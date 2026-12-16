use crate::config::Config;
use crate::download::{self, ProgressState};
use anyhow::{anyhow, bail, Context, Result};
use futures::stream::{FuturesUnordered, StreamExt};
use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, USER_AGENT,
};
use reqwest::StatusCode;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 单个链接最多开几个连接；再高对源站和本机都没好处
const MAX_SEGMENTS: u32 = 8;
/// 小于这个体积不分块：小文件的分块开销比收益大
const SEGMENT_THRESHOLD: u64 = 4 * 1024 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_BUFFER: usize = 256 * 1024;
/// 单分块的速度探测窗口与下限：低于 256 KB/s 视为慢源，交给上层重试换源
const SLOW_PROBE_WINDOW: Duration = Duration::from_secs(6);
const SLOW_SEGMENT_BPS: f64 = 256.0 * 1024.0;

#[derive(Debug, Clone, Serialize)]
pub struct LinkMeta {
    pub url: String,
    pub final_url: String,
    pub file_name: String,
    pub size: u64,
    pub content_type: String,
    /// 服务器是否声明支持 Range；决定能不能开分块
    pub supports_range: bool,
    /// ETag / Last-Modified，用于校验分块续传对应的还是同一份文件
    pub validator: String,
    /// 按扩展名给出的初步分类；压缩包要下载后再细判
    pub kind: String,
    pub label: String,
}

#[derive(Debug, Serialize)]
pub struct LinkResult {
    pub path: String,
    pub file_name: String,
    pub size: u64,
    pub kind: String,
    pub label: String,
    pub sha1: String,
    /// 实际使用的连接数，1 表示单连接
    pub segments: u32,
}

struct RawMeta {
    final_url: String,
    size: u64,
    content_type: String,
    supports_range: bool,
    disposition: Option<String>,
    validator: String,
}

/// 统一整理用户输入：允许省略协议，其余协议直接拒绝。
fn normalize_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("请输入下载链接");
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = reqwest::Url::parse(&candidate).map_err(|_| anyhow!("链接格式不正确"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => bail!("只支持 http / https 链接（当前 {other}）"),
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        bail!("链接缺少域名");
    }
    Ok(parsed.to_string())
}

fn domain_blocked(host: &str, list: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    list.split([',', ';', '\n', '\r'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let entry = entry
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .to_ascii_lowercase();
            !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}")))
        })
}

fn ensure_allowed(cfg: &Config, host: &str) -> Result<()> {
    if domain_blocked(host, &cfg.link_domain_blacklist) {
        bail!("该域名在下载黑名单中：{host}");
    }
    Ok(())
}

fn check_size(cfg: &Config, size: u64) -> Result<()> {
    let limit = cfg.link_max_size_mb as u64 * 1024 * 1024;
    if limit > 0 && size > limit {
        bail!(
            "文件大小 {} 超过单文件上限 {} MB",
            human_size(size),
            cfg.link_max_size_mb
        );
    }
    Ok(())
}

/// 种子文件本身不该很大：超过这个体积直接拒绝，避免把未知大文件当种子抓。
const MAX_TORRENT_BYTES: u64 = 16 * 1024 * 1024;

/// `.torrent` 直链也要按普通链接的规则过一遍（协议、域名黑名单、体积上限），
/// 命中后返回真实的下载地址，避免 BT 通道绕过下载限制。
pub(crate) async fn check_torrent_url(
    client: &reqwest::Client,
    cfg: &Config,
    url: &str,
) -> Result<String> {
    let url = normalize_url(url)?;
    let parsed = reqwest::Url::parse(&url)?;
    ensure_allowed(cfg, parsed.host_str().unwrap_or(""))?;
    let raw = probe_headers(client, &url).await?;
    check_size(cfg, raw.size)?;
    if raw.size > MAX_TORRENT_BYTES {
        bail!(
            "种子文件大小 {} 超出限制（{} MB），已拒绝",
            human_size(raw.size),
            MAX_TORRENT_BYTES / (1024 * 1024)
        );
    }
    Ok(raw.final_url)
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_val(bytes[index + 1]), hex_val(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// 从 Content-Disposition 里取文件名，优先 RFC 5987 的 filename*。
fn file_name_from_disposition(value: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    for part in value.split(';') {
        let part = part.trim();
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let raw = part[10..].trim().trim_matches('"');            // 形如 UTF-8''%E4%B8%AD.zip，取第二个单引号之后的部分
            let payload = raw.splitn(3, '\'').nth(2).unwrap_or(raw);
            let decoded = percent_decode(payload).trim().to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if lower.starts_with("filename=") {
            let raw = part[9..].trim().trim_matches('"');
            let decoded = percent_decode(raw).trim().to_string();
            if !decoded.is_empty() {
                plain = Some(decoded);
            }
        }
    }
    plain
}

fn file_name_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let last = parsed.path_segments()?.filter(|part| !part.is_empty()).last()?;
    let decoded = percent_decode(last);
    (!decoded.trim().is_empty()).then_some(decoded)
}

pub(crate) fn sanitize_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = "download".into();
    }

    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        cleaned = format!("_{cleaned}");
    }

    // 文件名过长在 Windows 上会直接写失败，按字节截断并保留扩展名
    const MAX_NAME_BYTES: usize = 180;
    if cleaned.len() > MAX_NAME_BYTES {
        let path = Path::new(&cleaned);
        let ext = path.extension().and_then(|value| value.to_str()).unwrap_or("");
        // 扩展名自己也可能超长（`a.xxxx…`），先截短再算预算，否则拼回去还是超限
        let ext: String = ext.chars().take(16).collect();
        let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("");
        let budget = MAX_NAME_BYTES.saturating_sub(if ext.is_empty() {
            0
        } else {
            ext.len() + 1
        });
        let mut truncated = String::new();
        for ch in stem.chars() {
            if truncated.len() + ch.len_utf8() > budget {
                break;
            }
            truncated.push(ch);
        }
        if truncated.is_empty() {
            truncated = "download".into();
        }
        cleaned = if ext.is_empty() {
            truncated
        } else {
            format!("{truncated}.{ext}")
        };
    }
    cleaned
}

fn guess_kind(name: &str) -> (&'static str, &'static str) {
    let ext = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jar" => ("mods", "模组"),
        "mrpack" | "zip" | "mcworld" | "mctemplate" => ("archive", "压缩包"),
        "litematic" | "schem" | "schematic" | "nbt" => ("schematics", "投影文件"),
        "torrent" => ("torrent", "BT 种子"),
        _ => ("other", "文件"),
    }
}

