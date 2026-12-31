use crate::config::Config;
use crate::download;
use crate::install;
use crate::launch;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_LOG_LINES: usize = 400;

#[derive(Debug, Clone, Serialize)]
pub struct ServerVersionOption {
    pub id: String,
    pub game_version: String,
    pub java_major: u32,
    pub loader: String,
    /// 服务端整合包的显示名；普通版本为空
    pub name: String,
    /// 服务端包不含启动文件，首次开服需要自动安装加载器
    pub needs_install: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerSnapshot {
    pub version_id: String,
    pub game_version: String,
    pub pid: u32,
    pub port: u16,
    pub lan_address: String,
    /// 本机全部可用的局域网地址（ip:port），方便多网卡用户选择正确网段
    pub lan_addresses: Vec<String>,
    pub local_address: String,
    pub started_at: u64,
    pub online: bool,
    pub attached: bool,
    pub loader: String,
    pub dir: String,
    pub java: String,
    /// 正版验证是否开启，前端据此提示离线模式风险
    pub online_mode: bool,
    /// 当前白名单里的玩家名
    pub white_list: Vec<String>,
    pub log: Vec<String>,
    /// 崩溃后正在按退避等待重启
    pub restarting: bool,
}

/// 启动器退出后仍保留的服务端信息，用于下次启动时接管。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedServer {
    version_id: String,
    game_version: String,
    pid: u32,
    port: u16,
    lan_address: String,
    local_address: String,
    started_at: u64,
    dir: String,
    java: String,
    #[serde(default)]
    loader: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerOptions {
    pub port: u16,
    pub motd: String,
    pub max_players: u32,
    pub view_distance: u32,
    pub online_mode: bool,
    pub white_list: bool,
    pub accept_eula: bool,
    /// 开服人自己的游戏 ID：白名单开启时自动写入，省掉“开完服进不去”的一步
    #[serde(default)]
    pub player_name: String,
    /// 手动指定的内存（MB）；None / 0 表示跟随整合包脚本或启动器全局
    #[serde(default)]
    pub memory_mb: Option<u32>,
    /// 自动备份间隔（分钟）；0 = 关闭
    #[serde(default)]
    pub backup_interval_min: u32,
    /// 自动备份保留份数；0 表示按默认 5 份
    #[serde(default)]
    pub backup_keep: u32,
    /// 自动备份保留天数；0 = 不按天数清理
    #[serde(default)]
    pub backup_keep_days: u32,
    /// 开服前自动备份一次
    #[serde(default)]
    pub backup_before_start: bool,
    /// 异常退出时按退避自动重启
    #[serde(default)]
    pub auto_restart: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            port: 25565,
            motd: "DOCL 本地服务器".into(),
            max_players: 10,
            view_distance: 8,
            online_mode: true,
            white_list: false,
            accept_eula: false,
            player_name: String::new(),
            memory_mb: None,
            backup_interval_min: 0,
            backup_keep: 5,
            backup_keep_days: 0,
            backup_before_start: true,
            auto_restart: true,
        }
    }
}

pub struct ServerRuntime {
    version_id: String,
    game_version: String,
    pid: u32,
    port: u16,
    lan_address: String,
    local_address: String,
    started_at: u64,
    dir: PathBuf,
    java: String,
    online_mode: bool,
    white_list: Vec<String>,
    log: Arc<Mutex<VecDeque<String>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    online: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    /// 用户主动停止：用于和崩溃退出区分，避免停止后又被自动拉起
    stopping: Arc<AtomicBool>,
    /// 崩溃后处于退避等待中
    restarting: Arc<AtomicBool>,
    attached: bool,
    loader: String,
}

impl ServerRuntime {
    fn snapshot(&self) -> ServerSnapshot {
        let log = self
            .log
            .lock()
            .map(|lines| lines.iter().cloned().collect())
            .unwrap_or_default();
        // 运行中可能用 /whitelist add 加了人，每次快照都回读一次，徽章才不会停在旧列表
        let white_list = {
            let current = read_whitelist(&self.dir);
            if current.is_empty() {
                self.white_list.clone()
            } else {
                current
            }
        };
        let mut lan_addresses = crate::lan::lan_addresses(self.port);
        if !self.lan_address.starts_with("127.") && !lan_addresses.contains(&self.lan_address) {
            lan_addresses.insert(0, self.lan_address.clone());
        }
        ServerSnapshot {
            version_id: self.version_id.clone(),
            game_version: self.game_version.clone(),
            pid: self.pid,
            port: self.port,
            lan_address: self.lan_address.clone(),
            lan_addresses,
            local_address: self.local_address.clone(),
            started_at: self.started_at,
            online: self.online.load(Ordering::Relaxed),
            attached: self.attached,
            loader: self.loader.clone(),
            dir: self.dir.to_string_lossy().to_string(),
            java: self.java.clone(),
            online_mode: self.online_mode,
            white_list,
            log,
            restarting: self.restarting.load(Ordering::Relaxed),
        }
    }
}

static SLOT: OnceLock<Mutex<Option<ServerRuntime>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<ServerRuntime>> {
    SLOT.get_or_init(|| Mutex::new(None))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn persisted_path() -> PathBuf {
    crate::config::data_dir().join("server.json")
}

fn save_persisted(snapshot: &ServerSnapshot, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(crate::config::data_dir())?;
    let data = PersistedServer {
        version_id: snapshot.version_id.clone(),
        game_version: snapshot.game_version.clone(),
        pid: snapshot.pid,
        port: snapshot.port,
        lan_address: snapshot.lan_address.clone(),
        local_address: snapshot.local_address.clone(),
        started_at: snapshot.started_at,
        dir: dir.to_string_lossy().to_string(),
        java: snapshot.java.clone(),
        loader: snapshot.loader.clone(),
    };
    std::fs::write(persisted_path(), serde_json::to_vec_pretty(&data)?)?;
    Ok(())
}

fn load_persisted() -> Option<PersistedServer> {
    let bytes = std::fs::read(persisted_path()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn clear_persisted() {
    let _ = std::fs::remove_file(persisted_path());
}

/// 判断 PID 对应的进程是否仍然存活，并确认它是 Java 进程，避免 PID 复用误判。
fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut command = Command::new("tasklist");
    command
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let Ok(output) = command.output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
    text.contains("java")
}

fn port_open(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(400)).is_ok()
}

/// 找不到运行中的实例时，从 server.json 恢复一个只能查看/停止的接管状态。
fn attach_persisted() -> Option<ServerSnapshot> {
    let saved = load_persisted()?;
    if !process_alive(saved.pid) {
        clear_persisted();
        return None;
    }
    let log = Arc::new(Mutex::new(VecDeque::from([format!(
        "已接管启动器上次退出前运行的服务端（PID {}）。控制台输出与命令输入不可用，可停止或复制地址。",
        saved.pid
    )])));
    let online = Arc::new(AtomicBool::new(port_open(saved.port)));
    let dir = PathBuf::from(&saved.dir);
    let runtime = ServerRuntime {
        version_id: saved.version_id,
        game_version: saved.game_version,
        pid: saved.pid,
        port: saved.port,
        lan_address: saved.lan_address,
        local_address: saved.local_address,
        started_at: saved.started_at,
        java: saved.java,
        online_mode: property_bool(&dir, "online-mode", true),
        white_list: read_whitelist(&dir),
        dir,
        log,
        stdin: Arc::new(Mutex::new(None)),
        online,
        alive: Arc::new(AtomicBool::new(true)),
        stopping: Arc::new(AtomicBool::new(false)),
        restarting: Arc::new(AtomicBool::new(false)),
        attached: true,
        loader: saved.loader,
    };
    let snapshot = runtime.snapshot();
    *slot().lock().unwrap() = Some(runtime);
    Some(snapshot)
}

pub(crate) fn safe_id(id: &str) -> String {
    let mapped: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    // 防止 "." / ".." / 纯点号把服务端目录带出 docl-servers
    let trimmed = mapped.trim().trim_matches('.');
    if trimmed.is_empty() {
        "_".into()
    } else {
        mapped
    }
}

fn server_dir(cfg: &Config, version_id: &str) -> PathBuf {
    cfg.game_root()
        .join("docl-servers")
        .join(safe_id(version_id))
}

/// 实例重命名 / 复制时用于定位该实例对应的本地服务端目录。
pub(crate) fn instance_server_dir(cfg: &Config, version_id: &str) -> PathBuf {
    server_dir(cfg, version_id)
}

/// 服务端整合包实例：把实例目录里的模组、配置等复制到服务端目录，
/// 已有文件不覆盖（保留玩家改过的配置）。
fn sync_instance_payload(cfg: &Config, version_id: &str, dir: &Path) -> Result<()> {
    if crate::instance::get(cfg, version_id).category != "modpack" {
        return Ok(());
    }
    let src = cfg.game_root().join("versions").join(safe_id(version_id));
    if !src.is_dir() {
        return Ok(());
    }
    // 客户端专属目录与版本文件不复制到服务端目录
    const SKIP_DIRS: &[&str] = &[
        "versions",
        "saves",
        "logs",
        "crash-reports",
        "screenshots",
        "natives",
        "shaderpacks",
        "resourcepacks",
    ];
    fn walk(from: &Path, to: &Path, skip: &[&str], top: bool) -> Result<()> {
        for entry in std::fs::read_dir(from)?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let target = to.join(&name);
            if path.is_dir() {
                if skip.iter().any(|item| item.eq_ignore_ascii_case(&name)) {
                    continue;
                }
                std::fs::create_dir_all(&target)?;
                walk(&path, &target, skip, false)?;
                continue;
            }
            // 顶层 <id>.json / <id>.jar 是启动器用的版本文件
            if top && (name.to_lowercase().ends_with(".json") || name.to_lowercase().ends_with(".jar")) {
                continue;
            }
            if target.exists() {
                continue;
            }
            if let Err(e) = std::fs::copy(&path, &target) {
                eprintln!("复制服务端内容失败：{} {e}", path.display());
            }
        }
        Ok(())
    }
    walk(&src, dir, SKIP_DIRS, true)
}

fn pick_port(preferred: u16) -> u16 {
    let start = if preferred == 0 { 25565 } else { preferred };
    for offset in 0..20u16 {
        let port = start.saturating_add(offset);
        if port == 0 {
            continue;
        }
        if TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return port;
        }
    }
    start
}

fn lan_ip() -> String {
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(address) = socket.local_addr() {
                if !address.ip().is_loopback() {
                    return address.ip().to_string();
                }
            }
        }
    }
    "127.0.0.1".into()
}

fn clean_motd(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim().to_string()
}

