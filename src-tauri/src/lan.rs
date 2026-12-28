use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 2, 60);
const PORT: u16 = 4445;
/// 广播里没写端口时按 Minecraft 默认端口连；4445 是发现端口，不能拿来连游戏
const DEFAULT_GAME_PORT: u16 = 25565;
const ROOM_TTL: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LanRoom {
    pub id: String,
    pub motd: String,
    pub host: String,
    pub port: u16,
    pub address: String,
    pub last_seen: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LanView {
    pub rooms: Vec<LanRoom>,
    pub error: Option<String>,
}

/// 直连目标，负责统一 host/port 的格式。
#[derive(Debug, Clone)]
pub struct ServerTarget {
    pub host: String,
    pub port: u16,
}

impl ServerTarget {
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

struct LanState {
    rooms: HashMap<String, LanRoom>,
    error: Option<String>,
}

static STATE: OnceLock<Mutex<LanState>> = OnceLock::new();

fn state() -> &'static Mutex<LanState> {
    STATE.get_or_init(|| {
        Mutex::new(LanState {
            rooms: HashMap::new(),
            error: None,
        })
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn between(text: &str, start: &str, end: &str) -> Option<String> {
    let from = text.find(start)? + start.len();
    let rest = &text[from..];
    let to = rest.find(end)?;
    Some(rest[..to].to_string())
}

fn split_address(raw: &str, fallback_host: &str) -> (String, u16) {
    let value = raw.trim();
    if value.is_empty() {
        return (fallback_host.to_string(), PORT);
    }
    if let Some(rest) = value.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .and_then(|port| port.parse::<u16>().ok())
                .unwrap_or(DEFAULT_GAME_PORT);
            return (host.to_string(), port);
        }
    }
    if value.chars().all(|ch| ch.is_ascii_digit()) {
        // 纯数字是端口；解析失败说明超出 0-65535，不能退回发现端口 4445
        return (fallback_host.to_string(), value.parse::<u16>().unwrap_or(DEFAULT_GAME_PORT));
    }
    match value.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) => (
            host.to_string(),
            port.parse::<u16>().unwrap_or(DEFAULT_GAME_PORT),
        ),
        // 只给了主机名：按 Minecraft 默认端口处理，4445 是发现端口，不能拿来连游戏
        _ => (value.to_string(), DEFAULT_GAME_PORT),
    }
}

/// `[ADDR]` 里可能填 0.0.0.0、回环、组播或 APIPA，这些地址拿去连接必然失败。
/// 遇到这种就退回广播包的真实来源地址，宁可用源地址也不要一个连不上的房间。
fn preferred_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return !(ip.is_unspecified()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_multicast()
            || ip.is_broadcast());
    }
    if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        let first = ip.segments()[0];
        return !(ip.is_unspecified()
            || ip.is_loopback()
            // fe80::/10 链路本地、ff00::/8 组播
            || (first & 0xffc0) == 0xfe80
            || (first & 0xff00) == 0xff00);
    }
    !host.eq_ignore_ascii_case("localhost")
}

fn parse_room(payload: &str, source: SocketAddr) -> Option<LanRoom> {
    let text = payload.trim();
    let fallback_host = source.ip().to_string();
    let motd = between(text, "[MOTD]", "[/MOTD]").unwrap_or_default();
    let raw_address = between(text, "[ADDR]", "[/ADDR]").or_else(|| between(text, "[AD]", "[/AD]"));

    let (raw_host, port) = if let Some(raw) = raw_address {
        split_address(&raw, &fallback_host)
    } else if let Some(rest) = text.strip_prefix("[ADVERTISED]") {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Advertised {
            motd: String,
            port: u16,
        }
        let advertised: Advertised = serde_json::from_str(rest).ok()?;
        (
            fallback_host.clone(),
            if advertised.port == 0 {
                DEFAULT_GAME_PORT
            } else {
                advertised.port
            },
        )
    } else {
        return None;
    };

    let host = raw_host.trim();
    if host.is_empty() || port == 0 {
        return None;
    }
    let host = if preferred_host(host) {
        host.to_string()
    } else {
        fallback_host
    };
    // IPv6 房间地址要带方括号，否则「host:port」会被再解析一次成主机名 + 默认端口
    let address = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let title = motd.trim().to_string();
    Some(LanRoom {
        id: address.clone(),
        motd: if title.is_empty() {
            address.clone()
        } else {
            title
        },
        host,
        port,
        address,
        last_seen: now_secs(),
    })
}