/// 识别 Modrinth 项目页链接：`/mod/xxx`、`/resourcepack/xxx`，以及 `/version/<id>`。
fn modrinth_page(url: &reqwest::Url) -> Option<(String, String, Option<String>)> {
    let host = url.host_str()?;
    if !(host.eq_ignore_ascii_case("modrinth.com") || host.ends_with(".modrinth.com")) {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.filter(|part| !part.is_empty()).collect();
    if segments.len() < 2 {
        return None;
    }
    let category = segments[0];
    if !matches!(
        category,
        "mod" | "plugin" | "datapack" | "shader" | "resourcepack" | "project"
    ) {
        return None;
    }
    let version = (segments.len() >= 4 && segments[2] == "version")
        .then(|| segments[3].to_string())
        .filter(|value| !value.is_empty());
    Some((category.to_string(), segments[1].to_string(), version))
}

/// 项目页链接按当前实例的游戏版本与加载器挑一个文件，避免把网页当文件下载。
async fn resolve_modrinth(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: Option<&str>,
    category: &str,
    slug: &str,
    pinned_version: Option<&str>,
) -> Result<LinkMeta> {
    let (game_version, loader) = match version_id.filter(|value| !value.trim().is_empty()) {
        Some(id) => crate::instance::info(cfg, id)
            .map(|info| (info.game_version, info.loader))
            .unwrap_or_default(),
        None => (String::new(), String::new()),
    };
    // 链接明确指向某个版本时优先按版本 ID 取，取不到再退回最新匹配文件
    if let Some(version) = pinned_version {
        if let Ok(Some(file)) = crate::modrinth::version_file(client, version).await {
            let has_url = file
                .download_url
                .as_deref()
                .map(|value| !value.is_empty())
                .unwrap_or(false);
            if has_url {
                return meta_from_file(file, category, slug);
            }
        }
    }
    // 只有 Mod / 插件按加载器过滤；资源包、光影、数据包的 loader 字段不是实例加载器
    let loader_filter = if matches!(category, "mod" | "plugin") && !loader.is_empty() {
        Some(loader.as_str())
    } else {
        None
    };
    let files = crate::modrinth::files(
        client,
        slug,
        (!game_version.is_empty()).then_some(game_version.as_str()),
        loader_filter,
    )
    .await?;
    let Some(file) = files.into_iter().find(|file| file.download_url.is_some()) else {
        bail!("这个项目没有适配当前实例的文件，请换一个版本或先切换实例");
    };
    meta_from_file(file, category, slug)
}

fn meta_from_file(
    file: crate::curseforge::CfFileView,
    category: &str,
    slug: &str,
) -> Result<LinkMeta> {
    let Some(url) = file.download_url.clone().filter(|value| !value.is_empty()) else {
        bail!("项目「{slug}」没有可下载的文件");
    };
    let file_name = sanitize_file_name(&file.file_name);
    let (kind, label) = match category {
        "resourcepack" => ("resourcepacks", "资源包"),
        "shader" => ("shaderpacks", "光影包"),
        "datapack" => ("datapacks", "数据包"),
        "mod" | "plugin" => ("mods", "模组"),
        _ => guess_kind(&file_name),
    };
    Ok(LinkMeta {
        url: url.clone(),
        final_url: url,
        file_name,
        size: file.size,
        content_type: String::new(),
        supports_range: true,
        validator: String::new(),
        kind: kind.to_string(),
        label: label.to_string(),
    })
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    // bytes 0-0/12345
    let (_, total) = value.rsplit_once('/')?;
    total.trim().parse::<u64>().ok()
}

fn raw_from_response(resp: &reqwest::Response) -> RawMeta {
    let headers = resp.headers();
    let status = resp.status();
    let mut supports_range = status == StatusCode::PARTIAL_CONTENT
        || headers
            .get(ACCEPT_RANGES)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase().contains("bytes"))
            .unwrap_or(false);
    let mut size = resp.content_length().unwrap_or(0);
    if let Some(total) = headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range_total)
    {
        size = total;
        supports_range = true;
    }
    // 个别服务器 Range 返回 206 但没写 Content-Range，用总长度兜底
    if status == StatusCode::PARTIAL_CONTENT && size > 0 {
        supports_range = true;
    }
    RawMeta {
        final_url: resp.url().to_string(),
        size,
        content_type: headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string(),
        supports_range,
        disposition: headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
        validator: headers
            .get(ETAG)
            .or_else(|| headers.get(LAST_MODIFIED))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string(),
    }
}

/// 百度系站点对非浏览器 UA 的直链会直接返回 403，命中时换成它们认的固定值。
/// 这是经验补丁，只对这几个域名生效，不动全局 client 的 UA。
fn ua_for(url: &str) -> Option<&'static str> {
    let host = reqwest::Url::parse(url)
        .ok()?
        .host_str()?
        .to_ascii_lowercase();
    let baidu = host == "baidu.com"
        || host.ends_with(".baidu.com")
        || host.ends_with(".baidupcs.com")
        || host.ends_with(".baidupcs.net");
    baidu.then_some("LogStatistic")
}

/// 按域名给请求补 UA；不命中的站点沿用 client 的默认 UA。
fn with_ua(builder: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
    match ua_for(url) {
        Some(ua) => builder.header(USER_AGENT, ua),
        None => builder,
    }
}

async fn probe_headers(client: &reqwest::Client, url: &str) -> Result<RawMeta> {
    let mut head_meta: Option<RawMeta> = None;
    if let Ok(resp) = with_ua(client.head(url), url)
        .header(ACCEPT_ENCODING, "identity")
        .timeout(HEAD_TIMEOUT)
        .send()
        .await
    {
        if resp.status().is_success() {
            let meta = raw_from_response(&resp);
            // 有些源站 HEAD 不给长度，再补一次 Range 请求拿 Content-Range
            if meta.size > 0 {
                return Ok(meta);
            }
            head_meta = Some(meta);
        }
    }

    let resp = match with_ua(client.get(url), url)
        .header(ACCEPT_ENCODING, "identity")
        .header(RANGE, "bytes=0-0")
        .timeout(HEAD_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            // HEAD 已经拿到长度但 GET 被拒时，仍然可以按 HEAD 的结果下载
            if let Some(meta) = head_meta {
                return Ok(meta);
            }
            return Err(err).with_context(|| format!("无法连接：{url}"));
        }
    };
    if !resp.status().is_success() && resp.status() != StatusCode::PARTIAL_CONTENT {
        if let Some(meta) = head_meta {
            return Ok(meta);
        }
        bail!("服务器返回 {}", resp.status());
    }
    Ok(raw_from_response(&resp))
}

fn cf_kind(class_id: i64) -> (&'static str, &'static str) {
    match class_id {
        6 => ("mods", "模组"),
        12 => ("resourcepacks", "资源包"),
        6552 => ("shaderpacks", "光影包"),
        6945 => ("datapacks", "数据包"),
        4471 => ("archive", "整合包"),
        17 => ("archive", "地图"),
        _ => ("other", "文件"),
    }
}