/// server.properties 按 ISO-8859-1 读取，非 ASCII 字符需要转成 \\uXXXX。
fn escape_property(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ':' => out.push_str("\\:"),
            '=' => out.push_str("\\="),
            ch if ch.is_ascii() => out.push(ch),
            ch => {
                let mut buffer = [0u16; 2];
                for unit in ch.encode_utf16(&mut buffer).iter() {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
    }
    out
}

fn update_properties(dir: &Path, options: &ServerOptions, port: u16) -> Result<()> {
    let path = dir.join("server.properties");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let wanted: Vec<(&str, String)> = vec![
        ("server-port", port.to_string()),
        ("motd", {
            let motd = clean_motd(&options.motd);
            escape_property(if motd.is_empty() {
                "DOCL 本地服务器"
            } else {
                &motd
            })
        }),
        ("max-players", options.max_players.clamp(1, 200).to_string()),
        ("view-distance", options.view_distance.clamp(3, 32).to_string()),
        ("online-mode", bool_text(options.online_mode).to_string()),
        ("white-list", bool_text(options.white_list).to_string()),
        ("enforce-whitelist", bool_text(options.white_list).to_string()),
        // 本地开服时不要因为启动瞬间的阻塞被 watchdog 结束进程
        ("max-tick-time", "-1".to_string()),
    ];

    let mut lines: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for line in existing.lines() {
        let key = line
            .split_once('=')
            .map(|(key, _)| key.trim())
            .unwrap_or_default();
        if let Some((name, value)) = wanted.iter().find(|(name, _)| *name == key) {
            lines.push(format!("{name}={value}"));
            seen.insert(*name);
        } else {
            lines.push(line.to_string());
        }
    }
    for (name, value) in &wanted {
        if !seen.contains(name) {
            lines.push(format!("{name}={value}"));
        }
    }
    std::fs::write(&path, format!("{}\n", lines.join("\n")))?;
    Ok(())
}

/// 读取 server.properties 到键值对（忽略注释与空行）。
fn read_properties(dir: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(dir.join("server.properties")).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

fn property_value(dir: &Path, key: &str) -> Option<String> {
    read_properties(dir)
        .into_iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn property_bool(dir: &Path, key: &str, fallback: bool) -> bool {
    match property_value(dir, key).as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => fallback,
    }
}

/// 当前白名单里的玩家名（读取失败时按空处理，不影响开服）。
fn read_whitelist(dir: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(dir.join("whitelist.json")) else {
        return Vec::new();
    };
    let Ok(list) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| entry.get("name").and_then(|name| name.as_str()))
        .map(|name| name.to_string())
        .collect()
}

/// 开服前把开服人自己的 ID 写进白名单。
/// 离线模式的 UUID 由用户名推导，所以名字必须与客户端登录名完全一致，这里不做任何变形。
fn ensure_whitelist(
    dir: &Path,
    options: &ServerOptions,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<()> {
    if !options.white_list {
        return Ok(());
    }
    let name = options.player_name.trim();
    if name.is_empty() {
        return Ok(());
    }
    if !crate::auth::valid_player_name(name) {
        bail!("玩家 ID 只能用 1-16 位字母、数字或下划线");
    }
    let path = dir.join("whitelist.json");
    let mut list: Vec<serde_json::Value> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let exists = list.iter().any(|entry| {
        entry
            .get("name")
            .and_then(|value| value.as_str())
            .map(|value| value.eq_ignore_ascii_case(name))
            .unwrap_or(false)
    });
    if exists {
        return Ok(());
    }
    let uuid = if options.online_mode {
        // 正版模式下白名单按 Mojang UUID 比对，必须用账号真实 UUID；拿不到就不写，避免写错后把人挡在外面
        let Some(account) = crate::auth::load_accounts()
            .into_iter()
            .find(|account| account.name.eq_ignore_ascii_case(name))
        else {
            if let Ok(mut lines) = log.lock() {
                lines.push_back(format!(
                    "未自动写入白名单：正版验证需要该账号的 UUID，请进服后执行 /whitelist add {name}"
                ));
            }
            return Ok(());
        };
        account.uuid
    } else {
        crate::auth::offline_uuid(name)
    };
    list.push(serde_json::json!({ "uuid": uuid, "name": name }));
    std::fs::write(&path, serde_json::to_vec_pretty(&list)?)?;
    if let Ok(mut lines) = log.lock() {
        lines.push_back(format!("已把 {name} 加入白名单"));
    }
    Ok(())
}

fn bool_text(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// 服务端 jar / 安装器多为几十 MB，必须走文件流下载：
/// 以前用 get_bytes 会整份读进内存，且 45 秒请求超时会在慢网络下直接判失败。
async fn fetch_to_path(client: &reqwest::Client, url: &str, path: &Path) -> Result<()> {
    let mut urls = vec![crate::mirror::rewrite(url), url.to_string()];
    urls.dedup();
    let mut ignore = |_: u64, _: u64| {};
    download::download_stream(client, &urls, path, &mut ignore).await
}

/// 从合并后的版本信息里识别加载器类型与版本。
struct LoaderInfo {
    loader: String,
    version: String,
}

fn loader_info(merged: &install::MergedDetail) -> Option<LoaderInfo> {
    for library in &merged.detail.libraries {
        let parts: Vec<&str> = library.name.split(':').collect();
        if parts.len() < 3 {
            continue;
        }
        let (group, artifact, version) = (parts[0], parts[1], parts[2]);
        match (group, artifact) {
            ("net.fabricmc", "fabric-loader") => {
                return Some(LoaderInfo {
                    loader: "fabric".into(),
                    version: version.to_string(),
                })
            }
            ("org.quiltmc", "quilt-loader") => {
                return Some(LoaderInfo {
                    loader: "quilt".into(),
                    version: version.to_string(),
                })
            }
            ("net.minecraftforge", "forge") => {
                return Some(LoaderInfo {
                    loader: "forge".into(),
                    version: version
                        .split_once('-')
                        .map(|(_, value)| value.to_string())
                        .unwrap_or_else(|| version.to_string()),
                })
            }
            ("net.neoforged", "neoforge") => {
                return Some(LoaderInfo {
                    loader: "neoforge".into(),
                    version: version.to_string(),
                })
            }
            ("net.neoforged", "forge") => {
                return Some(LoaderInfo {
                    loader: "neoforge".into(),
                    version: version
                        .split_once('-')
                        .map(|(_, value)| value.to_string())
                        .unwrap_or_else(|| version.to_string()),
                })
            }
            _ => {}
        }
    }
    None
}

/// 可以开服的已安装版本：纯原版 + 已支持的加载器。
pub fn versions(cfg: &Config) -> Vec<ServerVersionOption> {
    let mut result = Vec::new();
    for item in install::list_installed(cfg) {
        let Ok(merged) = install::resolve_detail(cfg, &item.id) else {
            continue;
        };
        let game_version = merged
            .chain
            .last()
            .cloned()
            .unwrap_or_else(|| item.id.clone());
        let info = loader_info(&merged);
        let loader = if merged.chain.len() == 1 && info.is_none() {
            if merged
                .detail
                .downloads
                .as_ref()
                .and_then(|downloads| downloads.server.as_ref())
                .is_none()
            {
                continue;
            }
            "vanilla".to_string()
        } else if let Some(info) = info {
            if !matches!(info.loader.as_str(), "fabric" | "quilt" | "forge" | "neoforge") {
                continue;
            }
            info.loader
        } else {
            continue;
        };
        result.push(ServerVersionOption {
            id: item.id,
            game_version,
            java_major: merged.detail.required_java(),
            loader,
            name: String::new(),
            needs_install: false,
        });
    }
    // 已导入的服务端整合包：直接从解压目录启动
    for pack in load_packs() {
        if !Path::new(&pack.dir).is_dir() {
            continue;
        }
        result.push(ServerVersionOption {
            id: pack.id,
            game_version: pack.game_version,
            java_major: pack.java_major,
            loader: pack.loader,
            name: pack.name,
            needs_install: pack.needs_install,
        });
    }
    result
}

pub fn status() -> Option<ServerSnapshot> {
    let mut guard = slot().lock().unwrap();
    if let Some(runtime) = guard.as_ref() {
        if runtime.attached {
            if !process_alive(runtime.pid) {
                *guard = None;
                clear_persisted();
                return None;
            }
            let mut snapshot = runtime.snapshot();
            snapshot.online = port_open(runtime.port);
            return Some(snapshot);
        }
        if !runtime.alive.load(Ordering::Relaxed) {
            // 退避等待重启期间保持运行状态，前端能显示「正在重启」而不是闪回开服页
            if runtime.restarting.load(Ordering::Relaxed) {
                return Some(runtime.snapshot());
            }
            *guard = None;
            return None;
        }
        return Some(runtime.snapshot());
    }
    drop(guard);
    attach_persisted()
}

#[derive(Clone)]
enum LaunchMode {
    Jar(PathBuf),
    Args(Vec<PathBuf>),
    /// GTNH / lwjgl3ify 的 Java 17+ 服务端：`@java9args.txt -jar 包装 jar`
    Wrapper { jar: PathBuf, args: PathBuf },
}

fn installer_cache() -> PathBuf {
    crate::config::data_dir().join("installers")
}

/// 安装器缓存必须同时是有效 zip，避免 HTML 错误页或截断包被当成安装器。
fn installer_zip_ok(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() < 10_000 {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(archive) = zip::ZipArchive::new(file) else {
        return false;
    };
    archive.len() > 0
}

async fn ensure_installer(
    client: &reqwest::Client,
    url: &str,
    file_name: &str,
) -> Result<PathBuf> {
    let dir = installer_cache();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(file_name);
    if installer_zip_ok(&path) {
        return Ok(path);
    }
    let _ = std::fs::remove_file(&path);
    fetch_to_path(client, url, &path)
        .await
        .with_context(|| format!("下载安装器失败：{file_name}"))?;
    if !installer_zip_ok(&path) {
        let _ = std::fs::remove_file(&path);
        bail!("安装器下载不完整：{file_name}");
    }
    Ok(path)
}

async fn run_installer(
    java: &str,
    installer: &Path,
    args: &[String],
    dir: &Path,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<()> {
    let mut command = tokio::process::Command::new(java);
    command
        .arg("-jar")
        .arg(installer)
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    let child = command.spawn().context("启动加载器安装器失败")?;
    let output = tokio::time::timeout(Duration::from_secs(900), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("加载器安装器运行超时"))??;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let tail: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(6)
        .collect();
    if !tail.is_empty() {
        if let Ok(mut lines) = log.lock() {
            for line in tail.into_iter().rev() {
                lines.push_back(format!(
                    "[安装器] {}",
                    line.trim().chars().take(200).collect::<String>()
                ));
            }
        }
    }
    if !output.status.success() {
        // 安装器失败时只会打一行“There was an error…”，把原因带进错误信息方便排查
        let hint = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| {
                let lower = line.to_lowercase();
                lower.contains("error")
                    || lower.contains("failed")
                    || lower.contains("exception")
                    || lower.contains("timeout")
            })
            .map(|line| line.chars().take(160).collect::<String>())
            .unwrap_or_default();
        if hint.is_empty() {
            bail!(
                "加载器安装器退出码：{}",
                output.status.code().unwrap_or(-1)
            );
        }
        bail!(
            "加载器安装器退出码：{}（{hint}）",
            output.status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

async fn quilt_installer_version(client: &reqwest::Client) -> String {
    let url = "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer/maven-metadata.xml";
    if let Ok(bytes) = download::get_bytes(client, url, false).await {
        let text = String::from_utf8_lossy(&bytes);
        if let Some(rest) = text.split("<release>").nth(1) {
            if let Some(version) = rest.split("</release>").next() {
                let version = version.trim();
                if !version.is_empty() {
                    return version.to_string();
                }
            }
        }
    }
    "0.15.1".into()
}

async fn fabric_installer_version(client: &reqwest::Client) -> String {
    let url = "https://maven.fabricmc.net/net/fabricmc/fabric-installer/maven-metadata.xml";
    if let Ok(bytes) = download::get_bytes(client, url, false).await {
        let text = String::from_utf8_lossy(&bytes);
        if let Some(rest) = text.split("<release>").nth(1) {
            if let Some(version) = rest.split("</release>").next() {
                let version = version.trim();
                if !version.is_empty() {
                    return version.to_string();
                }
            }
        }
    }
    "1.1.2".into()
}

async fn prepare_vanilla(
    client: &reqwest::Client,
    merged: &install::MergedDetail,
    dir: &Path,
) -> Result<LaunchMode> {
    let server_ref = merged
        .detail
        .downloads
        .as_ref()
        .and_then(|downloads| downloads.server.clone())
        .ok_or_else(|| anyhow!("该版本没有官方服务端"))?;
    let jar_path = dir.join("server.jar");
    let need_download = match std::fs::metadata(&jar_path) {
        Ok(meta) => meta.len() == 0 || (server_ref.size > 0 && meta.len() != server_ref.size),
        Err(_) => true,
    };
    if need_download {
        if server_ref.url.trim().is_empty() {
            bail!("服务端下载地址为空");
        }
        fetch_to_path(client, &server_ref.url, &jar_path)
            .await
            .context("下载服务端失败")?;
        // 校验直接对文件做，避免为几十 MB 的 jar 再整份读进内存
        let mut hasher = Sha1::new();
        download::hash_existing(&jar_path, &mut hasher)
            .await
            .context("读取服务端文件失败")?;
        let actual = format!("{:x}", hasher.finalize());
        if !server_ref.sha1.trim().is_empty() && !actual.eq_ignore_ascii_case(&server_ref.sha1) {
            let _ = std::fs::remove_file(&jar_path);
            bail!("服务端文件校验失败，请重试");
        }
    }
    Ok(LaunchMode::Jar(jar_path))
}

async fn prepare_fabric(
    client: &reqwest::Client,
    java: &str,
    dir: &Path,
    game_version: &str,
    loader_version: &str,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<LaunchMode> {
    let launch = dir.join("fabric-server-launch.jar");
    if !launch.exists() {
        let version = fabric_installer_version(client).await;
        let file_name = format!("fabric-installer-{version}.jar");
        let url = format!(
            "https://maven.fabricmc.net/net/fabricmc/fabric-installer/{version}/{file_name}"
        );
        let installer = ensure_installer(client, &url, &file_name).await?;
        let args = vec![
            "server".to_string(),
            "-mcversion".to_string(),
            game_version.to_string(),
            "-loader".to_string(),
            loader_version.to_string(),
            "-downloadMinecraft".to_string(),
            "-dir".to_string(),
            dir.to_string_lossy().to_string(),
        ];
        run_installer(java, &installer, &args, dir, log).await?;
    }
    if !launch.exists() {
        bail!("Fabric 服务端生成失败（缺少 fabric-server-launch.jar）");
    }
    Ok(LaunchMode::Jar(launch))
}

async fn prepare_quilt(
    client: &reqwest::Client,
    java: &str,
    dir: &Path,
    game_version: &str,
    loader_version: &str,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<LaunchMode> {
    let launch = dir.join("quilt-server-launch.jar");
    if !launch.exists() {
        let version = quilt_installer_version(client).await;
        let file_name = format!("quilt-installer-{version}.jar");
        let url = format!(
            "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer/{version}/{file_name}"
        );
        let installer = ensure_installer(client, &url, &file_name).await?;
        let mut args = vec![
            "install".to_string(),
            "server".to_string(),
            game_version.to_string(),
        ];
        if !loader_version.trim().is_empty() {
            args.push(loader_version.trim().to_string());
        }
        args.push(format!("--install-dir={}", dir.to_string_lossy()));
        args.push("--download-server".into());
        run_installer(java, &installer, &args, dir, log).await?;
    }
    if !launch.exists() {
        bail!("Quilt 服务端生成失败（缺少 quilt-server-launch.jar）");
    }
    Ok(LaunchMode::Jar(launch))
}

/// 旧版 Forge 安装器不会生成 win_args.txt，而是留下 universal / server jar；
/// 1.12 的新安装器只生成 `forge-<mc>-<ver>.jar`，因此最后兜底取任意非安装器 jar。
/// GTNH 的 Java 17+ 服务端把 Forge 启动封装在 `lwjgl3ify-forgePatches.jar` 里，
/// 配合 `java9args.txt` 设置 RFB 系统类加载器；直接跑 Forge universal 在 Java 17 下起不来。
fn find_wrapper_jar(dir: &Path) -> Option<PathBuf> {
    if !dir.join("java9args.txt").is_file() {
        return None;
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .map(|name| {
                        let name = name.to_string_lossy().to_ascii_lowercase();
                        name.ends_with(".jar") && name.contains("forgepatches")
                    })
                    .unwrap_or(false)
        })
}

fn find_forge_jar(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut fallback: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.ends_with(".jar") || name.contains("installer") || !name.contains("forge") {
            continue;
        }
        if name.contains("universal") || name.contains("server") {
            return Some(path);
        }
        if fallback.is_none() {
            fallback = Some(path);
        }
    }
    fallback
}

fn find_win_args(root: &Path) -> Option<PathBuf> {
    fn walk(path: &Path, depth: usize) -> Option<PathBuf> {
        if depth > 10 {
            return None;
        }
        let entries = std::fs::read_dir(path).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = walk(&path, depth + 1) {
                    return Some(found);
                }
            } else if entry.file_name().to_string_lossy() == "win_args.txt" {
                return Some(path);
            }
        }
        None
    }
    walk(&root.join("libraries"), 0)
}

async fn prepare_forge_like(
    client: &reqwest::Client,
    cfg: &Config,
    java: &str,
    dir: &Path,
    game_version: &str,
    info: &LoaderInfo,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<LaunchMode> {
    if find_win_args(dir).is_none() && find_forge_jar(dir).is_none() {
        let (url, file_name) = if info.loader == "neoforge" {
            let short = if game_version == "1.20.1" {
                info.version.trim_start_matches("1.20.1-").to_string()
            } else {
                info.version.clone()
            };
            let (_, url, file) = install::neoforge_installer_for(game_version, &short);
            (url, file)
        } else {
            let (_, url, file) = install::forge_installer_for(game_version, &info.version);
            (url, file)
        };
        let installer = ensure_installer(client, &url, &file_name).await?;
        let mut args = vec![
            "--installServer".to_string(),
            dir.to_string_lossy().to_string(),
        ];
        // BMCLAPI 的 maven 镜像没有 net.neoforged（实测 403），
        // 给 NeoForge 安装器传 --mirror 只会让每个依赖先失败再回退，白等一轮。
        let use_mirror = cfg.use_mirror() && info.loader == "forge";
        if use_mirror {
            args.push("--mirror".into());
            args.push("https://bmclapi2.bangbang93.com/maven".into());
        }
        let retry_args = vec![
            "--installServer".to_string(),
            dir.to_string_lossy().to_string(),
        ];
        let first = if use_mirror {
            run_installer(java, &installer, &args, dir, log).await
        } else {
            run_installer(java, &installer, &retry_args, dir, log).await
        };
        if first.is_err() {
            if let Ok(mut lines) = log.lock() {
                lines.push_back(if use_mirror {
                    "带镜像参数的安装失败，改用官方源重试…".into()
                } else {
                    "安装器失败，重试一次（已下载的依赖会跳过）…".into()
                });
            }
            // 换源 / 网络抖动都可能让安装器中断，重跑会跳过已下载的依赖
            run_installer(java, &installer, &retry_args, dir, log).await?;
        }
    }

    let Some(win_args) = find_win_args(dir) else {
        if let Some(jar) = find_forge_jar(dir) {
            return Ok(LaunchMode::Jar(jar));
        }
        bail!("安装器没有生成可用的启动参数，服务端安装失败");
    };
    let mut files = Vec::new();
    let user_args = dir.join("user_jvm_args.txt");
    if user_args.exists() {
        files.push(user_args);
    }
    files.push(win_args);
    Ok(LaunchMode::Args(files))
}

pub async fn start(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    options: &ServerOptions,
) -> Result<ServerSnapshot> {
    if !options.accept_eula {
        bail!("需要先阅读并同意 Minecraft EULA");
    }
    if status().is_some() {
        bail!("已经有一个本地服务端在运行");
    }

    let merged = install::resolve_detail(cfg, version_id)?;
    let game_version = merged
        .chain
        .last()
        .cloned()
        .unwrap_or_else(|| version_id.to_string());
    let required = merged.detail.required_java();
    let info = loader_info(&merged);
    let loader = if merged.chain.len() == 1 && info.is_none() {
        "vanilla".to_string()
    } else {
        info.as_ref()
            .map(|item| item.loader.clone())
            .ok_or_else(|| anyhow!("无法识别该版本的加载器"))?
    };
    let dir = server_dir(cfg, version_id);
    std::fs::create_dir_all(&dir)?;
    // 服务端整合包：先把实例内容同步过来，再准备启动文件
    sync_instance_payload(cfg, version_id, &dir)?;
    let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    {
        let mut lines = log.lock().unwrap();
        lines.push_back(format!("版本：{version_id}（{loader}）"));
        lines.push_back(format!("游戏版本：{game_version}"));
    }

    let java = launch::find_java(cfg, required)?;
    let mode = match loader.as_str() {
        "vanilla" => prepare_vanilla(client, &merged, &dir).await?,
        "fabric" => {
            let info = info.as_ref().ok_or_else(|| anyhow!("无法识别 Fabric 加载器版本"))?;
            prepare_fabric(
                client,
                &java.path,
                &dir,
                &game_version,
                &info.version,
                &log,
            )
            .await?
        }
        "quilt" => {
            let info = info.as_ref().ok_or_else(|| anyhow!("无法识别 Quilt 加载器版本"))?;
            prepare_quilt(
                client,
                &java.path,
                &dir,
                &game_version,
                &info.version,
                &log,
            )
            .await?
        }
        "forge" | "neoforge" => {
            let info = info
                .as_ref()
                .ok_or_else(|| anyhow!("无法识别 {loader} 加载器版本"))?;
            prepare_forge_like(
                client,
                cfg,
                &java.path,
                &dir,
                &game_version,
                info,
                &log,
            )
            .await?
        }
        other => bail!("{other} 服务端暂未支持"),
    };

    spawn_server_blocking(
        cfg,
        &dir,
        &java,
        &mode,
        options,
        None,
        version_id,
        &game_version,
        &loader,
        log,
    )
    .await
}

/// 过滤掉由启动器统一管理的 JVM 参数，避免 -Xmx / GC 策略重复出现造成冲突。
fn server_extra_args(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .filter(|arg| {
            let lower = arg.to_ascii_lowercase();
            !(lower.starts_with("-xms")
                || lower.starts_with("-xmx")
                || (lower.starts_with("-xx:+use") && lower.ends_with("gc")))
        })
        .map(|arg| arg.to_string())
        .collect()
}

/// 一次启动所需的全部信息：自动重启时原样复用，保证端口、内存与启动方式一致。
#[derive(Clone)]
struct LaunchBundle {
    cfg: Config,
    dir: PathBuf,
    java: crate::java::JavaInfo,
    mode: LaunchMode,
    options: ServerOptions,
    memory_mb: Option<u32>,
    version_id: String,
    game_version: String,
    loader: String,
    log: Arc<Mutex<VecDeque<String>>>,
}

/// 异常退出后的最大自动重启次数与退避秒数。
const MAX_RESTARTS: u32 = 3;
const RESTART_BACKOFF: [u64; MAX_RESTARTS as usize] = [5, 15, 30];
/// 运行超过这个时长后再崩溃，重启次数重新计算，避免隔几天崩一次就被永久停掉。
const RESTART_STABLE_SECS: u64 = 120;

/// 区分正常停止与崩溃：用户主动停止或退出码为 0 都算正常。
fn is_crash(user_stop: bool, exit_code: Option<i32>) -> bool {
    !user_stop && exit_code != Some(0)
}

fn should_restart(crashed: bool, enabled: bool, uptime_secs: u64, attempts: u32) -> bool {
    let attempts = if uptime_secs >= RESTART_STABLE_SECS {
        0
    } else {
        attempts
    };
    crashed && enabled && attempts < MAX_RESTARTS
}

fn push_log(log: &Arc<Mutex<VecDeque<String>>>, line: impl Into<String>) {
    if let Ok(mut lines) = log.lock() {
        lines.push_back(line.into());
        while lines.len() > MAX_LOG_LINES {
            lines.pop_front();
        }
    }
}

/// 崩溃后把最近的控制台输出留一份文件，重启上限用尽或启动器关闭后仍能排查。
fn save_crash_log(dir: &Path, log: &Arc<Mutex<VecDeque<String>>>) {
    let tail: Vec<String> = log
        .lock()
        .map(|lines| lines.iter().rev().take(200).rev().cloned().collect())
        .unwrap_or_default();
    let path = dir.join(format!("docl-crash-{}.log", now_secs()));
    let _ = std::fs::write(path, tail.join("\n"));
}

/// 真正拉起服务端进程：写 eula / server.properties、启动 Java、接管日志与状态。
#[allow(clippy::too_many_arguments)]
fn spawn_server(
    cfg: &Config,
    dir: &Path,
    java: &crate::java::JavaInfo,
    mode: &LaunchMode,
    options: &ServerOptions,
    memory_mb: Option<u32>,
    version_id: &str,
    game_version: &str,
    loader: &str,
    log: Arc<Mutex<VecDeque<String>>>,
) -> Result<ServerSnapshot> {
    let bundle = LaunchBundle {
        cfg: cfg.clone(),
        dir: dir.to_path_buf(),
        java: java.clone(),
        mode: mode.clone(),
        options: options.clone(),
        memory_mb,
        version_id: version_id.to_string(),
        game_version: game_version.to_string(),
        loader: loader.to_string(),
        log,
    };
    // 开服前备份上一次的世界；首次开服没有世界时静默跳过
    if bundle.options.backup_before_start {
        run_backup(&bundle, false, "开服前自动备份");
    }
    let stopping = Arc::new(AtomicBool::new(false));
    begin_process(&bundle, 0, None, stopping)
}

/// `spawn_server` 的异步包装：开服前备份整个世界、逐个 jar 算 SHA-1 都是同步重活，
/// 直接放在 async 命令里会把 Tokio worker 占住几十秒，其它命令一起卡住。
#[allow(clippy::too_many_arguments)]
async fn spawn_server_blocking(
    cfg: &Config,
    dir: &Path,
    java: &crate::java::JavaInfo,
    mode: &LaunchMode,
    options: &ServerOptions,
    memory_mb: Option<u32>,
    version_id: &str,
    game_version: &str,
    loader: &str,
    log: Arc<Mutex<VecDeque<String>>>,
) -> Result<ServerSnapshot> {
    let cfg = cfg.clone();
    let dir = dir.to_path_buf();
    let java = java.clone();
    let mode = mode.clone();
    let options = options.clone();
    let version_id = version_id.to_string();
    let game_version = game_version.to_string();
    let loader = loader.to_string();
    tokio::task::spawn_blocking(move || {
        spawn_server(
            &cfg,
            &dir,
            &java,
            &mode,
            &options,
            memory_mb,
            &version_id,
            &game_version,
            &loader,
            log,
        )
    })
    .await
    .map_err(|err| anyhow!("启动服务端失败：{err}"))?
}

/// 启动（或自动重启）一次 Java 进程，并接上退出等待与定时备份。
fn begin_process(
    bundle: &LaunchBundle,
    attempts: u32,
    port_hint: Option<u16>,
    stopping: Arc<AtomicBool>,
) -> Result<ServerSnapshot> {
    // 退避期间用户已经点了停止，不要再拉起来
    if stopping.load(Ordering::Relaxed) {
        bail!("用户已停止服务端");
    }
    let dir = &bundle.dir;
    std::fs::write(dir.join("eula.txt"), "eula=true\n")?;
    // 每次启动都刷新服务端 Mod 清单，客户端在服务端页可直接对照校验
    match write_mod_manifest(&bundle.version_id, dir) {
        Ok(manifest) => push_log(
            &bundle.log,
            format!("Mod 清单：{} 个文件（SHA-1）", manifest.count),
        ),
        Err(e) => push_log(&bundle.log, format!("生成 Mod 清单失败：{e}")),
    }
    let port = port_hint.unwrap_or_else(|| pick_port(bundle.options.port));
    update_properties(dir, &bundle.options, port)?;
    ensure_whitelist(dir, &bundle.options, &bundle.log)?;

    let memory = bundle
        .options
        .memory_mb
        .filter(|mb| *mb >= 512)
        .or(bundle.memory_mb)
        .unwrap_or_else(|| launch::effective_memory_mb(&bundle.cfg));
    let mut command = Command::new(&bundle.java.path);
    command
        .current_dir(dir)
        .arg(format!("-Xmx{memory}M"))
        .arg(format!("-Xms{}M", (memory / 2).clamp(256, 2048)))
        .arg("-XX:+UseG1GC")
        .arg("-Dfile.encoding=UTF-8")
        .arg("-Dstdout.encoding=UTF-8")
        .arg("-Dstderr.encoding=UTF-8");
    for extra in server_extra_args(&bundle.cfg.java_args) {
        command.arg(extra);
    }
    match &bundle.mode {
        LaunchMode::Jar(path) => {
            let relative = path.strip_prefix(dir).unwrap_or(path);
            command.arg("-jar").arg(relative).arg("nogui");
        }
        LaunchMode::Args(files) => {
            for file in files {
                let relative = file.strip_prefix(dir).unwrap_or(file);
                command.arg(format!("@{}", relative.display()));
            }
            command.arg("nogui");
        }
        LaunchMode::Wrapper { jar, args } => {
            // 和 GTNH 的 startserver-java9 保持一致：JVM 参数文件在前，包装 jar 作为主程序
            let relative_args = args.strip_prefix(dir).unwrap_or(args);
            command.arg(format!("@{}", relative_args.display()));
            let relative_jar = jar.strip_prefix(dir).unwrap_or(jar);
            command.arg("-jar").arg(relative_jar).arg("nogui");
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }

    let mut child = command.spawn().context("启动服务端进程失败")?;
    // spawn 到接管之间用户也可能点了停止，别把刚拉起的进程留在后台
    if stopping.load(Ordering::Relaxed) {
        let _ = child.kill();
        let _ = child.wait();
        bail!("用户已停止服务端");
    }
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();

    let online = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let restarting = Arc::new(AtomicBool::new(false));
    let stdin_slot = Arc::new(Mutex::new(stdin));

    {
        let mut lines = bundle.log.lock().unwrap();
        lines.push_back(format!("使用 Java：{}", bundle.java.path));
        lines.push_back(format!("端口：{port}"));
    }

    spawn_reader(stdout, bundle.log.clone(), online.clone(), false);
    spawn_reader(stderr, bundle.log.clone(), online.clone(), true);
    spawn_backup_loop(bundle, alive.clone());

    let alive_for_wait = alive.clone();
    let log_for_wait = bundle.log.clone();
    let online_for_wait = online.clone();
    let stopping_for_wait = stopping.clone();
    let restarting_for_wait = restarting.clone();
    let bundle_for_wait = bundle.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        let status = child.wait();
        let code = status.as_ref().ok().and_then(|value| value.code());
        let uptime = started.elapsed().as_secs();
        alive_for_wait.store(false, Ordering::Relaxed);
        online_for_wait.store(false, Ordering::Relaxed);
        push_log(
            &log_for_wait,
            format!(
                "服务端已退出：{}",
                code.map(|value| format!("退出码 {value}"))
                    .unwrap_or_else(|| "进程结束".into())
            ),
        );

        let user_stop = stopping_for_wait.load(Ordering::Relaxed);
        let crashed = is_crash(user_stop, code);
        if crashed {
            save_crash_log(&bundle_for_wait.dir, &log_for_wait);
        }

        if should_restart(crashed, bundle_for_wait.options.auto_restart, uptime, attempts) {
            let next = if uptime >= RESTART_STABLE_SECS {
                1
            } else {
                attempts + 1
            };
            let backoff = RESTART_BACKOFF[(next - 1).min(MAX_RESTARTS - 1) as usize];
            restarting_for_wait.store(true, Ordering::Relaxed);
            push_log(
                &log_for_wait,
                format!("[自动重启] 异常退出，{backoff} 秒后第 {next}/{MAX_RESTARTS} 次重启"),
            );
            let mut remaining = backoff;
            while remaining > 0 && !stopping_for_wait.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                remaining -= 1;
            }
            if stopping_for_wait.load(Ordering::Relaxed) {
                restarting_for_wait.store(false, Ordering::Relaxed);
                return;
            }
            let result = begin_process(
                &bundle_for_wait,
                next,
                Some(port),
                stopping_for_wait.clone(),
            );
            // 新运行时已经接管 slot，或重启失败；这之前保持 restarting，
            // 避免状态短暂变成「已停止」让用户又点一次启动
            restarting_for_wait.store(false, Ordering::Relaxed);
            match result {
                Ok(_) => push_log(&log_for_wait, "[自动重启] 服务端已重新启动"),
                Err(e) => {
                    push_log(&log_for_wait, format!("[自动重启] 重启失败：{e}"));
                    clear_persisted();
                    // 只清掉这次已经退出的旧 runtime，别动别人刚拉起来的新实例
                    let _ = slot().lock().map(|mut guard| {
                        if guard.as_ref().map(|runtime| runtime.pid) == Some(pid) {
                            guard.take();
                        }
                    });
                }
            }
            return;
        }

        if crashed && bundle_for_wait.options.auto_restart {
            push_log(
                &log_for_wait,
                format!("[自动重启] 已达到 {MAX_RESTARTS} 次上限，停止重启并保留日志"),
            );
        }
        if load_persisted()
            .map(|saved| saved.pid == pid)
            .unwrap_or(false)
        {
            clear_persisted();
        }
        let _ = slot().lock().map(|mut guard| {
            if guard.as_ref().map(|runtime| runtime.pid) == Some(pid) {
                guard.take();
            }
        });
        // 只有干净退出（退出码 0）才补关服备份；强制结束的进程世界可能不一致
        if code == Some(0)
            && (bundle_for_wait.options.backup_interval_min > 0
                || bundle_for_wait.options.backup_before_start)
        {
            run_backup(&bundle_for_wait, false, "关服备份");
        }
    });

    let runtime = ServerRuntime {
        version_id: bundle.version_id.clone(),
        game_version: bundle.game_version.clone(),
        pid,
        port,
        lan_address: format!("{}:{port}", lan_ip()),
        local_address: format!("127.0.0.1:{port}"),
        started_at: now_secs(),
        dir: dir.to_path_buf(),
        java: bundle.java.path.clone(),
        online_mode: property_bool(dir, "online-mode", bundle.options.online_mode),
        white_list: read_whitelist(dir),
        log: bundle.log.clone(),
        stdin: stdin_slot,
        online,
        alive,
        stopping: stopping.clone(),
        restarting,
        attached: false,
        loader: bundle.loader.clone(),
    };
    let snapshot = runtime.snapshot();
    // 进程已拉起但用户在这期间点了停止：收掉刚启动的进程，不写入接管记录
    if stopping.load(Ordering::Relaxed) {
        let _ = launch::kill(pid);
        bail!("用户已停止服务端");
    }
    save_persisted(&snapshot, dir)?;
    *slot().lock().unwrap() = Some(runtime);
    Ok(snapshot)
}

/// 定时备份：间隔到点且服务端仍在运行就打包一次，运行中标注「可能不一致」。
fn spawn_backup_loop(bundle: &LaunchBundle, alive: Arc<AtomicBool>) {
    let interval = bundle.options.backup_interval_min;
    if interval == 0 {
        return;
    }
    let bundle = bundle.clone();
    std::thread::spawn(move || {
        let mut waited = 0u64;
        loop {
            std::thread::sleep(Duration::from_secs(10));
            if !alive.load(Ordering::Relaxed) {
                break;
            }
            waited += 10;
            if waited < interval as u64 * 60 {
                continue;
            }
            waited = 0;
            run_backup(&bundle, true, "定时备份（运行中，可能不一致）");
        }
    });
}

fn run_backup(bundle: &LaunchBundle, running: bool, label: &str) {
    match create_backup(
        &bundle.dir,
        Some((bundle.options.backup_keep, bundle.options.backup_keep_days)),
        running,
        false,
    ) {
        Ok(Some(backup)) => push_log(
            &bundle.log,
            format!(
                "{label}：{}（{:.1} MB）",
                backup.path,
                backup.size as f64 / 1048576.0
            ),
        ),
        Ok(None) => {}
        Err(e) => push_log(&bundle.log, format!("{label}失败：{e}")),
    }
}

fn spawn_reader(
    stream: Option<impl std::io::Read + Send + 'static>,
    log: Arc<Mutex<VecDeque<String>>>,
    online: Arc<AtomicBool>,
    is_error: bool,
) {
    let Some(stream) = stream else {
        return;
    };
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let text = if is_error {
                format!("[stderr] {line}")
            } else {
                line
            };
            if text.contains("Done (") && text.contains("For help") {
                online.store(true, Ordering::Relaxed);
            }
            if let Ok(mut lines) = log.lock() {
                lines.push_back(text);
                while lines.len() > MAX_LOG_LINES {
                    lines.pop_front();
                }
            }
        }
    });
}

pub fn send(command: &str) -> Result<()> {
    let line = command.replace(['\r', '\n'], " ");
    let line = line.trim();
    if line.is_empty() {
        return Ok(());
    }
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("-xms")
        || lower.starts_with("-xmx")
        || lower.starts_with("-xx:")
        || lower.starts_with("-d")
    {
        bail!("这是 Java 虚拟机参数，请在「设置 → 性能与参数 → Java 虚拟机参数」中填写，重启服务端后生效");
    }
    let guard = slot().lock().unwrap();
    let runtime = guard
        .as_ref()
        .ok_or_else(|| anyhow!("服务端未运行"))?;
    let mut stdin = runtime.stdin.lock().unwrap();
    let stdin = stdin.as_mut().ok_or_else(|| {
        if runtime.attached {
            anyhow!("启动器重启后无法向服务端发送命令，可直接停止服务端")
        } else {
            anyhow!("服务端控制台不可用")
        }
    })?;
    writeln!(stdin, "{line}")?;
    stdin.flush()?;
    Ok(())
}

enum StopAction {
    Sent,
    Attached(u32),
    Kill(u32),
    Cleanup,
    Persisted,
}

pub fn stop() -> Result<()> {
    let action = {
        let guard = slot().lock().unwrap();
        match guard.as_ref() {
            None => StopAction::Persisted,
            Some(runtime) if runtime.attached => StopAction::Attached(runtime.pid),
            Some(runtime) if !runtime.alive.load(Ordering::Relaxed) => {
                // 可能正在退避等待自动重启：标记为用户停止，让等待线程放弃重启
                runtime.stopping.store(true, Ordering::Relaxed);
                StopAction::Cleanup
            }
            Some(runtime) => {
                runtime.stopping.store(true, Ordering::Relaxed);
                let mut stdin = runtime.stdin.lock().unwrap();
                match stdin.as_mut() {
                    Some(stdin) => {
                        if writeln!(stdin, "stop").is_ok() && stdin.flush().is_ok() {
                            StopAction::Sent
                        } else {
                            StopAction::Kill(runtime.pid)
                        }
                    }
                    None => StopAction::Kill(runtime.pid),
                }
            }
        }
    };

    match action {
        StopAction::Sent => Ok(()),
        StopAction::Attached(pid) | StopAction::Kill(pid) => {
            // 先杀进程再清状态：kill 失败时保留状态，用户还能重试，
            // 不至于界面显示「未运行」而端口仍被占用、又无法再接管
            launch::kill(pid)?;
            *slot().lock().unwrap() = None;
            clear_persisted();
            Ok(())
        }
        StopAction::Cleanup => {
            *slot().lock().unwrap() = None;
            clear_persisted();
            Ok(())
        }
        StopAction::Persisted => {
            if let Some(saved) = load_persisted() {
                launch::kill(saved.pid)?;
                clear_persisted();
            }
            Ok(())
        }
    }
}

/// 生成一份可直接复制给客服/其它 AI 的诊断报告。
/// 把版本、内存、关键配置、白名单和最近的日志一次给全，避免来回追问。
pub fn diagnostic(cfg: &Config) -> Result<String> {
    use std::fmt::Write as _;
    let guard = slot().lock().unwrap();
    let runtime = guard.as_ref().ok_or_else(|| anyhow!("服务端未运行"))?;
    let dir = runtime.dir.clone();
    let props = read_properties(&dir);
    let get = |key: &str| {
        props
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| "（未设置）".into())
    };
    let memory = launch::effective_memory_mb(cfg);
    let system = crate::system::memory_info();
    let whitelist = read_whitelist(&dir);

    let mut out = String::new();
    writeln!(out, "## DOCL 服务端诊断报告")?;
    writeln!(out)?;
    writeln!(out, "- 启动器版本：DOCL {}", env!("CARGO_PKG_VERSION"))?;
    writeln!(
        out,
        "- 服务端核心：{}（Minecraft {}）",
        runtime.loader, runtime.game_version
    )?;
    writeln!(out, "- Java：{}", runtime.java)?;
    writeln!(
        out,
        "- 系统：{} / 总内存 {:.1} GB（可用 {:.1} GB）",
        std::env::consts::OS,
        system.total_mb as f64 / 1024.0,
        system.available_mb as f64 / 1024.0
    )?;
    writeln!(
        out,
        "- 服务端内存分配：{} MB（策略 {}）",
        memory,
        if cfg.memory_auto {
            "自动".to_string()
        } else {
            cfg.memory_mode.clone()
        }
    )?;
    writeln!(
        out,
        "- 关键配置：online-mode={} · white-list={} · max-tick-time={} · view-distance={} · simulation-distance={} · server-port={}",
        get("online-mode"),
        get("white-list"),
        get("max-tick-time"),
        get("view-distance"),
        get("simulation-distance"),
        get("server-port")
    )?;
    writeln!(
        out,
        "- 地址：本机 {} · 局域网 {}",
        runtime.local_address, runtime.lan_address
    )?;
    writeln!(
        out,
        "- 白名单（{}）：{}",
        whitelist.len(),
        if whitelist.is_empty() {
            "空".to_string()
        } else {
            whitelist.join(" / ")
        }
    )?;
    if let Ok(extra) = std::fs::read_to_string(dir.join("eula.txt")) {
        writeln!(out, "- EULA：{}", extra.trim().replace('\n', " "))?;
    }
    writeln!(out)?;
    writeln!(out, "### 最近日志（最多 40 行）")?;
    writeln!(out, "```")?;
    let log = runtime
        .log
        .lock()
        .map(|lines| lines.iter().rev().take(40).rev().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    for line in log {
        writeln!(out, "{line}")?;
    }
    writeln!(out, "```")?;
    Ok(out)
}

/* ---------- 服务端整合包：解压到独立目录后直接启动 ---------- */
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerPack {
    /// 形如 pack:<slug>，与已安装版本 ID 区分
    pub id: String,
    pub name: String,
    pub dir: String,
    pub game_version: String,
    pub java_major: u32,
    pub loader: String,
    pub imported_at: u64,
    /// 包里没有启动文件（常见于只含 mods/config 的 CurseForge 服务端包），
    /// 开服时需要先自动安装对应加载器的服务端
    #[serde(default)]
    pub needs_install: bool,
    #[serde(default)]
    pub loader_version: String,
    /// 启动脚本里写的 -Xmx；没有时跟随启动器全局内存
    #[serde(default)]
    pub memory_mb: Option<u32>,
}

fn packs_path() -> PathBuf {
    crate::config::data_dir().join("server-packs.json")
}

pub fn load_packs() -> Vec<ServerPack> {
    std::fs::read(packs_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_packs(packs: &[ServerPack]) -> Result<()> {
    std::fs::create_dir_all(crate::config::data_dir())?;
    std::fs::write(packs_path(), serde_json::to_vec_pretty(packs)?)?;
    Ok(())
}

fn pack_slug(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '.' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("pack-{}", now_secs())
    } else {
        trimmed.chars().take(40).collect()
    }
}

/// 从文件名里找形如 1.12.2 / 1.21 的 Minecraft 版本。
fn find_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'1' && bytes[i + 1] == b'.' && (i == 0 || !bytes[i - 1].is_ascii_digit()) {
            let rest = &text[i..];
            let mut end = 0usize;
            let mut dots = 0usize;
            for (offset, ch) in rest.char_indices() {
                if ch.is_ascii_digit() {
                    end = offset + ch.len_utf8();
                } else if ch == '.' && dots < 2 {
                    dots += 1;
                    end = offset + 1;
                } else {
                    break;
                }
            }
            let candidate = rest[..end].trim_end_matches('.');
            if candidate.len() >= 3 {
                return Some(candidate.to_string());
            }
        }
        i += 1;
    }
    None
}