fn prune(state: &mut LanState) {
    let now = now_secs();
    state
        .rooms
        .retain(|_, room| now.saturating_sub(room.last_seen) <= ROOM_TTL);
}

/// 打开监听 4445 的 UDP 套接字。
/// PCL / HMCL / 另一个 DOCL 也会监听这个端口，先开 SO_REUSEADDR：
/// 双方都开了 reuse 时能同时收组播；对方独占时绑定会失败，只能等它退出。
fn bind_socket(port: u16) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    let address = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    socket.bind(&address.into())?;
    Ok(socket.into())
}

/// 在所有本地 IPv4 网卡上加入组播组。
///
/// 只用 INADDR_ANY 时 Windows 只按默认路由选一块网卡；装了 VPN、游戏加速器或
/// 虚拟机网卡后，默认路由可能落在虚拟网卡上，就收不到同一局域网里 Minecraft 的广播。
fn join_group(socket: &UdpSocket) -> std::io::Result<()> {
    let mut last_error: Option<std::io::Error> = None;
    let mut joined = false;
    let interfaces = std::iter::once(Ipv4Addr::UNSPECIFIED).chain(local_ipv4_addresses());
    for interface in interfaces {
        match socket.join_multicast_v4(&GROUP, &interface) {
            Ok(()) => joined = true,
            // 定期重复加入时，同一网卡会返回「已在组内」，按成功处理
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => joined = true,
            Err(err) => last_error = Some(err),
        }
    }
    if joined {
        Ok(())
    } else {
        Err(last_error.unwrap_or_else(|| std::io::Error::other("没有可用的 IPv4 网卡")))
    }
}

/// 当前机器可用于局域网联机的 IPv4 地址列表（已过滤回环、链路本地与未指定地址）。
pub(crate) fn local_ipv4_addresses() -> Vec<Ipv4Addr> {
    local_ipv4_addresses_impl()
}

/// 把本机全部局域网 IPv4 拼成 `ip:port`，供本地开服页展示。
pub fn lan_addresses(port: u16) -> Vec<String> {
    local_ipv4_addresses()
        .into_iter()
        .map(|ip| format!("{ip}:{port}"))
        .collect()
}