/// 识别 CurseForge 项目页：`/minecraft/<分类>/<slug>[/files/<fileId>]`。
fn curseforge_page(url: &reqwest::Url) -> Option<(i64, String, Option<i64>)> {
    let host = url.host_str()?;
    if !(host.eq_ignore_ascii_case("curseforge.com") || host.ends_with(".curseforge.com")) {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.filter(|part| !part.is_empty()).collect();
    if segments.len() < 3 || !segments[0].eq_ignore_ascii_case("minecraft") {
        return None;
    }
    let class_id = match segments[1] {
        "mc-mods" => 6,
        "texture-packs" => 12,
        "shaders" => 6552,
        "data-packs" => 6945,
        "modpacks" => 4471,
        "worlds" => 17,
        "customization" | "skins" => 4546,
        _ => return None,
    };
    let file_id = if segments.len() >= 5 && segments[3].eq_ignore_ascii_case("files") {
        segments[4].parse::<i64>().ok()
    } else {
        None
    };
    Some((class_id, segments[2].to_string(), file_id))
}

/// CurseForge 项目页：按 slug 查项目，再按当前实例选文件；带 files/<id> 时直接取该文件。
async fn resolve_curseforge(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: Option<&str>,
    class_id: i64,
    slug: &str,
    file_id: Option<i64>,
) -> Result<LinkMeta> {
    let (game_version, loader) = match version_id.filter(|value| !value.trim().is_empty()) {
        Some(id) => crate::instance::info(cfg, id)
            .map(|info| (info.game_version, info.loader))
            .unwrap_or_default(),
        None => (String::new(), String::new()),
    };
    let Some(project) = crate::curseforge::project_by_slug(client, class_id, slug).await? else {
        bail!("没有在 CurseForge 找到项目「{slug}」，可以打开社区页搜索安装");
    };
    let mod_id: i64 = project.id.parse().context("CurseForge 项目 ID 无效")?;

    let file = if let Some(file_id) = file_id {
        crate::curseforge::file_download(client, mod_id, file_id, true).await?
    } else {
        let game_version = if game_version.is_empty() {
            None
        } else {
            Some(game_version.as_str())
        };
        let loader = if loader.is_empty() || loader == "vanilla" {
            None
        } else {
            Some(loader.as_str())
        };
        let files = crate::curseforge::files(client, mod_id, game_version, loader).await?;
        let Some(first) = files.into_iter().next() else {
            bail!("这个项目没有适配当前实例的文件，请换一个版本或先切换实例");
        };
        let file_id: i64 = first.id.parse().context("CurseForge 文件 ID 无效")?;
        crate::curseforge::file_download(client, mod_id, file_id, true).await?
    };

    let (kind, label) = cf_kind(class_id);
    Ok(LinkMeta {
        url: file.url.clone(),
        final_url: file.url,
        file_name: sanitize_file_name(&file.name),
        size: file.size,
        content_type: String::new(),
        supports_range: true,
        validator: String::new(),
        kind: kind.to_string(),
        label: label.to_string(),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct MagnetMeta {
    pub name: String,
    pub info_hash: String,
}

/// 解析磁力链接：只取显示名与 info hash，不做磁力搜索。
pub(crate) fn parse_magnet(raw: &str) -> Result<MagnetMeta> {
    let text = raw.trim();
    if !text.to_ascii_lowercase().starts_with("magnet:?") {
        bail!("不是磁力链接");
    }
    let parsed = reqwest::Url::parse(text).context("磁力链接格式不正确")?;
    let mut name = String::new();
    let mut hash = String::new();
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "dn" => name = value.to_string(),
            "xt" if hash.is_empty() => {
                let lower = value.to_ascii_lowercase();
                if let Some(rest) = lower.strip_prefix("urn:btih:") {
                    hash = rest.to_string();
                }
            }
            _ => {}
        }
    }
    if hash.is_empty() {
        bail!("磁力链接缺少 info hash（xt=urn:btih:…）");
    }
    let hex = hash.len() == 40 && hash.chars().all(|ch| ch.is_ascii_hexdigit());
    // base32 只允许 A-Z 与 2-7：放行任意 32 位字母数字会让明显写错的 hash 漏到引擎层空转
    let base32 = hash.len() == 32
        && hash
            .chars()
            .all(|ch| matches!(ch, 'A'..='Z' | 'a'..='z' | '2'..='7'));
    if !hex && !base32 {
        bail!("磁力链接的 info hash 格式不正确");
    }
    let fallback = format!("bt-{}", &hash[..8]);
    let name = sanitize_file_name(if name.trim().is_empty() {
        &fallback
    } else {
        name.trim()
    });
    Ok(MagnetMeta { name, info_hash: hash })
}

fn magnet_link_meta(raw: &str) -> Result<LinkMeta> {
    let magnet = parse_magnet(raw)?;
    Ok(LinkMeta {
        url: raw.trim().to_string(),
        final_url: raw.trim().to_string(),
        file_name: magnet.name,
        size: 0,
        content_type: "application/x-bittorrent".into(),
        supports_range: false,
        validator: String::new(),
        kind: "torrent".into(),
        label: "BT 磁力".into(),
    })
}

/// 需要登录 / 客户端才能取文件的网盘：只提示改用浏览器，不做账号或接口逆向。
fn is_netdisk(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    [
        "pan.baidu.com",
        "yun.baidu.com",
        "aliyundrive.com",
        "alipan.com",
        "pan.quark.cn",
        "cloud.189.cn",
        "123pan.com",
        "123684.com",
        "123865.com",
        "lanzou",
        "weiyun.com",
        "drive.google.com",
        "1drv.ms",
    ]
    .iter()
    .any(|item| host == *item || host.ends_with(&format!(".{item}")))
}

pub async fn probe(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: Option<&str>,
    url: &str,
) -> Result<LinkMeta> {
    // 磁力链接不是 http(s)，要在规范化之前拦下来，交给 BT 引擎
    if url.trim().to_ascii_lowercase().starts_with("magnet:") {
        return magnet_link_meta(url);
    }
    let url = normalize_url(url)?;
    let parsed = reqwest::Url::parse(&url)?;
    ensure_allowed(cfg, parsed.host_str().unwrap_or(""))?;

    // 项目页不是文件；只有打开「链接智能识别」时才去解析成具体文件。
    // 解析失败不报错，继续按普通链接探测，让后面的网页判定给出可读提示。
    if cfg.link_smart_detect {
        let resolved = if let Some((category, slug, pinned)) = modrinth_page(&parsed) {
            resolve_modrinth(client, cfg, version_id, &category, &slug, pinned.as_deref())
                .await
                .ok()
        } else if let Some((class_id, slug, file_id)) = curseforge_page(&parsed) {
            resolve_curseforge(client, cfg, version_id, class_id, &slug, file_id)
                .await
                .ok()
        } else {
            None
        };
        if let Some(meta) = resolved {
            check_size(cfg, meta.size)?;
            return Ok(meta);
        }
    }

    let raw = probe_headers(client, &url).await?;
    check_size(cfg, raw.size)?;

    let file_name = raw
        .disposition
        .as_deref()
        .and_then(file_name_from_disposition)
        .or_else(|| file_name_from_url(&raw.final_url))
        .or_else(|| file_name_from_url(&url))
        .unwrap_or_else(|| "download".into());
    let file_name = sanitize_file_name(&file_name);

    let content_type = raw.content_type.to_ascii_lowercase();
    let lower_name = file_name.to_ascii_lowercase();
    if content_type.starts_with("text/html")
        && !lower_name.ends_with(".html")
        && !lower_name.ends_with(".htm")
    {
        let final_host = reqwest::Url::parse(&raw.final_url)
            .ok()
            .and_then(|value| value.host_str().map(str::to_string))
            .unwrap_or_default();
        if is_netdisk(parsed.host_str().unwrap_or("")) || is_netdisk(&final_host) {
            bail!(
                "这个网盘链接需要登录或客户端才能拿到文件，启动器无法直接下载。请用浏览器下载后拖进启动器。"
            );
        }
        bail!("这个链接返回的是网页，不是文件。请打开项目的文件/下载页，复制具体文件链接。");
    }

    let (kind, label) = guess_kind(&file_name);

    Ok(LinkMeta {
        url,
        final_url: raw.final_url,
        file_name,
        size: raw.size,
        content_type: raw.content_type,
        supports_range: raw.supports_range,
        validator: raw.validator,
        kind: kind.to_string(),
        label: label.to_string(),
    })
}

/// 失败原因是不是「这个源根本不支持分块」：只有这种才值得丢掉分片缓存。
fn range_unsupported(err: &anyhow::Error) -> bool {
    let text = err.to_string();
    text.contains("不支持分块") || text.contains("范围无效") || text.contains("范围不符")
}

/// 分片目录的失效标记：总长、校验标识与分片布局。任一项变化都得整目录丢弃——
/// 只记总长和校验标识时，改过连接数后旧分片的字节对应的是别的区间，会被当成
/// 「这段已经下好」，拼出大小正确但内容错位的文件。
fn parts_marker(total: u64, validator: &str, segments: u32, segment_len: u64) -> String {
    format!("{total}\n{validator}\n{segments}\n{segment_len}")
}

/// 临时文件带上 URL 指纹：同名但不同链接不会互相续传，同一链接重试仍能续上。
fn url_tag(url: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(url.as_bytes());
    format!("{:x}", hasher.finalize())[..8].to_string()
}

fn part_path(dest: &Path, url: &str) -> PathBuf {
    PathBuf::from(format!("{}.{}.part", dest.display(), url_tag(url)))
}

fn parts_dir(dest: &Path, url: &str) -> PathBuf {
    PathBuf::from(format!("{}.{}.parts", dest.display(), url_tag(url)))
}

fn resolve_dir(cfg: &Config, dir: Option<&str>) -> PathBuf {
    if let Some(dir) = dir.map(str::trim).filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    let configured = cfg.link_download_dir.trim();
    if !configured.is_empty() {
        return PathBuf::from(configured);
    }
    crate::config::data_dir().join("downloads")
}

fn dest_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 进程内已占用的目标路径。
fn reserved_dests() -> &'static Mutex<HashSet<String>> {
    static RESERVED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    RESERVED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 释放目标路径占位；任务成功 / 失败 / 取消都会走到 Drop。
struct DestGuard(String);

impl Drop for DestGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = reserved_dests().lock() {
            set.remove(&self.0);
        }
    }
}

