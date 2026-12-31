use crate::auth::Account;
use crate::config::Config;
use crate::install;
use crate::java;
use crate::lan::ServerTarget;
use crate::models::*;
use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};

/// 当前游戏会话的根进程 PID；0 表示没有运行中的游戏。
/// 放在模块级而不是 AppState，方便等待线程在进程树全部退出后清空。
static RUNNING_PID: AtomicU32 = AtomicU32::new(0);

pub fn running_pid() -> Option<u32> {
    let pid = RUNNING_PID.load(Ordering::SeqCst);
    (pid != 0).then_some(pid)
}

/// 串行化启动流程，避免两次点击同时通过「未运行」检查后互相覆盖运行状态
static LAUNCH_LOCK: Mutex<()> = Mutex::new(());

/// 启动流程进行中（已拿到会话但还没写入 RUNNING_PID）。
/// 让其它命令在启动窗口期也能感知到游戏会话，避免动到正在启动的实例文件。
static LAUNCHING: AtomicBool = AtomicBool::new(false);

/// 是否有正在启动或运行中的游戏会话
pub fn session_active() -> bool {
    LAUNCHING.load(Ordering::SeqCst) || running_pid().is_some()
}

/// 只在槽里仍记录该 PID 时清零：防止旧会话的等待线程误清后来启动的新会话
fn clear_pid_if_owner(slot: &AtomicU32, pid: u32) -> bool {
    slot.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

/// Windows Job 槽位同样按所属根 PID 匹配，清理与终止都不能跨会话操作
#[cfg(windows)]
fn clear_job_if_owner(slot: &mut Option<(u32, isize)>, pid: u32) -> bool {
    if slot.is_some_and(|(owner, _)| owner == pid) {
        *slot = None;
        true
    } else {
        false
    }
}

#[cfg(windows)]
fn job_handle_for(slot: Option<(u32, isize)>, pid: u32) -> Option<isize> {
    slot.filter(|(owner, _)| *owner == pid).map(|(_, handle)| handle)
}

/// 启动会话 guard：持有期间标记 LAUNCHING 并独占启动锁，释放时清除启动中标记。
#[derive(Debug)]
struct SessionGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        LAUNCHING.store(false, Ordering::SeqCst);
    }
}

/// 取得启动互斥并确认当前没有运行中的游戏；返回的 guard 持有期间会阻止其它启动。
fn begin_session() -> Result<SessionGuard> {
    let lock = LAUNCH_LOCK
        .try_lock()
        .map_err(|_| anyhow!("游戏正在启动或运行中，请稍候"))?;
    if let Some(pid) = running_pid() {
        bail!("游戏已在运行（PID {pid}）");
    }
    LAUNCHING.store(true, Ordering::SeqCst);
    Ok(SessionGuard { _lock: lock })
}

/// 记录 Job 句柄及其所属根 PID，清理 / 终止时只处理匹配的会话
#[cfg(windows)]
static RUNNING_JOB: Mutex<Option<(u32, isize)>> = Mutex::new(None);

/// Windows Job Object：把游戏进程及其后续子进程（例如 lwjgl3ify Relauncher
/// 重新拉起的 JVM）放进同一个作业，用于判断整棵进程树何时真正退出。
#[cfg(windows)]
struct JobHandle(isize);

#[cfg(windows)]
impl JobHandle {
    fn attach(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW,
        };
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let process = child.as_raw_handle() as HANDLE;
            if AssignProcessToJobObject(job, process) == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self(job as isize))
        }
    }

    fn handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0 as usize as windows_sys::Win32::Foundation::HANDLE
    }

    fn active_processes(&self) -> Option<u32> {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicAccountingInformation, QueryInformationJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        };
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle(),
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(info.ActiveProcesses)
    }
}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            CloseHandle(self.handle());
        }
    }
}

#[derive(Serialize, Clone)]
pub struct LogLine {
    pub stream: String,
    pub line: String,
}

#[derive(Serialize, Clone)]
pub struct GameExit {
    pub code: Option<i32>,
    pub pid: u32,
}

fn arg_values(list: &[ArgValue]) -> Vec<String> {
    let mut result = Vec::new();
    for arg in list {
        match arg {
            ArgValue::Plain(s) => result.push(s.clone()),
            ArgValue::Conditional { rules, value } => {
                if install::rules_allow(Some(rules)) {
                    match value {
                        RawArgValue::One(s) => result.push(s.clone()),
                        RawArgValue::Many(v) => result.extend(v.iter().cloned()),
                    }
                }
            }
        }
    }
    result
}

/// 版本 JSON 里 `arguments.jvm` 的值（含条件规则）。
/// launch 与启动前自检必须用同一份口径，否则会出现「自检通过、点启动被拦」。
pub(crate) fn profile_jvm_args(detail: &crate::models::VersionDetail) -> Vec<String> {
    detail
        .arguments
        .as_ref()
        .map(|args| arg_values(&args.jvm))
        .unwrap_or_default()
}

fn replace(template: &str, vars: &std::collections::HashMap<&str, String>) -> String {
    let mut out = template.to_string();
    for (key, value) in vars {
        out = out.replace(&format!("${{{key}}}"), value);
    }
    out
}