/// 从公网 IP 接口返回的文本里提取第一个 IPv4 地址。
pub(crate) fn extract_ipv4(text: &str) -> Option<String> {
    text.split(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .find(|token| token.parse::<std::net::Ipv4Addr>().is_ok())
        .map(str::to_string)
}

#[cfg(windows)]
fn local_ipv4_addresses_impl() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 16 * 1024;
    // 用 u64 承载，保证内存按 8 字节对齐，直接当 IP_ADAPTER_ADDRESSES_LH 链表读
    let mut buffer: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
    // SAFETY: 缓冲区按 8 字节对齐且长度不小于 GetAdaptersAddresses 要求的 size；
    // 返回的链表只在 buffer 生命周期内使用，遍历时只读取指针字段。
    unsafe {
        let mut code = GetAdaptersAddresses(
            AF_INET as u32,
            flags,
            std::ptr::null(),
            buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
            &mut size,
        );
        if code == ERROR_BUFFER_OVERFLOW {
            buffer.resize((size as usize).div_ceil(8), 0);
            code = GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut size,
            );
        }
        if code != 0 {
            return Vec::new();
        }

        let mut addresses = Vec::new();
        let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            // IfOperStatusUp = 1；断开的 TAP / Wi-Fi Direct 网卡参与组播会返回 10022
            if (*adapter).OperStatus != 1 {
                adapter = (*adapter).Next;
                continue;
            }
            // IF_TYPE_SOFTWARE_LOOPBACK = 24；跳过挂在回环上的代理/VPN 地址
            if (*adapter).IfType == 24 {
                adapter = (*adapter).Next;
                continue;
            }
            let mut unicast = (*adapter).FirstUnicastAddress;
            while !unicast.is_null() {
                let sockaddr = (*unicast).Address.lpSockaddr;
                if !sockaddr.is_null() {
                    // sockaddr_in：family(2) + port(2) + addr(4)，IPv4 固定 16 字节
                    let raw = std::slice::from_raw_parts(sockaddr as *const u8, 16);
                    if u16::from_ne_bytes([raw[0], raw[1]]) == AF_INET {
                        let ip = Ipv4Addr::new(raw[4], raw[5], raw[6], raw[7]);
                        // 169.254/16 是 APIPA，0.0.0.0 也不能用于加入组播
                        if !ip.is_loopback()
                            && !ip.is_link_local()
                            && !ip.is_unspecified()
                            && !addresses.contains(&ip)
                        {
                            addresses.push(ip);
                        }
                    }
                }
                unicast = (*unicast).Next;
            }
            adapter = (*adapter).Next;
        }
        addresses
    }
}

#[cfg(not(windows))]
fn local_ipv4_addresses_impl() -> Vec<Ipv4Addr> {
    Vec::new()
}

fn receive(socket: UdpSocket) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(800)));
    let mut buffer = [0u8; 4096];
    // 网卡切换（插网线 / 连 Wi-Fi / 开关 VPN）后组播成员关系会失效，定期重新加入
    let mut last_join = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    loop {
        if last_join.elapsed() >= Duration::from_secs(30) {
            last_join = Instant::now();
            match join_group(&socket) {
                Ok(()) => state().lock().unwrap().error = None,
                Err(err) => {
                    state().lock().unwrap().error = Some(format!(
                        "加入局域网组播失败（{err}）。如果开了 VPN / 游戏加速器，请先关闭后重试。"
                    ));
                }
            }
        }
        match socket.recv_from(&mut buffer) {
            Ok((len, source)) => {
                if let Ok(text) = std::str::from_utf8(&buffer[..len]) {
                    if let Some(room) = parse_room(text, source) {
                        let mut guard = state().lock().unwrap();
                        guard.error = None;
                        guard.rooms.insert(room.address.clone(), room);
                    }
                }
            }
            Err(_) => {}
        }
        let mut guard = state().lock().unwrap();
        prune(&mut guard);
    }
}