fn java_major_for(game_version: &str) -> u32 {
    let mut parts = game_version.split('.');
    let major = parts.next().and_then(|value| value.parse::<u32>().ok()).unwrap_or(1);
    // 2026 年起版本号改为年份（26.1.2），官方清单要求 Java 25
    if major >= 26 {
        return 25;
    }
    if major >= 21 {
        return 21;
    }
    if major != 1 {
        return 17;
    }
    let minor = parts.next().and_then(|value| value.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|value| value.parse::<u32>().ok()).unwrap_or(0);
    if minor >= 21 || (minor == 20 && patch >= 5) {
        21
    } else if minor >= 18 {
        17
    } else if minor == 17 {
        16
    } else {
        8
    }
}

/// 1.7.10 默认 Java 8，但带 lwjgl3ify 包装 jar 的 GTNH 服务端需要 Java 17+。
fn pack_java_major(launch: Option<&LaunchMode>, game_version: &str) -> u32 {
    if matches!(launch, Some(LaunchMode::Wrapper { .. })) {
        return 17;
    }
    if game_version.is_empty() {
        17
    } else {
        java_major_for(game_version)
    }
}

/// GTNH 只支持 17/21/25/26；优先精确匹配，避免选中不支持的 22-24。
fn find_wrapper_java(cfg: &Config) -> Result<crate::java::JavaInfo> {
    for major in [17u32, 21, 25, 26] {
        if let Some(java) = launch::find_java_exact(cfg, major) {
            return Ok(java);
        }
    }
    launch::find_java(cfg, 17)
}