fn claim_dest(set: &mut HashSet<String>, path: PathBuf) -> (PathBuf, DestGuard) {
    let key = dest_key(&path);
    set.insert(key.clone());
    (path, DestGuard(key))
}

/// 选一个没被别的任务占着的目标文件。
/// 只看文件是否存在不够：两个同 URL 任务会同时算到同一个名字，然后共用同一套
/// `.part` / `.parts` 互相污染（续传标记又只认总长与校验值），所以再加一层
/// 进程内的名字占位。跨进程撞名不在范围内。
fn reserve_dest(dir: &Path, name: &str) -> (PathBuf, DestGuard) {
    let mut set = match reserved_dests().lock() {
        Ok(guard) => guard,
        // 别的线程 panic 过也要能用：占位表本身没有需要保护的不变量
        Err(poisoned) => poisoned.into_inner(),
    };
    let candidate = dir.join(name);
    if !candidate.exists() && !set.contains(&dest_key(&candidate)) {
        return claim_dest(&mut set, candidate);
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|value| value.to_str());
    for index in 1..1000 {
        let next = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({index}).{ext}"),
            _ => format!("{stem} ({index})"),
        };
        let candidate = dir.join(next);
        if !candidate.exists() && !set.contains(&dest_key(&candidate)) {
            return claim_dest(&mut set, candidate);
        }
    }
    let fallback = format!("{stem}-{}", uuid::Uuid::new_v4());
    let path = dir.join(match ext {
        Some(ext) if !ext.is_empty() => format!("{fallback}.{ext}"),
        _ => fallback,
    });
    claim_dest(&mut set, path)
}

fn classify_path(raw: &str) -> (String, String) {
    let items = crate::dropzone::inspect(&[raw.to_string()]);
    match items.into_iter().next() {
        Some(item) if item.kind != "unknown" => (item.kind, item.label),
        _ => ("other".into(), "文件".into()),
    }
}

async fn sha1_of(path: &Path) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 无 ETag / Last-Modified 时，用首尾采样确认旧分片仍属于同一份文件。
/// 比整份重下便宜得多，也能避免把新旧内容拼在一起。
async fn remote_sample(
    client: &reqwest::Client,
    url: &str,
    start: u64,
    end: u64,
) -> Option<Vec<u8>> {
    let resp = with_ua(client.get(url), url)
        .header(ACCEPT_ENCODING, "identity")
        .header(RANGE, format!("bytes={start}-{end}"))
        .timeout(CONNECT_TIMEOUT)
        .send()
        .await
        .ok()?;
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    (bytes.len() as u64 == end - start + 1).then(|| bytes.to_vec())
}

async fn local_sample(path: &Path, start: u64, end: u64) -> Option<Vec<u8>> {
    use tokio::io::AsyncSeekExt;
    let mut file = tokio::fs::File::open(path).await.ok()?;
    file.seek(std::io::SeekFrom::Start(start)).await.ok()?;
    let mut buffer = vec![0u8; (end - start + 1) as usize];
    file.read_exact(&mut buffer).await.ok()?;
    Some(buffer)
}

async fn part_matches_remote(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    total_hint: u64,
) -> bool {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    let len = meta.len();
    if len == 0 || (total_hint > 0 && len > total_hint) {
        return false;
    }
    let sample = 64 * 1024u64.min(len);
    let Some(remote) = remote_sample(client, url, 0, sample - 1).await else {
        return false;
    };
    if local_sample(path, 0, sample - 1).await.as_deref() != Some(remote.as_slice()) {
        return false;
    }
    if len > sample {
        let start = len - sample;
        let Some(remote) = remote_sample(client, url, start, len - 1).await else {
            return false;
        };
        if local_sample(path, start, len - 1).await.as_deref() != Some(remote.as_slice()) {
            return false;
        }
    }
    true
}

