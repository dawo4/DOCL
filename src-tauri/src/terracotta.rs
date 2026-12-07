use crate::config;
use crate::download::ProgressState;
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const PKG_URL: &str =
    "https://github.com/burningtnt/Terracotta/releases/download/v0.4.2/terracotta-0.4.2-windows-x86_64-pkg.tar.gz";
const PKG_SHA1: &str = "4d634eff075da6cf86514ec88f34168620b60991";
const PKG_EXE: &str = "terracotta-0.4.2-windows-x86_64.exe";
const BIN_NAME: &str = "terracotta.exe";

/// GitHub Releases 在国内经常连不上，按顺序再试几个公共加速前缀。
/// 组件包带 SHA1 校验，经由任何中转下载都不会被污染。
const GH_PROXIES: [&str; 3] = [
    "https://gh-proxy.com/",
    "https://ghfast.top/",
    "https://ghproxy.net/",
];

#[derive(Debug, Clone, Serialize, Default)]
pub struct TcStatus {
    pub running: bool,
    pub port: u16,
    pub version: String,
    pub error: Option<String>,
    pub state: Option<serde_json::Value>,
}

struct TcRuntime {
    port: u16,
    version: String,
    client: reqwest::Client,
    /// 进程由本实例启动；复用了其他启动器已在跑的实例时为 false，
    /// 退出时不能发 /panic，否则会把别人的房间一起关掉
    owned: bool,
    /// 引导进程句柄，仅用于超时兜底与回收
    child: Option<Child>,
}

static SLOT: OnceLock<Mutex<Option<TcRuntime>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<TcRuntime>> {
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 串行化启动流程，避免并发调用重复下载/启动两个进程
fn prepare_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn terracotta_dir() -> PathBuf {
    config::data_dir().join("terracotta")
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// 状态轮询专用：本地回环 1.2 秒还没响应就按失败处理，别让前端干等。
fn state_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(1200))
            .build()
            .unwrap_or_else(|_| local_client())
    })
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
}

/// 下载地址：官方直链优先（挂了代理时最快），失败再依次走加速前缀。
fn package_urls() -> Vec<String> {
    let mut urls = vec![PKG_URL.to_string()];
    for prefix in GH_PROXIES {
        urls.push(format!("{prefix}{PKG_URL}"));
    }
    urls
}

/// 下载单个源，边下边更新进度。组件包只有 8 MB 左右，
/// 但走国内加速源可能要几分钟，没有进度用户会以为卡死。
async fn fetch_one(
    url: &str,
    client: &reqwest::Client,
    progress: Option<&Arc<ProgressState>>,
) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(600))
        .send()
        .await?;
    if !response.status().is_success() {
        bail!("HTTP {}", response.status());
    }
    let total = response.content_length().unwrap_or(0);
    if let Some(progress) = progress {
        progress.files_total.store(1, Ordering::Relaxed);
        progress.files_done.store(0, Ordering::Relaxed);
        progress.bytes_total.store(total, Ordering::Relaxed);
        progress.bytes_done.store(0, Ordering::Relaxed);
        progress.set_message("正在下载陶瓦联机组件…");
    }

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::with_capacity(total as usize);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if let Some(progress) = progress {
            progress
                .bytes_done
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        buffer.extend_from_slice(&chunk);
    }
    if let Some(progress) = progress {
        progress.files_done.store(1, Ordering::Relaxed);
    }
    Ok(buffer)
}