/// 按空格拆参数，支持用双引号包住带空格的路径。
pub(crate) fn split_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// 旧版 Prism 导入按 token 去重，把重复的 `--add-opens` / `--add-exports` /
/// `--add-reads` 标志合并掉了，只剩一串 `java.base/...=ALL-UNNAMED`。JVM 会把
/// 第一个裸值之后的内容当成主类 / 应用参数，后面的 `-cp` 也就失效了。
/// 这里按目标格式把缺失的标志补回来；已经正确的参数不会变化。
pub(crate) fn normalized_java_args(raw: &str) -> String {
    fn is_target(value: &str) -> bool {
        !value.starts_with('-')
            && value.contains('/')
            && value.contains('=')
            && !value.chars().any(char::is_whitespace)
    }
    let tokens = split_args(raw);
    let mut out: Vec<String> = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        out.push(token.clone());
        if matches!(token.as_str(), "--add-opens" | "--add-exports" | "--add-reads") {
            if let Some(value) = tokens.get(index + 1) {
                if is_target(value) {
                    out.push(value.clone());
                    index += 2;
                    while let Some(next) = tokens.get(index) {
                        if is_target(next) {
                            out.push(token.clone());
                            out.push(next.clone());
                            index += 1;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        index += 1;
    }
    out.iter()
        .map(|token| quote_arg(token))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 内存管理预设，返回需要追加的 GC 参数。
fn memory_args(mode: &str, java_major: u32) -> Vec<&'static str> {
    match mode {
        "g1gc" => vec![
            "-XX:+UseG1GC",
            "-XX:+UnlockExperimentalVMOptions",
            "-XX:G1NewSizePercent=20",
            "-XX:G1ReservePercent=20",
            "-XX:MaxGCPauseMillis=50",
            "-XX:G1HeapRegionSize=32M",
        ],
        "zgc" => {
            // ZGenerational 在 Java 24 已被移除，继续传入只会得到一条 VM 警告；
            // Java 24+ 的 ZGC 默认就是分代模式，无需再显式开启。
            if java_major >= 24 {
                vec!["-XX:+UseZGC"]
            } else if java_major >= 21 {
                vec!["-XX:+UseZGC", "-XX:+ZGenerational"]
            } else if java_major >= 15 {
                vec!["-XX:+UseZGC"]
            } else {
                vec!["-XX:+UseG1GC"]
            }
        }
        "custom" => Vec::new(),
        _ => vec!["-XX:+UseG1GC"],
    }
}

/// 启动参数与本地服务端共用的内存分配值。
/// 自动模式在启动瞬间重新读取系统内存，随当时的可用量浮动（参考 PCL）。
pub fn effective_memory_mb(cfg: &Config) -> u32 {
    if cfg.memory_auto {
        let info = crate::system::memory_info();
        crate::system::recommended_memory_mb(info.total_mb, info.available_mb)
    } else {
        cfg.memory_mb.max(512)
    }
}

/// 1.20 起支持 --quickPlayMultiplayer；26.x 等新版本号同样走快速加入。
fn supports_quick_play(game_version: &str) -> bool {
    let mut parts = game_version.split(['.', '-', '+']);
    let Some(major) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
        return false;
    };
    if major >= 21 {
        return true;
    }
    if major != 1 {
        return false;
    }
    parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .map(|minor| minor >= 20)
        .unwrap_or(false)
}

pub fn find_java(cfg: &Config, required: u32) -> Result<java::JavaInfo> {
    if let Some(path) = &cfg.java_path {
        if let Some(info) = java::inspect_java(std::path::Path::new(path), "手动指定") {
            // 手动指定优先，但版本严重不匹配时（例如 1.12 配 Java 21）
            // 游戏和 Forge 安装器都会直接崩，这种情况继续往下找匹配版本。
            // Java 8 时代的版本只认 8，更高版本才允许向上兼容。
            if info.major >= required && (required > 8 || info.major == required) {
                return Ok(info);
            }
        }
    }
    let detected = java::detect(cfg);
    if let Some(info) = java::pick_for_major(&detected, required) {
        return Ok(info);
    }
    Err(anyhow!(
        "LAUNCH_NO_JAVA:当前版本需要 Java {required}，本机未找到可用运行时"
    ))
}

/// 安装加载器时优先用版本要求的精确 Java 大版本。
/// 旧版 Forge 的处理器被更高版本 JDK 运行（例如 1.18 + Java 21）可能直接退出 1。
pub fn find_java_exact(cfg: &Config, required: u32) -> Option<java::JavaInfo> {
    if let Some(path) = &cfg.java_path {
        let info = java::inspect_java(&PathBuf::from(path), "手动指定");
        if let Some(info) = info {
            if info.major == required {
                return Some(info);
            }
        }
    }
    java::detect(cfg)
        .into_iter()
        .find(|info| info.major == required)
}

fn version_json_from_jar(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut bytes = Vec::new();
    {
        use std::io::Read;
        let mut entry = archive.by_name("version.json").ok()?;
        entry.read_to_end(&mut bytes).ok()?;
    }
    if bytes.is_empty() {
        None
    } else {
        Some(bytes)
    }
}

/// 优先从原版 jar 取 version.json；导入的实例可能没有原版 jar，
/// 再退回 Forge / NeoForge 安装器产出的 `client-*-extra.jar`。
fn version_json_bytes(game_root: &Path, root_id: &str) -> Option<Vec<u8>> {
    let vanilla = game_root
        .join("versions")
        .join(root_id)
        .join(format!("{root_id}.jar"));
    if let Some(bytes) = version_json_from_jar(&vanilla) {
        return Some(bytes);
    }

    let client_root = game_root
        .join("libraries")
        .join("net")
        .join("minecraft")
        .join("client");
    let prefix = format!("{root_id}-");
    for entry in std::fs::read_dir(client_root).ok()?.flatten() {
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if !dir_name.starts_with(&prefix) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let file_name = file.file_name().to_string_lossy().to_string();
            if !file_name.ends_with("-extra.jar") {
                continue;
            }
            if let Some(bytes) = version_json_from_jar(&file.path()) {
                return Some(bytes);
            }
        }
    }
    None
}

/// 只含 version.json 的小包：Forge / NeoForge 的补丁客户端 jar 里没有这个文件，
/// 而 CustomSkinLoader 这类 Mod 靠 classpath 上的它识别游戏版本。
/// 缺失时会退回「版本 0」，把旧版补丁打到新类上直接崩。
fn version_meta_jar(game_root: &Path, root_id: &str) -> Option<PathBuf> {
    if root_id.is_empty() {
        return None;
    }
    let dest = crate::config::data_dir()
        .join("runtime")
        .join(format!("{root_id}-version.jar"));
    // 只认非空文件：上次写到一半崩溃留下的空包会让 CSL 继续识别失败
    if let Ok(meta) = std::fs::metadata(&dest) {
        if meta.len() > 64 {
            return Some(dest);
        }
        let _ = std::fs::remove_file(&dest);
    }
    let bytes = version_json_bytes(game_root, root_id)?;
    std::fs::create_dir_all(dest.parent()?).ok()?;
    let tmp = dest.with_file_name(format!("{root_id}-version.jar.tmp"));
    let out = std::fs::File::create(&tmp).ok()?;
    let mut writer = zip::ZipWriter::new(out);
    writer
        .start_file("version.json", zip::write::SimpleFileOptions::default())
        .ok()?;
    writer.write_all(&bytes).ok()?;
    writer.finish().ok()?;
    if std::fs::rename(&tmp, &dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(dest)
}

/// 同一条 classpath 路径的比较键（Windows 大小写不敏感）
fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_ascii_lowercase()
}

/// 用当前平台的路径分隔符（Windows 是 `;`）拼 classpath。
fn join_classpath(entries: &[PathBuf]) -> String {
    match std::env::join_paths(entries.iter().map(|p| p.as_os_str())) {
        Ok(joined) => joined.to_string_lossy().to_string(),
        Err(_) => entries
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(";"),
    }
}

/// jar 里是否带 RetroFuturaBootstrap 的系统类加载器。
fn jar_has_rfb_loader(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return false;
    };
    let found = archive
        .by_name("com/gtnewhorizons/retrofuturabootstrap/RfbSystemClassLoader.class")
        .is_ok();
    found
}

/// 只遍历 jar 文件名，按需再打开 jar 检查内容。
fn scan_jars(dir: &Path, depth: u8, visit: &mut impl FnMut(&Path, &str)) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            scan_jars(&path, depth - 1, visit);
        } else if kind.is_file() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".jar") {
                visit(&path, &name);
            }
        }
    }
}

fn push_extra(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.exists() {
        return;
    }
    let key = path_key(&path);
    if out.iter().any(|item| path_key(item) == key) {
        return;
    }
    out.push(path);
}