/// 单连接下载：支持断点续传、暂停、取消与限速。
async fn download_single(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    total_hint: u64,
    max_bytes: u64,
    validator: &str,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    let tmp = part_path(dest, url);
    let mut existing = tokio::fs::metadata(&tmp)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    // 没有 ETag / Last-Modified 时用首尾采样确认旧分片，确认不了才从头下载
    if existing > 0 && validator.is_empty() {
        if !part_matches_remote(client, url, &tmp, total_hint).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            existing = 0;
        }
    }
    if total_hint > 0 && existing > total_hint {
        let _ = tokio::fs::remove_file(&tmp).await;
        existing = 0;
    }
    if total_hint > 0 && existing == total_hint {
        if dest.exists() {
            let _ = tokio::fs::remove_file(dest).await;
        }
        tokio::fs::rename(&tmp, dest).await?;
        progress.bytes_done.store(existing, Ordering::Relaxed);
        return Ok(());
    }

    let mut attempt = 0;
    loop {
        attempt += 1;
        let _permit = match download::GatePermit::acquire(progress.as_ref()).await {
            Some(permit) => permit,
            None => bail!("下载已取消"),
        };
        let mut request = with_ua(client.get(url), url).header(ACCEPT_ENCODING, "identity");
        if existing > 0 {
            request = request.header(RANGE, format!("bytes={existing}-"));
            // 文件变了就让服务器返回完整内容，避免旧分片和新内容拼在一起
            if !validator.is_empty() {
                request = request.header(IF_RANGE, validator);
            }
        }
        // 只限制「连接 + 响应头」，不能给整个请求设总超时，否则大文件会被 15 秒截断
        let resp = match tokio::time::timeout(CONNECT_TIMEOUT, request.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(err.into()),
            Err(_) => bail!("连接超时"),
        };
        if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE && existing > 0 {
            let _ = tokio::fs::remove_file(&tmp).await;
            existing = 0;
            if attempt < 2 {
                continue;
            }
            bail!("断点已失效，请重试");
        }
        if !resp.status().is_success() {
            bail!("服务器返回 {}", resp.status());
        }

        let append = existing > 0 && resp.status() == StatusCode::PARTIAL_CONTENT;
        if !append {
            existing = 0;
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        let total = if total_hint > 0 {
            total_hint
        } else {
            resp.content_length()
                .map(|len| len + existing)
                .unwrap_or(0)
        };
        if total > 0 {
            progress.bytes_total.store(total, Ordering::Relaxed);
        }
        let mut file = if append {
            tokio::fs::OpenOptions::new().append(true).open(&tmp).await?
        } else {
            tokio::fs::File::create(&tmp).await?
        };
        progress.bytes_done.store(existing, Ordering::Relaxed);
        let mut done = existing;
        let mut stream = resp.bytes_stream();
        let mut buffer: Vec<u8> = Vec::with_capacity(WRITE_BUFFER);
        loop {
            if progress.is_cancelled() {
                let _ = file.flush().await;
                bail!("下载已取消");
            }
            progress.wait_if_paused().await;
            if progress.is_cancelled() {
                let _ = file.flush().await;
                bail!("下载已取消");
            }
            let next = match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
                Ok(value) => value,
                Err(_) => {
                    let _ = file.flush().await;
                    bail!("下载超时（15 秒无数据）");
                }
            };
            let Some(chunk) = next else { break };
            let chunk = chunk?;
            buffer.extend_from_slice(&chunk);
            if buffer.len() >= WRITE_BUFFER {
                file.write_all(&buffer).await?;
                buffer.clear();
            }
            done += chunk.len() as u64;
            if max_bytes > 0 && done > max_bytes {
                // Windows 上句柄未释放时删不掉，先关闭再清理
                drop(file);
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!("文件超过单文件上限 {} MB", max_bytes / (1024 * 1024));
            }
            progress.bytes_done.store(done, Ordering::Relaxed);
            download::throttle_bytes(chunk.len() as u64).await;
        }
        if !buffer.is_empty() {
            file.write_all(&buffer).await?;
        }
        file.flush().await?;
        drop(file);

        let actual = tokio::fs::metadata(&tmp)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        if total > 0 && actual != total {
            let _ = tokio::fs::remove_file(&tmp).await;
            if attempt < 2 {
                existing = 0;
                continue;
            }
            bail!("文件大小不符（预期 {total} 字节，实际 {actual}）");
        }
        if dest.exists() {
            let _ = tokio::fs::remove_file(dest).await;
        }
        tokio::fs::rename(&tmp, dest).await?;
        return Ok(());
    }
}

async fn download_segment(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    start: u64,
    end: u64,
    validator: &str,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    let want = end - start + 1;
    let mut have = tokio::fs::metadata(path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    if have > want {
        let _ = tokio::fs::remove_file(path).await;
        have = 0;
    }
    if have == want {
        return Ok(());
    }

    // 分块走独立的额度：一个链接的 8 段不该占掉 8 个「文件」名额
    let _permit = match download::GatePermit::acquire_segment(progress.as_ref()).await {
        Some(permit) => permit,
        None => bail!("下载已取消"),
    };
    let from = start + have;
    let mut request = with_ua(client.get(url), url)
        .header(ACCEPT_ENCODING, "identity")
        .header(RANGE, format!("bytes={from}-{end}"));
    if have > 0 && !validator.is_empty() {
        request = request.header(IF_RANGE, validator);
    }
    let resp = match tokio::time::timeout(CONNECT_TIMEOUT, request.send()).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return Err(err.into()),
        Err(_) => bail!("分块连接超时"),
    };
    if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        bail!("分块范围无效");
    }
    // 服务器对 Range 返回 200 说明它忽略了分块请求，整条任务改回单连接
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        bail!("服务器不支持分块下载");
    }
    if let Some(value) = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    {
        if !value.starts_with(&format!("bytes {from}-")) {
            bail!("分块响应范围不符");
        }
    }

    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await?;
    let mut done = have;
    let mut stream = resp.bytes_stream();
    let mut buffer: Vec<u8> = Vec::with_capacity(WRITE_BUFFER);
    let probe_start = Instant::now();
    let mut probe_bytes = 0u64;
    let mut probed = false;
    loop {
        if progress.is_cancelled() {
            let _ = file.flush().await;
            bail!("下载已取消");
        }
        progress.wait_if_paused().await;
        if progress.is_cancelled() {
            let _ = file.flush().await;
            bail!("下载已取消");
        }
        let next = match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
            Ok(value) => value,
            Err(_) => {
                let _ = file.flush().await;
                bail!("分块下载超时");
            }
        };
        let Some(chunk) = next else { break };
        let chunk = chunk?;
        buffer.extend_from_slice(&chunk);
        if buffer.len() >= WRITE_BUFFER {
            file.write_all(&buffer).await?;
            buffer.clear();
        }
        done += chunk.len() as u64;
        progress
            .bytes_done
            .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        download::throttle_bytes(chunk.len() as u64).await;

        // 单个分块长期低速会把整条任务拖住：探测窗口后主动放弃，交给上层重试。
        // 用户开了全局限速时不判定，否则每个分块都会被自己的限速判成慢源。
        if !probed {
            probe_bytes += chunk.len() as u64;
            let elapsed = probe_start.elapsed();
            if elapsed >= SLOW_PROBE_WINDOW {
                probed = true;
                let speed = probe_bytes as f64 / elapsed.as_secs_f64();
                if !download::speed_limited() && speed < SLOW_SEGMENT_BPS {
                    let _ = file.flush().await;
                    bail!("分块速度过慢（{} KB/s），重试换源", (speed / 1024.0) as u64);
                }
            }
        }
    }
    if !buffer.is_empty() {
        file.write_all(&buffer).await?;
    }
    file.flush().await?;
    if done != want {
        bail!("分块长度不符（预期 {want}，实际 {done}）");
    }
    Ok(())
}