/// 从启动脚本里解析 `-Xmx`，GTNH 一类服务端会在脚本里写死 6G。
fn parse_xmx(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut cursor = 0;
    while let Some(found) = lower[cursor..].find("-xmx") {
        let mut index = cursor + found + 4;
        let mut digits = String::new();
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            digits.push(bytes[index] as char);
            index += 1;
        }
        if !digits.is_empty() && index < bytes.len() {
            if let Ok(value) = digits.parse::<u32>() {
                let mb = match bytes[index] as char {
                    'g' => value.saturating_mul(1024),
                    'm' => value,
                    'k' => value / 1024,
                    _ => 0,
                };
                if mb >= 512 {
                    return Some(mb);
                }
            }
        }
        cursor = index.max(cursor + 1);
    }
    None
}

/// 优先看 start*.bat / start*.sh，再看 user_jvm_args.txt。
fn detect_pack_memory(dir: &Path) -> Option<u32> {
    let mut candidates: Vec<(u8, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let rank = if name.contains("start") && (name.ends_with(".bat") || name.ends_with(".sh")) {
            0
        } else if name == "user_jvm_args.txt" {
            1
        } else if name.ends_with(".bat") || name.ends_with(".sh") || name.ends_with(".txt") {
            2
        } else {
            continue;
        };
        candidates.push((rank, path));
    }
    candidates.sort_by_key(|(rank, _)| *rank);
    for (_, path) in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Some(memory) = parse_xmx(&text) {
                return Some(memory);
            }
        }
    }
    None
}

fn detect_pack_launch(dir: &Path) -> Option<LaunchMode> {
    // GTNH / lwjgl3ify 的 Java 17+ 服务端启动方式优先
    if let Some(jar) = find_wrapper_jar(dir) {
        return Some(LaunchMode::Wrapper {
            jar,
            args: dir.join("java9args.txt"),
        });
    }
    // 1) Forge / NeoForge 1.17+ 的 @win_args.txt 方式
    if let Some(win_args) = find_win_args(dir) {
        let mut files = Vec::new();
        let user_args = dir.join("user_jvm_args.txt");
        if user_args.exists() {
            files.push(user_args);
        }
        files.push(win_args);
        return Some(LaunchMode::Args(files));
    }
    // 2) 根目录的各个 jar，按常见优先级挑一个
    let mut jars: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !name.ends_with(".jar") || name.contains("installer") || name.starts_with("minecraft_server")
            {
                return None;
            }
            Some((name, path))
        })
        .collect();
    let prefer = [
        "quilt-server",
        "fabric-server",
        "forge-",
        "neoforge-",
        "paper-",
        "purpur-",
        "spigot-",
        "server.jar",
    ];
    for key in prefer {
        if let Some((_, path)) = jars.iter().find(|(name, _)| name.starts_with(key)) {
            return Some(LaunchMode::Jar(path.clone()));
        }
    }
    jars.sort_by(|a, b| a.0.cmp(&b.0));
    jars.into_iter().next().map(|(_, path)| LaunchMode::Jar(path))
}

fn detect_pack_loader(dir: &Path) -> String {
    let has = |needle: &str| -> bool {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(needle)
                })
            })
            .unwrap_or(false)
    };
    if has("quilt-server") {
        return "quilt".into();
    }
    if dir.join("libraries").join("org").join("quiltmc").is_dir() {
        return "quilt".into();
    }
    if has("fabric-server") {
        return "fabric".into();
    }
    if dir.join("libraries").join("net").join("neoforged").is_dir() {
        return "neoforge".into();
    }
    if dir.join("libraries").join("net").join("minecraftforge").is_dir() || has("forge-") {
        return "forge".into();
    }
    if dir.join("libraries").join("net").join("fabricmc").is_dir() {
        return "fabric".into();
    }
    if has("paper-") || has("purpur-") || has("spigot-") {
        return "paper".into();
    }
    "vanilla".into()
}

/// 现代版本号（如 26.1.2）：首段 20~99。
/// 注意 NeoForge 自身版本（21.1.66）也长这样，调用方需要先排除加载器文件名。
fn find_modern_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index + 2 < bytes.len() {
        if bytes[index].is_ascii_digit() && (index == 0 || !bytes[index - 1].is_ascii_digit()) {
            let rest = &text[index..];
            let mut end = 0usize;
            let mut dots = 0usize;
            for (offset, ch) in rest.char_indices() {
                if ch.is_ascii_digit() {
                    end = offset + ch.len_utf8();
                } else if ch == '.' && dots < 2 {
                    dots += 1;
                    end = offset + 1;
                } else {
                    break;
                }
            }
            let candidate = rest[..end].trim_end_matches('.');
            let major = candidate
                .split('.')
                .next()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            if (20..=99).contains(&major) && candidate.len() >= 3 {
                return Some(candidate.to_string());
            }
        }
        index += 1;
    }
    None
}

fn guess_pack_game_version(dir: &Path) -> String {
    let files: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();

    // 根目录文件名（forge-1.12.2-14.23.5.2860.jar、paper-1.20.1-196.jar）
    for name in &files {
        if let Some(value) = find_version(name) {
            return value;
        }
    }
    // 现代版本号（26.1.2）：跳过加载器文件，避免把 NeoForge 21.1.66 当成 MC 版本
    for name in &files {
        let lower = name.to_lowercase();
        if lower.contains("forge") || lower.contains("fabric") || lower.contains("installer") {
            continue;
        }
        if let Some(value) = find_modern_version(&lower) {
            return value;
        }
    }
    // libraries 下的加载器目录（minecraftforge/forge/1.12.2-14.23.5.2860）
    if let Ok(entries) = std::fs::read_dir(dir.join("libraries").join("minecraftforge").join("forge"))
    {
        for entry in entries.flatten() {
            if let Some(value) = find_version(&entry.file_name().to_string_lossy()) {
                return value;
            }
        }
    }
    // NeoForge 目录名是加载器版本：21.1.66 → MC 1.21.1（新版本号规则不适用，交给调用方提示）
    if let Ok(entries) = std::fs::read_dir(dir.join("libraries").join("neoforged").join("neoforge")) {
        for entry in entries.flatten() {
            let version = entry.file_name().to_string_lossy().to_string();
            let mut parts = version.split('.');
            let major = parts
                .next()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            if (20..=25).contains(&major) {
                let minor = parts.next().unwrap_or("0");
                return format!("1.{major}.{minor}");
            }
        }
    }
    String::new()
}

/// 从 mods 里的元数据推断服务端包对应的游戏版本与加载器
/// （CurseForge 的 server pack 常常只有 mods/config，没有 Forge 安装文件）。
fn infer_from_mods(dir: &Path) -> (String, String, String) {
    let mods_dir = dir.join("mods");
    let Ok(entries) = std::fs::read_dir(&mods_dir) else {
        return (String::new(), String::new(), String::new());
    };
    let mut game_version = String::new();
    let mut loader = String::new();
    let mut loader_version = String::new();
    for entry in entries.flatten().take(80) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.ends_with(".jar") {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let Ok(mut zip) = zip::ZipArchive::new(file) else {
            continue;
        };
        // Forge 1.12 及更早用 mcmod.info，没有 mods.toml
        if let Ok(mut entry) = zip.by_name("mcmod.info") {
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                    let first = match &json {
                        serde_json::Value::Array(list) => list.first(),
                        serde_json::Value::Object(map) => map
                            .get("modList")
                            .and_then(|value| value.as_array())
                            .and_then(|list| list.first()),
                        _ => None,
                    };
                    if let Some(item) = first {
                        if loader.is_empty() {
                            loader = "forge".into();
                        }
                        if game_version.is_empty() {
                            if let Some(value) = item
                                .get("mcversion")
                                .and_then(|value| value.as_str())
                                .map(|value| value.to_string())
                                .filter(|value| !value.is_empty())
                            {
                                game_version = first_version_number(&value).unwrap_or_default();
                            }
                        }
                    }
                }
            }
        }
        for toml_name in ["META-INF/mods.toml", "META-INF/neoforge.mods.toml"] {
            let Ok(mut entry) = zip.by_name(toml_name) else {
                continue;
            };
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_err() {
                continue;
            }
            let neoforge_toml = toml_name.ends_with("neoforge.mods.toml")
                || toml_has_dependency(&text, "neoforge");
            if neoforge_toml {
                // 带 neoforge.mods.toml 或依赖 neoforge 的 jar 就是 NeoForge Mod
                // （1.20.1 / 1.20.4 的 NeoForge Mod 仍用 mods.toml），modLoader 写 javafml 也不能判成 Forge
                loader = "neoforge".into();
            } else if loader.is_empty() {
                loader = "forge".into();
            }
            if game_version.is_empty() {
                if let Some(value) = toml_dependency_version(&text, "minecraft") {
                    game_version = value;
                }
            }
            if loader_version.is_empty() {
                if let Some(value) = toml_value_of(&text, "loaderVersion") {
                    loader_version = first_version_number(&value).unwrap_or_default();
                }
            }
            if let Some(value) = toml_value_of(&text, "modLoader") {
                if neoforge_toml || value.to_lowercase().contains("neoforge") {
                    loader = "neoforge".into();
                } else if value.eq_ignore_ascii_case("javafml") && loader != "neoforge" {
                    // 已识别出 NeoForge 时不要被后续仅含 mods.toml 的 Mod 改回 Forge
                    loader = "forge".into();
                }
            }
        }
        if let Ok(mut entry) = zip.by_name("fabric.mod.json") {
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                    let depends = json.get("depends");
                    if loader.is_empty() {
                        loader = "fabric".into();
                    }
                    if game_version.is_empty() {
                        if let Some(value) = depends
                            .and_then(|value| value.get("minecraft"))
                            .and_then(|value| value.as_str())
                        {
                            game_version = first_version_number(value).unwrap_or_default();
                        }
                    }
                    if loader_version.is_empty() {
                        if let Some(value) = depends
                            .and_then(|value| value.get("fabricloader"))
                            .and_then(|value| value.as_str())
                        {
                            loader_version = first_version_number(value).unwrap_or_default();
                        }
                    }
                }
            }
        }
        if !game_version.is_empty() && !loader.is_empty() {
            break;
        }
    }
    (game_version, loader, loader_version)
}