/// 把配置里的额外 classpath 项解析成真实路径。相对路径依次按游戏根目录、
/// 实例目录、实例版本目录解析，方便用户写 `libraries/.../forgePatches.jar`。
fn resolve_extra_path(cfg: &Config, version_id: &str, raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        return path.exists().then_some(path);
    }
    let game_root = cfg.game_root();
    let game_dir = crate::instance::game_dir(cfg, version_id);
    for base in [
        game_root.clone(),
        game_dir,
        game_root.join("versions").join(version_id),
    ] {
        let candidate = base.join(raw);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// 这个实例是否使用 GTNH / lwjgl3ify 的 RetroFuturaBootstrap 启动链。
fn is_rfb_instance(cfg: &Config, detail: &VersionDetail) -> bool {
    let main = detail.main_class.as_deref().unwrap_or_default().to_ascii_lowercase();
    if main.contains("retrofuturabootstrap") || main.contains("rfbsystemclassloader") {
        return true;
    }
    let custom = cfg.java_args.to_ascii_lowercase();
    if custom.contains("rfbsystemclassloader") || custom.contains("retrofuturabootstrap") {
        return true;
    }
    if let Some(args) = &detail.arguments {
        if arg_values(&args.jvm).iter().any(|arg| {
            let lower = arg.to_ascii_lowercase();
            lower.contains("rfbsystemclassloader") || lower.contains("retrofuturabootstrap")
        }) {
            return true;
        }
    }
    if detail
        .libraries
        .iter()
        .any(|lib| lib.name.to_ascii_lowercase().contains("lwjgl3ify"))
    {
        return true;
    }
    // 只有「启动链确实是 RFB」才算数：mods 里放了 lwjgl3ify 只是装了模组，
    // 不代表要用 RfbSystemClassLoader 启动。以前这里把「装了模组」当依据，
    // 导致普通实例每次启动 / 自检都要把 libraries 整棵树扫一遍。
    false
}

fn library_classpath_path(cfg: &Config, lib: &Library) -> Option<PathBuf> {
    let path = lib
        .downloads
        .as_ref()
        .and_then(|d| d.artifact.as_ref())
        .and_then(|a| a.path.clone())
        .or_else(|| install::maven_path(&lib.name))?;
    let full = cfg
        .game_root()
        .join("libraries")
        .join(path.replace('/', "\\"));
    full.is_file().then_some(full)
}

/// 解析要前置到 `-cp` 的额外项：先放配置里的显式项，再为 GTNH / RFB 实例
/// 自动查找 `lwjgl3ify-*-forgePatches.jar`（`mods/lwjgl3ify-*.jar` 仅作为识别依据，
/// 不带 RfbSystemClassLoader 的模组 jar 不会塞进系统 classpath）。
pub(crate) fn extra_classpath_entries(cfg: &Config, version_id: &str, detail: &VersionDetail) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in &cfg.extra_classpath {
        if let Some(path) = resolve_extra_path(cfg, version_id, raw) {
            push_extra(&mut out, path);
        }
    }
    if !is_rfb_instance(cfg, detail) {
        return out;
    }

    let game_root = cfg.game_root();
    let game_dir = crate::instance::game_dir(cfg, version_id);
    let version_dir = game_root.join("versions").join(version_id);

    // 清单里已经声明过的本地库优先按声明路径找；找到正确的 forgePatches jar
    // 就停止自动搜索，避免把 libraries 里其他版本的旧 jar 也塞进系统 classpath。
    let mut found = false;
    for lib in &detail.libraries {
        let lower = lib.name.to_ascii_lowercase();
        if lower.contains("forgepatches") || lower.contains("lwjgl3ify") {
            if let Some(path) = library_classpath_path(cfg, lib) {
                let is_forge = lower.contains("forgepatches")
                    || path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_ascii_lowercase().contains("forgepatches"))
                        .unwrap_or(false);
                if is_forge || jar_has_rfb_loader(&path) {
                    push_extra(&mut out, path);
                    found = true;
                }
            }
        }
    }

    let collect = |dir: &Path, depth: u8, out: &mut Vec<PathBuf>| {
        scan_jars(dir, depth, &mut |path, name| {
            if name.contains("forgepatches")
                || (name.contains("lwjgl3ify") && jar_has_rfb_loader(path))
            {
                push_extra(out, path.to_path_buf());
            }
        });
    };

    // 实例根目录可能直接放着 forgePatches.jar；库目录按 Maven 路径深层查找。
    // 按优先级逐处搜索，找到一份就停。
    if !found {
        let mut scanned: Vec<PathBuf> = Vec::new();
        for dir in [
            version_dir.clone(),
            game_dir.clone(),
            version_dir.join("libraries"),
            game_dir.join("libraries"),
            game_root.join("libraries"),
        ] {
            // 非版本隔离时 game_dir 就是 game_root，同一棵 libraries 不要走两遍
            let key = path_key(&dir);
            if scanned.iter().any(|item| path_key(item) == key) || !dir.is_dir() {
                continue;
            }
            scanned.push(dir.clone());
            let depth = if dir.ends_with("libraries") { 8 } else { 1 };
            let before = out.len();
            collect(&dir, depth, &mut out);
            if out.len() > before {
                found = true;
                break;
            }
        }
    }

    // 兜底：mods/lwjgl3ify-*.jar 自己带 RfbSystemClassLoader 时也能启动
    if !found {
        for mods in [version_dir.join("mods"), game_dir.join("mods")] {
            for entry in std::fs::read_dir(&mods).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("lwjgl3ify-") && name.ends_with(".jar") {
                    let path = entry.path();
                    if jar_has_rfb_loader(&path) {
                        push_extra(&mut out, path);
                        found = true;
                        break;
                    }
                }
            }
            if found {
                break;
            }
        }
    }
    out
}

/// 把 classpath 接到 JVM 参数里：已有 -cp / -classpath 时只把额外项前置合并到
/// 原来的值，绝不再追加第二个 -cp；否则使用启动器生成（已含额外前置项）的 classpath。
fn attach_classpath(combined_jvm: &mut Vec<String>, classpath: &str, extra: &[PathBuf]) {
    let Some(index) = combined_jvm
        .iter()
        .position(|arg| arg == "-cp" || arg == "-classpath")
    else {
        combined_jvm.push("-cp".into());
        combined_jvm.push(classpath.to_string());
        return;
    };
    // 用户写了 -cp 却没给值：补上启动器生成的那份，否则整条 classpath 会消失，
    // 启动时只会得到「找不到主类」，界面上还看不出原因
    let Some(value) = combined_jvm.get(index + 1).cloned() else {
        combined_jvm.push(classpath.to_string());
        return;
    };
    if extra.is_empty() {
        return;
    }
    let mut parts = extra.to_vec();
    for path in std::env::split_paths(&value) {
        let key = path_key(&path);
        if !parts.iter().any(|item| path_key(item) == key) {
            parts.push(path);
        }
    }
    combined_jvm[index + 1] = join_classpath(&parts);
}