async fn download_segmented(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    total: u64,
    validator: &str,
    segments: u32,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    let parts = parts_dir(dest, url);
    let marker = parts.join("total");
    let segment_len = total.div_ceil(segments as u64);
    let expected = parts_marker(total, validator, segments, segment_len);
    // 没有校验标识时分片无法确认是否同一份文件，直接丢弃旧分片
    let stale = validator.is_empty()
        || tokio::fs::read_to_string(&marker).await.ok().as_deref() != Some(expected.as_str());
    if stale {
        let _ = tokio::fs::remove_dir_all(&parts).await;
    }
    tokio::fs::create_dir_all(&parts).await?;
    tokio::fs::write(&marker, expected).await?;

    let mut plan: Vec<(PathBuf, u64, u64)> = Vec::new();
    let mut existing_total = 0u64;
    for index in 0..segments as u64 {
        let start = index * segment_len;
        if start >= total {
            break;
        }
        let end = (start + segment_len).min(total) - 1;
        let path = parts.join(index.to_string());
        let have = tokio::fs::metadata(&path)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0)
            .min(end - start + 1);
        existing_total += have;
        plan.push((path, start, end));
    }
    progress.bytes_done.store(existing_total, Ordering::Relaxed);

    let mut running = FuturesUnordered::new();
    for (path, start, end) in &plan {
        let client = client.clone();
        let url = url.to_string();
        let progress = progress.clone();
        let path = path.clone();
        running.push(async move {
            download_segment(&client, &url, &path, *start, *end, validator, &progress).await
        });
    }
    while let Some(result) = running.next().await {
        result?;
    }

    let tmp = part_path(dest, url);
    let mut last: Option<anyhow::Error> = None;
    for attempt in 0..3u64 {
        match merge_segments(dest, &parts, &tmp, &plan, total, progress).await {
            Ok(()) => return Ok(()),
            Err(err) if progress.is_cancelled() => return Err(err),
            Err(err) => {
                // 每次重试前删掉写了一半的 .part，但保留 .parts：
                // 合并失败不该连已下好的分片一起丢，下次还能直接续上
                let _ = tokio::fs::remove_file(&tmp).await;
                last = Some(err);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
                }
            }
        }
    }
    bail!(
        "分块合并失败：{}",
        last.map(|err| err.to_string()).unwrap_or_default()
    )
}

/// 分片合并。单分片直接改名（省一次全量拷贝），多分片按顺序拼接后校验总长。
async fn merge_segments(
    dest: &Path,
    parts: &Path,
    tmp: &Path,
    plan: &[(PathBuf, u64, u64)],
    total: u64,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    // 只有一段且已经下满：直接改名，避免几个 GB 的文件再多拷一遍
    if let [(source, _, _)] = plan {
        let done = tokio::fs::metadata(source)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        if done == total {
            if dest.exists() {
                let _ = tokio::fs::remove_file(dest).await;
            }
            tokio::fs::rename(source, dest).await?;
            let _ = tokio::fs::remove_dir_all(parts).await;
            return Ok(());
        }
    }

    {
        let mut output = tokio::fs::File::create(tmp).await?;
        let mut buffer = vec![0u8; WRITE_BUFFER];
        for (path, _, _) in plan {
            let mut input = tokio::fs::File::open(path).await?;
            loop {
                if progress.is_cancelled() {
                    let _ = tokio::fs::remove_file(tmp).await;
                    bail!("下载已取消");
                }
                progress.wait_if_paused().await;
                if progress.is_cancelled() {
                    let _ = tokio::fs::remove_file(tmp).await;
                    bail!("下载已取消");
                }
                let read = input.read(&mut buffer).await?;
                if read == 0 {
                    break;
                }
                output.write_all(&buffer[..read]).await?;
            }
        }
        output.flush().await?;
    }
    let actual = tokio::fs::metadata(tmp).await?.len();
    if actual != total {
        let _ = tokio::fs::remove_file(tmp).await;
        bail!("分块合并后大小不符（预期 {total}，实际 {actual}）");
    }
    if dest.exists() {
        let _ = tokio::fs::remove_file(dest).await;
    }
    tokio::fs::rename(tmp, dest).await?;
    let _ = tokio::fs::remove_dir_all(parts).await;
    Ok(())
}

/// 段数按体积分档：小文件多开连接只会增加合并与重试的开销，大文件才值得拉满。
/// 设置里的「分块连接」是上限，不是固定值。
fn segment_limit(setting: u32, concurrency: u32, size: u64) -> u32 {
    let by_size = if size >= 64 * 1024 * 1024 {
        MAX_SEGMENTS
    } else if size >= 16 * 1024 * 1024 {
        4
    } else {
        2
    };
    setting
        .clamp(1, MAX_SEGMENTS)
        .min(concurrency.max(1))
        .min(by_size)
}

/// 下载前的目标盘空间预检。分块下载在合并阶段 `.parts` 与 `.part` 会同时存在，
/// 峰值接近 2 倍体积；单连接只需比文件略大一点。拿不到剩余空间就跳过，
/// 不因为一次系统调用失败挡住正常下载。
fn check_free_space(dir: &Path, size: u64, chunked: bool) -> Result<()> {
    // 小文件不查：省一次系统调用，也不至于误报
    const MIN_CHECK: u64 = 50 * 1024 * 1024;
    if size < MIN_CHECK {
        return Ok(());
    }
    let Some(free) = crate::preflight::free_space_bytes(dir) else {
        return Ok(());
    };
    let need = if chunked {
        size.saturating_mul(2)
    } else {
        size.saturating_mul(11) / 10
    };
    if free >= need {
        return Ok(());
    }
    bail!(
        "目标磁盘剩余空间不足：这次下载约需 {:.1} GB，当前只剩 {:.1} GB，请清理后再试",
        need as f64 / 1024.0 / 1024.0 / 1024.0,
        free as f64 / 1024.0 / 1024.0 / 1024.0
    )
}

