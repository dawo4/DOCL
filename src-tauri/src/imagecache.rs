//! 详情页图片代理与本地磁盘缓存。
//!
//! 前端把图片地址交给后端，后端校验协议 / 主机 / 大小 / 格式后下载并落盘，
//! 返回 `data:image/...;base64,...`。同一地址第二次直接读本地缓存。
//!
//! 国内无代理时境外图片 CDN 仍可能不可达，失败由前端显示占位，不影响页面其余内容。

use crate::config;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use sha1::{Digest, Sha1};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

/// 单张图片上限 8 MB
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// 最多跟随 3 次重定向
const MAX_REDIRECTS: usize = 3;
/// 本地图片缓存总上限 256 MB
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
/// 同时下载的图片数量上限，避免详情页图库一次打开大量连接
const MAX_CONCURRENT_FETCHES: usize = 6;

fn fetch_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_FETCHES))
}

fn blocked_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || o[0] == 0
        // 100.64.0.0/10 运营商级 NAT
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // 注意：198.18.0.0/15 虽然属于基准测试保留网段，但 Clash / mihomo 等
        // TUN fake-IP 默认也使用它；该网段不可路由到本机或局域网，放行才能让
        // 开启 fake-IP 的用户正常加载详情页图片（否则所有代理图片都会被判为内网）
        // 192.0.0.0/24 协议保留
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        // 192.88.99.0/24 6to4 中继任播
        || (o[0] == 192 && o[1] == 88 && o[2] == 99)
        // 240.0.0.0/4 保留与广播
        || o[0] >= 240
}

fn blocked_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4() {
        return blocked_v4(v4);
    }
    let seg = ip.segments();
    let unspecified = seg.iter().all(|value| *value == 0);
    let loopback = seg == [0, 0, 0, 0, 0, 0, 0, 1];
    // fc00::/7 唯一本地地址
    let unique_local = (seg[0] & 0xfe00) == 0xfc00;
    // fe80::/10 链路本地地址
    let link_local = (seg[0] & 0xffc0) == 0xfe80;
    let multicast = (seg[0] & 0xff00) == 0xff00;
    // 2001:db8::/32 文档地址
    let documentation = seg[0] == 0x2001 && seg[1] == 0x0db8;
    unspecified || loopback || unique_local || link_local || multicast || documentation
}

fn blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => blocked_v6(v6),
    }
}

/// 解析 WHATWG 风格的 IPv4 字面量（`127.1`、`0177.0.0.1`、`2130706433` 等）。
/// url crate 大多数情况下会先规范化，这里再兜底识别非标准写法，避免漏过内网地址。
fn legacy_ipv4(host: &str) -> Option<Ipv4Addr> {
    let trimmed = host.trim_end_matches('.');
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut numbers: Vec<u64> = Vec::with_capacity(parts.len());
    for part in &parts {
        if part.is_empty() {
            return None;
        }
        let (radix, digits) = if let Some(rest) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (16, rest)
        } else if part.len() > 1 && part.starts_with('0') {
            (8, &part[1..])
        } else {
            (10, *part)
        };
        if digits.is_empty() || !digits.chars().all(|ch| ch.is_digit(radix)) {
            return None;
        }
        numbers.push(u64::from_str_radix(digits, radix).ok()?);
    }
    let last = numbers.pop()?;
    if numbers.iter().any(|value| *value > 255) {
        return None;
    }
    let max_last = 1u64.checked_shl(8 * (4 - numbers.len()) as u32)?;
    if last >= max_last {
        return None;
    }
    let mut value = last;
    for (index, part) in numbers.iter().enumerate() {
        value += part << (8 * (3 - index));
    }
    Some(Ipv4Addr::from(value as u32))
}

/// 校验图片地址：只允许公网 http(s)、标准端口，拒绝本机 / 内网地址与账号信息。
pub fn validate_image_url(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw.trim()).context("图片地址无效")?;
    match url.scheme() {
        "http" | "https" => {}
        _ => bail!("只允许 http/https 图片地址"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("图片地址不能包含账号信息");
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("图片地址缺少主机名"))?
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        bail!("图片地址缺少主机名");
    }
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        bail!("不允许访问本地地址");
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if blocked_ip(ip) {
            bail!("不允许访问内网地址");
        }
    } else if let Some(v4) = legacy_ipv4(&host) {
        if blocked_v4(v4) {
            bail!("不允许访问内网地址");
        }
    } else if !host.contains('.') {
        // 没有点的主机名通常是内网短名或纯数字 IP，一律拒绝
        bail!("图片地址主机名无效");
    }
    if let Some(port) = url.port() {
        let standard = (url.scheme() == "http" && port == 80)
            || (url.scheme() == "https" && port == 443);
        if !standard {
            bail!("不允许使用非标准端口");
        }
    }
    Ok(url)
}