/// 从形如 `[1.12.2,1.13)`、`>=1.20.1` 的文本里取第一个版本号。
fn first_version_number(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index + 2 < bytes.len() {
        if (bytes[index] == b'1' || bytes[index].is_ascii_digit())
            && index + 1 < bytes.len()
            && bytes[index + 1] == b'.'
            && (index == 0 || !bytes[index - 1].is_ascii_digit())
        {
            let rest = &text[index..];
            let mut end = 0usize;
            for (offset, ch) in rest.char_indices() {
                if ch.is_ascii_digit() || ch == '.' {
                    end = offset + ch.len_utf8();
                } else {
                    break;
                }
            }
            let candidate = rest[..end].trim_end_matches('.');
            if candidate.len() >= 3 {
                return Some(candidate.to_string());
            }
        }
        index += 1;
    }
    None
}

/// 读 toml 里某个 key 的字符串值（去掉行内注释，不处理多行）。
fn toml_value_of(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let cleaned = crate::moddeps::strip_toml_comment(line);
        let trimmed = cleaned.trim();
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        if !rest.starts_with(|ch: char| ch.is_whitespace() || ch == '=') {
            continue;
        }
        let value = rest.trim_start();
        let Some(value) = value.strip_prefix('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// 在 `[[dependencies.xxx]]` 段里找指定 modId 的 versionRange。
/// 依赖列表里是否声明了指定 modId（不要求带 versionRange）
fn toml_has_dependency(text: &str, mod_id: &str) -> bool {
    let needle = format!("\"{mod_id}\"");
    text.lines()
        .any(|line| line.contains("modId") && line.contains(&needle))
}

fn toml_dependency_version(text: &str, mod_id: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if !line.contains("modId") || !line.contains(&format!("\"{mod_id}\"")) {
            continue;
        }
        for _ in 0..6 {
            let Some(next) = lines.next() else {
                break;
            };
            if next.contains("versionRange") {
                if let Some(value) = toml_value_of(next, "versionRange") {
                    return first_version_number(&value);
                }
            }
        }
    }
    None
}

fn extract_zip_into(archive: &str, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(archive).with_context(|| format!("无法打开压缩包：{archive}"))?;
    let mut zip = zip::ZipArchive::new(file).context("压缩包损坏或格式不支持")?;
    std::fs::create_dir_all(dest)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&target)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

/// ServerPackCreator 生成的 manifest.json 带有精确版本信息，例如
/// `{"minecraftVersion":"26.1.2","modloader":"NeoForge","modloaderVersion":"26.1.2.116"}`。
/// 本地导入时文件元数据不可用，靠它才知道 26.x 这类新版本号。
fn read_serverpack_manifest(dir: &Path) -> (String, String, String) {
    let Ok(text) = std::fs::read_to_string(dir.join("manifest.json")) else {
        return (String::new(), String::new(), String::new());
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (String::new(), String::new(), String::new());
    };
    let game = json
        .get("minecraftVersion")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let loader = match json
        .get("modloader")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "neoforge" => "neoforge",
        "forge" => "forge",
        // Quilt 不能当 Fabric 装，否则会漏掉 Quilt Loader 直接起不来
        "fabric" => "fabric",
        "quilt" => "quilt",
        _ => "",
    };
    // NeoForge 的 modloaderVersion 可能已含 MC 版本（26.1.2.116），也可能带 1.21.1- 前缀
    let mut version = json
        .get("modloaderVersion")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if !game.is_empty() {
        if let Some(rest) = version.strip_prefix(&format!("{game}-")) {
            version = rest.to_string();
        }
    }
    (game, loader.to_string(), version)
}

/// 导入服务端整合包：解压到 docl-servers/<slug>，记录启动所需的元信息。
/// `hint_game` / `hint_loader` 来自源站文件元数据（在线下载时最准确），优先于包内推断。
pub fn import_pack(
    cfg: &Config,
    archive: &str,
    name: &str,
    slug: &str,
    hint_game: Option<&str>,
    hint_loader: Option<&str>,
) -> Result<ServerPack> {
    let stem = Path::new(archive)
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "server-pack".into());
    let display = if name.trim().is_empty() {
        stem.clone()
    } else {
        name.trim().to_string()
    };
    let hint = if slug.trim().is_empty() { display.clone() } else { slug.trim().to_string() };
    let id = format!("pack:{}", pack_slug(&hint));
    let dir = server_dir(cfg, &id.trim_start_matches("pack:"));

    // 重复导入时覆盖旧目录，保证与服务端包版本一致
    if dir.exists() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("无法清理旧目录：{}", dir.display()))?;
    }
    extract_zip_into(archive, &dir)?;

    // 有些包外面多套一层目录
    let mut root = dir.clone();
    if detect_pack_launch(&root).is_none() {
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut children: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            // 只有一个子目录时下探（无论它是不是 libraries/mods）
            if children.len() == 1 {
                let child = children.remove(0);
                let name = child
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_default();
                if name != "libraries" && name != "mods" {
                    root = child;
                }
            }
        }
    }

    let launch = detect_pack_launch(&root);
    let launch_ready = launch.is_some();
    let mut game_version = guess_pack_game_version(&root);
    let mut loader = detect_pack_loader(&root);
    let mut loader_version = String::new();

    if !launch_ready {
        // 只含 mods/config 的服务端包：从 Mod 元数据推断加载器与版本
        let (inferred_game, inferred_loader, inferred_version) = infer_from_mods(&root);
        if !inferred_game.is_empty() {
            game_version = inferred_game;
        }
        if !inferred_loader.is_empty() {
            loader = inferred_loader;
        }
        loader_version = inferred_version;
    }

    // ServerPackCreator 的 manifest.json 最精确（本地导入也能拿到 26.x 与加载器版本）
    let (manifest_game, manifest_loader, manifest_version) = read_serverpack_manifest(&root);
    if !manifest_game.is_empty() {
        game_version = manifest_game;
    }
    if !manifest_loader.is_empty() {
        loader = manifest_loader;
    }
    if !manifest_version.is_empty() {
        loader_version = manifest_version;
    }

    // 源站元数据优先（例如 26.1.2 这种新版本号无法从文件名稳定推断）
    if let Some(value) = hint_game.map(str::trim).filter(|value| !value.is_empty()) {
        game_version = value.to_string();
    }
    if let Some(value) = hint_loader
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
    {
        loader = match value.as_str() {
            "neoforge" => "neoforge".into(),
            "forge" => "forge".into(),
            // Quilt 不能当 Fabric 装，保留原值由开服流程给出明确提示
            "fabric" => "fabric".into(),
            "quilt" => "quilt".into(),
            other => other.to_string(),
        };
    }

    if !launch_ready && (game_version.is_empty() || loader == "vanilla") {
        bail!(
            "没有找到服务端启动文件，也无法从 mods 推断游戏版本与加载器；\
             请确认这是服务端整合包，或先手动安装对应加载器的服务端"
        );
    }

    let java_major = pack_java_major(launch.as_ref(), &game_version);
    let memory_mb = detect_pack_memory(&root);

    let pack = ServerPack {
        id,
        name: display,
        dir: root.to_string_lossy().to_string(),
        game_version,
        java_major,
        loader,
        imported_at: now_secs(),
        needs_install: !launch_ready,
        loader_version,
        memory_mb,
    };
    let mut packs = load_packs();
    packs.retain(|item| item.id != pack.id);
    packs.push(pack.clone());
    save_packs(&packs)?;
    Ok(pack)
}

pub fn remove_pack(cfg: &Config, id: &str) -> Result<()> {
    // 运行中的服务端还占着目录，先停止再删，避免删到一半进程报错
    if status()
        .map(|snapshot| snapshot.version_id == id)
        .unwrap_or(false)
    {
        bail!("服务端正在运行，请先停止再删除");
    }
    let mut packs = load_packs();
    if let Some(pack) = packs.iter().find(|item| item.id == id).cloned() {
        if let Ok(root) = std::fs::canonicalize(&pack.dir) {
            // 只允许删除 docl-servers 内的目录
            if let Ok(base) = std::fs::canonicalize(cfg.game_root().join("docl-servers")) {
                if root.starts_with(base) {
                    let _ = std::fs::remove_dir_all(&root);
                }
            }
        }
    }
    packs.retain(|item| item.id != id);
    save_packs(&packs)?;
    Ok(())
}

/// 服务端包不含启动文件时，自动安装对应加载器的服务端（Forge/NeoForge/Fabric）。
async fn install_loader_server(
    client: &reqwest::Client,
    cfg: &Config,
    java: &str,
    dir: &Path,
    pack: &ServerPack,
    log: &Arc<Mutex<VecDeque<String>>>,
) -> Result<()> {
    match pack.loader.as_str() {
        "forge" | "neoforge" => {
            let mut version = pack.loader_version.clone();
            // 推断到的是 Mod 要求的最低版本，未必有安装器；优先用官方推荐版本
            if let Ok(list) =
                crate::install::loader_versions(client, cfg, &pack.game_version, &pack.loader).await
            {
                let preferred = list
                    .iter()
                    .find(|item| item.recommended)
                    .or_else(|| list.first())
                    .map(|item| item.version.clone());
                if let Some(preferred) = preferred {
                    if version.is_empty() || !list.iter().any(|item| item.version == version) {
                        version = preferred;
                    }
                }
            }
            if version.is_empty() {
                bail!("无法确定 {} 版本，请手动安装对应服务端", pack.loader);
            }
            if let Ok(mut lines) = log.lock() {
                lines.push_back(format!("使用 {} {} 安装服务端", pack.loader, version));
            }
            let info = LoaderInfo {
                loader: pack.loader.clone(),
                version,
            };
            prepare_forge_like(client, cfg, java, dir, &pack.game_version, &info, log).await?;
        }
        "fabric" => {
            let mut version = pack.loader_version.clone();
            if version.is_empty() {
                if let Ok(list) =
                    crate::install::loader_versions(client, cfg, &pack.game_version, "fabric").await
                {
                    version = list
                        .iter()
                        .find(|item| item.recommended)
                        .or_else(|| list.first())
                        .map(|item| item.version.clone())
                        .unwrap_or_default();
                }
            }
            if version.is_empty() {
                bail!("无法确定 Fabric 版本，请手动安装对应服务端");
            }
            if let Ok(mut lines) = log.lock() {
                lines.push_back(format!("使用 Fabric {} 安装服务端", version));
            }
            prepare_fabric(client, java, dir, &pack.game_version, &version, log).await?;
        }
        "quilt" => {
            let mut version = pack.loader_version.trim().to_string();
            if let Ok(list) =
                crate::install::loader_versions(client, cfg, &pack.game_version, "quilt").await
            {
                let preferred = list
                    .iter()
                    .find(|item| item.recommended)
                    .or_else(|| {
                        list.iter().find(|item| {
                            let lower = item.version.to_ascii_lowercase();
                            !lower.contains("beta") && !lower.contains("rc")
                        })
                    })
                    .or_else(|| list.first())
                    .map(|item| item.version.clone());
                if let Some(preferred) = preferred {
                    // 导入推断出的版本可能不是 Quilt Loader 版本，找不到时回退到可用版本
                    if version.is_empty() || !list.iter().any(|item| item.version == version) {
                        version = preferred;
                    }
                }
            }
            if version.is_empty() {
                bail!("无法确定 Quilt 版本，请手动安装对应服务端");
            }
            if let Ok(mut lines) = log.lock() {
                lines.push_back(format!("使用 Quilt {} 安装服务端", version));
            }
            prepare_quilt(client, java, dir, &pack.game_version, &version, log).await?;
        }
        other => bail!("暂不支持自动安装 {other} 服务端，请手动安装"),
    }
    Ok(())
}

pub async fn start_pack(
    client: &reqwest::Client,
    cfg: &Config,
    id: &str,
    options: &ServerOptions,
) -> Result<ServerSnapshot> {
    if !options.accept_eula {
        bail!("需要先阅读并同意 Minecraft EULA");
    }
    if status().is_some() {
        bail!("已经有一个本地服务端在运行");
    }
    let pack = load_packs()
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| anyhow!("服务端整合包不存在，请重新导入"))?;
    let dir = PathBuf::from(&pack.dir);
    if !dir.is_dir() {
        bail!("服务端目录不存在：{}", pack.dir);
    }
    // 先看启动文件再选 Java：GTNH 的包装 jar 需要 17+，
    // 旧导入记录里存的 java_major 可能已经过时
    let mut mode = detect_pack_launch(&dir);
    let java = if matches!(mode.as_ref(), Some(LaunchMode::Wrapper { .. })) {
        find_wrapper_java(cfg)?
    } else {
        launch::find_java(cfg, pack_java_major(mode.as_ref(), &pack.game_version))?
    };

    let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    {
        let mut lines = log.lock().unwrap();
        lines.push_back(format!("服务端整合包：{}", pack.name));
        if !pack.game_version.is_empty() {
            lines.push_back(format!("游戏版本：{}", pack.game_version));
        }
        lines.push_back(format!("加载器：{}", pack.loader));
    }

    if mode.is_none() {
        if pack.game_version.is_empty() || matches!(pack.loader.as_str(), "" | "vanilla" | "paper") {
            bail!("该服务端包不含启动文件，请先手动安装对应加载器的服务端");
        }
        if let Ok(mut lines) = log.lock() {
            lines.push_back("包内没有启动文件，正在安装服务端（首次会下载依赖）…".into());
        }
        install_loader_server(client, cfg, &java.path, &dir, &pack, &log).await?;
        mode = detect_pack_launch(&dir);
    }
    let mode = mode.ok_or_else(|| anyhow!("服务端安装完成，但仍未找到启动文件"))?;

    spawn_server_blocking(
        cfg,
        &dir,
        &java,
        &mode,
        options,
        detect_pack_memory(&dir).or(pack.memory_mb),
        id,
        &pack.game_version,
        &pack.loader,
        log,
    )
    .await
}

/* ---------- 服务端备份 ---------- */

#[derive(Debug, Clone, Serialize)]
pub struct ServerBackup {
    pub path: String,
    pub size: u64,
    pub created: u64,
    /// 是否在服务端运行中生成：世界可能处于写入中间状态
    pub consistent: bool,
}

pub(crate) fn resolved_server_dir(cfg: &Config, version_id: &str) -> PathBuf {
    if let Some(pack) = load_packs().into_iter().find(|item| item.id == version_id) {
        let dir = PathBuf::from(&pack.dir);
        if dir.is_dir() {
            return dir;
        }
    }
    server_dir(cfg, version_id)
}

fn backup_root(dir: &Path) -> PathBuf {
    dir.join("docl-backups")
}

fn level_name(dir: &Path) -> String {
    let raw = property_value(dir, "level-name")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "world".into());
    // server.properties 可能被手改或来自导入包：带分隔符时备份与世界目录都会跑出
    // 服务端目录之外，这里只保留安全字符，`.` / `..` 退回默认世界名
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "world".into()
    } else {
        cleaned
    }
}

/// 主世界 + 地狱 + 末地；只打包实际存在的目录。
fn world_dirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let level = level_name(dir);
    let mut list = Vec::new();
    for name in [
        level.clone(),
        format!("{level}_nether"),
        format!("{level}_the_end"),
    ] {
        let path = dir.join(&name);
        if path.is_dir() {
            list.push((name, path));
        }
    }
    list
}

fn list_backup_entries(root: &Path) -> Vec<(String, u64)> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !name.ends_with(".zip") {
                return None;
            }
            let created = entry
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some((path.to_string_lossy().to_string(), created))
        })
        .collect()
}

/// 手动备份（文件名带 `__manual-`）不参与自动轮转。
fn is_manual_backup(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().contains("__manual-"))
        .unwrap_or(false)
}

/// 备份轮转：保留最新 N 份，并按天数清理；`keep` 为 0 时按 5 份处理。
fn plan_rotation(entries: &[(String, u64)], keep: usize, keep_days: u32, now: u64) -> Vec<String> {
    let keep = if keep == 0 { 5 } else { keep };
    let mut sorted: Vec<&(String, u64)> = entries.iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1));
    let cutoff = if keep_days == 0 {
        None
    } else {
        Some(now.saturating_sub(keep_days as u64 * 86400))
    };
    let mut remove = Vec::new();
    for (index, (path, created)) in sorted.into_iter().enumerate() {
        let too_many = index >= keep;
        let too_old = cutoff
            .map(|cutoff| *created > 0 && *created < cutoff)
            .unwrap_or(false);
        if too_many || too_old {
            remove.push(path.clone());
        }
    }
    remove
}