pub async fn download(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: Option<&str>,
    url: &str,
    file_name: Option<&str>,
    dir: Option<&str>,
    expected_sha1: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<LinkResult> {
    let meta = probe(client, cfg, version_id, url).await?;
    let name = file_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(sanitize_file_name)
        .unwrap_or_else(|| meta.file_name.clone());
    let target_dir = resolve_dir(cfg, dir);
    tokio::fs::create_dir_all(&target_dir).await?;
    let (dest, _dest_guard) = reserve_dest(&target_dir, &name);

    let limit = segment_limit(cfg.link_segments, cfg.concurrency, meta.size);
    let chunked = meta.supports_range && meta.size >= SEGMENT_THRESHOLD && limit > 1;
    // 空间不够就别开始：下到一半才发现写不进去，前面几百 MB 全白费
    check_free_space(&target_dir, meta.size, chunked)?;

    progress.begin_phase(1, meta.size);
    download::begin_stage(app, &progress, format!("下载 {name}…"));

    let mut segments = 1u32;
    let mut finished = false;
    if chunked {
        // 个别连接抖动不该让整份从头再来：原样重试一次，已下好的分片会接着用
        for attempt in 0..2 {
            match download_segmented(
                client,
                &meta.url,
                &dest,
                meta.size,
                &meta.validator,
                limit,
                &progress,
            )
            .await
            {
                Ok(()) => {
                    segments = limit;
                    finished = true;
                    break;
                }
                Err(err) if progress.is_cancelled() => return Err(err),
                Err(err) if attempt == 0 && !range_unsupported(&err) => {
                    download::begin_stage(app, &progress, format!("分块下载中断，重试 {name}…"));
                    continue;
                }
                Err(err) => {
                    // 服务器忽略 Range 时这些分片再也用不上；其它错误留着，下次还能续传，
                    // 也不再把已经下好的几百 MB 直接清掉
                    if range_unsupported(&err) {
                        let _ = tokio::fs::remove_dir_all(parts_dir(&dest, &meta.url)).await;
                    }
                    let _ = tokio::fs::remove_file(part_path(&dest, &meta.url)).await;
                    progress.begin_phase(1, meta.size);
                    download::begin_stage(app, &progress, format!("改用单连接下载 {name}…"));
                    break;
                }
            }
        }
    }
    if !finished {
        let max_bytes = cfg.link_max_size_mb as u64 * 1024 * 1024;
        download_single(
            client,
            &meta.url,
            &dest,
            meta.size,
            max_bytes,
            &meta.validator,
            &progress,
        )
        .await?;
        // 单连接已经下完，分片目录留着只占盘
        let _ = tokio::fs::remove_dir_all(parts_dir(&dest, &meta.url)).await;
    }

    let actual = tokio::fs::metadata(&dest).await?.len();
    if meta.size > 0 && actual != meta.size {
        let _ = tokio::fs::remove_file(&dest).await;
        bail!("文件大小不符（预期 {} 字节，实际 {actual}）", meta.size);
    }
    let sha1 = sha1_of(&dest).await?;
    if let Some(expected) = expected_sha1.map(str::trim).filter(|value| !value.is_empty()) {
        if !expected.eq_ignore_ascii_case(&sha1) {
            let _ = tokio::fs::remove_file(&dest).await;
            bail!("文件校验失败（SHA1 不匹配）");
        }
    }

    progress.bytes_done.store(actual, Ordering::Relaxed);
    progress.files_done.store(1, Ordering::Relaxed);
    progress.set_message("下载完成");

    let raw = dest.to_string_lossy().to_string();
    let (kind, label) = match tokio::task::spawn_blocking(move || classify_path(&raw)).await {
        Ok(value) => value,
        Err(_) => ("other".into(), "文件".into()),
    };

    Ok(LinkResult {
        path: dest.to_string_lossy().to_string(),
        file_name: dest
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or(name),
        size: actual,
        kind,
        label,
        sha1,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_url_without_scheme() {
        assert_eq!(
            normalize_url("example.com/a.zip").unwrap(),
            "https://example.com/a.zip"
        );
        assert!(normalize_url("ftp://example.com/a.zip").is_err());
        assert!(normalize_url("   ").is_err());
    }

    #[test]
    fn sanitizes_file_names() {
        assert_eq!(sanitize_file_name("../../evil.zip"), "evil.zip");
        assert_eq!(sanitize_file_name("a:b*c?.jar"), "abc.jar");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("..."), "download");
        assert!(sanitize_file_name(&"a".repeat(300)).chars().count() <= 180);
        // 扩展名自己超长时也要截断，否则拼回去仍然超限、写入直接失败
        assert!(sanitize_file_name(&format!("a.{}", "x".repeat(300))).len() <= 180);
    }

    /// 两个同 URL 任务并发开始时不能拿到同一个目标文件，否则会共用同一套分片互相污染
    #[test]
    fn reserve_dest_keeps_concurrent_tasks_apart() {
        let dir = std::env::temp_dir().join("docl-linkdl-reserve");
        std::fs::create_dir_all(&dir).unwrap();
        let (first, first_guard) = reserve_dest(&dir, "pack.jar");
        let (second, second_guard) = reserve_dest(&dir, "pack.jar");
        assert_ne!(first, second, "并发任务拿到了同一个目标文件");
        // 前一个任务结束后，名字要能重新用
        drop(first_guard);
        let (third, third_guard) = reserve_dest(&dir, "pack.jar");
        assert_eq!(third, first);
        drop((second_guard, third_guard));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_range_failures() {
        // 只有「源不支持分块」才值得丢掉分片缓存，其它错误要保留
        assert!(range_unsupported(&anyhow!("服务器不支持分块下载")));
        assert!(range_unsupported(&anyhow!("分块响应范围不符")));
        assert!(!range_unsupported(&anyhow!("分块连接超时")));
    }

    #[test]
    fn parses_magnet_links() {
        let hex = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
        let magnet = parse_magnet(&format!(
            "magnet:?xt=urn:btih:{hex}&dn=%E6%B5%8B%E8%AF%95%E5%8C%85&tr=udp%3A%2F%2Ftracker"
        ))
        .unwrap();
        assert_eq!(magnet.name, "测试包");
        assert_eq!(magnet.info_hash, hex);

        // 缺 hash / hash 长度不对都要拦下来
        assert!(parse_magnet("magnet:?dn=x").is_err());
        assert!(parse_magnet("magnet:?xt=urn:btih:1234").is_err());
        // 只有 hash 时用前 8 位做名称
        let bare = parse_magnet(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
        assert_eq!(bare.name, format!("bt-{}", &hex[..8]));
        assert!(!is_netdisk("example.com"));
        assert!(is_netdisk("pan.baidu.com"));
        assert!(is_netdisk("www.aliyundrive.com"));
    }

    #[test]
    fn reads_rfc5987_file_name() {
        let value = "attachment; filename*=UTF-8''%E4%B8%AD%E6%96%87.zip";
        assert_eq!(file_name_from_disposition(value).as_deref(), Some("中文.zip"));
        let plain = "attachment; filename=\"pack.jar\"";
        assert_eq!(file_name_from_disposition(plain).as_deref(), Some("pack.jar"));
    }

    #[test]
    fn decodes_percent_escaped_url_file_name() {
        // URL 末段里的中文常是 %E4.. 形式，不解码就会把乱码名落盘
        assert_eq!(
            file_name_from_url("https://example.com/files/%E4%B8%AD%E6%96%87.zip").as_deref(),
            Some("中文.zip")
        );
        assert_eq!(
            file_name_from_url("https://example.com/a/b/pack.jar?x=1#f").as_deref(),
            Some("pack.jar")
        );
        assert_eq!(file_name_from_url("https://example.com/").as_deref(), None);
    }

    #[test]
    fn caps_segments_by_size() {
        // 小文件不必拉满，大文件才用设置里的上限
        assert_eq!(segment_limit(8, 16, 4 * 1024 * 1024), 2);
        assert_eq!(segment_limit(8, 16, 20 * 1024 * 1024), 4);
        assert_eq!(segment_limit(8, 16, 128 * 1024 * 1024), 8);
        // 并发数与设置值仍然是硬上限
        assert_eq!(segment_limit(4, 16, 128 * 1024 * 1024), 4);
        assert_eq!(segment_limit(8, 2, 128 * 1024 * 1024), 2);
    }

    #[test]
    fn overrides_user_agent_for_baidu_hosts() {
        // 百度直链对非浏览器 UA 返回 403，只在这几个域名上换 UA
        assert_eq!(ua_for("https://pan.baidu.com/s/1abc"), Some("LogStatistic"));
        assert_eq!(
            ua_for("https://d.pcs.baidupcs.com/file/x.zip"),
            Some("LogStatistic")
        );
        assert_eq!(ua_for("https://example.com/a.zip"), None);
        assert_eq!(ua_for("https://notbaidu.com/a.zip"), None);
    }

    #[test]
    fn parses_content_range_total() {
        assert_eq!(parse_content_range_total("bytes 0-99/12345"), Some(12345));
        assert_eq!(parse_content_range_total("bytes 0-99/*"), None);
    }

    #[test]
    fn parts_marker_tracks_segment_layout() {
        let base = parts_marker(1000, "\"etag\"", 4, 250);
        assert_eq!(base, parts_marker(1000, "\"etag\"", 4, 250));
        // 改连接数：旧分片装的是别的区间，标记必须变化才会整目录丢弃
        assert_ne!(base, parts_marker(1000, "\"etag\"", 8, 125));
        assert_ne!(base, parts_marker(1001, "\"etag\"", 4, 251));
        assert_ne!(base, parts_marker(1000, "", 4, 250));
    }

    #[test]
    fn blocks_configured_domains() {
        let list = "bad.com, *.evil.net; sample.org";
        assert!(domain_blocked("bad.com", list));
        assert!(domain_blocked("cdn.bad.com", list));
        assert!(domain_blocked("x.evil.net", list));
        assert!(!domain_blocked("good.com", list));
    }

    #[test]
    fn classifies_known_extensions() {
        assert_eq!(guess_kind("a.jar").0, "mods");
        assert_eq!(guess_kind("a.litematic").0, "schematics");
        assert_eq!(guess_kind("a.mrpack").0, "archive");
        assert_eq!(guess_kind("a.exe").0, "other");
    }

    #[test]
    fn parses_project_page_links() {
        let modrinth = reqwest::Url::parse(
            "https://modrinth.com/mod/jei/version/AbC123xyz",
        )
        .unwrap();
        let (category, slug, version) = modrinth_page(&modrinth).unwrap();
        assert_eq!(category, "mod");
        assert_eq!(slug, "jei");
        assert_eq!(version.as_deref(), Some("AbC123xyz"));

        let curseforge =
            reqwest::Url::parse("https://www.curseforge.com/minecraft/mc-mods/jei/files/123456")
                .unwrap();
        let (class_id, slug, file_id) = curseforge_page(&curseforge).unwrap();
        assert_eq!(class_id, 6);
        assert_eq!(slug, "jei");
        assert_eq!(file_id, Some(123456));
    }

    #[tokio::test]
    async fn sampled_resume_rejects_changed_content() {
        let body: Vec<u8> = (0..200_000u32).map(|value| (value % 251) as u8).collect();
        let url = spawn_range_server(body.clone(), true).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let path = temp_dest("resume.bin");
        std::fs::write(&path, &body[..100_000]).unwrap();
        assert!(part_matches_remote(&client, &url, &path, body.len() as u64).await);

        // 同样长度但内容不同，采样必须判定为不可续传
        let mut changed = body[..100_000].to_vec();
        changed[0] ^= 0xff;
        std::fs::write(&path, &changed).unwrap();
        assert!(!part_matches_remote(&client, &url, &path, body.len() as u64).await);
        std::fs::remove_file(path).ok();
    }

    /// 极简 HTTP 服务：按 Range 返回分片，用来验证多连接合并
    async fn spawn_range_server(body: Vec<u8>, support_range: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let lower = request.to_ascii_lowercase();
                    let range = if support_range {
                        lower
                            .lines()
                            .find_map(|line| line.strip_prefix("range: bytes="))
                            .and_then(|spec| spec.split_once('-'))
                            .and_then(|(start, end)| {
                                Some((start.trim().parse::<usize>().ok()?, end.trim().parse::<usize>().ok()?))
                            })
                    } else {
                        None
                    };
                    let response = match range {
                        Some((start, end)) if start < body.len() => {
                            let end = end.min(body.len() - 1);
                            let slice = &body[start..=end];
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nConnection: close\r\n\r\n",
                                slice.len(),
                                body.len()
                            );
                            let mut out = head.into_bytes();
                            out.extend_from_slice(slice);
                            out
                        }
                        _ => {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let mut out = head.into_bytes();
                            out.extend_from_slice(&body);
                            out
                        }
                    };
                    let _ = socket.write_all(&response).await;
                    let _ = socket.flush().await;
                });
            }
        });
        format!("http://{addr}/file")
    }

    fn temp_dest(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("docl-linkdl-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[tokio::test]
    async fn segmented_download_merges_in_order() {
        let body: Vec<u8> = (0..300_000u32).map(|value| (value % 251) as u8).collect();
        let url = spawn_range_server(body.clone(), true).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let progress = ProgressState::new("link");
        progress.begin_phase(1, body.len() as u64);
        let dest = temp_dest("segmented.bin");

        download_segmented(&client, &url, &dest, body.len() as u64, "", 4, &progress)
            .await
            .unwrap();
        let actual = std::fs::read(&dest).unwrap();
        assert_eq!(actual, body);
        assert_eq!(
            progress.bytes_done.load(Ordering::Relaxed),
            body.len() as u64
        );
        std::fs::remove_file(dest).ok();
    }

    #[tokio::test]
    async fn merges_single_part_by_rename() {
        let dir = std::env::temp_dir().join(format!("docl-linkdl-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let parts = dir.join("parts");
        std::fs::create_dir_all(&parts).unwrap();
        let source = parts.join("0");
        let body = vec![3u8; 4096];
        std::fs::write(&source, &body).unwrap();
        let dest = dir.join("out.bin");
        let tmp = dir.join("out.bin.part");
        let progress = ProgressState::new("link");
        progress.begin_phase(1, body.len() as u64);

        merge_segments(
            &dest,
            &parts,
            &tmp,
            &[(source.clone(), 0, body.len() as u64 - 1)],
            body.len() as u64,
            &progress,
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        // 单分片走改名快路径：分片目录与临时文件都不该留下
        assert!(!source.exists());
        assert!(!parts.exists());
        assert!(!tmp.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn falls_back_when_range_is_ignored() {
        let body = vec![7u8; 200_000];
        let url = spawn_range_server(body.clone(), false).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let progress = ProgressState::new("link");
        progress.begin_phase(1, body.len() as u64);
        let dest = temp_dest("fallback.bin");

        // 服务器不认 Range，分块必须失败
        assert!(download_segmented(
            &client,
            &url,
            &dest,
            body.len() as u64,
            "",
            3,
            &progress
        )
        .await
        .is_err());

        // 回退单连接后应完整落地
        progress.begin_phase(1, body.len() as u64);
        download_single(&client, &url, &dest, body.len() as u64, 0, "", &progress)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        std::fs::remove_file(dest).ok();
    }
}
