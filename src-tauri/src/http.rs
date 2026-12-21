use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 读取 Windows「Internet 选项」里的系统代理，国内直连不到的 API
/// （CurseForge、部分 Mojang 接口）需要走用户已配置的代理。
fn system_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(
                r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                KEY_READ,
            )
            .ok()?;
        let enabled: u32 = key.get_value("ProxyEnable").ok()?;
        if enabled == 0 {
            return None;
        }
        let server: String = key.get_value("ProxyServer").ok()?;
        let server = server.trim();
        if server.is_empty() {
            return None;
        }
        // 可能是 "127.0.0.1:7897" 或 "http=127.0.0.1:7897;https=127.0.0.1:7897"
        let address = if let Some((_, value)) = server
            .split(';')
            .filter_map(|part| part.split_once('='))
            .find(|(scheme, _)| scheme.eq_ignore_ascii_case("http"))
        {
            value
        } else if server.contains('=') {
            server
                .split(';')
                .filter_map(|part| part.split_once('='))
                .map(|(_, value)| value)
                .next()
                .unwrap_or(server)
        } else {
            server
        };
        let address = address.trim();
        if address.is_empty() {
            return None;
        }
        if address.contains("://") {
            Some(address.to_string())
        } else {
            Some(format!("http://{address}"))
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 系统里可能设置了代理但代理软件没启动，先探测一下可用性，
/// 否则所有请求都会因为连不上代理而失败。
fn proxy_reachable(address: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let target = address
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    if let Ok(mut addrs) = target.to_socket_addrs() {
        if let Some(addr) = addrs.next() {
            return TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok();
        }
    }
    false
}

/// 给 Java 子进程用的系统代理地址，已确认端口可连接。
pub fn usable_system_proxy() -> Option<String> {
    system_proxy().filter(|address| proxy_reachable(address))
}

/// 系统是否配置了代理（只读注册表，不做连通性探测）。
/// 未配置代理时通常处于国内直连环境，免费翻译会优先走无需代理的接口。
pub(crate) fn proxy_configured() -> bool {
    system_proxy().is_some()
}

/// 本地服务与国内镜像不走代理
fn proxy_bypass(host: &str) -> bool {
    matches!(
        host,
        "localhost" | "127.0.0.1" | "::1" | "bmclapi2.bangbang93.com" | "bmclapi.bangbang93.com"
    )
}

/// 代理可达性缓存：切换 VPN 后系统代理可能变化，每次请求都探测会阻塞，
/// 这里按地址缓存 10 秒。
fn proxy_reachable_cached(address: &str) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<String, (bool, Instant)>>> = OnceLock::new();
    static PROBING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    const TTL: Duration = Duration::from_secs(10);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let probing = PROBING.get_or_init(|| Mutex::new(HashSet::new()));
    let cached = cache
        .lock()
        .ok()
        .and_then(|map| map.get(address).copied());

    match cached {
        Some((reachable, checked)) if checked.elapsed() < TTL => reachable,
        Some((reachable, _)) => {
            // 缓存过期时返回旧值，同时交给后台线程刷新；
            // 不能在 reqwest 的同步代理回调里做 DNS/TCP 探测并持锁，否则会阻塞 async worker
            let should_probe = probing
                .lock()
                .map(|mut set| set.insert(address.to_string()))
                .unwrap_or(false);
            if should_probe {
                let address = address.to_string();
                std::thread::spawn(move || {
                    let reachable = proxy_reachable(&address);
                    if let Ok(mut map) = cache.lock() {
                        map.insert(address.clone(), (reachable, Instant::now()));
                    }
                    if let Ok(mut set) = probing.lock() {
                        set.remove(&address);
                    }
                });
            }
            reachable
        }
        None => {
            // 首次没有缓存：同步探一次，保证第一批请求能用上代理；之后走后台刷新
            let reachable = proxy_reachable(address);
            if let Ok(mut map) = cache.lock() {
                map.insert(address.to_string(), (reachable, Instant::now()));
            }
            reachable
        }
    }
}

fn base_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("DOCL/", env!("CARGO_PKG_VERSION"), " (Minecraft Launcher)"))
        .connect_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(16)
        // VPN / 网络切换后旧连接会失效，缩短空闲复用窗口，尽快换新连接
        .pool_idle_timeout(Duration::from_secs(20))
        // 每请求读取系统代理：切换 VPN 改变代理端口或开关后无需重启启动器
        .proxy(reqwest::Proxy::custom(|url| {
            if proxy_bypass(url.host_str()?) {
                return None;
            }
            let address = system_proxy()?;
            if !proxy_reachable_cached(&address) {
                return None;
            }
            reqwest::Url::parse(&address).ok()
        }))
}

pub fn client() -> reqwest::Client {
    base_builder().build().expect("无法创建 HTTP 客户端")
}

/// 图片代理专用客户端构建器：禁用自动重定向，由调用方逐跳校验目标地址后再跟随，
/// 并由图片缓存模块挂上“连接前校验公网地址”的自定义 DNS 解析器。
pub(crate) fn image_client_builder() -> reqwest::ClientBuilder {
    base_builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
}

#[cfg(test)]
mod tests {
    use super::proxy_bypass;

    #[test]
    fn bypasses_local_and_mirror_hosts() {
        assert!(proxy_bypass("localhost"));
        assert!(proxy_bypass("127.0.0.1"));
        assert!(proxy_bypass("::1"));
        assert!(proxy_bypass("bmclapi2.bangbang93.com"));
        assert!(proxy_bypass("bmclapi.bangbang93.com"));
        assert!(!proxy_bypass("api.github.com"));
        assert!(!proxy_bypass("cdn.jsdelivr.net"));
    }
}