fn add_zip_tree(
    writer: &mut zip::ZipWriter<std::fs::File>,
    prefix: &str,
    dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().replace('\\', "/");
        let key = format!("{prefix}/{name}");
        if path.is_dir() {
            writer.add_directory(format!("{key}/"), options)?;
            add_zip_tree(writer, &key, &path, options)?;
            continue;
        }
        // 运行中个别文件可能被独占打开，跳过而不是让整份备份失败
        let Ok(mut file) = std::fs::File::open(&path) else {
            continue;
        };
        writer.start_file(&key, options)?;
        std::io::copy(&mut file, writer)?;
    }
    Ok(())
}

fn write_worlds_zip(dest: &Path, worlds: &[(String, PathBuf)]) -> Result<()> {
    let file = std::fs::File::create(dest)
        .with_context(|| format!("无法创建备份：{}", dest.display()))?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, path) in worlds {
        add_zip_tree(&mut writer, name, path, options)?;
    }
    writer.finish()?;
    Ok(())
}

/// 打包一次世界；没有世界目录时返回 None（首次开服还没生成）。
/// `rotation` 为 Some 时按份数 / 天数清理旧备份；手动备份传 None，且在文件名里带
/// `__manual`，自动轮转只统计非手动备份——否则用户特意留的那份会被份数规则删掉。
fn create_backup(
    dir: &Path,
    rotation: Option<(u32, u32)>,
    running: bool,
    manual: bool,
) -> Result<Option<ServerBackup>> {
    let worlds = world_dirs(dir);
    if worlds.is_empty() {
        return Ok(None);
    }
    let root = backup_root(dir);
    std::fs::create_dir_all(&root)?;
    let stamp = now_secs();
    let level = level_name(dir);
    let name = if manual {
        if running {
            format!("{level}__manual-{stamp}-live.zip")
        } else {
            format!("{level}__manual-{stamp}.zip")
        }
    } else if running {
        format!("{level}__{stamp}-live.zip")
    } else {
        format!("{level}__{stamp}.zip")
    };
    let dest = root.join(name);
    let temp = root.join(format!(".{}.part", uuid::Uuid::new_v4().simple()));
    if let Err(e) = write_worlds_zip(&temp, &worlds) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, &dest) {
        let _ = std::fs::remove_file(&temp);
        return Err(e).with_context(|| format!("无法保存备份：{}", dest.display()));
    }
    if let Some((keep, keep_days)) = rotation {
        // 手动备份不参与自动轮转：用户特意点「立即备份」留下的那份不能被份数规则删掉
        let entries: Vec<(String, u64)> = list_backup_entries(&root)
            .into_iter()
            .filter(|(path, _)| !is_manual_backup(path))
            .collect();
        for path in plan_rotation(&entries, keep as usize, keep_days, now_secs()) {
            let _ = std::fs::remove_file(path);
        }
    }
    let meta = std::fs::metadata(&dest)?;
    Ok(Some(ServerBackup {
        path: dest.to_string_lossy().to_string(),
        size: meta.len(),
        created: stamp,
        consistent: !running,
    }))
}

/// 手动立即备份；服务端运行中也能备份，但会标注「可能不一致」。
pub fn backup_now(cfg: &Config, version_id: &str) -> Result<ServerBackup> {
    let dir = resolved_server_dir(cfg, version_id);
    if !dir.is_dir() {
        bail!("服务端目录不存在，还没有可备份的世界");
    }
    let running = status()
        .map(|snapshot| snapshot.version_id == version_id)
        .unwrap_or(false);
    // 手动备份不参与轮转：运行中的参数可能已和当前表单不同，避免误删自动备份
    create_backup(&dir, None, running, true)?
        .ok_or_else(|| anyhow!("还没有可备份的世界（缺少世界目录）"))
}

pub fn backups(cfg: &Config, version_id: &str) -> Vec<ServerBackup> {
    let dir = resolved_server_dir(cfg, version_id);
    let mut list: Vec<ServerBackup> = list_backup_entries(&backup_root(&dir))
        .into_iter()
        .map(|(path, created)| ServerBackup {
            size: std::fs::metadata(&path)
                .map(|meta| meta.len())
                .unwrap_or(0),
            consistent: !path.to_lowercase().ends_with("-live.zip"),
            path,
            created,
        })
        .collect();
    list.sort_by(|a, b| b.created.cmp(&a.created));
    list
}