/// 解析后的所有地址都必须是公网地址，防止域名解析到内网造成 SSRF。
fn ensure_public_addrs(addrs: &[std::net::SocketAddr]) -> Result<()> {
    if addrs.is_empty() {
        bail!("图片主机无法解析");
    }
    if addrs.iter().any(|addr| blocked_ip(addr.ip())) {
        bail!("不允许访问内网地址");
    }
    Ok(())
}

fn resolver_error(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(std::io::Error::new(
        std::io::ErrorKind::Other,
        message.into(),
    ))
}

/// 图片专用 DNS 解析器：在真正建立连接时解析并校验全部 IP，
/// 防止“预检时解析到公网、连接时又解析到内网”的 DNS 重绑定。
struct SafePublicResolver;

impl Resolve for SafePublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name
            .as_str()
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        Box::pin(async move {
            // 系统代理可能使用 localhost / 127.0.0.1，仅对代理本身放行回环地址；
            // 图片目标 URL 的本地地址已在 validate_image_url 入口及每次重定向时拒绝。
            if host == "localhost" {
                let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                    .await
                    .map_err(|error| resolver_error(format!("图片主机名解析失败：{error}")))?
                    .collect();
                if addrs.is_empty() {
                    return Err(resolver_error("图片主机无法解析"));
                }
                return Ok(Box::new(addrs.into_iter()) as Addrs);
            }
            if let Ok(ip) = host.parse::<IpAddr>() {
                if blocked_ip(ip) && !ip.is_loopback() {
                    return Err(resolver_error("不允许访问内网地址"));
                }
                let addrs: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(addrs);
            }
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|error| resolver_error(format!("图片主机名解析失败：{error}")))?
                .collect();
            ensure_public_addrs(&resolved).map_err(|error| resolver_error(error.to_string()))?;
            let addrs: Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

/// 全局复用的图片客户端：固定使用 SafePublicResolver，连接时校验解析结果。
fn image_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::http::image_client_builder()
                .dns_resolver(Arc::new(SafePublicResolver))
                .build()
                .expect("无法创建图片 HTTP 客户端")
        })
        .clone()
}

/// 对主机名做 DNS 解析并校验全部结果；已是公网 IP 字面量时直接返回。
async fn ensure_public_host(url: &reqwest::Url) -> Result<()> {
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("图片地址缺少主机名"))?
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        if blocked_ip(ip) {
            bail!("不允许访问内网地址");
        }
        return Ok(());
    }
    if let Some(v4) = legacy_ipv4(&host) {
        if blocked_v4(v4) {
            bail!("不允许访问内网地址");
        }
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .context("图片主机名解析失败")?
        .collect();
    ensure_public_addrs(&addrs)
}

/// 识别 SVG（shields.io 等徽章常用）：只接受以 `<svg` 或 XML 声明开头的文本，
/// 并拒绝内嵌脚本 / 外部框架等危险内容。SVG 通过 `<img src="data:...">` 渲染，
/// 浏览器不会执行其中的脚本，这里再做一层保守过滤。
fn sniff_svg(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let trimmed = prefix.trim_start_matches('\u{feff}').trim_start();
    let lower_prefix = trimmed.to_ascii_lowercase();
    let starts_svg = lower_prefix.starts_with("<svg");
    let xml_has_svg =
        lower_prefix.starts_with("<?xml") && lower_prefix.find("<svg").is_some_and(|pos| pos < 512);
    if !starts_svg && !xml_has_svg {
        return None;
    }
    let full = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    for bad in [
        "<script",
        "<foreignobject",
        "<iframe",
        "<embed",
        "<object",
        "javascript:",
        " onload=",
        " onerror=",
    ] {
        if full.contains(bad) {
            return None;
        }
    }
    Some("image/svg+xml")
}

/// 按文件魔数识别图片格式；不信任服务端返回的 Content-Type。
/// 位图按魔数识别；SVG 仅接受安全徽章类内容。
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    sniff_svg(bytes)
}

fn encode_data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

fn cache_dir() -> PathBuf {
    config::data_dir().join("cache").join("images")
}