/// 逐个源重试，拿到内容后立刻校验 SHA1，校验不过直接换下一个源。
async fn download_package(
    client: &reqwest::Client,
    progress: Option<&Arc<ProgressState>>,
) -> Result<Vec<u8>> {
    let mut last_err: Option<anyhow::Error> = None;
    for url in package_urls() {
        for attempt in 0..2 {
            match fetch_one(&url, client, progress).await {
                Ok(bytes) => {
                    if format!("{:x}", Sha1::digest(&bytes)).eq_ignore_ascii_case(PKG_SHA1) {
                        return Ok(bytes);
                    }
                    last_err = Some(anyhow!("组件校验失败（{url}）"));
                    // 内容已经不对，重试同一个源没有意义
                    break;
                }
                Err(err) => last_err = Some(err),
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("没有可用的下载地址")))
}

/// 组件包是固定结构的 tar.gz，直接在内存里解压。
/// 不再调用系统 `tar`：部分电脑 PATH 里的 tar 来自 Cygwin / BusyBox，
/// 或者根本没有 tar，下载完成后会卡在「解压失败」。
fn extract_package(bytes: &[u8], dir: &Path) -> Result<()> {
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(dir)
        .with_context(|| format!("解压陶瓦联机组件失败：{}", dir.display()))?;
    Ok(())
}

async fn ensure_binary(
    client: &reqwest::Client,
    progress: Option<&Arc<ProgressState>>,
) -> Result<PathBuf> {
    let dir = terracotta_dir();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(BIN_NAME);
    if std::fs::metadata(&target)
        .map(|meta| meta.len() > 1024 * 1024)
        .unwrap_or(false)
    {
        return Ok(target);
    }

    let bytes = download_package(client, progress)
        .await
        .context("下载陶瓦联机组件失败，请检查网络后重试")?;
    if let Some(progress) = progress {
        progress.set_message("正在解压陶瓦联机组件…");
    }
    // 清掉旧版本可能残留的压缩包
    let _ = std::fs::remove_file(dir.join("terracotta-pkg.tar.gz"));
    // 把底层原因一并带进提示，用户反馈时能直接看到是权限、磁盘还是压缩包问题
    extract_package(&bytes, &dir)
        .map_err(|err| anyhow!("陶瓦联机组件解压失败（{err:#}），请检查磁盘权限或杀毒软件拦截"))?;

    let extracted = dir.join(PKG_EXE);
    let meta = std::fs::metadata(&extracted).context("陶瓦联机组件缺少可执行文件")?;
    if meta.len() < 1024 * 1024 {
        bail!("陶瓦联机组件不完整，请重试或检查杀毒软件是否拦截了解压");
    }
    if target.exists() {
        std::fs::remove_file(&target)
            .context("无法替换旧的陶瓦联机组件，请先退出正在运行的陶瓦联机")?;
    }
    std::fs::rename(&extracted, &target)
        .context("无法替换旧的陶瓦联机组件，请先退出正在运行的陶瓦联机")?;
    Ok(target)
}

fn start_process(exe: &Path) -> Result<(u16, Child)> {
    let dir = terracotta_dir();
    let port_file = dir.join("port.json");
    let _ = std::fs::remove_file(&port_file);

    let mut command = Command::new(exe);
    command
        .arg("--hmcl")
        .arg(&port_file)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut command);
    let mut child = command.spawn().context("启动陶瓦联机组件失败")?;

    for _ in 0..120 {
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(port) = value.get("port").and_then(|port| port.as_u64()) {
                    if port > 0 && port < 65536 {
                        return Ok((port as u16, child));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("陶瓦联机组件启动超时")
}

#[derive(Deserialize)]
struct Meta {
    #[serde(default)]
    version: String,
}

async fn fetch_state(port: u16, client: &reqwest::Client) -> Option<serde_json::Value> {
    client
        .get(format!("http://127.0.0.1:{port}/state"))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

async fn fetch_meta(port: u16, client: &reqwest::Client) -> Option<String> {
    let response = client
        .get(format!("http://127.0.0.1:{port}/meta"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Meta>().await.ok().map(|meta| meta.version)
}

/// 复用其他启动器（HMCL / PCL-CE）已经启动的陶瓦实例。
/// 不拥有进程：应用退出时不会给别人的房间发 /panic。
async fn attach_external() -> Option<String> {
    let port = lock_port()?;
    // 锁文件可能来自已崩溃的进程，先确认 /state 真的能读
    fetch_state(port, state_client()).await?;
    let client = local_client();
    // /meta 也只用轮询超时，避免识别一个半死的实例时卡 4 秒
    let version = fetch_meta(port, state_client()).await.unwrap_or_default();
    let mut guard = slot().lock().unwrap();
    if guard.is_none() {
        *guard = Some(TcRuntime {
            port,
            version: version.clone(),
            client,
            owned: false,
            child: None,
        });
    }
    Some(version)
}

fn current() -> Result<(u16, reqwest::Client)> {
    let guard = slot().lock().unwrap();
    let runtime = guard
        .as_ref()
        .ok_or_else(|| anyhow!("陶瓦联机尚未启动"))?;
    Ok((runtime.port, runtime.client.clone()))
}

/// 陶瓦自身在系统临时目录写锁文件，内容为 2 字节大端端口号。
/// 用来判断启动前是否已有别的启动器实例在跑。
fn lock_port() -> Option<u16> {
    let path = std::env::temp_dir()
        .join("terracotta")
        .join("terracotta.lock");
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 2 {
        return None;
    }
    let port = u16::from_be_bytes([bytes[0], bytes[1]]);
    (port > 0).then_some(port)
}

/// 探测组件是否真的活着；本地回环请求很快，连续三次失败才判定为不可用，
/// 避免系统瞬时卡顿被误判成进程死亡而重启房间
async fn reachable(port: u16) -> bool {
    for _ in 0..3 {
        if fetch_state(port, state_client()).await.is_some() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    false
}

/// 首次使用时下载并启动陶瓦联机组件，随后返回当前状态。
pub async fn prepare(
    client: &reqwest::Client,
    progress: Option<Arc<ProgressState>>,
) -> Result<TcStatus> {
    let _guard = prepare_lock().lock().await;

    if let Ok((port, _http)) = current() {
        if reachable(port).await {
            return Ok(status().await);
        }
        // 组件已退出或卡死：清掉死槽位，走一次真正的重启
        *slot().lock().unwrap() = None;
    }

    // 其他启动器（HMCL / PCL-CE）已经在跑陶瓦时直接复用它的端口。
    // 陶瓦有单实例锁，再启动一个进程只会立即退出，最终表现为「启动超时」。
    if let Some(port) = lock_port() {
        if reachable(port).await && attach_external().await.is_some() {
            return Ok(status().await);
        }
    }

    let exe = ensure_binary(client, progress.as_ref()).await?;
    if let Some(progress) = progress.as_ref() {
        progress.set_message("正在启动陶瓦联机…");
    }
    let (port, child) = start_process(&exe)?;
    let http = local_client();
    let version = fetch_meta(port, &http).await.unwrap_or_default();

    {
        let mut guard = slot().lock().unwrap();
        *guard = Some(TcRuntime {
            port,
            version,
            client: http,
            owned: true,
            child: Some(child),
        });
    }
    Ok(status().await)
}

pub async fn status() -> TcStatus {
    // 刚打开页面时陶瓦可能由其他启动器（HMCL / PCL-CE）启动，
    // 识别到就直接只读展示，不再要求用户先点「启动」。
    if current().is_err() {
        attach_external().await;
    }
    let current = { current() };
    let Ok((port, _client)) = current else {
        return TcStatus::default();
    };
    let version = slot()
        .lock()
        .unwrap()
        .as_ref()
        .map(|runtime| runtime.version.clone())
        .unwrap_or_default();
    let state = fetch_state(port, state_client()).await;
    TcStatus {
        running: true,
        port,
        version,
        error: if state.is_none() {
            Some("无法读取陶瓦联机状态".into())
        } else {
            None
        },
        state,
    }
}

async fn call(path: &str, query: &[(&str, String)]) -> Result<reqwest::StatusCode> {
    let (port, client) = current()?;
    let mut url = reqwest::Url::parse(&format!("http://127.0.0.1:{port}{path}"))?;
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query {
            if !value.trim().is_empty() {
                pairs.append_pair(key, value);
            }
        }
    }
    let response = client.get(url).send().await.context("请求陶瓦联机失败")?;
    Ok(response.status())
}

/// 解析设置里的公共节点：逗号、中文逗号、空格、换行分隔，去重保序。
/// 只接受 http(s) 地址，避免把误输入的普通文字传给陶瓦。
pub fn parse_nodes(raw: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.split(|c: char| c == ',' || c == '，' || c.is_whitespace())
        .map(str::trim)
        .filter(|item| item.starts_with("http://") || item.starts_with("https://"))
        .filter(|item| seen.insert(item.to_string()))
        .map(str::to_string)
        .collect()
}

pub async fn host(room: Option<String>, player: Option<String>, nodes: &[String]) -> Result<()> {
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(room) = room.filter(|value| !value.trim().is_empty()) {
        query.push(("room", room));
    }
    if let Some(player) = player.filter(|value| !value.trim().is_empty()) {
        query.push(("player", player));
    }
    for node in nodes {
        query.push(("public_nodes", node.clone()));
    }
    let status = call("/state/scanning", &query).await?;
    if !status.is_success() {
        bail!("陶瓦联机返回 {status}");
    }
    Ok(())
}

pub async fn join(room: String, player: Option<String>, nodes: &[String]) -> Result<()> {
    let room = room.trim();
    if room.is_empty() {
        bail!("请输入房间邀请码");
    }
    let mut query: Vec<(&str, String)> = vec![("room", room.to_string())];
    if let Some(player) = player.filter(|value| !value.trim().is_empty()) {
        query.push(("player", player));
    }
    for node in nodes {
        query.push(("public_nodes", node.clone()));
    }
    let status = call("/state/guesting", &query).await?;
    if status == reqwest::StatusCode::BAD_REQUEST {
        bail!("邀请码无效，或当前状态无法加入房间");
    }
    if !status.is_success() {
        bail!("陶瓦联机返回 {status}");
    }
    Ok(())
}

pub async fn reset() -> Result<()> {
    let status = call("/state/ide", &[]).await?;
    if !status.is_success() {
        bail!("陶瓦联机返回 {status}");
    }
    Ok(())
}

pub async fn shutdown() -> Result<()> {
    let runtime = { slot().lock().unwrap().take() };
    if let Some(runtime) = runtime {
        if runtime.owned {
            let _ = runtime
                .client
                .get(format!("http://127.0.0.1:{}/panic?peaceful=true", runtime.port))
                .send()
                .await;
        }
        // 引导进程通常已经自行退出，这里只是回收句柄
        if let Some(mut child) = runtime.child {
            for _ in 0..10 {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    Ok(())
}

/// 应用退出时只让陶瓦回到空闲，不退出进程。
/// 它把内置 EasyTier 解压到「临时目录 + 时间戳 + PID」下，每次重启都会换可执行文件路径，
/// Windows 防火墙会把新路径当成新程序反复弹窗；保持进程存活即可复用同一条路径。
pub fn shutdown_blocking() {
    let runtime = { slot().lock().unwrap().take() };
    if let Some(runtime) = runtime {
        if runtime.owned {
            let _ = raw_get(runtime.port, "/state/ide");
        }
    }
}

fn raw_get(port: u16, path: &str) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").as_bytes(),
    )?;
    let mut buffer = [0u8; 128];
    let _ = stream.read(&mut buffer);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_urls_try_official_first_then_proxies() {
        let urls = package_urls();
        assert_eq!(urls[0], PKG_URL);
        assert_eq!(urls.len(), GH_PROXIES.len() + 1);
        for (index, prefix) in GH_PROXIES.iter().enumerate() {
            assert_eq!(urls[index + 1], format!("{prefix}{PKG_URL}"));
        }
    }

    /// 组件包用内置 tar 解析，不能再依赖系统命令
    #[test]
    fn extracts_package_without_system_tar() {
        let dir = std::env::temp_dir().join(format!("docl-tc-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let payload = b"fake terracotta exe";
        let mut package = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut package, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, PKG_EXE, &payload[..])
                .unwrap();
            builder.finish().unwrap();
        }

        extract_package(&package, &dir).unwrap();
        assert_eq!(
            std::fs::read(dir.join(PKG_EXE)).unwrap().as_slice(),
            &payload[..]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_public_nodes() {
        let nodes = parse_nodes(
            "https://etnode.example.org/node1, https://etnode.example.org/node2\nhttps://etnode.example.org/node1 随便写的文字",
        );
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].ends_with("node1"));
        assert!(nodes[1].ends_with("node2"));
        assert!(parse_nodes("").is_empty());
        assert!(parse_nodes("不是地址").is_empty());
        let cn = parse_nodes("https://a.example.org，https://b.example.org");
        assert_eq!(cn.len(), 2);
    }

    #[tokio::test]
    #[ignore]
    async fn prepare_real_terracotta() {
        let client = crate::http::client();
        let initial = prepare(&client, None).await.expect("准备陶瓦联机失败");
        println!("{}", serde_json::to_string_pretty(&initial).unwrap_or_default());
        assert!(initial.running);
        let state = initial.state.clone().expect("缺少 state");
        assert!(state.get("state").is_some(), "state 结构异常：{state}");

        host(None, Some("DOCL Test".into()), &[])
            .await
            .expect("创建房间请求失败");
        let mut scanning = false;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let current = status().await;
            let name = current
                .state
                .as_ref()
                .and_then(|state| state.get("state"))
                .and_then(|state| state.as_str())
                .unwrap_or("");
            if name == "host-scanning" {
                scanning = true;
                break;
            }
            if name == "exception" {
                panic!("创建房间进入异常：{:?}", current.state);
            }
        }
        reset().await.ok();
        shutdown().await.ok();
        assert!(scanning, "未进入 host-scanning 状态");
    }
}