fn quote_arg(arg: &str) -> String {
    if arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

fn redact_arg(arg: &str) -> String {
    let lower = arg.to_ascii_lowercase();
    for key in [
        "--accesstoken",
        "--auth_access_token",
        "--session",
        "--password",
        "--clienttoken",
    ] {
        if lower == key {
            return arg.to_string();
        }
        if lower.starts_with(&format!("{key}=")) {
            let head = arg.split('=').next().unwrap_or(arg);
            return format!("{head}=<已隐藏>");
        }
    }
    arg.to_string()
}

/// 启动时打到界面与 game.log 的命令摘要：classpath 只列前几项，令牌隐藏。
fn launch_summary_lines(
    java: &Path,
    args: &[String],
    main_class: &str,
    extra: &[String],
) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "额外 classpath（前置 {} 项）：{}",
        extra.len(),
        if extra.is_empty() {
            "无".to_string()
        } else {
            extra.join("；")
        }
    ));
    let main_index = args.iter().position(|arg| arg == main_class);
    let jvm = &args[..main_index.unwrap_or(args.len())];
    let mut shown: Vec<String> = Vec::new();
    let mut index = 0;
    while index < jvm.len() {
        let arg = &jvm[index];
        if arg == "-cp" || arg == "-classpath" {
            shown.push(arg.clone());
            if let Some(value) = jvm.get(index + 1) {
                let entries: Vec<PathBuf> = std::env::split_paths(value).collect();
                let first: Vec<String> = entries
                    .iter()
                    .take(3)
                    .map(|path| quote_arg(&path.to_string_lossy()))
                    .collect();
                let has_rfb_jars = entries.iter().any(|path| {
                    let lower = path.to_string_lossy().to_ascii_lowercase();
                    lower.contains("lwjgl3ify") || lower.contains("forgepatches")
                });
                shown.push(format!(
                    "<{} 项，前 {} 项：{}；含 lwjgl3ify/forgePatches：{}>",
                    entries.len(),
                    first.len(),
                    first.join("; "),
                    has_rfb_jars
                ));
                index += 2;
                continue;
            }
        }
        shown.push(quote_arg(&redact_arg(arg)));
        index += 1;
    }
    lines.push(format!(
        "最终启动命令摘要：{} {} {} <游戏参数 {} 个，accessToken 等令牌已隐藏>",
        quote_arg(&java.to_string_lossy()),
        shown.join(" "),
        main_class,
        args.get(main_index.map(|i| i + 1).unwrap_or(args.len())..)
            .map(|game| game.len())
            .unwrap_or(0)
    ));
    lines
}

/// 版本隔离时每个实例都有独立的 options.txt；首次启动补一份中文并跳过
/// 无障碍引导，避免每个新版本都被语言 / 辅助功能向导拦一次。
fn ensure_default_options(game_dir: &Path) {
    let path = game_dir.join("options.txt");
    if path.exists() {
        return;
    }
    let _ = std::fs::write(&path, "lang:zh_cn\nonboardAccessibility:false\n");
}