fn url_key(url: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(url.trim().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_cached_image(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = sniff_image_mime(&bytes)?;
    Some(encode_data_url(mime, &bytes))
}

fn prune_cache(dir: &Path, keep: &Path, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        total = total.saturating_add(meta.len());
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        files.push((path, meta.len(), modified));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// 从单个地址下载图片（手动跟随重定向并逐跳校验），返回原始字节。
async fn download_image_bytes(
    client: &reqwest::Client,
    mut current: reqwest::Url,
) -> Result<Vec<u8>> {
    let mut redirects = 0usize;
    loop {
        ensure_public_host(&current).await?;
        let response = client
            .get(current.clone())
            .header(
                reqwest::header::ACCEPT,
                "image/webp,image/png,image/jpeg,image/gif,image/bmp,*/*;q=0.5",
            )
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .with_context(|| {
                format!(
                    "请求图片失败：{}",
                    current.host_str().unwrap_or("未知主机")
                )
            })?;
        let status = response.status();
        if status.is_redirection() {
            if redirects >= MAX_REDIRECTS {
                bail!("图片重定向次数过多");
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .trim()
                .to_string();
            if location.is_empty() {
                bail!("图片重定向缺少目标地址");
            }
            let next = current.join(&location).context("图片重定向地址无效")?;
            current = validate_image_url(next.as_str())?;
            redirects += 1;
            continue;
        }
        if !status.is_success() {
            bail!("图片请求失败：HTTP {status}");
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_IMAGE_BYTES)
        {
            bail!("图片超过 8 MB 限制");
        }
        // 没有 Content-Length 的 chunked 响应边读边计数，超限立即中断，避免整包进内存
        let mut bytes: Vec<u8> = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("读取图片响应失败")?;
            if bytes.len() as u64 + chunk.len() as u64 > MAX_IMAGE_BYTES {
                bail!("图片超过 8 MB 限制");
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            bail!("图片内容为空");
        }
        return Ok(bytes);
    }
}

/// 下载图片并返回 data URL。命中缓存时不再发起网络请求。
pub async fn fetch_image(raw_url: &str) -> Result<String> {
    validate_image_url(raw_url)?;
    let dir = cache_dir();
    let path = dir.join(url_key(raw_url));
    if let Some(data_url) = read_cached_image(&path) {
        return Ok(data_url);
    }
    let _permit = fetch_semaphore()
        .acquire()
        .await
        .map_err(|_| anyhow!("图片下载队列不可用"))?;
    let client = image_client();
    // 官方图片 CDN 失败时按下载层候选顺序尝试镜像（如 Modrinth / ForgeCDN）
    let mut candidates: Vec<String> = Vec::new();
    for candidate in crate::sources::candidates(raw_url, true) {
        if !candidates.iter().any(|item| item == &candidate) {
            candidates.push(candidate);
        }
    }
    if candidates.is_empty() {
        candidates.push(raw_url.to_string());
    }
    let mut last_error: Option<anyhow::Error> = None;
    for candidate in candidates {
        let Ok(url) = validate_image_url(&candidate) else {
            continue;
        };
        match download_image_bytes(&client, url).await {
            Ok(bytes) => match sniff_image_mime(&bytes) {
                Some(mime) => {
                    let _ = config::write_atomic(&path, &bytes);
                    prune_cache(&dir, &path, MAX_CACHE_BYTES);
                    return Ok(encode_data_url(mime, &bytes));
                }
                // 镜像偶尔会把错误页当成 200 返回，继续尝试下一个候选
                None => last_error = Some(anyhow!("不支持的图片格式")),
            },
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("图片下载失败")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_public_image_urls() {
        for url in [
            "https://cdn.modrinth.com/data/a/images/b.webp",
            "https://media.forgecdn.net/attachments/1/2/3.png",
            "http://apps.modpacks.ch/modpacks/art/115/logo.png",
            "https://i.imgur.com/YTuxxOL.png",
            "https://cdn.modrinth.com:443/data/a.png",
        ] {
            assert!(validate_image_url(url).is_ok(), "应允许：{url}");
        }
    }

    #[test]
    fn rejects_unsafe_or_internal_image_urls() {
        for url in [
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "ftp://example.com/a.png",
            "https://user:pass@example.com/a.png",
            "https://example.com:8443/a.png",
            "http://localhost/a.png",
            "http://localhost./a.png",
            "http://sub.localhost/a.png",
            "http://127.1/a.png",
            "http://0177.0.0.1/a.png",
            "http://127.0.0.1./a.png",
            "http://printer.local/a.png",
            "http://intranet/a.png",
            "http://127.0.0.1/a.png",
            "http://10.0.0.1/a.png",
            "http://172.16.0.1/a.png",
            "http://192.168.1.2/a.png",
            "http://169.254.1.1/a.png",
            "http://100.64.0.1/a.png",
            "http://0.0.0.0/a.png",
            "http://[::1]/a.png",
            "http://[fd00::1]/a.png",
            "http://[fe80::1]/a.png",
            "http://[::ffff:127.0.0.1]/a.png",
            "http://2130706433/a.png",
        ] {
            assert!(validate_image_url(url).is_err(), "应拒绝：{url}");
        }
    }

    #[test]
    fn legacy_ipv4_is_parsed_and_blocked() {
        assert_eq!(legacy_ipv4("127.1"), Some(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(legacy_ipv4("0177.0.0.1"), Some(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(legacy_ipv4("2130706433"), Some(Ipv4Addr::new(127, 0, 0, 1)));
        assert_eq!(legacy_ipv4("8.8.8.8"), Some(Ipv4Addr::new(8, 8, 8, 8)));
        assert_eq!(legacy_ipv4("evil.example.com"), None);
    }

    #[test]
    fn allows_tun_fake_ip_range() {
        // Clash TUN fake-IP 常见地址，不能当成内网地址拦截
        assert!(validate_image_url("https://198.18.0.112/a.png").is_ok());
        let addrs: Vec<SocketAddr> = vec!["198.18.0.112:443".parse().unwrap()];
        assert!(ensure_public_addrs(&addrs).is_ok());
    }

    #[test]
    fn rejects_dns_results_pointing_to_internal_addresses() {
        use std::net::SocketAddr;
        let public: Vec<SocketAddr> = vec!["8.8.8.8:443".parse().unwrap()];
        assert!(ensure_public_addrs(&public).is_ok());
        for addr in [
            "127.0.0.1:443",
            "10.0.0.1:443",
            "172.16.0.1:443",
            "192.168.1.1:443",
            "169.254.1.1:443",
            "100.64.0.1:443",
            "0.0.0.0:443",
            "240.0.0.1:443",
            "[::1]:443",
            "[fd00::1]:443",
            "[fe80::1]:443",
        ] {
            let addrs: Vec<SocketAddr> = vec![addr.parse().unwrap()];
            assert!(ensure_public_addrs(&addrs).is_err(), "应拒绝解析结果：{addr}");
        }
        // 同一域名只要有一个内网地址就整体拒绝
        let mixed: Vec<SocketAddr> = vec![
            "8.8.8.8:443".parse().unwrap(),
            "127.0.0.1:443".parse().unwrap(),
        ];
        assert!(ensure_public_addrs(&mixed).is_err());
        assert!(ensure_public_addrs(&[]).is_err());
    }

    #[test]
    fn sniffs_image_magic_bytes() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0];
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0, 0];
        let gif = b"GIF89a\x01\x00";
        let webp = b"RIFF\x00\x00\x00\x00WEBPVP8 ";
        let bmp = b"BM\x00\x00\x00\x00";
        assert_eq!(sniff_image_mime(&png), Some("image/png"));
        assert_eq!(sniff_image_mime(&jpeg), Some("image/jpeg"));
        assert_eq!(sniff_image_mime(gif), Some("image/gif"));
        assert_eq!(sniff_image_mime(webp), Some("image/webp"));
        assert_eq!(sniff_image_mime(bmp), Some("image/bmp"));
        assert_eq!(
            sniff_image_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(
            sniff_image_mime(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_image_mime(b"<html></html>"), None);
        assert_eq!(sniff_image_mime(b"<svg><script>alert(1)</script></svg>"), None);
        assert_eq!(
            sniff_image_mime(b"<svg><foreignObject><div>x</div></foreignObject></svg>"),
            None
        );
        assert_eq!(sniff_image_mime(b""), None);
    }

    #[test]
    fn encodes_data_url_from_bytes() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let url = encode_data_url("image/png", &png);
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.ends_with("iVBORw0KGgo="));
    }

    #[test]
    fn url_key_is_stable_sha1_hex() {
        let key = url_key("https://cdn.modrinth.com/a.png");
        assert_eq!(key.len(), 40);
        assert!(key.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(key, url_key("  https://cdn.modrinth.com/a.png  "));
    }

    /// 手动验收用：真实下载一张图片并确认命中本地缓存
    #[test]
    #[ignore]
    fn live_fetches_and_caches_image() {
        let url = "https://cdn.modrinth.com/data/AANobbMI/images/d84313e6f57dc9e7896961dbd2dfc2689d482758_350.webp";
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let data_url = runtime.block_on(fetch_image(url)).unwrap();
        assert!(data_url.starts_with("data:image/webp;base64,"));
        let cached = read_cached_image(&cache_dir().join(url_key(url))).unwrap();
        assert_eq!(cached, data_url);
    }
}