/// 只允许删除该服务端备份目录内的文件，挡掉前端传入的任意路径。
pub fn delete_backup(cfg: &Config, version_id: &str, path: &str) -> Result<()> {
    let dir = resolved_server_dir(cfg, version_id);
    let root = std::fs::canonicalize(backup_root(&dir)).context("备份目录不存在")?;
    let file = std::fs::canonicalize(path).with_context(|| format!("备份文件不存在：{path}"))?;
    if !file.starts_with(&root) {
        bail!("备份文件不在该服务端的备份目录内");
    }
    if !file.is_file() {
        bail!("备份路径不是文件");
    }
    std::fs::remove_file(&file)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerRestore {
    /// 从备份里解压出的文件数
    pub files: u32,
    /// 覆盖前自动留下的安全备份；还没有世界目录时为 None
    pub safety: Option<ServerBackup>,
}

/// 备份包内容规划：先把条目全部校验一遍再动手，避免删了世界才发现包是坏的。
struct WorldArchive {
    /// 备份里出现过的顶层世界目录名（主世界 / 地狱 / 末地）
    tops: Vec<String>,
    entries: Vec<(usize, PathBuf, bool)>,
}

/// 只接受「顶层目录 = 当前世界名」的条目，`..` 与绝对路径由 enclosed_name 挡掉。
/// 服务端目录里除世界以外还有 mods / 配置，解压越界会直接改坏服务端。
fn plan_world_archive(source: &Path, level: &str) -> Result<WorldArchive> {
    let file = std::fs::File::open(source)
        .with_context(|| format!("无法读取备份：{}", source.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("备份文件已损坏或不完整")?;
    let allowed = [
        level.to_string(),
        format!("{level}_nether"),
        format!("{level}_the_end"),
    ];
    let mut tops: Vec<String> = Vec::new();
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let item = archive.by_index(index)?;
        let raw = item.name().replace('\\', "/");
        let Some(relative) = item.enclosed_name() else {
            bail!("备份里存在非法路径：{raw}");
        };
        let top = relative
            .components()
            .next()
            .map(|part| part.as_os_str().to_string_lossy().to_string())
            .unwrap_or_default();
        if !allowed.contains(&top) {
            bail!("备份内容不属于当前世界（{top}），已取消还原");
        }
        if !tops.contains(&top) {
            tops.push(top);
        }
        entries.push((index, relative, item.is_dir()));
    }
    if entries.is_empty() {
        bail!("备份包里没有世界文件");
    }
    Ok(WorldArchive { tops, entries })
}

fn extract_world_archive(
    source: &Path,
    dir: &Path,
    plan: &WorldArchive,
) -> Result<u32> {
    let file = std::fs::File::open(source)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut files = 0u32;
    for (index, relative, is_dir) in &plan.entries {
        let target = dir.join(relative);
        if *is_dir {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut item = archive.by_index(*index)?;
        let mut out = std::fs::File::create(&target)
            .with_context(|| format!("无法写入 {}", target.display()))?;
        std::io::copy(&mut item, &mut out)?;
        files += 1;
    }
    Ok(files)
}

/// 从备份还原世界：先把当前世界另存一份（选错备份还能退回来），再覆盖解压。
pub fn restore_backup(cfg: &Config, version_id: &str, path: &str) -> Result<ServerRestore> {
    let dir = resolved_server_dir(cfg, version_id);
    if !dir.is_dir() {
        bail!("服务端目录不存在，没有可还原的世界");
    }
    if status()
        .map(|snapshot| snapshot.version_id == version_id)
        .unwrap_or(false)
    {
        bail!("服务端正在运行，请先停止再还原备份");
    }
    let root = std::fs::canonicalize(backup_root(&dir)).context("备份目录不存在")?;
    let source = std::fs::canonicalize(path).with_context(|| format!("备份文件不存在：{path}"))?;
    if !source.starts_with(&root) || !source.is_file() {
        bail!("备份文件不在该服务端的备份目录内");
    }
    let plan = plan_world_archive(&source, &level_name(&dir))?;
    // 先留底再删：还原是破坏性操作，中途失败至少还有上一步的世界
    let safety = create_backup(&dir, None, false, true)?;
    for name in &plan.tops {
        let target = dir.join(name);
        if target.is_dir() {
            std::fs::remove_dir_all(&target)
                .with_context(|| format!("无法清理旧世界目录：{}", target.display()))?;
        }
    }
    let files = extract_world_archive(&source, &dir, &plan)?;
    Ok(ServerRestore { files, safety })
}

/* ---------- 服务端包导出 ---------- */

#[derive(Debug, Clone, Serialize)]
pub struct ServerPackExport {
    pub path: String,
    pub files: u32,
    pub bytes: u64,
}

/// 导出时只带服务端真正需要的内容：Mod / 配置 / 插件，世界与运行日志不打包。
const EXPORT_DIRS: &[&str] = &[
    "mods",
    "config",
    "defaultconfigs",
    "plugins",
    "kubejs",
    "scripts",
    "datapacks",
];
const EXPORT_FILES: &[&str] = &["server.properties", "user_jvm_args.txt", "java9args.txt"];

fn collect_export_tree(
    root: &Path,
    dir: &Path,
    skip: &[PathBuf],
    out: &mut Vec<(PathBuf, String)>,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if skip.iter().any(|item| item == &path) {
            continue;
        }
        if entry
            .file_type()
            .map(|kind| kind.is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        if path.is_dir() {
            collect_export_tree(root, &path, skip, out)?;
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        out.push((path, relative));
    }
    Ok(())
}

pub(crate) fn server_context(cfg: &Config, version_id: &str) -> Result<(String, String, String)> {
    if let Some(pack) = load_packs().into_iter().find(|item| item.id == version_id) {
        return Ok((pack.game_version, pack.loader, pack.loader_version));
    }
    let merged = install::resolve_detail(cfg, version_id)?;
    let game_version = merged
        .chain
        .last()
        .cloned()
        .unwrap_or_else(|| version_id.to_string());
    let info = loader_info(&merged);
    let loader = info
        .as_ref()
        .map(|item| item.loader.clone())
        .unwrap_or_else(|| "vanilla".into());
    Ok((
        game_version,
        loader,
        info.map(|item| item.version).unwrap_or_default(),
    ))
}

/// 把服务端实际加载的 Mod / 配置 / 插件打包成可分发的服务端包。
/// 不含世界、日志、备份与 libraries；Forge / NeoForge 导入后会自动补装加载器。
pub fn export_pack(cfg: &Config, version_id: &str, target: &str) -> Result<ServerPackExport> {
    let dir = resolved_server_dir(cfg, version_id);
    if !dir.is_dir() {
        bail!("服务端目录不存在，请先启动一次服务端");
    }
    let target = PathBuf::from(target.trim());
    if target.as_os_str().is_empty() {
        bail!("请选择保存位置");
    }
    let target = if target
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("zip"))
        .unwrap_or(false)
    {
        target
    } else {
        target.with_extension("zip")
    };
    if let Some(parent) = target.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let temp = target.with_file_name(format!(".{}.part", uuid::Uuid::new_v4().simple()));
    let skip = vec![target.clone(), temp.clone()];
    let (game_version, loader, loader_version) = server_context(cfg, version_id)?;

    let mut files: Vec<(PathBuf, String)> = Vec::new();
    for name in EXPORT_DIRS {
        let path = dir.join(name);
        if path.is_dir() {
            collect_export_tree(&dir, &path, &skip, &mut files)?;
        }
    }
    for name in EXPORT_FILES {
        let path = dir.join(name);
        if path.is_file() {
            files.push((path, name.to_string()));
        }
    }
    // 只有原版 / Paper 系的启动 jar 是自包含的；Forge / Fabric 缺 libraries 时
    // 反而会让导入误判为可直接启动，所以交给导入流程自动安装加载器。
    if matches!(loader.as_str(), "vanilla" | "paper") {
        if let Some(LaunchMode::Jar(jar)) = detect_pack_launch(&dir) {
            if jar.starts_with(&dir) && jar.is_file() {
                let relative = jar
                    .strip_prefix(&dir)
                    .unwrap_or(&jar)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((jar, relative));
            }
        }
    }
    if files.is_empty() {
        bail!("没有可导出的服务端内容（mods / config / plugins 都是空的）");
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));

    let manifest = serde_json::json!({
        "minecraftVersion": game_version,
        "modloader": loader,
        "modloaderVersion": loader_version,
        "doclExport": true,
    });
    let mut bytes = 0u64;
    {
        let file = std::fs::File::create(&temp)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("manifest.json", options)?;
        zip.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
        for (path, relative) in &files {
            // 运行中的服务端可能独占个别文件，跳过而不是让整份导出失败
            let Ok(mut source) = std::fs::File::open(path) else {
                continue;
            };
            zip.start_file(relative, options)?;
            bytes += std::io::copy(&mut source, &mut zip)?;
        }
        zip.finish()?;
    }
    let _ = std::fs::remove_file(&target);
    if let Err(e) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(e).with_context(|| format!("无法保存服务端包：{}", target.display()));
    }
    Ok(ServerPackExport {
        path: target.to_string_lossy().to_string(),
        files: files.len() as u32,
        bytes,
    })
}

/* ---------- 客户端-服务端 Mod 一致性 ---------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModFileEntry {
    pub file: String,
    pub sha1: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerModManifest {
    pub version_id: String,
    pub count: usize,
    pub total_size: u64,
    pub generated: u64,
    pub entries: Vec<ModFileEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModChanged {
    pub file: String,
    pub server_sha1: String,
    pub client_sha1: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerModCheck {
    /// 服务端目录（整合包为解压目录）
    pub server_dir: String,
    /// 客户端实例目录
    pub client_dir: String,
    pub server_count: usize,
    pub client_count: usize,
    pub same: usize,
    /// 服务端有、客户端缺少的文件名
    pub missing: Vec<String>,
    /// 客户端多出来的文件名
    pub extra: Vec<String>,
    /// 同名但内容不同
    pub changed: Vec<ModChanged>,
}

fn hash_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

fn jar_mod_entries(root: &Path) -> Vec<ModFileEntry> {
    let mods = root.join("mods");
    let Ok(entries) = std::fs::read_dir(&mods) else {
        return Vec::new();
    };
    let mut list: Vec<ModFileEntry> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let file = entry.file_name().to_string_lossy().to_string();
            if !file.to_lowercase().ends_with(".jar") {
                return None;
            }
            let size = entry.metadata().ok()?.len();
            let sha1 = hash_file(&path)?;
            Some(ModFileEntry { file, sha1, size })
        })
        .collect();
    list.sort_by_key(|entry| entry.file.to_lowercase());
    list
}

fn diff_mod_entries(
    server: &[ModFileEntry],
    client: &[ModFileEntry],
) -> (usize, Vec<String>, Vec<String>, Vec<ModChanged>) {
    let server_map: HashMap<String, &ModFileEntry> = server
        .iter()
        .map(|entry| (entry.file.to_lowercase(), entry))
        .collect();
    let client_map: HashMap<String, &ModFileEntry> = client
        .iter()
        .map(|entry| (entry.file.to_lowercase(), entry))
        .collect();
    let mut same = 0;
    let mut missing = Vec::new();
    let mut changed = Vec::new();
    for entry in server {
        match client_map.get(&entry.file.to_lowercase()) {
            None => missing.push(entry.file.clone()),
            Some(other) if other.sha1 == entry.sha1 => same += 1,
            Some(other) => changed.push(ModChanged {
                file: entry.file.clone(),
                server_sha1: entry.sha1.clone(),
                client_sha1: other.sha1.clone(),
            }),
        }
    }
    let mut extra: Vec<String> = client
        .iter()
        .filter(|entry| !server_map.contains_key(&entry.file.to_lowercase()))
        .map(|entry| entry.file.clone())
        .collect();
    missing.sort_by_key(|name| name.to_lowercase());
    extra.sort_by_key(|name| name.to_lowercase());
    changed.sort_by(|a, b| a.file.to_lowercase().cmp(&b.file.to_lowercase()));
    (same, missing, extra, changed)
}

fn write_mod_manifest(version_id: &str, dir: &Path) -> Result<ServerModManifest> {
    let entries = jar_mod_entries(dir);
    let manifest = ServerModManifest {
        version_id: version_id.to_string(),
        count: entries.len(),
        total_size: entries.iter().map(|entry| entry.size).sum(),
        generated: now_secs(),
        entries,
    };
    std::fs::write(
        dir.join("docl-mods-manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(manifest)
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerModSyncResult {
    pub direction: String,
    pub copied: usize,
    pub failed: Vec<String>,
    /// 覆盖前备份旧文件的目录；没有覆盖任何文件时为 None
    pub backup_dir: Option<String>,
}

fn sync_safe_file_name(file: &str) -> Result<String> {
    let name = file.trim();
    let single = std::path::Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .map(|value| value == name)
        .unwrap_or(false);
    let invalid_char = name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'));
    if name.len() <= 4
        || !single
        || invalid_char
        || name.ends_with(['.', ' '])
        || !name.to_ascii_lowercase().ends_with(".jar")
    {
        bail!("无效的 Mod 文件名：{file}");
    }
    Ok(name.to_string())
}

fn unique_sync_backup_dir(server_root: &Path) -> PathBuf {
    let base = server_root.join("backups").join("mods-sync");
    let stamp = now_secs();
    let mut candidate = base.join(stamp.to_string());
    let mut counter = 1u32;
    while candidate.exists() {
        candidate = base.join(format!("{stamp}-{counter}"));
        counter += 1;
    }
    candidate
}

/// 同一时间只允许一个同步任务，避免并发写同一份备份目录与目标文件
static MOD_SYNC_LOCK: Mutex<()> = Mutex::new(());

/// 按用户勾选把 Mod 在客户端与服务端之间同步；覆盖前先备份，复制后校验 SHA-1。
pub fn mod_sync(
    cfg: &Config,
    version_id: &str,
    direction: &str,
    files: &[String],
) -> Result<ServerModSyncResult> {
    // 旧 ID 必须是单一安全路径段，防止通过 version_id 把读写带出实例目录
    let version_id = crate::instance::validate_existing_id(version_id)?;
    if status().is_some() {
        bail!("服务端正在运行，请先停止服务端再同步 Mod");
    }
    if launch::session_active() {
        bail!("游戏正在运行，请先退出游戏再同步 Mod");
    }
    let _sync_guard = MOD_SYNC_LOCK
        .try_lock()
        .map_err(|_| anyhow!("已有 Mod 同步任务正在进行，请稍候"))?;
    if files.is_empty() {
        bail!("请选择要同步的 Mod");
    }
    let server_root = resolved_server_dir(cfg, &version_id);
    if !server_root.is_dir() {
        bail!("还没有本地服务端目录，请先启动一次服务端或创建服务端后再同步 Mod");
    }
    let client_root = crate::instance::game_dir(cfg, &version_id);
    let (src_root, dst_root) = match direction {
        "to_server" => (client_root.clone(), server_root.clone()),
        "to_client" => (server_root.clone(), client_root.clone()),
        other => bail!("不支持的同步方向：{other}"),
    };
    let src_dir = src_root.join("mods");
    let dst_dir = dst_root.join("mods");
    std::fs::create_dir_all(&dst_dir)?;
    let mut copied = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut backup_root: Option<PathBuf> = None;
    let mut seen: Vec<String> = Vec::new();
    for raw in files {
        let file = match sync_safe_file_name(raw) {
            Ok(name) => name,
            Err(error) => {
                failed.push(format!("{raw}：{error}"));
                continue;
            }
        };
        if seen.iter().any(|item| item.eq_ignore_ascii_case(&file)) {
            continue;
        }
        seen.push(file.clone());
        let src = src_dir.join(&file);
        if !src.is_file() {
            failed.push(format!("{file}：源目录中没有这个文件"));
            continue;
        }
        let dst = dst_dir.join(&file);
        let src_hash = match hash_file(&src) {
            Some(hash) => hash,
            None => {
                failed.push(format!("{file}：读取源文件失败"));
                continue;
            }
        };
        let tmp = dst.with_file_name(format!("{file}.docl-sync.part"));
        if let Err(error) = std::fs::copy(&src, &tmp) {
            failed.push(format!("{file}：复制失败（{error}）"));
            continue;
        }
        if hash_file(&tmp).as_deref() != Some(src_hash.as_str()) {
            let _ = std::fs::remove_file(&tmp);
            failed.push(format!("{file}：SHA-1 校验失败"));
            continue;
        }
        let mut backup_path: Option<PathBuf> = None;
        if dst.is_file() {
            let mut created_dir: Option<PathBuf> = None;
            let backup_dir = match backup_root.as_ref() {
                Some(dir) => dir.clone(),
                None => {
                    let dir = unique_sync_backup_dir(&server_root);
                    if let Err(error) = std::fs::create_dir_all(&dir) {
                        let _ = std::fs::remove_file(&tmp);
                        failed.push(format!("{file}：创建备份目录失败（{error}）"));
                        continue;
                    }
                    created_dir = Some(dir.clone());
                    dir
                }
            };
            let target = backup_dir.join(&file);
            if let Err(error) = std::fs::copy(&dst, &target) {
                if let Some(dir) = created_dir {
                    let _ = std::fs::remove_dir_all(dir);
                }
                let _ = std::fs::remove_file(&tmp);
                failed.push(format!("{file}：备份旧文件失败（{error}）"));
                continue;
            }
            if let Some(dir) = created_dir {
                backup_root = Some(dir);
            }
            backup_path = Some(target);
        }
        if dst.exists() {
            if let Err(error) = std::fs::remove_file(&dst) {
                let _ = std::fs::remove_file(&tmp);
                failed.push(format!("{file}：无法替换旧文件（{error}）"));
                continue;
            }
        }
        if let Err(error) = std::fs::rename(&tmp, &dst) {
            let _ = std::fs::remove_file(&tmp);
            if let Some(backup) = backup_path {
                let _ = std::fs::copy(&backup, &dst);
            }
            failed.push(format!("{file}：写入目标失败（{error}）"));
            continue;
        }
        copied += 1;
    }
    Ok(ServerModSyncResult {
        direction: direction.to_string(),
        copied,
        failed,
        backup_dir: backup_root.map(|path| path.to_string_lossy().to_string()),
    })
}

/// 对比同一实例的客户端 mods 与服务端 mods，只列差异，不阻止进入游戏。
pub fn mod_check(cfg: &Config, version_id: &str) -> Result<ServerModCheck> {
    let version_id = crate::instance::validate_existing_id(version_id)?;
    let server_root = resolved_server_dir(cfg, &version_id);
    if !server_root.is_dir() {
        bail!("还没有本地服务端目录，请先启动一次服务端或创建服务端后再对比 Mod");
    }
    let client_root = crate::instance::game_dir(cfg, &version_id);
    let server_entries = jar_mod_entries(&server_root);
    let client_entries = jar_mod_entries(&client_root);
    let (same, missing, extra, changed) = diff_mod_entries(&server_entries, &client_entries);
    Ok(ServerModCheck {
        server_dir: server_root.to_string_lossy().to_string(),
        client_dir: client_root.to_string_lossy().to_string(),
        server_count: server_entries.len(),
        client_count: client_entries.len(),
        same,
        missing,
        extra,
        changed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 联网测试会写入真实的 server-packs.json，结束后恢复，避免污染本机服务端列表。
    struct PacksGuard {
        original: Option<Vec<u8>>,
    }

    impl PacksGuard {
        fn new() -> Self {
            Self {
                original: std::fs::read(packs_path()).ok(),
            }
        }
    }

    impl Drop for PacksGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(bytes) => {
                    let _ = std::fs::write(packs_path(), bytes);
                }
                None => {
                    let _ = std::fs::remove_file(packs_path());
                }
            }
        }
    }

    #[test]
    fn mod_sync_copies_verifies_and_backs_up() {
        let root = std::env::temp_dir().join(format!("docl-mod-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let client_mods = root.join("mods");
        let server_mods = root.join("docl-servers").join("sync-test").join("mods");
        std::fs::create_dir_all(&client_mods).unwrap();
        std::fs::create_dir_all(&server_mods).unwrap();
        std::fs::write(client_mods.join("a.jar"), b"client-new").unwrap();
        std::fs::write(server_mods.join("a.jar"), b"server-old").unwrap();
        let cfg = Config {
            game_dir: root.to_string_lossy().to_string(),
            version_isolation: false,
            ..Default::default()
        };

        let result = mod_sync(&cfg, "sync-test", "to_client", &["a.jar".into()]).unwrap();
        assert_eq!(result.copied, 1);
        assert!(result.failed.is_empty());
        assert_eq!(std::fs::read(client_mods.join("a.jar")).unwrap(), b"server-old");
        let backup = PathBuf::from(result.backup_dir.expect("应备份被覆盖的旧文件"));
        assert_eq!(std::fs::read(backup.join("a.jar")).unwrap(), b"client-new");

        std::fs::write(client_mods.join("a.jar"), b"client-v2").unwrap();
        let result = mod_sync(&cfg, "sync-test", "to_server", &["a.jar".into()]).unwrap();
        assert_eq!(result.copied, 1);
        assert_eq!(std::fs::read(server_mods.join("a.jar")).unwrap(), b"client-v2");

        // 路径穿越与源文件缺失都必须被拒绝，不能写到 mods 目录之外
        assert!(sync_safe_file_name("../evil.jar").is_err());
        assert!(sync_safe_file_name("not-a-jar.txt").is_err());
        assert!(sync_safe_file_name("a:b.jar").is_err());
        assert!(sync_safe_file_name("bad\nname.jar").is_err());
        assert!(sync_safe_file_name(".jar").is_err());
        assert!(sync_safe_file_name("ok-mod.jar").is_ok());
        let missing = mod_sync(&cfg, "sync-test", "to_client", &["missing.jar".into()]).unwrap();
        assert_eq!(missing.copied, 0);
        assert_eq!(missing.failed.len(), 1);

        // 服务端目录不存在时必须报错，不能把客户端目录当成服务端自己复制给自己
        let err = mod_sync(&cfg, "no-server", "to_server", &["a.jar".into()]).unwrap_err();
        assert!(err.to_string().contains("服务端目录"));
        let err = mod_check(&cfg, "no-server").unwrap_err();
        assert!(err.to_string().contains("服务端目录"));
        // 带路径分隔符或穿越段的实例 ID 必须在校验阶段就被拒绝
        let err = mod_sync(&cfg, "../evil", "to_server", &["a.jar".into()]).unwrap_err();
        assert!(err.to_string().contains("无效的实例 ID"), "{err}");
        let err = mod_check(&cfg, "a/b").unwrap_err();
        assert!(err.to_string().contains("无效的实例 ID"), "{err}");
        assert_ne!(safe_id(".."), "..");
        assert_ne!(safe_id("."), ".");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_properties_and_escape_motd() {
        let dir = std::env::temp_dir().join(format!("docl-server-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("server.properties"),
            "level-name=world\ndifficulty=easy\nmotd=old\n",
        )
        .unwrap();

        let options = ServerOptions {
            port: 25565,
            motd: "我的世界".into(),
            max_players: 20,
            view_distance: 10,
            online_mode: false,
            white_list: true,
            accept_eula: true,
            player_name: "Tank".into(),
            memory_mb: None,
            backup_interval_min: 0,
            backup_keep: 5,
            backup_keep_days: 0,
            backup_before_start: false,
            auto_restart: false,
        };
        update_properties(&dir, &options, 25566).unwrap();
        let content = std::fs::read_to_string(dir.join("server.properties")).unwrap();

        assert!(content.contains("level-name=world"));
        assert!(content.contains("difficulty=easy"));
        assert!(content.contains("server-port=25566"));
        assert!(content.contains("motd=\\u6211\\u7684\\u4E16\\u754C"));
        assert!(!content.contains("motd=old"));
        assert_eq!(content.matches("motd=").count(), 1);
        assert!(content.contains("online-mode=false"));
        assert!(content.contains("white-list=true"));
        assert!(content.contains("max-players=20"));
        assert!(content.contains("view-distance=10"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ports_are_picked_in_range() {
        let port = pick_port(0);
        assert!(port >= 25565);
    }

    #[test]
    fn whitelist_keeps_offline_name_case() {
        let dir = std::env::temp_dir().join(format!("docl-whitelist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let options = ServerOptions {
            port: 25565,
            motd: "test".into(),
            max_players: 10,
            view_distance: 8,
            online_mode: false,
            white_list: true,
            accept_eula: true,
            player_name: "Tank".into(),
            memory_mb: None,
            backup_interval_min: 0,
            backup_keep: 5,
            backup_keep_days: 0,
            backup_before_start: false,
            auto_restart: false,
        };
        let log = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        ensure_whitelist(&dir, &options, &log).unwrap();
        // 重复开服不应重复写入
        ensure_whitelist(&dir, &options, &log).unwrap();

        assert_eq!(read_whitelist(&dir), vec!["Tank".to_string()]);
        let bytes = std::fs::read(dir.join("whitelist.json")).unwrap();
        let entries: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["uuid"], crate::auth::offline_uuid("Tank"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_pack_launch_and_versions() {
        let dir = std::env::temp_dir().join(format!("docl-pack-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("forge-1.12.2-14.23.5.2860.jar"), b"x").unwrap();

        assert_eq!(
            find_version("forge-1.12.2-14.23.5.2860.jar").as_deref(),
            Some("1.12.2")
        );
        assert_eq!(find_version("paper-1.20.1-196.jar").as_deref(), Some("1.20.1"));
        assert_eq!(
            find_version("minecraft_server.1.21.jar").as_deref(),
            Some("1.21")
        );
        assert_eq!(java_major_for("1.12.2"), 8);
        assert_eq!(java_major_for("1.16.5"), 8);
        assert_eq!(java_major_for("1.17.1"), 16);
        assert_eq!(java_major_for("1.20.4"), 17);
        assert_eq!(java_major_for("1.20.5"), 21);
        assert_eq!(java_major_for("1.21.1"), 21);
        // 2026 年起改为年份版本号，官方清单要求 Java 25
        assert_eq!(java_major_for("26.1.2"), 25);

        match detect_pack_launch(&dir) {
            Some(LaunchMode::Jar(path)) => {
                assert!(path.ends_with("forge-1.12.2-14.23.5.2860.jar"))
            }
            _ => panic!("未识别到 forge 服务端 jar"),
        }

        std::fs::write(dir.join("fabric-server-launch.jar"), b"x").unwrap();
        match detect_pack_launch(&dir) {
            Some(LaunchMode::Jar(path)) => {
                assert!(path.to_string_lossy().contains("fabric-server-launch"))
            }
            _ => panic!("fabric 服务端 jar 未优先"),
        }

        let args_dir = dir.join("libraries/net/minecraftforge/forge/1.20.1-47.2.0");
        std::fs::create_dir_all(&args_dir).unwrap();
        std::fs::write(args_dir.join("win_args.txt"), b"").unwrap();
        assert!(matches!(
            detect_pack_launch(&dir),
            Some(LaunchMode::Args(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 联网实测：下载真实的 CurseForge 服务端整合包，验证解压与启动文件识别。
    /// cargo test --lib server::tests::live_import_real_server_pack -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_import_real_server_pack() {
        let _guard = PacksGuard::new();
        let client = crate::http::client();
        // RLCraft（项目 285109）的配套服务端包
        let download = crate::curseforge::file_download(&client, 285109, 4612990, true)
            .await
            .expect("获取服务端包直链失败");
        let (url, file_name) = (download.url, download.name);
        println!("下载 {file_name} <- {url}");
        let bytes = crate::download::get_bytes(&client, &url, true)
            .await
            .expect("下载服务端包失败");
        println!("大小 {} MB", bytes.len() / 1024 / 1024);
        assert!(bytes.len() > 5 * 1024 * 1024);

        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("docl-serverpack-live-{stamp}"));
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join(&file_name);
        std::fs::write(&archive, &bytes).unwrap();

        let mut cfg = crate::config::Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();

        let pack = import_pack(
            &cfg,
            &archive.to_string_lossy(),
            "RLCraft 服务端",
            "rlcraft-server",
            None,
            None,
        )
        .expect("导入服务端包失败");
        println!("{pack:?}");
        assert!(!pack.game_version.is_empty(), "未识别出游戏版本");
        assert_eq!(pack.loader, "forge");
        // RLCraft 的 server pack 只有 mods/config，需要开服时自动安装 Forge
        assert!(pack.needs_install, "应标记为需要安装服务端");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_serverpackcreator_manifest() {
        let dir = std::env::temp_dir().join(format!("docl-spc-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("manifest.json"),
            r#"{"minecraftVersion":"26.1.2","modloader":"NeoForge","modloaderVersion":"26.1.2.116"}"#,
        )
        .unwrap();
        assert_eq!(
            read_serverpack_manifest(&dir),
            ("26.1.2".into(), "neoforge".into(), "26.1.2.116".into())
        );

        // 旧格式：modloaderVersion 带 MC 版本前缀
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"minecraftVersion":"1.20.1","modloader":"Forge","modloaderVersion":"1.20.1-47.2.0"}"#,
        )
        .unwrap();
        assert_eq!(
            read_serverpack_manifest(&dir),
            ("1.20.1".into(), "forge".into(), "47.2.0".into())
        );

        // Quilt 不能映射成 Fabric，否则会装错加载器
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"minecraftVersion":"1.20.1","modloader":"Quilt","modloaderVersion":"0.23.1"}"#,
        )
        .unwrap();
        assert_eq!(
            read_serverpack_manifest(&dir),
            ("1.20.1".into(), "quilt".into(), "0.23.1".into())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 联网实测：高版本（MC 26.1.2 / NeoForge）服务端整合包。
    /// cargo test --lib server::tests::live_import_modern_server_pack -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_import_modern_server_pack() {
        let _guard = PacksGuard::new();
        let client = crate::http::client();
        // BMC6（项目 1634429）的配套服务端包，manifest 记录 MC 26.1.2 / NeoForge
        let download = crate::curseforge::file_download(&client, 1634429, 9167839, true)
            .await
            .expect("获取服务端包直链失败");
        let (url, file_name) = (download.url, download.name);
        println!("下载 {file_name} <- {url}");
        let bytes = crate::download::get_bytes(&client, &url, true)
            .await
            .expect("下载服务端包失败");
        println!("大小 {} MB", bytes.len() / 1024 / 1024);
        assert!(bytes.len() > 50 * 1024 * 1024);

        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("docl-serverpack-modern-{stamp}"));
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join(&file_name);
        std::fs::write(&archive, &bytes).unwrap();

        let mut cfg = crate::config::Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();

        // 本地导入场景：不给 hint，完全靠包内 manifest.json 推断
        let pack = import_pack(
            &cfg,
            &archive.to_string_lossy(),
            "BMC6 服务端",
            "bmc6-server",
            None,
            None,
        )
        .expect("导入高版本服务端包失败");
        println!("{pack:?}");

        assert_eq!(pack.game_version, "26.1.2");
        assert_eq!(pack.loader, "neoforge");
        assert_eq!(pack.loader_version, "26.1.2.116");
        assert_eq!(pack.java_major, 25);
        // 该包只有 mods/config，需要开服时自动安装 NeoForge
        assert!(pack.needs_install, "应标记为需要安装服务端");

        // 高版本的加载器列表必须能查到（NeoForge 从 26.1.2 起版本号跟 MC 对齐）
        let versions = crate::install::loader_versions(&client, &cfg, "26.1.2", "neoforge")
            .await
            .expect("查询 NeoForge 版本失败");
        println!("NeoForge 版本数：{}", versions.len());
        assert!(
            versions.iter().any(|item| item.version.starts_with("26.1.2.")),
            "没有查到适配 26.1.2 的 NeoForge"
        );

        // 有 Java 25 时把自动安装也跑完，确认能生成启动文件
        let java = crate::java::detect(&cfg)
            .into_iter()
            .find(|info| info.major >= 25)
            .map(|info| info.path)
            .or_else(|| {
                ["D:\\java25\\bin\\java.exe"]
                    .into_iter()
                    .find(|path| Path::new(path).exists())
                    .map(str::to_string)
            });
        let Some(java) = java else {
            println!("本机没有 Java 25，跳过自动安装");
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        println!("使用 Java：{java}");

        let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let installed = install_loader_server(
            &client,
            &cfg,
            &java,
            Path::new(&pack.dir),
            &pack,
            &log,
        )
        .await;
        for line in log.lock().unwrap().iter() {
            println!("[log] {line}");
        }
        if let Err(err) = installed {
            // 安装器要从 maven.neoforged.net 拉依赖，部分网络下 DNS 会被污染，
            // 这里不把外部网络问题当成代码回归。
            println!("自动安装失败（外网依赖站不可达）：{err}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        assert!(
            detect_pack_launch(Path::new(&pack.dir)).is_some(),
            "安装后仍未找到启动文件"
        );
        assert!(
            Path::new(&pack.dir)
                .join("libraries/net/neoforged")
                .is_dir(),
            "缺少 NeoForge 依赖库"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_forge_jar_variants() {
        let dir = std::env::temp_dir().join(format!("docl-forge-jar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 安装器本身不能当启动 jar
        std::fs::write(dir.join("forge-1.12.2-14.23.5.2860-installer.jar"), b"x").unwrap();
        assert!(find_forge_jar(&dir).is_none());

        // 1.12 新安装器只生成这个
        std::fs::write(dir.join("forge-1.12.2-14.23.5.2860.jar"), b"x").unwrap();
        let found = find_forge_jar(&dir).expect("应兜底识别 forge jar");
        assert!(found.ends_with("forge-1.12.2-14.23.5.2860.jar"));

        // universal 优先
        std::fs::write(dir.join("forge-1.12.2-14.23.5.2860-universal.jar"), b"x").unwrap();
        let found = find_forge_jar(&dir).expect("应识别 universal");
        assert!(found.to_string_lossy().contains("universal"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_legacy_mcmod_info() {
        let dir = std::env::temp_dir().join(format!("docl-mcmod-info-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        {
            let file = std::fs::File::create(dir.join("mods/legacy-1.12.2.jar")).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("mcmod.info", options).unwrap();
            zip.write_all(br#"[{"modid":"legacy","mcversion":"1.12.2"}]"#)
                .unwrap();
            zip.finish().unwrap();
        }
        let (game, loader, _) = infer_from_mods(&dir);
        assert_eq!(game, "1.12.2");
        assert_eq!(loader, "forge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// NeoForge 1.20.1 的 Mod 仍用 mods.toml + modLoader="javafml"，靠依赖 neoforge 区分；
    /// 新版则直接带 neoforge.mods.toml
    #[test]
    fn infers_neoforge_from_mod_metadata() {
        let dir = std::env::temp_dir().join(format!("docl-neoforge-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        {
            let file = std::fs::File::create(dir.join("mods/neoforge-early.jar")).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/mods.toml", options).unwrap();
            zip.write_all(
                br#"modLoader="javafml"
loaderVersion="[1,)"
[[mods]]
modId="early"
version="1.0"
[[dependencies.early]]
modId="minecraft"
versionRange="[1.20.1,1.20.2)"
[[dependencies.early]]
modId="neoforge"
versionRange="[47,)"
"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let (game, loader, _) = infer_from_mods(&dir);
        assert_eq!(game, "1.20.1");
        assert_eq!(loader, "neoforge");
        let _ = std::fs::remove_dir_all(&dir);

        std::fs::create_dir_all(dir.join("mods")).unwrap();
        {
            let file = std::fs::File::create(dir.join("mods/neoforge-new.jar")).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/neoforge.mods.toml", options).unwrap();
            zip.write_all(
                br#"modLoader="javafml"
loaderVersion="[4,)"
[[mods]]
modId="newer"
version="1.0"
[[dependencies.newer]]
modId="minecraft"
versionRange="[1.21.1,1.22)"
"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let (game, loader, _) = infer_from_mods(&dir);
        assert_eq!(game, "1.21.1");
        assert_eq!(loader, "neoforge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GTNH 的 Java 17 服务端：包装 jar + java9args.txt 优先于 Forge universal
    #[test]
    fn detects_gtnh_wrapper_launch() {
        let dir = std::env::temp_dir().join(format!("docl-gtnh-wrapper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("minecraft_server.1.7.10.jar"), b"x").unwrap();
        std::fs::write(dir.join("forge-1.7.10-10.13.4.1614-1.7.10-universal.jar"), b"x").unwrap();
        std::fs::write(dir.join("lwjgl3ify-forgePatches.jar"), b"x").unwrap();
        std::fs::write(dir.join("java9args.txt"), b"-Dfoo=1\n").unwrap();

        let mode = detect_pack_launch(&dir).expect("应识别 GTNH 包装启动");
        match &mode {
            LaunchMode::Wrapper { jar, args } => {
                assert!(jar.to_string_lossy().contains("forgePatches"));
                assert!(args.ends_with("java9args.txt"));
            }
            _ => panic!("应优先使用包装 jar"),
        }
        assert_eq!(pack_java_major(Some(&mode), "1.7.10"), 17);

        // 没有 java9args.txt 时退回普通 Forge universal + Java 8
        std::fs::remove_file(dir.join("java9args.txt")).unwrap();
        match detect_pack_launch(&dir).expect("应退回 Forge universal") {
            LaunchMode::Jar(path) => assert!(path.to_string_lossy().contains("universal")),
            _ => panic!("应退回普通 jar 启动"),
        }
        assert_eq!(pack_java_major(None, "1.7.10"), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 启动脚本里的 -Xmx 作为服务端包默认内存；太小或没有时忽略
    #[test]
    fn parses_memory_from_start_script() {
        assert_eq!(parse_xmx("-Xms6G -Xmx6G"), Some(6144));
        assert_eq!(parse_xmx("-Xmx4G"), Some(4096));
        assert_eq!(parse_xmx("-Xmx2048M"), Some(2048));
        assert_eq!(parse_xmx("-Xmx256M"), None);
        assert_eq!(parse_xmx("no memory"), None);

        let dir = std::env::temp_dir().join(format!("docl-pack-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("startserver-java9.bat"),
            b"java -Xms6G -Xmx6G -jar server.jar nogui",
        )
        .unwrap();
        assert_eq!(detect_pack_memory(&dir), Some(6144));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn list_real_server_versions() {
        let cfg = crate::config::load();
        let list = versions(&cfg);
        println!("{list:?}");
        assert!(!list.is_empty(), "本机没有可开服的原版版本");
    }

    #[test]
    fn classifies_normal_exit_and_crash() {
        assert!(!is_crash(true, Some(1)), "用户主动停止不算崩溃");
        assert!(!is_crash(false, Some(0)), "退出码 0 是正常关服");
        assert!(is_crash(false, Some(1)), "非 0 退出码是崩溃");
        assert!(is_crash(false, None), "被外部结束且不是用户停止，按崩溃处理");

        assert!(!should_restart(false, true, 10, 0));
        assert!(!should_restart(true, false, 10, 0));
        assert!(should_restart(true, true, 10, 0));
        assert!(!should_restart(true, true, 10, MAX_RESTARTS));
        // 稳定运行超过阈值后崩溃：重启次数重新计算
        assert!(should_restart(
            true,
            true,
            RESTART_STABLE_SECS,
            MAX_RESTARTS
        ));
    }

    #[test]
    fn rotates_backups_by_count_and_days() {
        let now = 1_700_000_000u64;
        let entries = vec![
            ("a.zip".to_string(), now - 10),
            ("b.zip".to_string(), now - 20),
            ("c.zip".to_string(), now - 30),
            ("old.zip".to_string(), now - 5 * 86400),
        ];
        let removed = plan_rotation(&entries, 2, 0, now);
        assert!(removed.contains(&"c.zip".to_string()));
        assert!(removed.contains(&"old.zip".to_string()));
        assert!(!removed.contains(&"a.zip".to_string()));

        let removed = plan_rotation(&entries, 5, 1, now);
        assert_eq!(removed, vec!["old.zip".to_string()]);
    }

    #[test]
    fn builds_backup_zip_for_all_dimensions() {
        let dir = std::env::temp_dir().join(format!("docl-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world/region")).unwrap();
        std::fs::create_dir_all(dir.join("world_nether")).unwrap();
        std::fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(dir.join("world/level.dat"), b"level").unwrap();
        std::fs::write(dir.join("world/region/r.0.0.mca"), b"chunk").unwrap();
        std::fs::write(dir.join("world_nether/level.dat"), b"nether").unwrap();

        let backup = create_backup(&dir, Some((5, 0)), false, false).unwrap().unwrap();
        assert!(backup.consistent);
        let file = std::fs::File::open(&backup.path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut names = Vec::new();
        for index in 0..archive.len() {
            names.push(archive.by_index(index).unwrap().name().to_string());
        }
        assert!(names.iter().any(|name| name == "world/level.dat"));
        assert!(names.iter().any(|name| name == "world/region/r.0.0.mca"));
        assert!(names.iter().any(|name| name == "world_nether/level.dat"));

        // 运行中备份文件名带 -live，界面上可标注可能不一致
        let live = create_backup(&dir, Some((5, 0)), true, false).unwrap().unwrap();
        assert!(!live.consistent);
        assert!(live.path.ends_with("-live.zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 手动备份必须活过自动轮转：用户特意点「立即备份」留下的那份不能被份数规则删掉
    #[test]
    fn manual_backup_survives_rotation() {
        let dir = std::env::temp_dir().join(format!("docl-backup-manual-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(dir.join("world/level.dat"), b"level").unwrap();

        let manual = create_backup(&dir, None, false, true).unwrap().unwrap();
        assert!(is_manual_backup(&manual.path));
        // 份数设成 1 后连续两次自动备份，旧自动备份会被清掉，手动备份必须还在
        create_backup(&dir, Some((1, 0)), false, false).unwrap();
        create_backup(&dir, Some((1, 0)), false, false).unwrap();
        assert!(
            std::path::Path::new(&manual.path).is_file(),
            "手动备份被自动轮转删掉了"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// level-name 可能来自导入包或手改：不能带分隔符，否则备份与世界目录会跑出服务端目录
    #[test]
    fn sanitizes_level_name_for_paths() {
        let dir = std::env::temp_dir().join(format!("docl-level-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(dir.join("server.properties"), "level-name=../../evil\n").unwrap();
        let name = level_name(&dir);
        assert!(!name.contains('/') && !name.contains('\\'), "unexpected: {name}");
        assert_ne!(name, "..");

        std::fs::write(dir.join("server.properties"), "level-name=..\n").unwrap();
        assert_eq!(level_name(&dir), "world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 导出只收 mods / config / plugins 等目录，世界与日志不能进包
    #[test]
    fn export_collects_server_content_without_worlds() {
        let dir = std::env::temp_dir().join(format!("docl-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        std::fs::create_dir_all(dir.join("world/region")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("mods/a.jar"), b"a").unwrap();
        std::fs::write(dir.join("config/x.toml"), b"x").unwrap();
        std::fs::write(dir.join("plugins/p.jar"), b"p").unwrap();
        std::fs::write(dir.join("world/level.dat"), b"w").unwrap();
        std::fs::write(dir.join("logs/latest.log"), b"l").unwrap();

        let mut files = Vec::new();
        for name in EXPORT_DIRS {
            let path = dir.join(name);
            if path.is_dir() {
                collect_export_tree(&dir, &path, &[], &mut files).unwrap();
            }
        }
        let names: Vec<&str> = files.iter().map(|(_, rel)| rel.as_str()).collect();
        assert!(names.contains(&"mods/a.jar"));
        assert!(names.contains(&"config/x.toml"));
        assert!(names.contains(&"plugins/p.jar"));
        assert!(!names.iter().any(|name| name.starts_with("world/")));
        assert!(!names.iter().any(|name| name.starts_with("logs/")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diffs_client_and_server_mods() {
        let entry = |file: &str, sha1: &str| ModFileEntry {
            file: file.into(),
            sha1: sha1.into(),
            size: 1,
        };
        let server = vec![
            entry("jei.jar", "a"),
            entry("sodium.jar", "b"),
            entry("old.jar", "c"),
        ];
        let client = vec![
            entry("jei.jar", "a"),
            entry("sodium.jar", "x"),
            entry("extra.jar", "d"),
        ];
        let (same, missing, extra, changed) = diff_mod_entries(&server, &client);
        assert_eq!(same, 1);
        assert_eq!(missing, vec!["old.jar"]);
        assert_eq!(extra, vec!["extra.jar"]);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].file, "sodium.jar");
    }

    #[test]
    fn restore_plan_rejects_paths_outside_world_dirs() {
        let dir = std::env::temp_dir().join(format!("docl-restore-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let write_zip = |name: &str, entries: &[(&str, &[u8])]| {
            let path = dir.join(name);
            let file = std::fs::File::create(&path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            for (entry, body) in entries {
                writer.start_file(*entry, options).unwrap();
                writer.write_all(body).unwrap();
            }
            writer.finish().unwrap();
            path
        };

        let good = write_zip(
            "good.zip",
            &[
                ("world/level.dat", b"a"),
                ("world_nether/region/r.0.0.mca", b"b"),
            ],
        );
        let plan = plan_world_archive(&good, "world").unwrap();
        assert_eq!(plan.tops, vec!["world".to_string(), "world_nether".to_string()]);
        assert_eq!(plan.entries.len(), 2);

        // 解压落点必须是服务端目录下的世界目录，内容原样写出
        let server = dir.join("server");
        std::fs::create_dir_all(&server).unwrap();
        assert_eq!(extract_world_archive(&good, &server, &plan).unwrap(), 2);
        assert_eq!(
            std::fs::read(server.join("world").join("level.dat")).unwrap(),
            b"a"
        );
        assert_eq!(
            std::fs::read(server.join("world_nether").join("region").join("r.0.0.mca")).unwrap(),
            b"b"
        );

        // 服务端目录里还有 mods / 配置：备份包混进别的顶层目录必须整体拒绝
        let foreign = write_zip("foreign.zip", &[("mods/evil.jar", b"x")]);
        assert!(plan_world_archive(&foreign, "world").is_err());

        let escape = write_zip("escape.zip", &[("../escape.txt", b"x")]);
        assert!(plan_world_archive(&escape, "world").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