/// 4445 会被 Minecraft 本体或其他启动器短暂占用，绑定失败不能一走了之，
/// 否则端口释放后界面还会一直挂着旧的错误。
fn listen() {
    loop {
        match bind_socket(PORT) {
            Ok(socket) => {
                state().lock().unwrap().error = None;
                receive(socket);
                return;
            }
            Err(err) => {
                state().lock().unwrap().error = Some(format!(
                    "局域网端口 {PORT} 被占用（{err}）。可能是 PCL / HMCL 或另一个 DOCL 实例在监听，关闭后会自动重试。"
                ));
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
}

pub fn start() {
    std::thread::spawn(listen);
}

pub fn rooms() -> LanView {
    let mut guard = state().lock().unwrap();
    prune(&mut guard);
    let mut rooms: Vec<LanRoom> = guard.rooms.values().cloned().collect();
    rooms.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
    LanView {
        rooms,
        error: guard.error.clone(),
    }
}

/// 加入局域网房间前的连通性探测：只建立 TCP 连接，不做状态握手。
/// 把「连不上」提前暴露到界面，避免玩家进入游戏后才看到英文报错。
pub async fn probe(target: &ServerTarget, timeout_ms: u64) -> Result<()> {
    let limit = std::time::Duration::from_millis(timeout_ms.clamp(300, 5000));
    let connect = tokio::net::TcpStream::connect((target.host.as_str(), target.port));
    match tokio::time::timeout(limit, connect).await {
        Ok(Ok(stream)) => {
            drop(stream);
            Ok(())
        }
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
            bail!("对方没有在这个端口上开房间（连接被拒绝）")
        }
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::TimedOut => {
            bail!("连接超时，可能被防火墙拦截")
        }
        // 其余多是「没有路由 / 网段不同」，直接给用户可读原因，别把英文系统错误抛到界面
        Ok(Err(err)) => bail!("无法连接到这个地址（{err}），可能不在同一网段"),
        Err(_) => bail!("连接超时（{} 毫秒无响应）", limit.as_millis()),
    }
}

pub fn parse_address(raw: &str) -> Result<ServerTarget> {
    let value = raw.trim();
    if value.is_empty() {
        bail!("请输入服务器地址");
    }
    if value.chars().any(|ch| ch.is_whitespace()) {
        bail!("服务器地址不能包含空格");
    }
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("IPv6 地址缺少右括号"))?;
        let port = match tail.trim() {
            "" => 25565,
            other => other
                .strip_prefix(':')
                .ok_or_else(|| anyhow::anyhow!("IPv6 地址格式应为 [地址]:端口"))?
                .parse::<u16>()?,
        };
        (host.to_string(), port)
    } else if value.matches(':').count() > 1 {
        (value.to_string(), 25565)
    } else {
        match value.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() => (host.to_string(), port.parse::<u16>()?),
            _ => (value.to_string(), 25565),
        }
    };
    if host.is_empty() {
        bail!("服务器地址不能为空");
    }
    if port == 0 {
        bail!("端口必须在 1-65535 之间");
    }
    Ok(ServerTarget { host, port })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ad_with_port_only() {
        let source: SocketAddr = "192.168.1.9:50000".parse().unwrap();
        let room = parse_room("[MOTD]朋友的存档[/MOTD][AD]54321[/AD]", source).unwrap();
        assert_eq!(room.motd, "朋友的存档");
        assert_eq!(room.host, "192.168.1.9");
        assert_eq!(room.port, 54321);
        assert_eq!(room.address, "192.168.1.9:54321");
        assert_eq!(room.id, "192.168.1.9:54321");
    }

    #[test]
    fn parse_addr_with_explicit_host() {
        let source: SocketAddr = "192.168.1.9:50000".parse().unwrap();
        let room = parse_room("[MOTD]旧版广播[/MOTD][ADDR]10.0.0.2:25565[/ADDR]", source).unwrap();
        assert_eq!(room.host, "10.0.0.2");
        assert_eq!(room.port, 25565);
    }

    /// 广播里写了 0.0.0.0 / 回环 / APIPA / localhost 时，要用数据包来源地址兜底，
    /// 否则玩家会连到一个必然失败的地址（典型报错：Network is unreachable）
    #[test]
    fn falls_back_when_advertised_host_is_unusable() {
        let source: SocketAddr = "192.168.43.7:50000".parse().unwrap();
        for bad in ["0.0.0.0", "127.0.0.1", "169.254.3.4", "localhost", "[::1]", "224.0.2.60"] {
            let payload = format!("[MOTD]x[/MOTD][ADDR]{bad}:25566[/ADDR]");
            let room = parse_room(&payload, source).unwrap();
            assert_eq!(room.host, "192.168.43.7", "{bad} 应退回广播来源地址");
            assert_eq!(room.port, 25566);
        }
    }

    /// 只广播主机名时按默认端口连，不能把发现端口 4445 当游戏端口
    #[test]
    fn host_only_address_uses_default_port() {
        let source: SocketAddr = "192.168.43.7:50000".parse().unwrap();
        let room = parse_room("[MOTD]x[/MOTD][ADDR]192.168.43.9[/ADDR]", source).unwrap();
        assert_eq!(room.host, "192.168.43.9");
        assert_eq!(room.port, DEFAULT_GAME_PORT);
    }

    /// 端口越界时退回默认游戏端口，不能落到发现端口 4445
    #[test]
    fn out_of_range_port_falls_back_to_game_port() {
        let source: SocketAddr = "192.168.43.7:50000".parse().unwrap();
        let room = parse_room("[MOTD]x[/MOTD][AD]70000[/AD]", source).unwrap();
        assert_eq!(room.port, DEFAULT_GAME_PORT);
        assert_ne!(room.port, PORT);
    }

    /// IPv6 房间地址要带方括号，否则地址回填后再解析会丢掉端口
    #[test]
    fn ipv6_room_address_keeps_port() {
        let source: SocketAddr = "192.168.43.7:50000".parse().unwrap();
        let room = parse_room("[MOTD]x[/MOTD][ADDR]2001:db8::1:25566[/ADDR]", source).unwrap();
        assert_eq!(room.port, 25566);
        assert_eq!(room.address, "[2001:db8::1]:25566");
        let parsed = parse_address(&room.address).unwrap();
        assert_eq!(parsed.port, 25566);
    }

    /// 网卡枚举不能把回环地址算进去，也不能因为缓冲区/链表格式而崩
    #[test]
    fn scans_local_ipv4_interfaces() {
        let addresses = local_ipv4_addresses();
        assert!(addresses.iter().all(|ip| !ip.is_loopback()));
        assert!(addresses.iter().all(|ip| !ip.is_link_local()));
    }

    /// 真实的组播回环：绑定端口、加入组播组后，要能收到同机发到组里的包
    #[test]
    fn receives_multicast_loopback() {
        let port = 40000 + (std::process::id() % 20000) as u16;
        let socket = match bind_socket(port) {
            Ok(socket) => socket,
            Err(_) => return, // 端口被占用等环境问题，跳过
        };
        if join_group(&socket).is_err() {
            return; // 环境不支持组播（极少见），跳过
        }
        let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
        let sender = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
        let payload = b"[MOTD]probe[/MOTD][AD]19999[/AD]";
        sender.send_to(payload, (GROUP, port)).unwrap();
        let mut buffer = [0u8; 512];
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((len, _)) = socket.recv_from(&mut buffer) {
                if buffer[..len] == payload[..] {
                    return;
                }
            }
        }
        panic!("组播回环收不到自己发出的数据包");
    }

    #[test]
    fn parse_direct_addresses() {
        let plain = parse_address("play.example.com").unwrap();
        assert_eq!(plain.host, "play.example.com");
        assert_eq!(plain.port, 25565);
        assert_eq!(plain.address(), "play.example.com:25565");

        let with_port = parse_address("192.168.1.2:25570").unwrap();
        assert_eq!(with_port.host, "192.168.1.2");
        assert_eq!(with_port.port, 25570);

        let ipv6 = parse_address("[::1]:25565").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.address(), "[::1]:25565");

        assert!(parse_address("  ").is_err());
        assert!(parse_address("bad host").is_err());
    }

    #[test]
    fn extracts_ipv4_from_public_ip_text() {
        assert_eq!(
            extract_ipv4("当前 IP：113.57.44.244  来自于：中国 湖北 武汉  联通").as_deref(),
            Some("113.57.44.244")
        );
        assert_eq!(
            extract_ipv4("{\"ip\":\"203.0.113.9\"}").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(extract_ipv4("no ip here"), None);
        assert_eq!(extract_ipv4("999.1.1.1"), None);
    }
}