pub fn build(
    cfg: &Config,
    merged: &install::MergedDetail,
    version_id: &str,
    account: &Account,
    server: Option<&ServerTarget>,
) -> Result<(PathBuf, Vec<String>, Vec<String>)> {
    let detail = &merged.detail;
    let game_root = cfg.game_root();
    // 单人世界也会起内置服务端并校验名字；中文等字符会在进世界时被断开。
    if !crate::auth::valid_player_name(&account.name) {
        bail!(
            "账号名「{}」不符合 Minecraft 规则：只能用 1-16 位字母、数字或下划线。\
             进入世界会被服务器断开，请重新创建一个合法名称的账号。",
            account.name
        );
    }
    let game_dir = crate::instance::game_dir(cfg, version_id);
    std::fs::create_dir_all(&game_dir)?;
    ensure_default_options(&game_dir);

    let natives_dir = install::natives_dir(cfg, version_id);
    // 目录存在但只有空壳子目录时（旧版安装器/其他启动器留下的）也要补解压，
    // 否则 1.7.10 这类依赖 natives DLL 的版本会启动失败
    let needs_natives = merged.detail.libraries.iter().any(|lib| {
        install::rules_allow(lib.rules.as_ref()) && install::library_is_native(lib)
    });
    if !natives_dir.exists() || (needs_natives && !install::dir_has_files(&natives_dir)) {
        // PCL 等外部启动器导入的实例没走过安装流程，这里按需补建并解压本地库
        install::ensure_natives(cfg, version_id, &merged.detail)?;
    }

    let required = detail.required_java();
    let java = find_java(cfg, required)?;

    // Forge 1.17+ 引导参数用 ${version_name}.jar 把游戏 jar 排除出模块路径。
    // 隔离实例的 version_name 和 Forge 版本 id 不同，游戏 jar 必须以实例名
    // 落在实例目录里，否则它会被当成自动模块，和 fmlloader 找到的
    // minecraft 模块导出同一批包直接崩（ResolutionException）。
    // 注意官方清单没有 kind 字段，不能拿 kind 判断是否需要复制
    let mut jar_id = merged.jar_id.clone();
    // FML 11（NeoForge 26+）只要在 classpath 上看到 Minecraft 类就判定为开发环境，
    // 要求补丁 jar 带 Minecraft-Dists；生产模式下它自己按 libraryDirectory 定位
    // 补丁客户端与加载器本体，所以版本 jar 不能进 classpath。
    let fml_startup = detail
        .main_class
        .as_deref()
        .map(|name| name.starts_with("net.neoforged.fml.startup"))
        .unwrap_or(false);
    if fml_startup {
        jar_id = None;
    }
    let (game_version, loader) = install::context_from(version_id, detail, &merged.chain);
    // 只有补丁客户端留在 libraries 的加载器（Forge 1.17+ / NeoForge）才要求版本 jar
    // 等于原版客户端；旧版 Forge 的版本 jar 本身就是补丁客户端，不能用原版 SHA1 覆盖
    let expected_client_sha1 = if install::expects_vanilla_client_jar(&game_version, &loader) {
        detail
            .downloads
            .as_ref()
            .and_then(|downloads| downloads.client.as_ref())
            .map(|client| client.sha1.clone())
            .unwrap_or_default()
    } else {
        String::new()
    };
    if let Some(source_id) = jar_id.as_deref() {
        let dest = game_root
            .join("versions")
            .join(version_id)
            .join(format!("{version_id}.jar"));
        let dest_wrong = !dest.exists()
            || (!expected_client_sha1.is_empty()
                && !install::sha1_file_matches(&dest, &expected_client_sha1));
        if dest_wrong {
            // 统一按原版 SHA1 选来源：旧版 DOCL 误复制的补丁 jar 不能继续传播，
            // 优先使用期望来源，来源也不对时回退到 versions/<游戏版本>/<游戏版本>.jar
            if let Some(source) = install::resolve_client_jar_source(
                cfg,
                source_id,
                &expected_client_sha1,
                &game_version,
            ) {
                if source != dest {
                    let parent = dest
                        .parent()
                        .ok_or_else(|| anyhow!("无效的版本路径：{}", dest.display()))?;
                    std::fs::create_dir_all(parent)?;
                    std::fs::copy(&source, &dest)
                        .with_context(|| format!("复制游戏本体失败：{}", dest.display()))?;
                }
            }
        }
        if dest.exists() {
            jar_id = Some(version_id.to_string());
        }
    }

    // 额外 classpath 前置项：显式配置 + GTNH / lwjgl3ify 自动识别。
    // 必须放在启动器原有 classpath 之前：JVM 在 System.initPhase3 就通过
    // -Djava.system.class.loader 加载 RfbSystemClassLoader，不能等到后面才找到。
    let extra_classpath = extra_classpath_entries(cfg, version_id, detail);
    let classpath_entries = {
        let mut entries = install::merged_classpath_entries(cfg, detail, jar_id.as_deref());
        // CustomSkinLoader 这类按版本适配的 Mod 需要 classpath 上存在 version.json。
        // 正常版本 jar 就是原版客户端、自带 version.json；但旧版 DOCL 曾把 Forge 补丁客户端
        // 复制成版本 jar（里面没有 version.json），这里按游戏版本补一个只含 version.json 的小包。
        let version_jar_has_meta = jar_id
            .as_deref()
            .map(|id| {
                let jar = game_root
                    .join("versions")
                    .join(id)
                    .join(format!("{id}.jar"));
                version_json_from_jar(&jar).is_some()
            })
            .unwrap_or(false);
        if !version_jar_has_meta {
            let meta_id = if !game_version.is_empty() {
                game_version.clone()
            } else {
                merged.chain.last().cloned().unwrap_or_default()
            };
            if let Some(meta) = version_meta_jar(&game_root, &meta_id) {
                if !entries.contains(&meta) {
                    entries.push(meta);
                }
            }
        }
        let mut ordered: Vec<PathBuf> = extra_classpath.clone();
        for entry in entries {
            let key = path_key(&entry);
            if !extra_classpath.iter().any(|extra| path_key(extra) == key) {
                ordered.push(entry);
            }
        }
        ordered
    };
    let classpath = join_classpath(&classpath_entries);

    let mut vars: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    vars.insert("natives_directory", natives_dir.to_string_lossy().to_string());
    vars.insert("launcher_name", "DOCL".into());
    vars.insert("launcher_version", env!("CARGO_PKG_VERSION").into());
    vars.insert("classpath", classpath.clone());
    vars.insert("classpath_separator", ";".into());
    vars.insert("auth_player_name", account.name.clone());
    vars.insert("version_name", detail.id.clone());
    vars.insert(
        "game_directory",
        game_dir.to_string_lossy().to_string(),
    );
    vars.insert(
        "assets_root",
        game_root.join("assets").to_string_lossy().to_string(),
    );
    vars.insert(
        "assets_index_name",
        detail
            .asset_index
            .as_ref()
            .map(|a| a.id.clone())
            .or_else(|| detail.assets.clone())
            .unwrap_or_else(|| "legacy".into()),
    );
    vars.insert("auth_uuid", account.uuid.clone());
    vars.insert("auth_access_token", account.access_token.clone());
    vars.insert("auth_session", account.access_token.clone());
    vars.insert(
        "user_type",
        match account.kind.as_str() {
            "microsoft" => "msa".into(),
            "authlib" => "mojang".into(),
            _ => "legacy".into(),
        },
    );
    vars.insert(
        "version_type",
        if detail.kind.is_empty() {
            "release".into()
        } else {
            detail.kind.clone()
        },
    );
    vars.insert("user_properties", "{}".into());
    vars.insert("clientid", String::new());
    vars.insert("auth_xuid", String::new());
    vars.insert("resolution_width", cfg.window_width.to_string());
    vars.insert("resolution_height", cfg.window_height.to_string());
    vars.insert("library_directory", game_root.join("libraries").to_string_lossy().to_string());

    let mut jvm_args: Vec<String> = Vec::new();
    if let Some(args) = &detail.arguments {
        for value in arg_values(&args.jvm) {
            jvm_args.push(replace(&value, &vars));
        }
    }
    if let Some(logging) = detail.logging.as_ref().and_then(|l| l.client.as_ref()) {
        let file_name = logging
            .file
            .url
            .rsplit('/')
            .next()
            .unwrap_or("log4j.xml")
            .to_string();
        let log_path = game_root.join("assets").join("log_configs").join(file_name);
        if log_path.exists() {
            vars.insert("path", log_path.to_string_lossy().to_string());
            jvm_args.push(replace(&logging.argument, &vars));
        }
    }

    let memory_mb = effective_memory_mb(cfg);
    let mut combined_jvm: Vec<String> = vec![
        format!("-Xmx{memory_mb}M"),
        format!("-Xms{}M", (memory_mb / 2).clamp(256, 2048)),
    ];
    for arg in memory_args(&cfg.memory_mode, java.major) {
        combined_jvm.push(arg.to_string());
    }
    combined_jvm.push("-Dfile.encoding=UTF-8".into());
    combined_jvm.push("-Dstdout.encoding=UTF-8".into());
    combined_jvm.push("-Dstderr.encoding=UTF-8".into());
    if !cfg.disable_launch_wrapper {
        combined_jvm.push("-Dminecraft.launcher.brand=DOCL".into());
        combined_jvm.push(format!(
            "-Dminecraft.launcher.version={}",
            env!("CARGO_PKG_VERSION")
        ));
    }
    // Java 24 起 sun.misc.Unsafe 内存访问默认告警/拒绝，LWJGL 需要显式放行
    if !cfg.disable_lwjgl_unsafe && java.major >= 24 {
        combined_jvm.push("--sun-misc-unsafe-memory-access=allow".into());
    }
    // 第三方皮肤站（LittleSkin 等）：把认证端点指向该站点
    if let (Some(root), Some(jar)) = (account.authlib_url.as_deref(), crate::authlib::injector_path()) {
        combined_jvm.push(format!("-javaagent:{}={root}", jar.display()));
        combined_jvm.push("-Dauthlibinjector.side=client".into());
        combined_jvm.push("-Dauthlibinjector.noShowServerName".into());
    }
    combined_jvm.extend(jvm_args);
    // 兼容旧版 Prism 导入写坏的 JVM 参数：补回被合并掉的 --add-opens 标志，
    // 否则第一个裸值后的 -cp 会被 JVM 当成应用参数，RfbSystemClassLoader 找不到。
    for custom in split_args(&normalized_java_args(&cfg.java_args)) {
        combined_jvm.push(custom);
    }
    // GTNH / lwjgl3ify 用 -Djava.system.class.loader 接管类加载：
    // 类不在 classpath 时 JVM 初始化就会退出，游戏日志里只有一行 ClassNotFoundException
    if let Some(class) = install::system_class_loader_from_args(combined_jvm.iter().cloned()) {
        if !install::classpath_contains_class(&classpath_entries, &class) {
            bail!("{}", install::system_class_loader_error(&class));
        }
    }
    if !combined_jvm.iter().any(|a| a.starts_with("-Djava.library.path")) {
        combined_jvm.push(format!(
            "-Djava.library.path={}",
            natives_dir.to_string_lossy()
        ));
    }
    attach_classpath(&mut combined_jvm, &classpath, &extra_classpath);

    let mut game_args: Vec<String> = Vec::new();
    if let Some(args) = &detail.arguments {
        for value in arg_values(&args.game) {
            game_args.push(replace(&value, &vars));
        }
    } else if let Some(legacy) = &detail.minecraft_arguments {
        for value in legacy.split_whitespace() {
            game_args.push(replace(value, &vars));
        }
    }

    let mut command_args = combined_jvm;
    let main_class = detail
        .main_class
        .clone()
        .unwrap_or_else(|| "net.minecraft.client.main.Main".into());
    command_args.push(main_class);
    for extra in split_args(&cfg.game_args) {
        game_args.push(extra);
    }
    if cfg.fullscreen && !game_args.iter().any(|arg| arg == "--fullscreen") {
        game_args.push("--fullscreen".into());
    }
    if let Some(target) = server {
        let game_version = merged
            .chain
            .last()
            .cloned()
            .unwrap_or_else(|| version_id.to_string());
        if supports_quick_play(&game_version) {
            game_args.push("--quickPlayMultiplayer".into());
            game_args.push(target.address());
        } else {
            game_args.push("--server".into());
            game_args.push(target.host.clone());
            game_args.push("--port".into());
            game_args.push(target.port.to_string());
        }
    }
    command_args.extend(game_args);

    let extra_paths: Vec<String> = extra_classpath
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    Ok((PathBuf::from(java.path), command_args, extra_paths))
}

/// 让 Windows 为这个 java.exe 选择独立/高性能显卡。
#[cfg(windows)]
fn prefer_high_performance_gpu(java_path: &std::path::Path, app: &AppHandle) {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("reg");
    cmd.args([
        "add",
        r"HKCU\Software\Microsoft\DirectX\UserGpuPreferences",
        "/v",
        &java_path.to_string_lossy(),
        "/t",
        "REG_SZ",
        "/d",
        "GpuPreference=2;",
        "/f",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(0x08000000);
    match cmd.status() {
        Ok(status) if status.success() => {
            let _ = app.emit(
                "game-log",
                LogLine {
                    stream: "system".into(),
                    line: "已为当前 Java 写入高性能显卡偏好".into(),
                },
            );
        }
        _ => {
            let _ = app.emit(
                "game-log",
                LogLine {
                    stream: "system".into(),
                    line: "写入高性能显卡偏好失败，可在显卡控制面板手动设置".into(),
                },
            );
        }
    }
}

#[cfg(not(windows))]
fn prefer_high_performance_gpu(_java_path: &std::path::Path, _app: &AppHandle) {}

/// 按配置在启动游戏前执行命令，工作目录为游戏目录。
fn run_pre_launch(app: &AppHandle, cfg: &Config, game_dir: &std::path::Path) {
    let command = cfg.pre_launch.trim();
    if command.is_empty() {
        return;
    }
    let _ = app.emit(
        "game-log",
        LogLine {
            stream: "system".into(),
            line: format!("执行启动前命令：{command}"),
        },
    );
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", command])
        .current_dir(game_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let output = match cmd.output() {
        Ok(output) => output,
        Err(err) => {
            let _ = app.emit(
                "game-log",
                LogLine {
                    stream: "system".into(),
                    line: format!("启动前命令执行失败：{err}"),
                },
            );
            return;
        }
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let _ = app.emit(
            "game-log",
            LogLine {
                stream: "stdout".into(),
                line: line.to_string(),
            },
        );
    }
    for line in String::from_utf8_lossy(&output.stderr).lines() {
        let _ = app.emit(
            "game-log",
            LogLine {
                stream: "stderr".into(),
                line: line.to_string(),
            },
        );
    }
    if !output.status.success() {
        let _ = app.emit(
            "game-log",
            LogLine {
                stream: "system".into(),
                line: format!("启动前命令返回非零退出码：{:?}", output.status.code()),
            },
        );
    }
}

/// Windows 上 java.exe 按系统 ANSI 代码页解码参数：代码页外的字符会被替换成 `?`。
/// 返回第一个无法表示的参数（裁剪后），供启动前提示用户换路径或改系统区域。
#[cfg(windows)]
fn unrepresentable_arg(args: &[String]) -> Option<String> {
    args.iter()
        .find(|value| has_unrepresentable(value))
        .map(|value| value.chars().take(80).collect())
}

#[cfg(windows)]
fn has_unrepresentable(value: &str) -> bool {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, CP_ACP, WC_NO_BEST_FIT_CHARS};

    if value.is_ascii() {
        return false;
    }
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut out = vec![0u8; wide.len().saturating_mul(4).saturating_add(16)];
    let mut used_default = 0i32;
    // SAFETY: wide 以 0 结尾，out 按最坏情况（4 字节/字符）分配；
    // 转换失败时返回 0，按「可表示」处理，避免误拦正常启动。
    let written = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            -1,
            out.as_mut_ptr(),
            out.len() as i32,
            std::ptr::null(),
            &mut used_default,
        )
    };
    written != 0 && used_default != 0
}

#[cfg(not(windows))]
fn unrepresentable_arg(_args: &[String]) -> Option<String> {
    None
}

pub fn spawn(
    app: &AppHandle,
    cfg: &Config,
    version_id: &str,
    account: &Account,
    server: Option<&ServerTarget>,
) -> Result<u32> {
    let _launch_guard = begin_session()?;
    let merged = install::resolve_detail(cfg, version_id)?;
    let game_dir = crate::instance::game_dir(cfg, version_id);
    let mods_dir = game_dir.join("mods");
    let snapshot_version = version_id.to_string();
    let (java_path, args, extra_classpath) = build(cfg, &merged, version_id, account, server)?;
    let main_class = merged
        .detail
        .main_class
        .clone()
        .unwrap_or_else(|| "net.minecraft.client.main.Main".into());
    let mut summary = launch_summary_lines(&java_path, &args, &main_class, &extra_classpath);
    if extra_classpath.is_empty() && is_rfb_instance(cfg, &merged.detail) {
        summary.push(
            "警告：GTNH / RFB 实例没有找到 lwjgl3ify-forgePatches.jar（或带 RfbSystemClassLoader 的 jar），RfbSystemClassLoader 可能无法加载；请重新导入整合包或补回该文件。"
                .into(),
        );
    }

    let _ = app.emit(
        "game-log",
        LogLine {
            stream: "system".into(),
            line: format!("使用 Java：{}", java_path.display()),
        },
    );
    for line in &summary {
        let _ = app.emit(
            "game-log",
            LogLine {
                stream: "system".into(),
                line: line.clone(),
            },
        );
    }
    let _ = app.emit(
        "game-log",
        LogLine {
            stream: "system".into(),
            line: format!(
                "启动参数：{} 个，游戏目录：{}",
                args.len(),
                game_dir.display()
            ),
        },
    );

    // Windows 的 java.exe 用系统 ANSI 代码页解析命令行参数，代码页之外的字符会变成 `?`，
    // 例如英文系统上的中文目录。提前给出可操作的提示，别让用户看一堆 ??? 报错。
    if let Some(arg) = unrepresentable_arg(&args) {
        bail!(
            "游戏路径或启动参数里有当前系统编码不支持的字符（{arg}）。Java 读取命令行时会把它替换成 ?，导致找不到游戏核心或资源。请把游戏目录 / 实例目录换成纯英文名；如果是中文目录且系统区域不是中文，可在 Windows「区域设置 → 管理 → 更改系统区域设置」里改为中文。"
        );
    }

    let mut cmd = Command::new(&java_path);
    cmd.current_dir(&game_dir)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    if cfg.prefer_gpu {
        prefer_high_performance_gpu(&java_path, app);
    }
    run_pre_launch(app, cfg, &game_dir);

    let started_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stats_version = version_id.to_string();
    let mut child = cmd.spawn()?;
    let pid = child.id();
    RUNNING_PID.store(pid, Ordering::SeqCst);
    #[cfg(windows)]
    let job = JobHandle::attach(&child);
    #[cfg(windows)]
    if let Some(job) = &job {
        if let Ok(mut slot) = RUNNING_JOB.lock() {
            *slot = Some((pid, job.0));
        }
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // 把游戏输出同时落盘：进程被外部终止时也能留下现场
    let log_path = crate::config::data_dir().join("logs").join("game.log");
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let logger = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .ok()
        .map(|file| Arc::new(Mutex::new(BufWriter::new(file))));
    if let Some(logger) = &logger {
        if let Ok(mut writer) = logger.lock() {
            let _ = writeln!(
                writer,
                "=== DOCL 启动 {version_id} · Java {} · pid {pid} ===",
                java_path.display()
            );
            for line in &summary {
                let _ = writeln!(writer, "{line}");
            }
            let _ = writer.flush();
        }
    }

    if let Some(stdout) = stdout {
        let app = app.clone();
        let logger = logger.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(logger) = &logger {
                    if let Ok(mut writer) = logger.lock() {
                        let _ = writeln!(writer, "{line}");
                        let _ = writer.flush();
                    }
                }
                let _ = app.emit(
                    "game-log",
                    LogLine {
                        stream: "stdout".into(),
                        line,
                    },
                );
            }
        });
    }
    if let Some(stderr) = stderr {
        let app = app.clone();
        let logger = logger.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Some(logger) = &logger {
                    if let Ok(mut writer) = logger.lock() {
                        let _ = writeln!(writer, "[stderr] {line}");
                        let _ = writer.flush();
                    }
                }
                let _ = app.emit(
                    "game-log",
                    LogLine {
                        stream: "stderr".into(),
                        line,
                    },
                );
            }
        });
    }

    let app = app.clone();
    std::thread::spawn(move || {
        let status = child.wait();
        let code = status.as_ref().ok().and_then(|s| s.code());
        // lwjgl3ify Relauncher 等机制会拉起新的 JVM 后让原进程退出；
        // 原进程退出不代表游戏结束，必须等同一 Job 里的子进程也全部退出。
        #[cfg(windows)]
        if let Some(job) = &job {
            if job.active_processes().map(|count| count > 0).unwrap_or(false) {
                if let Some(logger) = &logger {
                    if let Ok(mut writer) = logger.lock() {
                        let _ = writeln!(
                            writer,
                            "=== 原进程已退出，但仍有游戏子进程在运行（可能由 lwjgl3ify 等重启），继续等待 ==="
                        );
                        let _ = writer.flush();
                    }
                }
                loop {
                    match job.active_processes() {
                        Some(0) | None => break,
                        _ => std::thread::sleep(std::time::Duration::from_millis(200)),
                    }
                }
            }
        }
        if let Some(logger) = &logger {
            if let Ok(mut writer) = logger.lock() {
                let _ = writeln!(writer, "=== 游戏退出：代码 {code:?}（pid {pid}）===");
                let _ = writer.flush();
            }
        }
        // 整棵进程树结束后再清空运行状态，避免后端仍认为有游戏占用文件；
        // 只清自己这一场会话，防止旧等待线程误清后来启动的新会话
        let _ = clear_pid_if_owner(&RUNNING_PID, pid);
        #[cfg(windows)]
        if let Ok(mut slot) = RUNNING_JOB.lock() {
            clear_job_if_owner(&mut slot, pid);
        }
        // 先记录本次游玩时长，再通知前端刷新，否则版本页会读到旧数据
        let ended = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(started_at);
        crate::stats::record(&stats_version, started_at, ended.saturating_sub(started_at));
        let _ = app.emit("game-exit", GameExit { code, pid });
        // 正常退出说明这组 Mod 能跑起来，记下快照，下次崩溃时用来对比改动。
        // 放在通知之后：大整合包算 SHA-256 要几秒，不能拖慢退出刷新。
        if code == Some(0) {
            crate::crash::save_mod_snapshot(&snapshot_version, &mods_dir);
        }
        #[cfg(windows)]
        drop(job);
    });

    Ok(pid)
}

pub fn kill(pid: u32) -> Result<()> {
    // 优先结束整个 Job（覆盖 Relauncher 拉起的新 JVM），失败再退回 taskkill
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if let Ok(guard) = RUNNING_JOB.lock() {
            // 只终止与请求 PID 匹配的会话，避免误杀新启动的游戏
            if let Some(handle) = job_handle_for(*guard, pid) {
                let ok = unsafe {
                    TerminateJobObject(
                        handle as usize as windows_sys::Win32::Foundation::HANDLE,
                        1,
                    )
                };
                if ok != 0 {
                    return Ok(());
                }
            }
        }
    }
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.status()?;
    Ok(())
}

#[cfg(test)]
mod extra_classpath_tests {
    use super::*;
    use std::io::Write;

    /// Windows Job Object 应能绑定游戏进程，并在进程退出后归零
    #[cfg(windows)]
    #[test]
    fn job_object_tracks_child_process_lifetime() {
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "2", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let job = JobHandle::attach(&child).expect("应能创建并绑定 Job Object");
        assert!(job.active_processes().map(|count| count >= 1).unwrap_or(false));
        let _ = child.wait();
        for _ in 0..50 {
            if job.active_processes() == Some(0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(job.active_processes(), Some(0));
    }

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "docl-launch-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_jar(path: &Path, entries: &[&str]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for entry in entries {
            writer
                .start_file(*entry, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"x").unwrap();
        }
        writer.finish().unwrap();
    }

    fn config_at(root: &Path) -> Config {
        Config {
            game_dir: root.to_string_lossy().to_string(),
            ..Default::default()
        }
    }

    fn detail(main_class: &str) -> VersionDetail {
        VersionDetail {
            id: "GTNH-2.9.2".into(),
            kind: "release".into(),
            main_class: Some(main_class.into()),
            assets: None,
            client_version: None,
            release_time: None,
            time: None,
            asset_index: None,
            downloads: None,
            libraries: Vec::new(),
            arguments: None,
            minecraft_arguments: None,
            java_version: None,
            logging: None,
            inherits_from: None,
            docl: None,
        }
    }

    /// GTNH 实例：即使清单里没有声明，也要在库目录里找到 forgePatches jar，
    /// 并在 mods/lwjgl3ify-*.jar 存在时识别出这是 RFB 实例。
    #[test]
    fn finds_forgepatches_jar_and_puts_it_first() {
        let root = temp_root("rfb");
        let cfg = config_at(&root);
        let id = "GTNH-2.9.2";
        let game_dir = crate::instance::game_dir(&cfg, id);
        write_jar(&game_dir.join("mods/lwjgl3ify-3.1.0.jar"), &["mods.toml"]);
        let forge_patches = root
            .join("libraries/com/github/GTNewHorizons/lwjgl3ify/3.1.0/lwjgl3ify-3.1.0-forgePatches.jar");
        write_jar(
            &forge_patches,
            &["com/gtnewhorizons/retrofuturabootstrap/RfbSystemClassLoader.class"],
        );

        let extras = extra_classpath_entries(
            &cfg,
            id,
            &detail("com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread"),
        );
        assert_eq!(extras.first(), Some(&forge_patches));
        // 不带 RFB 类的 mods/lwjgl3ify-*.jar 只用于识别，不塞进系统 classpath
        assert!(!extras.iter().any(|path| path.ends_with("lwjgl3ify-3.1.0.jar")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 非 GTNH 实例不自动加任何东西；显式配置的相对路径（含空格 / 中文）照常前置。
    #[test]
    fn explicit_extra_classpath_handles_spaces_and_chinese() {
        let root = temp_root("explicit");
        let mut cfg = config_at(&root);
        let jar = root.join("libraries/额外 库.jar");
        write_jar(&jar, &["a"]);
        cfg.extra_classpath = vec!["libraries/额外 库.jar".into()];

        let normal = detail("net.minecraft.client.main.Main");
        let mut plain = cfg.clone();
        plain.extra_classpath.clear();
        assert!(extra_classpath_entries(&plain, "1.20.1", &normal).is_empty());
        let extras = extra_classpath_entries(&cfg, "1.20.1", &normal);
        assert_eq!(extras, vec![jar.clone()]);

        let joined = join_classpath(&[jar.clone(), root.join("libraries/base.jar")]);
        let expected = std::env::join_paths([jar.as_os_str(), root.join("libraries/base.jar").as_os_str()])
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert_eq!(joined, expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 额外项只合并进同一个 -cp，不追加第二个；用户自带的 -cp 也能合并。
    #[test]
    fn extra_entries_merge_into_single_classpath_argument() {
        let root = temp_root("merge");
        let extras = vec![root.join("libraries/extra.jar")];
        let base = join_classpath(&[root.join("libraries/base.jar")]);
        let expected = join_classpath(&[
            root.join("libraries/extra.jar"),
            root.join("libraries/base.jar"),
        ]);

        let mut generated = vec!["-Xmx1G".to_string()];
        attach_classpath(&mut generated, &expected, &extras);
        assert_eq!(generated.iter().filter(|arg| *arg == "-cp").count(), 1);
        assert_eq!(generated.last().map(String::as_str), Some(expected.as_str()));

        let mut custom = vec!["-Xmx1G".to_string(), "-cp".into(), base.clone()];
        attach_classpath(&mut custom, "ignored", &extras);
        assert_eq!(custom.iter().filter(|arg| *arg == "-cp").count(), 1);
        assert_eq!(custom.get(2).map(String::as_str), Some(expected.as_str()));

        // 已有项不重复追加
        let mut already = vec!["-cp".to_string(), expected.clone()];
        attach_classpath(&mut already, "ignored", &extras);
        assert_eq!(already.get(1).map(String::as_str), Some(expected.as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Java 24+ 已移除 ZGenerational，不能再主动添加。
    #[test]
    fn zgc_does_not_add_removed_flag_on_java_24_plus() {
        assert!(!memory_args("zgc", 25).contains(&"-XX:+ZGenerational"));
        assert!(!memory_args("zgc", 24).contains(&"-XX:+ZGenerational"));
        assert!(memory_args("zgc", 21).contains(&"-XX:+ZGenerational"));
    }

    /// 旧版导入写坏的参数在启动前补回 --add-opens，已正确的参数保持不变。
    #[test]
    fn repairs_collapsed_add_opens_options() {
        let broken = "-Djava.system.class.loader=com.gtnewhorizons.retrofuturabootstrap.RfbSystemClassLoader --add-opens java.base/java.io=ALL-UNNAMED java.base/java.lang=ALL-UNNAMED -Dfoo=1";
        let tokens = split_args(&normalized_java_args(broken));
        assert_eq!(
            tokens,
            vec![
                "-Djava.system.class.loader=com.gtnewhorizons.retrofuturabootstrap.RfbSystemClassLoader",
                "--add-opens",
                "java.base/java.io=ALL-UNNAMED",
                "--add-opens",
                "java.base/java.lang=ALL-UNNAMED",
                "-Dfoo=1",
            ]
        );
        let correct = "--add-opens java.base/java.io=ALL-UNNAMED --add-opens java.base/java.lang=ALL-UNNAMED";
        assert_eq!(normalized_java_args(correct), correct);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// ASCII 参数永远可表示；代码页不是 UTF-8 时，emoji 这类字符必须被识别出来
    #[test]
    fn detects_unrepresentable_launch_args() {
        assert!(unrepresentable_arg(&["-Xmx2G".into(), "--gameDir".into(), ".".into()]).is_none());
        let acp = unsafe { windows_sys::Win32::Globalization::GetACP() };
        // 中文代码页下绝不能把中文路径误判成不可表示
        if acp == 936 || acp == 65001 {
            assert!(
                unrepresentable_arg(&["--gameDir=C:\\游戏\\元素觉醒".into()]).is_none(),
                "当前 ACP={acp}，中文路径应当可表示"
            );
        }
        let emoji = unrepresentable_arg(&["--gameDir=C:\\游戏😀".into()]);
        if acp == 65001 {
            assert!(emoji.is_none(), "UTF-8 代码页下 emoji 可表示");
        } else {
            assert!(
                emoji.is_some(),
                "当前 ACP={acp}，emoji 应当被判定为不可表示"
            );
        }
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    /// 启动互斥保护：前一次启动尚未释放时，第二次启动必须直接失败
    #[test]
    fn launch_lock_rejects_concurrent_session() {
        let guard = begin_session().expect("空闲时应能开始会话");
        // 拿到会话但 PID 还没写入的启动窗口期内，其它命令也要能感知会话占用
        assert!(session_active(), "会话持有期间应标记为占用中");
        let err = begin_session().expect_err("已有会话持有锁时不能重复启动");
        assert!(err.to_string().contains("正在启动或运行中"), "{err}");
        drop(guard);
        assert!(!session_active(), "会话释放后应恢复空闲");
        let again = begin_session().expect("释放后应能再次启动");
        drop(again);
    }

    /// 旧会话的等待线程只清自己的 PID，不能把后来启动的新会话清掉
    #[test]
    fn stale_session_does_not_clear_new_running_pid() {
        let slot = AtomicU32::new(200);
        assert!(!clear_pid_if_owner(&slot, 100));
        assert_eq!(slot.load(Ordering::SeqCst), 200);
        assert!(clear_pid_if_owner(&slot, 200));
        assert_eq!(slot.load(Ordering::SeqCst), 0);
    }

    /// Job 槽位同样按所属根 PID 匹配：旧会话不能清掉或终止新会话的 Job
    #[cfg(windows)]
    #[test]
    fn stale_session_keeps_new_job_slot() {
        let mut slot = Some((200, 0x1234));
        assert!(!clear_job_if_owner(&mut slot, 100));
        assert_eq!(slot, Some((200, 0x1234)));
        assert_eq!(job_handle_for(slot, 100), None);
        assert_eq!(job_handle_for(slot, 200), Some(0x1234));
        assert!(clear_job_if_owner(&mut slot, 200));
        assert_eq!(slot, None);
    }
}
