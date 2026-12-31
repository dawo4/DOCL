use crate::auth::{self, Account, AccountView, DeviceCode};
use crate::authlib;
use crate::mcmod;
use crate::modmeta;
use crate::translate;
use crate::appupdate;
use crate::config::{self, Config};
use crate::crash;
use crate::curseforge;
use crate::download::{self, ProgressState};
use crate::hall;
use crate::hmclimport;
use crate::install::{self, InstalledVersion, LoaderOption};
use crate::instance::{
    self, InstanceFile, InstanceInfo, InstanceMeta, InstancePaths, WorldSeed, WorldSummary,
};
use crate::java::{self, JavaInfo};
use crate::launcherimport;
use crate::lan;
use crate::launch;
use crate::littleskin;
use crate::lang;
use crate::models::*;
use crate::moddeps;
use crate::modpack;
use crate::news;
use crate::pclimport;
use crate::ping::{self, ServerPingResult};
use crate::profile;
use crate::repair;
use crate::sakurafrp;
use crate::server;
use crate::serverplugins;
use crate::saves;
use crate::schematics;
use crate::world_edit;
use crate::skins;
use crate::system;
use crate::terracotta;
use crate::update;
use crate::vibrancy;
use crate::AppState;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, State};

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// 登记一个下载任务：前端会带着同一个 job id 打开任务列表里的对应条目。
fn begin_job(
    state: &AppState,
    job_id: Option<String>,
    stage: &str,
    message: impl Into<String>,
) -> std::sync::Arc<ProgressState> {
    let job = job_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let progress = ProgressState::with_job(stage, job);
    progress.set_message(message);
    state.register_job(&progress);
    progress
}

fn finish_job(state: &AppState, app: &AppHandle, progress: &std::sync::Arc<ProgressState>) {
    progress.active.store(false, Ordering::Relaxed);
    download::emit_now(app, progress);
    state.unregister_job(&progress.job);
}

#[tauri::command]
pub fn open_folder(path: String) -> CmdResult<()> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.exists() {
        return Err(format!("目录不存在：{}", target.display()));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(&target)
            .spawn()
            .map_err(err)?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(&target)
            .spawn()
            .map_err(err)?;
        Ok(())
    }
}

#[tauri::command]
pub fn reveal_file(path: String) -> CmdResult<()> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.exists() {
        return Err(format!("文件不存在：{}", target.display()));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg("/select,")
            .arg(&target)
            .spawn()
            .map_err(err)?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        if let Some(parent) = target.parent() {
            std::process::Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .map_err(err)?;
        }
        Ok(())
    }
}

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> Config {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
pub fn system_memory() -> system::MemoryInfo {
    system::memory_info()
}

#[tauri::command]
pub async fn optimize_memory() -> system::MemoryRelease {
    // 遍历进程 + 等待系统回收会阻塞，放到阻塞线程池里跑，别卡住窗口
    tokio::task::spawn_blocking(system::optimize_memory)
        .await
        .unwrap_or(system::MemoryRelease {
            freed_mb: 0,
            processes: 0,
        })
}

#[tauri::command]
pub async fn news_feed(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> CmdResult<news::NewsFeed> {
    Ok(news::feed(&state.client, force.unwrap_or(false)).await)
}

#[tauri::command]
pub async fn news_article(
    state: State<'_, AppState>,
    path: String,
    wiki_title: Option<String>,
) -> CmdResult<String> {
    news::article(&state.client, &path, wiki_title.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
pub fn save_config(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    config: Config,
) -> CmdResult<Config> {
    let mut config = config;
    config.sync_game_dirs();
    // 背景图与毛玻璃互斥、缩放与材质强度范围统一在这里校正
    config.normalize();
    // 限速设置立即生效（字节/秒；0 = 不限）
    download::set_speed_limit(config.speed_limit as u64 * 1024 * 1024);
    crate::sources::apply(&config);
    download::set_concurrency_limit(config.concurrency as usize);
    download::set_segment_limit(config.link_segments as usize);
    // BT 会话已创建时，新的上下行限速立刻推给引擎；未创建则留到首个任务
    crate::torrent::apply_limits(&config);
    // 读-改-写全程持有配置锁：避免并发保存时旧快照覆盖重命名 / 导入后的结果
    let mut current = state.config.lock().unwrap();
    // 毛玻璃开关变化时实时应用；系统不支持则回滚为关闭并照常保存，
    // 返回回滚后的配置让前端把开关弹回去
    if config.window_vibrancy != current.window_vibrancy {
        if vibrancy::apply(&window, config.window_vibrancy).is_err() {
            config.window_vibrancy = false;
        }
    }
    config::save(&config).map_err(err)?;
    std::fs::create_dir_all(&config.game_dir).map_err(err)?;
    *current = config.clone();
    Ok(config)
}

/// 把当前设置导出成可读 JSON，方便迁移到另一台电脑。
/// API 密钥在导出文件里同样使用 DPAPI 加密，不会明文落盘。
#[tauri::command]
pub fn export_settings(state: State<'_, AppState>, path: String) -> CmdResult<()> {
    let mut config = state.config.lock().unwrap().clone();
    config::encrypt_secrets(&mut config).map_err(err)?;
    let text = serde_json::to_string_pretty(&config).map_err(err)?;
    config::write_atomic(std::path::Path::new(path.trim()), text.as_bytes()).map_err(err)?;
    Ok(())
}

/// 导入设置并立即生效；账号、皮肤等数据不在配置内，不会被覆盖。
#[tauri::command]
pub fn import_settings(state: State<'_, AppState>, path: String) -> CmdResult<Config> {
    let bytes = std::fs::read(path.trim()).map_err(err)?;
    let mut config: Config = serde_json::from_slice(&bytes)
        .map_err(|e| format!("配置文件格式不正确：{e}"))?;
    // 兼容旧版明文导出与加密后的 config.json 备份：统一先解密再写回
    config::decrypt_secrets(&mut config);
    // 导入的配置可能来自另一台电脑/另一个目录，先按当前位置纠正路径
    config.rebase_paths();
    config.heal_paths();
    config.sync_game_dirs();
    // 导入的配置同样校正数值范围与互斥项，避免把异常值落盘
    config.normalize();
    crate::sources::apply(&config);
    let mut current = state.config.lock().unwrap();
    config::save(&config).map_err(err)?;
    *current = config.clone();
    Ok(config)
}

/// 清理启动器缓存与各版本的游戏日志、崩溃报告等可再生成文件。
#[tauri::command]
pub async fn clean_junk(state: State<'_, AppState>) -> CmdResult<crate::cleanup::JunkReport> {
    // 下载/安装任务正在写临时目录，清理会把正在用的文件删掉
    let busy = state
        .progress
        .lock()
        .map(|jobs| jobs.values().any(|job| job.active.load(Ordering::Relaxed)))
        .unwrap_or(false);
    if busy {
        return Err("还有下载或安装任务在进行，完成后再清理".into());
    }
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || crate::cleanup::clean(&cfg))
        .await
        .map_err(err)
}

/// 统计游戏目录与启动器数据目录的磁盘占用（按实例与内容类型拆分）。
#[tauri::command]
pub async fn disk_usage(state: State<'_, AppState>) -> CmdResult<crate::diskusage::DiskUsage> {
    let cfg = state.config.lock().unwrap().clone();
    // 遍历所有版本的目录与共享目录，大目录耗时明显，放阻塞线程
    tokio::task::spawn_blocking(move || crate::diskusage::scan(&cfg))
        .await
        .map_err(err)
}

#[tauri::command]
pub fn app_version() -> String {
    appupdate::CURRENT_VERSION.to_string()
}

/// 便携版会把配置、账号、实例索引放在 exe 同目录的 data 下。
#[tauri::command]
pub fn app_portable() -> bool {
    config::is_portable()
}

/// 读取 PCL 目录里的设置并返回预览，不写入任何内容。
#[tauri::command]
pub async fn pcl_import_preview(path: String) -> CmdResult<pclimport::PclPreview> {
    // 会遍历所有游戏文件夹统计版本与隔离，放阻塞线程池避免卡界面
    tokio::task::spawn_blocking(move || pclimport::inspect(&path))
        .await
        .map_err(err)?
        .map_err(err)
}

/// 应用 PCL 设置；只覆盖确实读到的字段。
#[tauri::command]
pub async fn pcl_import_apply(
    state: State<'_, AppState>,
    path: String,
) -> CmdResult<Config> {
    let current = state.config.lock().unwrap().clone();
    let next = tokio::task::spawn_blocking(move || {
        let mut next = current;
        pclimport::apply(&mut next, &path).map(|_| next)
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    config::save(&next).map_err(err)?;
    *state.config.lock().unwrap() = next.clone();
    Ok(next)
}

/// 读取 HMCL 目录里的设置并返回预览，不写入任何内容。
#[tauri::command]
pub async fn hmcl_import_preview(path: String) -> CmdResult<hmclimport::HmclPreview> {
    // 会遍历每个游戏目录判断隔离，放阻塞线程池避免卡界面
    tokio::task::spawn_blocking(move || hmclimport::inspect(&path))
        .await
        .map_err(err)?
        .map_err(err)
}

/// 把导入流程对配置的改动合并到最新配置：只覆盖导入实际改过的顶层字段，
/// 避免耗时扫描期间设置页保存的其它修改被旧快照整体覆盖。
fn merge_changed_config(
    before: &Config,
    changed: &Config,
    latest: &mut Config,
) -> anyhow::Result<()> {
    let before_value = serde_json::to_value(before)?;
    let changed_value = serde_json::to_value(changed)?;
    let mut merged = serde_json::to_value(&*latest)?;
    if let (Some(before_obj), Some(changed_obj), Some(merged_obj)) = (
        before_value.as_object(),
        changed_value.as_object(),
        merged.as_object_mut(),
    ) {
        for (key, value) in changed_obj {
            if before_obj.get(key) != Some(value) {
                merged_obj.insert(key.clone(), value.clone());
            }
        }
    }
    *latest = serde_json::from_value(merged)?;
    Ok(())
}

/// 应用 HMCL 设置；只覆盖确实读到的字段。
#[tauri::command]
pub async fn hmcl_import_apply(
    state: State<'_, AppState>,
    path: String,
) -> CmdResult<Config> {
    let before = state.config.lock().unwrap().clone();
    let snapshot = before.clone();
    let changed = tokio::task::spawn_blocking(move || {
        let mut next = snapshot;
        hmclimport::apply(&mut next, &path).map(|_| next)
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    let next = {
        let mut current = state.config.lock().unwrap();
        merge_changed_config(&before, &changed, &mut current).map_err(err)?;
        current.sync_game_dirs();
        config::save(&current).map_err(err)?;
        current.clone()
    };
    Ok(next)
}

/// CurseForge / Prism 默认迁移目录（只返回本机存在的路径）
#[tauri::command]
pub fn launcher_import_default(kind: String) -> Option<String> {
    launcherimport::default_path(&kind)
}

/// 只读预览其他启动器（CurseForge / Prism / MultiMC）的实例列表
#[tauri::command]
pub async fn launcher_import_preview(
    kind: String,
    path: String,
) -> CmdResult<launcherimport::LauncherImportPreview> {
    tokio::task::spawn_blocking(move || launcherimport::inspect(&kind, &path))
        .await
        .map_err(err)?
        .map_err(err)
}

/// 接管用户勾选的实例：只登记 game_dirs 与缺失的实例元数据
#[tauri::command]
pub async fn launcher_import_apply(
    state: State<'_, AppState>,
    kind: String,
    path: String,
    selected: Vec<String>,
) -> CmdResult<LauncherImportApplied> {
    let before = state.config.lock().unwrap().clone();
    let snapshot = before.clone();
    let (changed, mut outcome) = tokio::task::spawn_blocking(move || {
        let mut next = snapshot;
        let outcome = launcherimport::apply(&mut next, &kind, &path, &selected)?;
        Ok::<_, anyhow::Error>((next, outcome))
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    // 只把本次新登记的目录合并进最新配置，避免覆盖扫描期间设置页保存的其它修改
    let next = {
        let mut current = state.config.lock().unwrap();
        for entry in &changed.game_dirs {
            let existed = before
                .game_dirs
                .iter()
                .any(|old| old.path.eq_ignore_ascii_case(&entry.path));
            if !existed {
                current.add_dir(&entry.path);
            }
        }
        current.sync_game_dirs();
        config::save(&current).map_err(err)?;
        current.clone()
    };
    // 配置已成功落盘，再写实例元数据；失败项从 applied 挪到 skipped 并记录原因
    for (name, message) in launcherimport::commit_meta(&next, &outcome.pending_meta) {
        outcome.preview.findings.push(message);
        outcome.applied.retain(|item| item != &name);
        if !outcome.skipped.iter().any(|item| item.starts_with(&format!("{name}："))) {
            outcome.skipped.push(format!("{name}：实例元数据写入失败"));
        }
    }
    Ok(LauncherImportApplied {
        config: next,
        preview: outcome.preview,
        applied: outcome.applied,
        skipped: outcome.skipped,
    })
}

#[derive(serde::Serialize)]
pub struct LauncherImportApplied {
    pub config: Config,
    pub preview: launcherimport::LauncherImportPreview,
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
}

#[tauri::command]
pub async fn update_check(url: String) -> CmdResult<appupdate::UpdateInfo> {
    appupdate::check(&url).await.map_err(err)
}

#[tauri::command]
pub async fn update_download(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    version: String,
    sha256: Option<String>,
    job_id: Option<String>,
) -> CmdResult<String> {
    let progress = begin_job(&state, job_id, "update", "准备下载启动器更新…");
    let result = appupdate::download(
        &app,
        &url,
        &version,
        sha256.as_deref(),
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    result
        .map(|path| path.to_string_lossy().to_string())
        .map_err(err)
}

#[tauri::command]
pub fn update_install(app: AppHandle, path: String, sha256: Option<String>) -> CmdResult<()> {
    appupdate::install(&app, &path, sha256.as_deref()).map_err(err)
}

/// 便携版原地更新：解压、替换自身、重启。
#[tauri::command]
pub fn portable_update_install(
    app: AppHandle,
    path: String,
    sha256: Option<String>,
) -> CmdResult<()> {
    appupdate::portable_install(&app, &path, sha256.as_deref()).map_err(err)
}

#[derive(serde::Serialize)]
pub struct GameDirsView {
    pub dirs: Vec<config::GameDirEntry>,
    pub active: String,
    pub official: String,
}

#[tauri::command]
pub fn game_dirs(state: State<'_, AppState>) -> GameDirsView {
    let cfg = state.config.lock().unwrap().clone();
    GameDirsView {
        dirs: cfg.game_dirs.clone(),
        active: cfg.game_dir.clone(),
        official: config::default_game_dir().to_string_lossy().to_string(),
    }
}

/// 每个游戏目录下的版本数量；只数文件存在与否，不解析清单。
#[tauri::command]
pub fn game_dir_version_counts(
    state: State<'_, AppState>,
) -> std::collections::HashMap<String, u32> {
    let cfg = state.config.lock().unwrap().clone();
    let mut result = std::collections::HashMap::new();
    for entry in &cfg.game_dirs {
        let versions = std::path::Path::new(&entry.path).join("versions");
        let mut count = 0u32;
        if let Ok(items) = std::fs::read_dir(&versions) {
            for item in items.flatten() {
                if !item.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let id = item.file_name().to_string_lossy().to_string();
                if item.path().join(format!("{id}.json")).exists() {
                    count += 1;
                }
            }
        }
        result.insert(entry.path.clone(), count);
    }
    result
}

/// 添加或切换目录；path 会先创建再写入配置。
#[tauri::command]
pub fn add_game_dir(state: State<'_, AppState>, path: String) -> CmdResult<Config> {
    let path = path.trim().to_string();
    if path.is_empty() {
        return Err("目录不能为空".into());
    }
    let mut cfg = state.config.lock().unwrap().clone();
    std::fs::create_dir_all(&path).map_err(err)?;
    cfg.set_active_dir(&path);
    config::save(&cfg).map_err(err)?;
    *state.config.lock().unwrap() = cfg.clone();
    Ok(cfg)
}

#[tauri::command]
pub fn switch_game_dir(state: State<'_, AppState>, path: String) -> CmdResult<Config> {
    let mut cfg = state.config.lock().unwrap().clone();
    let exists = cfg
        .game_dirs
        .iter()
        .any(|entry| entry.path.eq_ignore_ascii_case(&path));
    if !exists {
        return Err("目录不在列表中".into());
    }
    cfg.set_active_dir(&path);
    config::save(&cfg).map_err(err)?;
    *state.config.lock().unwrap() = cfg.clone();
    Ok(cfg)
}

#[tauri::command]
pub fn remove_game_dir(state: State<'_, AppState>, path: String) -> CmdResult<Config> {
    let mut cfg = state.config.lock().unwrap().clone();
    cfg.game_dirs
        .retain(|entry| !entry.path.eq_ignore_ascii_case(&path));
    if cfg.game_dirs.is_empty() {
        return Err("至少保留一个游戏目录".into());
    }
    if cfg.game_dir.eq_ignore_ascii_case(&path) {
        let next = cfg.game_dirs[0].path.clone();
        cfg.set_active_dir(&next);
    }
    cfg.sync_game_dirs();
    config::save(&cfg).map_err(err)?;
    *state.config.lock().unwrap() = cfg.clone();
    Ok(cfg)
}

#[tauri::command]
pub async fn fetch_versions(
    state: State<'_, AppState>,
    force: bool,
) -> CmdResult<Vec<VersionSummary>> {
    let cfg = state.config.lock().unwrap().clone();
    let manifest = if !force {
        state.manifest.lock().unwrap().clone()
    } else {
        None
    };
    let manifest = match manifest {
        Some(m) => m,
        None => {
            let m = install::fetch_manifest(&state.client, cfg.use_mirror())
                .await
                .map_err(err)?;
            *state.manifest.lock().unwrap() = Some(m.clone());
            m
        }
    };
    let installed: std::collections::HashSet<String> =
        install::list_installed(&cfg).into_iter().map(|v| v.id).collect();
    Ok(manifest
        .versions
        .into_iter()
        .map(|v| VersionSummary {
            installed: installed.contains(&v.id),
            id: v.id,
            kind: v.kind,
            release_time: v.release_time,
        })
        .collect())
}

#[tauri::command]
pub fn installed_versions(state: State<'_, AppState>) -> Vec<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    install::list_installed(&cfg)
}

#[tauri::command]
pub async fn install_version(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", format!("准备安装 {version_id}…"));
    download::reset_failed_batch(&progress.job);

    let result = install::install_version(&app, &state.client, &cfg, &version_id, progress.clone())
        .await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(version) => {
            // 用户主动安装原版 = 想要一个独立版本：解除它与其他实例的合并关系，
            // 否则它仍会被当作依赖隐藏，删除加载器时还会被一起带走
            let _ = instance::release_owned(&cfg, &version.id);
            *state.config.lock().unwrap() = {
                let mut c = cfg;
                c.selected_version = Some(version_id);
                let _ = config::save(&c);
                c
            };
            Ok(version)
        }
        Err(e) => Err(err(e)),
    }
}

#[tauri::command]
pub async fn loader_options(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<LoaderOption>> {
    let cfg = state.config.lock().unwrap().clone();
    Ok(install::loader_options(&state.client, &cfg, &version_id).await)
}

#[tauri::command]
pub async fn loader_versions(
    state: State<'_, AppState>,
    version_id: String,
    loader: String,
) -> CmdResult<Vec<install::LoaderVersion>> {
    let cfg = state.config.lock().unwrap().clone();
    install::loader_versions(&state.client, &cfg, &version_id, &loader)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn install_loader(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    loader: String,
    loader_version: Option<String>,
    job_id: Option<String>,
    merge: Option<bool>,
) -> CmdResult<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", format!("准备安装 {loader}…"));
    download::reset_failed_batch(&progress.job);

    let result = install::install_loader(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &loader,
        loader_version.as_deref(),
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(mut version) => {
            // 默认合并成自包含版本并删除没人引用的原版条目，避免版本库里同时出现
            // 原版和加载器两个条目；只有明确传 merge=false（如保留已有原版）才保留
            let keep_parent = !merge.unwrap_or(true);
            if let Err(detail) = materialize_loader_version(&cfg, &version.id, keep_parent).await {
                version.warning = Some(format!(
                    "加载器已安装，但未能整理为独立版本：{detail}；该版本仍依赖原版目录"
                ));
            }
            let mut current = cfg;
            current.selected_version = Some(version.id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(version)
        }
        Err(e) => Err(err(e)),
    }
}

/// 把加载器版本展开成自包含清单。失败时保留原来的继承结构，
/// 由调用方把错误作为 warning 返回给前端，避免任务显示成功却没有真正独立。
async fn materialize_loader_version(
    cfg: &Config,
    version_id: &str,
    keep_parent: bool,
) -> Result<(), String> {
    let merge_cfg = cfg.clone();
    let merge_id = version_id.to_string();
    match tokio::task::spawn_blocking(move || {
        if keep_parent {
            install::make_self_contained_keeping_parent(&merge_cfg, &merge_id)
        } else {
            install::make_self_contained(&merge_cfg, &merge_id)
        }
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("{error:#}")),
        Err(error) => Err(error.to_string()),
    }
}

#[tauri::command]
pub async fn install_profile_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    version_id: Option<String>,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备安装自定义版本…");
    download::reset_failed_batch(&progress.job);

    let result = async {
        let detail = profile::read_version_json(std::path::Path::new(&path))?;
        let id = version_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| detail.id.clone());
        let loader = install::loader_of_profile(detail.main_class.as_deref(), |prefix| {
            detail
                .libraries
                .iter()
                .any(|lib| lib.name.to_ascii_lowercase().starts_with(prefix))
        });
        // 游戏版本留空，由 context_from 按 clientVersion / 库坐标 / assets 推断
        let meta = crate::models::DoclMeta {
            game_version: String::new(),
            loader,
            source: Some("profile".into()),
        };
        profile::install_profile(
            &app,
            &state.client,
            &cfg,
            &id,
            &detail,
            &meta,
            progress.clone(),
        )
        .await
    }
    .await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(version) => {
            let mut current = cfg;
            current.selected_version = Some(version.id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(version)
        }
        Err(e) => Err(err(e)),
    }
}

#[tauri::command]
pub async fn reinstall_loader(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备重装加载器…");
    download::reset_failed_batch(&progress.job);

    let result =
        install::reinstall_loader(&app, &state.client, &cfg, &version_id, progress.clone()).await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(mut version) => {
            // 重装加载器时顺手转成自包含版本，同时保留可能仍在用的原版目录
            if let Err(detail) = materialize_loader_version(&cfg, &version.id, true).await {
                version.warning = Some(format!(
                    "加载器已重装，但未能整理为独立版本：{detail}；该版本仍依赖原版目录"
                ));
            }
            let mut current = cfg;
            current.selected_version = Some(version.id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(version)
        }
        Err(e) => Err(err(e)),
    }
}

#[tauri::command]
pub async fn update_game_version(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    game_version: String,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    if launch::session_active() {
        return Err(err("请先关闭游戏，再更新 Minecraft 版本"));
    }
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(
        &state,
        job_id,
        "install",
        format!("准备升级到 {game_version}…"),
    );
    download::reset_failed_batch(&progress.job);
    let result = install::update_game_version(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &game_version,
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub async fn remove_loader(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    if launch::session_active() {
        return Err(err("请先关闭游戏，再移除加载器"));
    }
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备移除加载器…".to_string());
    download::reset_failed_batch(&progress.job);
    let result =
        install::remove_loader(&app, &state.client, &cfg, &version_id, progress.clone()).await;
    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub async fn update_loader(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    loader_version: Option<String>,
    job_id: Option<String>,
) -> CmdResult<InstalledVersion> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备更新加载器…".to_string());
    download::reset_failed_batch(&progress.job);

    let result = install::update_loader(
        &app,
        &state.client,
        &cfg,
        &version_id,
        loader_version.as_deref(),
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);
    match result {
        Ok(mut version) => {
            if let Err(detail) = materialize_loader_version(&cfg, &version.id, true).await {
                version.warning = Some(format!(
                    "加载器已更新，但未能整理为独立版本：{detail}；该版本仍依赖原版目录"
                ));
            }
            Ok(version)
        }
        Err(e) => Err(err(e)),
    }
}

/// 取消任务；不传 id 时取消全部（兼容旧调用）
#[tauri::command]
pub fn cancel_install(state: State<'_, AppState>, job_id: Option<String>) {
    let targets = match job_id {
        Some(job) => state.job(&job).into_iter().collect(),
        None => state.active_jobs(),
    };
    for progress in targets {
        progress.cancel.store(true, Ordering::Relaxed);
        progress.resume();
        progress.active.store(false, Ordering::Relaxed);
    }
}

#[tauri::command]
pub fn pause_job(state: State<'_, AppState>, job_id: String) -> CmdResult<()> {
    match state.job(&job_id) {
        Some(progress) => {
            progress.pause();
            Ok(())
        }
        None => Err("任务不存在或已结束".into()),
    }
}

#[tauri::command]
pub fn resume_job(state: State<'_, AppState>, job_id: String) -> CmdResult<()> {
    match state.job(&job_id) {
        Some(progress) => {
            progress.resume();
            Ok(())
        }
        None => Err("任务不存在或已结束".into()),
    }
}

#[tauri::command]
pub fn active_jobs(state: State<'_, AppState>) -> Vec<String> {
    state.active_jobs().into_iter().map(|job| job.job.clone()).collect()
}

fn remove_version_files(cfg: &Config, version_id: &str) {
    let dir = install::resolve_version_dir(cfg, version_id);
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = instance::remove(cfg, version_id);
}

/// 删除实例并递归清理它占有的父版本（加载器合并进来的原版、整合包导入时的父版本）。
/// 还有其他版本在继承的父版本会保留，共享原版不会被误删。
fn delete_version_tree(cfg: &Config, version_id: &str, removed: &mut Vec<String>) {
    // 元数据会随版本目录一起删掉，先读出来
    let stored = instance::get(cfg, version_id);
    remove_version_files(cfg, version_id);
    removed.push(version_id.to_string());

    for parent in instance::owned_dependencies(version_id, &stored) {
        if removed.iter().any(|id| id == &parent) || !install::is_installed(cfg, &parent) {
            continue;
        }
        if install::is_referenced(cfg, &parent, removed) {
            continue;
        }
        delete_version_tree(cfg, &parent, removed);
    }
}

#[tauri::command]
pub fn delete_version(state: State<'_, AppState>, version_id: String) -> CmdResult<Vec<String>> {
    let cfg = state.config.lock().unwrap().clone();
    // 仍被其他版本继承时不能直接删版本文件，否则依赖它的加载器会断链
    if install::is_referenced(&cfg, &version_id, &[]) {
        return Err(format!("{version_id} 仍被其他版本继承，请先删除依赖它的版本"));
    }
    let mut removed = Vec::new();
    delete_version_tree(&cfg, &version_id, &mut removed);
    Ok(removed)
}

/// 重命名 / 复制实例前的安全检查：运行中的游戏、该实例的服务端或活跃任务都会占用文件。
fn ensure_instance_idle(state: &AppState, version_id: &str, action: &str) -> CmdResult<()> {
    if launch::session_active() {
        return Err(format!("游戏正在运行，请先退出后再{action}"));
    }
    if let Some(server) = server::status() {
        if server.version_id == version_id {
            return Err(format!("该实例的服务端正在运行，请先停止后再{action}"));
        }
    }
    if !state.active_jobs().is_empty() {
        return Err(format!("有下载或安装任务正在进行，请先等待完成或取消后再{action}"));
    }
    Ok(())
}

#[tauri::command]
pub fn instance_rename(
    state: State<'_, AppState>,
    version_id: String,
    new_id: String,
) -> CmdResult<InstanceInfo> {
    ensure_instance_idle(&state, &version_id, "重命名")?;
    let cfg = state.config.lock().unwrap().clone();
    let info = instance::rename_instance(&cfg, &version_id, &new_id).map_err(err)?;
    // 当前选中版本跟着改名，否则重启后仍指向旧 ID。
    // 此时实例已改名成功，配置落盘失败不能把整个操作报成失败，保留内存状态并记录日志。
    let mut save_error: Option<String> = None;
    {
        let mut current = state.config.lock().unwrap();
        if current.selected_version.as_deref() == Some(version_id.as_str()) {
            current.selected_version = Some(info.id.clone());
            if let Err(error) = config::save(&current) {
                save_error = Some(error.to_string());
            }
        }
    }
    if let Some(message) = save_error {
        eprintln!("重命名实例后保存配置失败（已保留内存状态）：{message}");
    }
    Ok(info)
}

#[tauri::command]
pub async fn instance_clone(
    state: State<'_, AppState>,
    version_id: String,
    new_id: String,
    include_saves: Option<bool>,
) -> CmdResult<InstanceInfo> {
    ensure_instance_idle(&state, &version_id, "复制")?;
    let cfg = state.config.lock().unwrap().clone();
    let include_saves = include_saves.unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        instance::clone_instance(&cfg, &version_id, &new_id, include_saves)
    })
    .await
    .map_err(|error| format!("复制实例失败：{error}"))?
    .map_err(err)
}

#[tauri::command]
pub fn instance_info(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<InstanceInfo> {
    let cfg = state.config.lock().unwrap().clone();
    instance::info(&cfg, &version_id).map_err(err)
}

#[tauri::command]
pub fn instance_metas(
    state: State<'_, AppState>,
) -> std::collections::HashMap<String, InstanceMeta> {
    let cfg = state.config.lock().unwrap().clone();
    instance::all(&cfg)
}

#[tauri::command]
pub fn instance_save_meta(
    state: State<'_, AppState>,
    version_id: String,
    mut meta: InstanceMeta,
) -> CmdResult<InstanceInfo> {
    let cfg = state.config.lock().unwrap().clone();
    let existing = instance::get(&cfg, &version_id);
    instance::preserve_managed(&mut meta, &existing);
    instance::save(&cfg, &version_id, &meta).map_err(err)?;
    instance::info(&cfg, &version_id).map_err(err)
}

#[tauri::command]
pub fn instance_set_icon(
    state: State<'_, AppState>,
    version_id: String,
    icon: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::set_icon(&cfg, &version_id, &icon).map_err(err)
}

#[tauri::command]
pub fn instance_set_icon_image(
    state: State<'_, AppState>,
    version_id: String,
    source: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    instance::set_icon_image(&cfg, &version_id, &source).map_err(err)
}

#[tauri::command]
pub fn instance_icon_image(
    state: State<'_, AppState>,
    version_id: String,
) -> Option<String> {
    let cfg = state.config.lock().unwrap().clone();
    instance::icon_image(&cfg, &version_id)
}

#[tauri::command]
pub fn instance_files(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
) -> CmdResult<Vec<InstanceFile>> {
    let cfg = state.config.lock().unwrap().clone();
    instance::list_files(&cfg, &version_id, &kind).map_err(err)
}

#[tauri::command]
pub fn instance_toggle_file(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::toggle_file(&cfg, &version_id, &kind, &name).map_err(err)
}

#[tauri::command]
pub fn instance_delete_file(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::delete_file(&cfg, &version_id, &kind, &name).map_err(err)
}

#[tauri::command]
pub fn instance_thumb(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    name: String,
) -> CmdResult<Option<String>> {
    let cfg = state.config.lock().unwrap().clone();
    instance::thumb(&cfg, &version_id, &kind, &name).map_err(err)
}

/// 识别实例里已安装模组的来源（图标 + 项目链接），识别不到的不返回。
#[tauri::command]
pub async fn instance_mod_meta(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<modmeta::ModMeta>> {
    let cfg = state.config.lock().unwrap().clone();
    modmeta::lookup(&state.client, &cfg, &version_id)
        .await
        .map_err(err)
}

#[tauri::command]
pub fn instance_open_content(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::open_content(&cfg, &version_id, &kind, &name).map_err(err)
}

/// 列出实例 config 目录下的可编辑文本文件。
#[tauri::command]
pub fn instance_config_tree(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<instance::ConfigEntry>> {
    let cfg = state.config.lock().unwrap().clone();
    instance::config_tree(&cfg, &version_id).map_err(err)
}

#[tauri::command]
pub fn instance_read_text(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<instance::ConfigText> {
    let cfg = state.config.lock().unwrap().clone();
    instance::read_config_text(&cfg, &version_id, &path).map_err(err)
}

#[tauri::command]
pub fn instance_write_text(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
    content: String,
    encoding: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::write_config_text(&cfg, &version_id, &path, &content, &encoding).map_err(err)
}

#[tauri::command]
pub fn instance_config_backups(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<Vec<instance::ConfigBackup>> {
    let cfg = state.config.lock().unwrap().clone();
    instance::config_backups(&cfg, &version_id, &path).map_err(err)
}

#[tauri::command]
pub fn instance_restore_config_backup(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
    backup: String,
) -> CmdResult<instance::ConfigText> {
    let cfg = state.config.lock().unwrap().clone();
    instance::config_restore_backup(&cfg, &version_id, &path, &backup).map_err(err)
}

#[tauri::command]
pub fn instance_delete_config_backup(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
    backup: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    instance::config_delete_backup(&cfg, &version_id, &path, &backup).map_err(err)
}

#[tauri::command]
pub fn instance_import_files(
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    paths: Vec<String>,
) -> CmdResult<u32> {
    let cfg = state.config.lock().unwrap().clone();
    instance::import_paths(&cfg, &version_id, &kind, &paths).map_err(err)
}

/// 投影目录列表：带 litematic 元数据，subdir 为空表示根目录。
#[tauri::command]
pub async fn schematics_list(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
) -> CmdResult<Vec<schematics::SchematicEntry>> {
    let cfg = state.config.lock().unwrap().clone();
    // 解析 litematic 需要读文件，放到阻塞线程池
    tokio::task::spawn_blocking(move || schematics::list(&cfg, &version_id, &subdir))
        .await
        .map_err(|e| format!("读取投影列表失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub fn schematics_mkdir(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    schematics::create_folder(&cfg, &version_id, &subdir, &name).map_err(err)
}

#[tauri::command]
pub fn schematics_rename(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
    new_name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    schematics::rename(&cfg, &version_id, &subdir, &name, &new_name).map_err(err)
}

#[tauri::command]
pub fn schematics_move(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    names: Vec<String>,
    target: String,
) -> CmdResult<u32> {
    let cfg = state.config.lock().unwrap().clone();
    schematics::move_entries(&cfg, &version_id, &subdir, &names, &target).map_err(err)
}

#[tauri::command]
pub fn schematics_delete(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    schematics::delete(&cfg, &version_id, &subdir, &name).map_err(err)
}

#[tauri::command]
pub async fn schematics_import(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    paths: Vec<String>,
) -> CmdResult<u32> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::import(&cfg, &version_id, &subdir, &paths))
        .await
        .map_err(|e| format!("导入投影失败：{e}"))?
        .map_err(err)
}

/// litematic 内嵌预览图，返回 data URL。
#[tauri::command]
pub async fn schematics_preview(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
) -> CmdResult<Option<String>> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::preview(&cfg, &version_id, &subdir, &name))
        .await
        .map_err(|e| format!("读取投影预览失败：{e}"))?
        .map_err(err)
}

/// 投影材料清单。
#[tauri::command]
pub async fn schematics_materials(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
) -> CmdResult<schematics::SchematicMaterials> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::materials(&cfg, &version_id, &subdir, &name))
        .await
        .map_err(|e| format!("读取投影材料失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn schematics_export_materials(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
    target: String,
) -> CmdResult<u32> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        schematics::export_materials(&cfg, &version_id, &subdir, &name, &target)
    })
    .await
    .map_err(|e| format!("导出材料清单失败：{e}"))?
    .map_err(err)
}

/// 3D 预览场景：抽稀并剔除内部方块后的方块列表。
#[tauri::command]
pub async fn schematics_scene(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
    name: String,
) -> CmdResult<schematics::SchematicScene> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::scene(&cfg, &version_id, &subdir, &name))
        .await
        .map_err(|e| format!("生成 3D 预览失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn schematics_duplicates(
    state: State<'_, AppState>,
    version_id: String,
    subdir: String,
) -> CmdResult<Vec<schematics::DuplicateGroup>> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::duplicates(&cfg, &version_id, &subdir))
        .await
        .map_err(|e| format!("检查重复投影失败：{e}"))?
        .map_err(err)
}

/// 投影 Mod 的本地版本检测，不联网。
/// 解析一批方块的贴图与材料图标（读取客户端 jar 与 Mod jar 里的模型 / 贴图）。
#[tauri::command]
pub async fn schematics_textures(
    state: State<'_, AppState>,
    version_id: String,
    names: Vec<String>,
) -> CmdResult<Vec<crate::blocktextures::BlockTexture>> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        crate::blocktextures::resolve_textures(&cfg, &version_id, &names)
    })
    .await
    .map_err(|e| format!("读取方块贴图失败：{e}"))?
    .map_err(err)
}

#[tauri::command]
pub async fn instance_projection_status(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<schematics::ProjectionModStatus> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || schematics::projection_mod_status(&cfg, &version_id))
        .await
        .map_err(|e| format!("读取投影 Mod 状态失败：{e}"))?
        .map_err(err)
}

/// 一键安装 Litematica + MaLiLib，走现有 Modrinth / CurseForge 通道。
#[tauri::command]
pub async fn instance_install_projection_mods(    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    job_id: Option<String>,
) -> CmdResult<Vec<String>> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "正在安装投影 Mod…");
    let result = schematics::install_projection_mods(
        &app,
        &state.client,
        &cfg,
        &version_id,
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub fn drop_inspect(paths: Vec<String>) -> Vec<crate::dropzone::DroppedItem> {
    crate::dropzone::inspect(&paths)
}

#[tauri::command]
pub async fn instance_import_mods(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    paths: Vec<String>,
    job_id: Option<String>,
) -> CmdResult<crate::moddeps::ModImportOutcome> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "正在导入模组…");

    let result = async {
        let imported = instance::import_paths(&cfg, &version_id, "mods", &paths)?;
        let mut report = crate::moddeps::DependencyReport::default();
        for path in &paths {
            let jar = std::path::Path::new(path);
            if !jar.is_file() || !path.to_lowercase().ends_with(".jar") {
                continue;
            }
            let part = crate::moddeps::install_missing(
                &app,
                &state.client,
                &cfg,
                &version_id,
                jar,
                progress.clone(),
            )
            .await;
            report.installed.extend(part.installed);
            report.failed.extend(part.failed);
            report.unresolved.extend(part.unresolved);
        }
        Ok::<_, anyhow::Error>(crate::moddeps::ModImportOutcome {
            imported,
            dependencies: report,
        })
    }
    .await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

#[tauri::command]
pub fn instance_paths(
    state: State<'_, AppState>,
    version_id: String,
) -> InstancePaths {
    let cfg = state.config.lock().unwrap().clone();
    instance::paths(&cfg, &version_id)
}

#[tauri::command]
pub fn instance_worlds(state: State<'_, AppState>, version_id: String) -> Vec<WorldSummary> {
    let cfg = state.config.lock().unwrap().clone();
    instance::worlds(&cfg, &version_id)
}

#[tauri::command]
pub fn instance_world_seed(
    state: State<'_, AppState>,
    version_id: String,
    folder: String,
) -> CmdResult<WorldSeed> {
    let cfg = state.config.lock().unwrap().clone();
    instance::world_seed(&cfg, &version_id, &folder).map_err(err)
}

#[tauri::command]
pub fn instance_backups(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<saves::WorldBackup>> {
    let cfg = state.config.lock().unwrap().clone();
    saves::list_backups(&cfg, &version_id).map_err(err)
}

#[tauri::command]
pub fn instance_backups_dir(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    saves::backups_dir(&cfg, &version_id)
        .map(|path| path.to_string_lossy().to_string())
        .map_err(err)
}

#[tauri::command]
pub async fn instance_backup_world(
    state: State<'_, AppState>,
    version_id: String,
    folder: String,
) -> CmdResult<saves::WorldBackup> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || saves::backup_world(&cfg, &version_id, &folder))
        .await
        .map_err(|error| format!("备份存档失败：{error}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn instance_restore_backup(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || saves::restore_backup(&cfg, &version_id, &path))
        .await
        .map_err(|error| format!("还原存档失败：{error}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn instance_import_world(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || saves::import_world(&cfg, &version_id, &path))
        .await
        .map_err(|error| format!("导入存档失败：{error}"))?
        .map_err(err)
}

#[tauri::command]
pub fn instance_delete_backup(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    saves::delete_backup(&cfg, &version_id, &path).map_err(err)
}

#[tauri::command]
pub fn instance_world_settings(
    state: State<'_, AppState>,
    version_id: String,
    folder: String,
) -> CmdResult<world_edit::WorldSettingsView> {
    let cfg = state.config.lock().unwrap().clone();
    world_edit::read_settings(&cfg, &version_id, &folder).map_err(err)
}

#[tauri::command]
pub async fn instance_save_world_settings(
    state: State<'_, AppState>,
    version_id: String,
    folder: String,
    patch: world_edit::WorldSettingsPatch,
) -> CmdResult<world_edit::WorldSettingsView> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        world_edit::save_settings(&cfg, &version_id, &folder, patch)
    })
    .await
    .map_err(|error| format!("保存世界设置失败：{error}"))?
    .map_err(err)
}

#[tauri::command]
pub async fn instance_game_rule_lang(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<std::collections::HashMap<String, lang::RuleLang>> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || lang::game_rule_translations(&cfg, &version_id))
        .await
        .map_err(|error| format!("读取语言文件失败：{error}"))
}

#[tauri::command]
pub async fn crash_analyze(
    state: State<'_, AppState>,
    version_id: String,
    exit_code: Option<i32>,
) -> CmdResult<crash::CrashReport> {
    let cfg = state.config.lock().unwrap().clone();
    // 会扫描 mods 目录、读大日志并检测 Java，放到阻塞线程池避免卡界面
    tokio::task::spawn_blocking(move || crash::analyze(&cfg, &version_id, exit_code))
        .await
        .map_err(|error| format!("分析崩溃日志失败：{error}"))?
        .map_err(err)
}

/// 导出崩溃报告 ZIP（分析结果 + 相关日志 + 实例信息，凭据行已隐藏）。
#[tauri::command]
pub async fn crash_export(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || crash::export(&cfg, &version_id))
        .await
        .map_err(|error| format!("导出崩溃报告失败：{error}"))?
        .map_err(err)
}

/// 当前崩溃规则的来源与条数。
#[tauri::command]
pub fn crash_rule_status() -> crash::RuleStatus {
    crash::rules_status()
}

/// 回滚到上一版崩溃规则。
#[tauri::command]
pub fn crash_rule_rollback() -> CmdResult<usize> {
    crash::rollback_rules().map_err(err)
}

/// 导出误报反馈 JSON（被标记的规则 + 实例上下文）。
#[tauri::command]
pub async fn crash_export_feedback(
    state: State<'_, AppState>,
    version_id: String,
    rule_ids: Vec<String>,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || crash::export_feedback(&cfg, &version_id, &rule_ids))
        .await
        .map_err(|error| format!("导出误报反馈失败：{error}"))?
        .map_err(err)
}

/// 撤销快照之后新增的 Mod：移到 mods-disabled，返回被移走的文件名。
#[tauri::command]
pub async fn crash_undo_added_mods(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<String>> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || {
        let game_dir = instance::game_dir(&cfg, &version_id);
        crash::undo_added_mods(&version_id, &game_dir)
    })
    .await
    .map_err(|error| format!("撤销新增 Mod 失败：{error}"))?
    .map_err(err)
}

/// 上传脱敏后的崩溃日志到 mclo.gs，返回分享链接。
#[tauri::command]
pub async fn crash_share(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    let report = {
        let cfg = cfg.clone();
        let version_id = version_id.clone();
        tokio::task::spawn_blocking(move || crash::analyze(&cfg, &version_id, None))
            .await
            .map_err(|error| format!("分析崩溃日志失败：{error}"))?
            .map_err(err)?
    };
    crash::share(&crate::http::client(), &cfg, &version_id, &report)
        .await
        .map_err(err)
}

/// 进房前的 Mod / 版本一致性校验：房间广播了 mod 列表或版本时才对比。
#[derive(serde::Serialize)]
pub struct RoomModCheck {
    pub game_version: String,
    pub loader: String,
    /// 房间需要、当前实例没有的（文件名或 mod id）
    pub missing: Vec<String>,
    /// 当前实例有、房间没有列出的（仅房间给出文件名列表时统计）
    pub extra: Vec<String>,
    /// 需要提示给用户的版本/加载器不一致说明
    pub problems: Vec<String>,
}

#[tauri::command]
pub async fn room_mod_check(
    state: State<'_, AppState>,
    version_id: String,
    room_version: String,
    room_loader: String,
    room_mods: Vec<String>,
) -> CmdResult<RoomModCheck> {
    let cfg = state.config.lock().unwrap().clone();
    // 解压/读取几百个 jar 可能持续几秒，放到阻塞线程，避免卡住界面
    tokio::task::spawn_blocking(move || -> CmdResult<RoomModCheck> {
        let (game_version, loader) =
            install::instance_context(&cfg, &version_id).map_err(err)?;
        // 只读扫描，不顺手创建 mods 目录
        let dir = instance::game_dir(&cfg, &version_id).join("mods");

        let mut problems = Vec::new();
        if !room_version.trim().is_empty()
            && !room_version.trim().eq_ignore_ascii_case(&game_version)
        {
            problems.push(format!(
                "房间是 {}，当前实例是 {game_version}",
                room_version.trim()
            ));
        }
        if !room_loader.trim().is_empty() && !room_loader.trim().eq_ignore_ascii_case(&loader) {
            problems.push(format!(
                "房间使用 {}，当前实例是 {loader}",
                room_loader.trim()
            ));
        }

        let local_ids = moddeps::installed_ids(&dir);
        let mut local_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.ends_with(".jar") {
                    local_names.insert(name);
                }
            }
        }

        let mut missing = Vec::new();
        for item in &room_mods {
            let value = item.trim();
            if value.is_empty() {
                continue;
            }
            let lower = value.to_lowercase();
            let present = if lower.ends_with(".jar") {
                local_names.contains(&lower)
            } else {
                local_ids.contains(&lower)
            };
            if !present {
                missing.push(value.to_string());
            }
        }

        // 只有房间给出的全是文件名时才推断「本地多装了哪些」，
        // 否则（给的是 mod id）无法可靠反查每个 jar 的 id，容易误报
        let room_files: std::collections::HashSet<String> = room_mods
            .iter()
            .map(|item| item.trim().to_lowercase())
            .filter(|item| item.ends_with(".jar"))
            .collect();
        let extra = if !room_mods.is_empty() && room_files.len() == room_mods.len() {
            local_names
                .iter()
                .filter(|name| !room_files.contains(*name))
                .take(30)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        Ok(RoomModCheck {
            game_version,
            loader,
            missing,
            extra,
            problems,
        })
    })
    .await
    .map_err(|error| format!("进房校验失败：{error}"))?
}

#[tauri::command]
pub async fn hall_rooms(
    state: State<'_, AppState>,
) -> CmdResult<Vec<hall::HallRoom>> {
    let url = state.config.lock().unwrap().hall_url.clone();
    hall::fetch(&state.client, &url).await.map_err(err)
}

#[tauri::command]
pub async fn mod_updates(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<update::ModUpdateReport> {
    let cfg = state.config.lock().unwrap().clone();
    update::check(&state.client, &cfg, &version_id)
        .await
        .map_err(err)
}

/// 只读检查 Mod 依赖、重复与已知冲突。
#[tauri::command]
pub async fn instance_mod_check(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<crate::modcheck::ModCheckReport> {
    let cfg = state.config.lock().unwrap().clone();
    // 每个 jar 都要开 zip 读元数据，上百个 Mod 时会占住线程好几秒
    tokio::task::spawn_blocking(move || crate::modcheck::check(&cfg, &version_id))
        .await
        .map_err(|e| format!("检查依赖失败：{e}"))?
        .map_err(err)
}

/// 按缺失的 Mod ID 一键补装前置。
#[tauri::command]
pub async fn instance_install_deps(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    ids: Vec<String>,
    job_id: Option<String>,
) -> CmdResult<moddeps::DependencyReport> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "正在补装前置…");
    let report = moddeps::install_requirements(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &ids,
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    Ok(report)
}

#[tauri::command]
pub async fn mod_update_install(
    state: State<'_, AppState>,
    version_id: String,
    url: String,
    file_name: String,
    old_name: String,
    sha1: Option<String>,
    batch_id: Option<String>,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    update::install_update(
        &state.client,
        &cfg,
        &version_id,
        &url,
        &file_name,
        &old_name,
        sha1,
        batch_id,
    )
    .await
    .map_err(err)
}

/// 撤销一次批量更新：删除新文件并还原旧文件。
#[tauri::command]
pub fn mod_update_rollback(
    state: State<'_, AppState>,
    version_id: String,
    batch_id: String,
) -> CmdResult<usize> {
    let cfg = state.config.lock().unwrap().clone();
    update::rollback_updates(&cfg, &version_id, &batch_id).map_err(err)
}

#[tauri::command]
pub fn modpack_inspect(path: String) -> CmdResult<modpack::PackPreview> {
    modpack::inspect(&path).map_err(err)
}

#[tauri::command]
pub async fn mmc_inspect(path: String) -> CmdResult<crate::mmcimport::MmcPreview> {
    // 目录形态要遍历整个实例，放到阻塞线程池，避免大实例卡住界面
    tokio::task::spawn_blocking(move || crate::mmcimport::inspect(&path))
        .await
        .map_err(|error| error.to_string())?
        .map_err(err)
}

#[tauri::command]
pub fn support_state() -> crate::support::SupportPrompt {
    crate::support::prompt()
}

#[tauri::command]
pub fn support_dismiss() -> crate::support::SupportPrompt {
    crate::support::dismiss()
}

#[tauri::command]
pub fn support_confirm() -> crate::support::SupportPrompt {
    crate::support::confirm()
}

#[tauri::command]
pub async fn sponsors_list(
    state: State<'_, AppState>,
) -> CmdResult<crate::support::SponsorsView> {
    Ok(crate::support::sponsors(&state.client).await)
}

/// 反馈弹窗的内容：环境信息与可直接粘贴的 Markdown。
#[derive(serde::Serialize)]
pub struct FeedbackPrepared {
    pub context: crate::feedback::FeedbackContext,
    pub markdown: String,
}

/// 用户把崩溃规则标记为「不是这个原因」或取消标记时同步到本地规则统计
#[tauri::command]
pub fn crash_rule_ignored(
    state: State<'_, AppState>,
    rule_id: String,
    ignored: bool,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    if !cfg.crash_rule_stats {
        return Ok(());
    }
    crate::crash::mark_rule_ignored(&rule_id, ignored);
    Ok(())
}

/// 收集环境信息并生成反馈正文。Java 检测与版本扫描可能较慢，放到阻塞线程。
#[tauri::command]
pub async fn feedback_prepare(
    state: State<'_, AppState>,
    version_id: Option<String>,
    kind: Option<String>,
    log_url: Option<String>,
) -> CmdResult<FeedbackPrepared> {
    let cfg = state.config.lock().unwrap().clone();
    let kind = kind.unwrap_or_else(|| "bug-other".into());
    let context =
        tauri::async_runtime::spawn_blocking(move || crate::feedback::collect(&cfg, version_id.as_deref()))
            .await
            .map_err(|error| err(format!("生成反馈信息失败：{error}")))?;
    let markdown = crate::feedback::build_markdown(&context, &kind, log_url.as_deref());
    Ok(FeedbackPrepared { context, markdown })
}

/// 导出诊断包 zip：环境信息、实例摘要、崩溃摘要与脱敏后的日志尾部
#[tauri::command]
pub async fn diagnostic_export(
    state: State<'_, AppState>,
    version_id: Option<String>,
    target: String,
    include_log: Option<bool>,
) -> CmdResult<crate::feedback::DiagnosticExport> {
    let cfg = state.config.lock().unwrap().clone();
    let include_log = include_log.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        crate::feedback::export_diagnostic(&cfg, version_id.as_deref(), &target, include_log)
    })
    .await
    .map_err(|error| err(format!("导出诊断包失败：{error}")))?
    .map_err(err)
}

#[tauri::command]
pub async fn mmc_import(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    instance_id: Option<String>,
    instance_name: Option<String>,
    job_id: Option<String>,
) -> CmdResult<crate::mmcimport::MmcImportOutcome> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备导入 Prism 实例…");
    download::reset_failed_batch(&progress.job);

    let result = crate::mmcimport::import(
        &app,
        &state.client,
        &cfg,
        &path,
        instance_id.as_deref(),
        instance_name.as_deref(),
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(outcome) => {
            let mut current = cfg;
            current.selected_version = Some(outcome.instance_id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(outcome)
        }
        Err(error) => Err(err(error)),
    }
}

#[tauri::command]
pub async fn modpack_download(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    file_name: String,
    job_id: Option<String>,
) -> CmdResult<String> {
    let progress = begin_job(
        &state,
        job_id,
        "install",
        format!("准备下载 {file_name}…"),
    );

    let result = modpack::download(&app, &state.client, &url, &file_name, progress.clone()).await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

#[tauri::command]
pub fn modpack_temp_remove(path: String) -> CmdResult<()> {
    modpack::temp_remove(&path).map_err(err)
}

/// 解析任意 http(s) 链接：文件名、大小、是否支持 Range，不做任何下载。
#[tauri::command]
pub async fn link_probe(
    state: State<'_, AppState>,
    url: String,
    version_id: Option<String>,
    force_smart: Option<bool>,
) -> CmdResult<crate::linkdl::LinkMeta> {
    let mut cfg = state.config.lock().unwrap().clone();
    // 社区资源里的 Modrinth / CurseForge 外链需要按当前实例解析成具体文件，
    // 即使用户没在设置里开启「链接智能识别」也强制解析一次。
    if force_smart.unwrap_or(false) {
        cfg.link_smart_detect = true;
    }
    crate::linkdl::probe(
        &state.client,
        &cfg,
        version_id.as_deref(),
        &url,
    )
    .await
    .map_err(err)
}

/// 通用链接下载：单连接或多连接分块，失败自动回退。
#[tauri::command]
pub async fn link_download(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    file_name: Option<String>,
    dir: Option<String>,
    sha1: Option<String>,
    job_id: Option<String>,
    version_id: Option<String>,
) -> CmdResult<crate::linkdl::LinkResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "link", "准备下载…");

    let result = crate::linkdl::download(
        &app,
        &state.client,
        &cfg,
        version_id.as_deref(),
        &url,
        file_name.as_deref(),
        dir.as_deref(),
        sha1.as_deref(),
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);
    result.map_err(err)
}

/// BT / 磁力下载：只落盘，不自动安装。需要先在设置里启用 BT 下载。
#[tauri::command]
pub async fn torrent_download(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    dir: Option<String>,
    job_id: Option<String>,
) -> CmdResult<crate::torrent::TorrentResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "bt", "准备 BT 下载…");
    let result = crate::torrent::download(
        &app,
        &state.client,
        &cfg,
        &url,
        dir.as_deref(),
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub async fn modpack_import(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    options: modpack::ImportOptions,
    job_id: Option<String>,
) -> CmdResult<modpack::ImportResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备导入整合包…");
    download::reset_failed_batch(&progress.job);
    modpack::reset_pending_specs(&progress.job);

    let result = modpack::import(&app, &state.client, &cfg, &path, &options, progress.clone()).await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(imported) => {
            let mut current = cfg;
            current.selected_version = Some(imported.instance_id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(imported)
        }
        Err(error) => Err(err(error)),
    }
}

/// 补下某个任务没装上的文件。`failed` 是文本摘要，`failures` 带项目 ID，
/// 任务卡片据此提供逐个重试与项目页入口。
#[derive(serde::Serialize)]
pub struct RetryDownloadsView {
    failed: Vec<String>,
    failures: Vec<modpack::ImportFailure>,
}

impl RetryDownloadsView {
    fn new(failures: Vec<modpack::ImportFailure>) -> Self {
        let failed = failures
            .iter()
            .map(|item| format!("{}：{}", item.name, item.reason))
            .collect();
        Self { failed, failures }
    }
}

#[tauri::command]
pub async fn retry_failed_downloads(
    app: AppHandle,
    state: State<'_, AppState>,
    source_job: Option<String>,
    job_id: Option<String>,
) -> CmdResult<RetryDownloadsView> {
    // 失败批次按任务存放：指定了原任务就只取它那一批，避免并行时重跑到别人的文件
    let job = source_job.as_deref();
    let pending = job.and_then(modpack::take_pending_specs);
    if pending.is_none() && !download::has_failed_batch(job) {
        return Err(
            "这个任务没有可补下的失败项；如果是缺前置或清单写入失败，请用对应的“重试补前置”或重新导入"
                .to_string(),
        );
    }
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "repair", "准备重试失败文件…");

    let outcome = if let Some(pending) = pending {
        // 整合包导入可能同时留下「解析失败」（拿不到下载地址）与「下载失败」两类，
        // 一次补下要把两个池子都跑完：解析失败走重新解析，下载失败按地址重下
        let spec_failures = modpack::install_specs(
            &app,
            &state.client,
            &cfg,
            &pending.instance_id,
            &pending.specs,
            progress.clone(),
        )
        .await;
        if progress.is_cancelled() {
            // 用户取消：解析失败的记回原任务，重试按钮会带着原任务 id 再来一遍；
            // 下载批次还没取走，仍留在原任务名下
            if let Some(target) = job {
                modpack::add_pending_specs(
                    target,
                    &pending.instance_id,
                    modpack::failure_specs(&spec_failures),
                );
            }
            finish_job(&state, &app, &progress);
            return Ok(RetryDownloadsView::new(spec_failures));
        }
        // 解析失败先登记到本次补下任务：后面跑下载批次若被取消，
        // run_tasks_reporting 会把仍失败的任务自动记到本次任务，两类都不会丢
        modpack::add_pending_specs(
            &progress.job,
            &pending.instance_id,
            modpack::failure_specs(&spec_failures),
        );
        let batch = download::take_failed_batch(job);
        let batch_failures: Vec<modpack::ImportFailure> = match batch {
            Some(batch) => {
                download::run_tasks_reporting(
                    &app,
                    &state.client,
                    batch.tasks,
                    batch.concurrency,
                    batch.use_mirror,
                    progress.clone(),
                )
                .await
                .map(|outcome| {
                    outcome
                        .failed
                        .into_iter()
                        .map(|(name, reason)| modpack::ImportFailure {
                            project_id: 0,
                            file_id: 0,
                            name,
                            reason,
                        })
                        .collect()
                })
                .map_err(err)?
            }
            None => Vec::new(),
        };
        Ok(RetryDownloadsView::new(
            [spec_failures, batch_failures].concat(),
        ))
    } else {
        let batch = download::take_failed_batch(job).expect("上面已确认有失败批次");
        download::run_tasks_reporting(
            &app,
            &state.client,
            batch.tasks,
            batch.concurrency,
            batch.use_mirror,
            progress.clone(),
        )
        .await
        .map(|outcome| {
            RetryDownloadsView::new(
                outcome
                    .failed
                    .into_iter()
                    .map(|(name, reason)| modpack::ImportFailure {
                        project_id: 0,
                        file_id: 0,
                        name,
                        reason,
                    })
                    .collect(),
            )
        })
        .map_err(err)
    };

    finish_job(&state, &app, &progress);
    outcome
}

/// 单项补下整合包清单里的一个文件：任务卡片上的失败清单逐个重试用。
/// 只读不取原任务的待补记录，失败时那条记录还留在原处。
#[tauri::command]
pub async fn modpack_retry_file(
    app: AppHandle,
    state: State<'_, AppState>,
    source_job: String,
    project_id: i64,
    file_id: i64,
    job_id: Option<String>,
) -> CmdResult<RetryDownloadsView> {
    let pending = modpack::pending_specs(&source_job)
        .filter(|pending| pending.specs.contains(&(project_id, file_id)))
        .ok_or_else(|| "这个任务没有待补的文件，请用任务卡片上的「补下失败文件」".to_string())?;
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "repair", "准备重新获取下载地址…");
    let failures = modpack::install_specs(
        &app,
        &state.client,
        &cfg,
        &pending.instance_id,
        &[(project_id, file_id)],
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    if failures.is_empty() {
        modpack::remove_pending_spec(&source_job, project_id, file_id);
    }
    Ok(RetryDownloadsView::new(failures))
}

/// 重新检查并补齐某个已装模组的前置；缺前置任务的重试入口。
#[tauri::command]
pub async fn retry_content_deps(
    app: AppHandle,
    state: State<'_, AppState>,
    instance_id: String,
    path: String,
    job_id: Option<String>,
) -> CmdResult<moddeps::DependencyReport> {
    let jar = std::path::PathBuf::from(path.trim());
    if !jar.is_file() {
        return Err("模组文件不存在，请重新安装".to_string());
    }
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备检查模组前置…");
    let report = moddeps::install_missing(
        &app,
        &state.client,
        &cfg,
        &instance_id,
        &jar,
        progress.clone(),
    )
    .await;
    finish_job(&state, &app, &progress);
    Ok(report)
}

/// 本地游玩画像：各版本累计时长、启动次数与最近几次游戏
#[tauri::command]
pub fn play_stats() -> crate::stats::PlayStats {
    crate::stats::summary()
}

#[tauri::command]
pub fn modpack_export_preview(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<modpack::ExportPreview> {
    let cfg = state.config.lock().unwrap().clone();
    modpack::export_preview(&cfg, &version_id).map_err(err)
}

#[tauri::command]
pub async fn modpack_export(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    options: modpack::ExportOptions,
    job_id: Option<String>,
) -> CmdResult<modpack::ExportResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备导出整合包…");

    let result = modpack::export(&app, &state.client, &cfg, &version_id, &options, progress.clone()).await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

/// 预览「用新版整合包文件更新实例」会做哪些改动，不下载、不修改文件。
#[tauri::command]
pub async fn modpack_update_preview(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<modpack::PackUpdatePreview> {
    let cfg = state.config.lock().unwrap().clone();
    modpack::update_preview(&state.client, &cfg, &version_id, &path)
        .await
        .map_err(err)
}

/// 用新版整合包文件更新实例：只改动整合包清单里的文件，覆盖前自动备份。
#[tauri::command]
pub async fn modpack_update_apply(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    path: String,
    install_optional: Option<bool>,
    job_id: Option<String>,
) -> CmdResult<modpack::PackUpdateResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(
        &state,
        job_id,
        "modpack-update",
        format!("正在更新 {version_id}…"),
    );
    download::reset_failed_batch(&progress.job);

    let result = modpack::update_apply(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &path,
        install_optional.unwrap_or(false),
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

#[derive(serde::Serialize)]
pub struct InstanceContext {
    pub game_version: String,
    pub loader: String,
}

#[tauri::command]
pub fn instance_context(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<InstanceContext> {
    let cfg = state.config.lock().unwrap().clone();
    let (game_version, loader) =
        install::instance_context(&cfg, &version_id).map_err(err)?;
    Ok(InstanceContext {
        game_version,
        loader,
    })
}

#[tauri::command]
pub fn instance_components(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<install::InstanceComponent>> {
    let cfg = state.config.lock().unwrap().clone();
    install::instance_components(&cfg, &version_id).map_err(err)
}

#[derive(serde::Serialize)]
pub struct InstanceCheck {
    pub scanned: u32,
    pub broken: Vec<modpack::BrokenFile>,
}

/// 实例文件自检：扫描 mods / 资源包 / 光影里打不开的压缩包。
/// 磁盘 IO 可能较慢，放阻塞线程池避免卡住 UI。
#[tauri::command]
pub async fn check_instance_files(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<InstanceCheck> {
    let cfg = state.config.lock().unwrap().clone();
    let root = instance::game_dir(&cfg, &version_id);
    let (scanned, broken) = tokio::task::spawn_blocking(move || modpack::scan_broken_files(&root))
        .await
        .map_err(err)?;
    Ok(InstanceCheck { scanned, broken })
}

/// 一键自愈：修清单、补缺失文件、重解本地库、禁用重复模组。
#[tauri::command]
pub async fn repair_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    options: Option<repair::RepairOptions>,
    job_id: Option<String>,
) -> CmdResult<repair::RepairReport> {
    let options = options.unwrap_or_default();
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "repair", format!("正在检查 {version_id}…"));
    download::reset_failed_batch(&progress.job);

    let result = repair::run(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &options,
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

/// 预览一键修复会改动的具体文件，不修改任何内容。
#[tauri::command]
pub async fn repair_preview(
    state: State<'_, AppState>,
    version_id: String,
    options: Option<repair::RepairOptions>,
) -> CmdResult<repair::RepairPreview> {
    let cfg = state.config.lock().unwrap().clone();
    let options = options.unwrap_or_default();
    // 扫描 mods 里的 jar 可能较慢，放阻塞线程池避免卡住 UI
    tokio::task::spawn_blocking(move || repair::preview(&cfg, &version_id, &options))
        .await
        .map_err(err)
}

/// 还原最近一次一键修复前的备份文件。
#[tauri::command]
pub fn repair_restore(state: State<'_, AppState>, version_id: String) -> CmdResult<usize> {
    let cfg = state.config.lock().unwrap().clone();
    repair::restore(&cfg, &version_id).map_err(err)
}

/// 列出该实例的全部修复备份，新的在前。
#[tauri::command]
pub async fn repair_backups(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<repair::BackupEntry>> {
    let cfg = state.config.lock().unwrap().clone();
    // 统计备份里的文件数要遍历目录，放阻塞线程池避免卡 UI
    Ok(tokio::task::spawn_blocking(move || repair::backups(&cfg, &version_id))
        .await
        .unwrap_or_default())
}

/// 还原指定一次的修复备份。
#[tauri::command]
pub async fn repair_restore_at(
    state: State<'_, AppState>,
    version_id: String,
    backup_id: String,
) -> CmdResult<usize> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || repair::restore_at(&cfg, &version_id, &backup_id))
        .await
        .map_err(err)?
        .map_err(err)
}

/// 检查实例有没有装光影加载器，没有就给出推荐
#[tauri::command]
pub fn shader_support(state: State<'_, AppState>, version_id: String) -> crate::moddeps::ShaderSupport {
    let cfg = state.config.lock().unwrap().clone();
    crate::moddeps::shader_support(&cfg, &version_id)
}

/// 给实例装一个推荐的光影加载器（Iris / Oculus）
#[tauri::command]
pub async fn install_shader_loader(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    job_id: Option<String>,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "shader", "准备安装光影加载器…");
    download::begin_stage(&app, &progress, "准备安装光影加载器…");

    let result = crate::moddeps::install_shader_loader(
        &app,
        &state.client,
        &cfg,
        &version_id,
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub async fn cf_search(
    state: State<'_, AppState>,
    class_id: i64,
    query: String,
    game_version: Option<String>,
    loader: Option<String>,
    category_id: Option<i64>,
    index: u32,
    sort_field: Option<u32>,
) -> CmdResult<curseforge::CfSearchResult> {
    curseforge::search(
        &state.client,
        class_id,
        &query,
        game_version.as_deref(),
        loader.as_deref(),
        category_id,
        index,
        20,
        sort_field.unwrap_or(2),
    )
    .await
    .map_err(err)
}

/// 类型筛选下拉：CurseForge 分类列表。
#[tauri::command]
pub async fn cf_categories(
    state: State<'_, AppState>,
    class_id: i64,
) -> CmdResult<Vec<curseforge::CfCategoryView>> {
    curseforge::categories(&state.client, class_id).await.map_err(err)
}

#[tauri::command]
pub async fn cf_game_versions(
    state: State<'_, AppState>,
) -> CmdResult<Vec<String>> {
    match curseforge::game_versions(&state.client).await {
        Ok(list) if !list.is_empty() => Ok(list),
        // CurseForge 的版本接口在镜像上缺失，退回官方版本清单保证下拉框可用
        _ => {
            let use_mirror = state.config.lock().unwrap().use_mirror();
            install::manifest_version_ids(&state.client, use_mirror)
                .await
                .map_err(err)
        }
    }
}

#[tauri::command]
pub async fn cf_files(
    state: State<'_, AppState>,
    mod_id: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<Vec<curseforge::CfFileView>> {
    let id: i64 = mod_id
        .parse()
        .map_err(|_| "无效的 CurseForge 项目 ID".to_string())?;
    curseforge::files(
        &state.client,
        id,
        game_version.as_deref(),
        loader.as_deref(),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn modrinth_search(
    state: State<'_, AppState>,
    kind: String,
    query: String,
    game_version: Option<String>,
    loader: Option<String>,
    category: Option<String>,
    index: u32,
    sort_field: Option<u32>,
) -> CmdResult<curseforge::CfSearchResult> {
    crate::modrinth::search(
        &state.client,
        &kind,
        &query,
        game_version.as_deref(),
        loader.as_deref(),
        category.as_deref(),
        index,
        20,
        sort_field.unwrap_or(2),
    )
    .await
    .map_err(err)
}

/// 类型筛选下拉：Modrinth 分类标签。
#[tauri::command]
pub async fn modrinth_categories(
    state: State<'_, AppState>,
    kind: String,
) -> CmdResult<Vec<String>> {
    crate::modrinth::categories(&state.client, &kind).await.map_err(err)
}

#[tauri::command]
pub async fn bbsmc_search(
    state: State<'_, AppState>,
    kind: String,
    query: String,
    game_version: Option<String>,
    loader: Option<String>,
    category: Option<String>,
    index: u32,
    sort_field: Option<u32>,
) -> CmdResult<curseforge::CfSearchResult> {
    crate::bbsmc::search(
        &state.client,
        &kind,
        &query,
        game_version.as_deref(),
        loader.as_deref(),
        category.as_deref(),
        index,
        20,
        sort_field.unwrap_or(2),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn bbsmc_files(
    state: State<'_, AppState>,
    project_id: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<Vec<curseforge::CfFileView>> {
    crate::bbsmc::files(
        &state.client,
        &project_id,
        game_version.as_deref(),
        loader.as_deref(),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn bbsmc_categories(
    state: State<'_, AppState>,
    kind: String,
) -> CmdResult<Vec<String>> {
    crate::bbsmc::categories(&state.client, &kind).await.map_err(err)
}

#[tauri::command]
pub async fn xyebbs_search(
    state: State<'_, AppState>,
    kind: String,
    query: String,
    game_version: Option<String>,
    loader: Option<String>,
    category: Option<String>,
    index: u32,
    sort_field: Option<u32>,
) -> CmdResult<curseforge::CfSearchResult> {
    let cfg = state.config.lock().unwrap().clone();
    crate::xyebbs::search(
        &state.client,
        &cfg,
        &kind,
        &query,
        game_version.as_deref(),
        loader.as_deref(),
        category.as_deref(),
        index,
        sort_field.unwrap_or(2),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn xyebbs_files(
    state: State<'_, AppState>,
    resource_id: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<Vec<curseforge::CfFileView>> {
    let cfg = state.config.lock().unwrap().clone();
    crate::xyebbs::files(
        &state.client,
        &cfg,
        &resource_id,
        game_version.as_deref(),
        loader.as_deref(),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn xyebbs_file_link(
    state: State<'_, AppState>,
    resource_id: String,
    release_id: String,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    crate::xyebbs::file_link(&state.client, &cfg, &resource_id, &release_id)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn xyebbs_test_credential(state: State<'_, AppState>) -> CmdResult<bool> {
    let cfg = state.config.lock().unwrap().clone();
    crate::xyebbs::test_credential(&state.client, &cfg)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn ftb_search(
    state: State<'_, AppState>,
    query: String,
    game_version: Option<String>,
    loader: Option<String>,
    index: u32,
    sort_field: Option<u32>,
    force: Option<bool>,
) -> CmdResult<curseforge::CfSearchResult> {
    let cfg = state.config.lock().unwrap().clone();
    crate::ftb::search(
        &state.client,
        &cfg,
        &query,
        game_version.as_deref(),
        loader.as_deref(),
        index,
        sort_field.unwrap_or(2),
        force.unwrap_or(false),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn ftb_files(
    state: State<'_, AppState>,
    pack_id: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<Vec<curseforge::CfFileView>> {
    crate::ftb::files(
        &state.client,
        &pack_id,
        game_version.as_deref(),
        loader.as_deref(),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn ftb_inspect(
    state: State<'_, AppState>,
    pack_id: String,
    version_id: String,
) -> CmdResult<modpack::PackPreview> {
    crate::ftb::preview(&state.client, &pack_id, &version_id)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn ftb_import(
    app: AppHandle,
    state: State<'_, AppState>,
    pack_id: String,
    version_id: String,
    options: modpack::ImportOptions,
    job_id: Option<String>,
) -> CmdResult<modpack::ImportResult> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "install", "准备导入 FTB 整合包…");
    download::reset_failed_batch(&progress.job);
    modpack::reset_pending_specs(&progress.job);

    let result = crate::ftb::import(
        &app,
        &state.client,
        &cfg,
        &pack_id,
        &version_id,
        &options,
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    match result {
        Ok(imported) => {
            let mut current = cfg;
            current.selected_version = Some(imported.instance_id.clone());
            let _ = config::save(&current);
            *state.config.lock().unwrap() = current;
            Ok(imported)
        }
        Err(error) => Err(err(error)),
    }
}

#[tauri::command]
pub async fn modrinth_files(
    state: State<'_, AppState>,
    project_id: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<Vec<curseforge::CfFileView>> {
    crate::modrinth::files(
        &state.client,
        &project_id,
        game_version.as_deref(),
        loader.as_deref(),
    )
    .await
    .map_err(err)
}

#[tauri::command]
pub async fn content_projects(
    state: State<'_, AppState>,
    source: String,
    ids: Vec<String>,
) -> CmdResult<Vec<curseforge::CfProject>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if source == "modrinth" {
        crate::modrinth::projects(&state.client, &ids)
            .await
            .map_err(err)
    } else if source == "bbsmc" {
        crate::bbsmc::projects(&state.client, &ids)
            .await
            .map_err(err)
    } else {
        let parsed: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
        Ok(curseforge::projects(&state.client, &parsed).await)
    }
}

/// 详情页统一详情：简介正文、版本与更新日志、图库、作者、相关链接等。
#[tauri::command]
pub async fn project_detail(
    state: State<'_, AppState>,
    source: String,
    id: String,
) -> CmdResult<crate::projectdetail::ProjectDetail> {
    crate::projectdetail::detail(&state.client, &source, &id)
        .await
        .map_err(err)
}

/// CurseForge 额外简介正文（其余来源的正文已包含在 project_detail 中）。
#[tauri::command]
pub async fn project_description(
    state: State<'_, AppState>,
    source: String,
    id: String,
) -> CmdResult<crate::projectdetail::ProjectBody> {
    crate::projectdetail::description(&state.client, &source, &id)
        .await
        .map_err(err)
}

/// 详情页图片代理：下载并缓存图片，返回 data URL。
#[tauri::command]
pub async fn image_proxy(url: String) -> CmdResult<String> {
    crate::imagecache::fetch_image(&url).await.map_err(err)
}

/// 取整合包配套服务端包的下载直链，供「下载服务端」一键使用。
#[tauri::command]
pub async fn cf_file_link(
    state: State<'_, AppState>,
    project_id: String,
    file_id: String,
) -> CmdResult<curseforge::FileLink> {
    let prefer_mirror = state.config.lock().unwrap().download_source != "official";
    curseforge::file_link(&state.client, &project_id, &file_id, prefer_mirror)
        .await
        .map_err(err)
}

/// 翻译进度事件：前端按 requestId 对应到简介或某个版本的更新日志
#[derive(serde::Serialize, Clone)]
struct TranslateProgressEvent {
    request_id: String,
    /// start / progress / finishing / done / error
    stage: String,
    done: usize,
    total: usize,
    error: Option<String>,
}

/// 翻译详情正文 / 更新日志：按设置优先级选择 LLM 或免费在线翻译，结果落盘缓存。
#[tauri::command]
pub async fn translate_content(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    format: String,
    request_id: Option<String>,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    let request_id = request_id.unwrap_or_default();
    let send = |stage: &str, done: usize, total: usize, error: Option<String>| {
        if request_id.is_empty() {
            return;
        }
        let _ = app.emit(
            "translate-progress",
            TranslateProgressEvent {
                request_id: request_id.clone(),
                stage: stage.to_string(),
                done,
                total,
                error,
            },
        );
    };
    send("start", 0, 0, None);
    let result = crate::translate::translate_content_with_progress(
        &state.client,
        &cfg,
        &text,
        &format,
        |done, total| {
            if request_id.is_empty() {
                return;
            }
            let stage = if total > 0 && done >= total {
                "finishing"
            } else {
                "progress"
            };
            let _ = app.emit(
                "translate-progress",
                TranslateProgressEvent {
                    request_id: request_id.clone(),
                    stage: stage.to_string(),
                    done,
                    total,
                    error: None,
                },
            );
        },
    )
    .await;
    match &result {
        Ok(_) => send("done", 0, 0, None),
        Err(error) => send("error", 0, 0, Some(error.to_string())),
    }
    result.map_err(err)
}

#[derive(serde::Serialize)]
pub struct AiTestReply {
    pub latency_ms: u64,
    pub reply: String,
}

/// 从 OpenAI 兼容服务商获取可用模型列表（一键获取新模型）。
#[tauri::command]
pub async fn ai_fetch_models(
    state: State<'_, AppState>,
    base_url: String,
    api_key: String,
) -> CmdResult<Vec<String>> {
    crate::translate::fetch_models(&state.client, &base_url, &api_key)
        .await
        .map_err(err)
}

/// 测试 AI 服务商连接：发送一条最小对话并返回耗时与模型回复。
#[tauri::command]
pub async fn ai_test_provider(
    state: State<'_, AppState>,
    base_url: String,
    api_key: String,
    model: String,
) -> CmdResult<AiTestReply> {
    let started = std::time::Instant::now();
    let reply = crate::translate::test_llm(&state.client, &base_url, &api_key, &model)
        .await
        .map_err(err)?;
    Ok(AiTestReply {
        latency_ms: started.elapsed().as_millis() as u64,
        reply,
    })
}

/// 取一批项目的中文名（CurseForge / Modrinth），失败时前端保持英文原名。
#[tauri::command]
pub async fn project_translations(
    state: State<'_, AppState>,
    source: String,
    ids: Vec<String>,
) -> CmdResult<std::collections::HashMap<String, translate::TranslatedProject>> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let source = if source == "modrinth" {
        "modrinth"
    } else {
        "curseforge"
    };
    Ok(translate::batch(&state.client, source, &ids).await)
}

/// 从 MC 百科补全项目中文名；关闭开关时直接返回空。
#[tauri::command]
pub async fn mcmod_names(
    state: State<'_, AppState>,
    queries: Vec<mcmod::NameQuery>,
) -> CmdResult<std::collections::HashMap<String, mcmod::ChineseName>> {
    if queries.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    if !state.config.lock().unwrap().mcmod_names {
        return Ok(std::collections::HashMap::new());
    }
    Ok(mcmod::batch(&state.client, queries).await)
}

#[tauri::command]
pub async fn cf_install_file(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    kind: String,
    url: String,
    file_name: String,
    job_id: Option<String>,
) -> CmdResult<curseforge::InstallOutcome> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(
        &state,
        job_id,
        "install",
        format!("准备下载 {file_name}…"),
    );

    let result = curseforge::install_file(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &kind,
        &url,
        &file_name,
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

#[tauri::command]
pub async fn cf_install_world(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    url: String,
    file_name: String,
    job_id: Option<String>,
) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(
        &state,
        job_id,
        "install",
        format!("正在下载地图 {file_name}…"),
    );

    let result = curseforge::install_world(
        &app,
        &state.client,
        &cfg,
        &version_id,
        &url,
        &file_name,
        progress.clone(),
    )
    .await;

    finish_job(&state, &app, &progress);

    result.map_err(err)
}

#[tauri::command]
pub fn default_skin() -> String {
    skins::default_skin()
}

#[tauri::command]
pub fn default_skins() -> Vec<skins::DefaultSkinView> {
    skins::default_skins()
}

#[tauri::command]
pub fn get_accounts(state: State<'_, AppState>) -> Vec<AccountView> {
    // 每次从磁盘重新读取，确保微软登录完成后能立即看到新账号
    let accounts = auth::load_accounts();
    *state.accounts.lock().unwrap() = accounts.clone();
    accounts.iter().map(AccountView::from).collect()
}

#[tauri::command]
pub fn create_offline_account(
    state: State<'_, AppState>,
    name: String,
) -> CmdResult<AccountView> {
    let mut account = auth::create_offline(&name).map_err(err)?;
    if let Ok((path, model)) = skins::install_default(&account.id, &account.id) {
        account.skin_path = Some(path.to_string_lossy().to_string());
        account.skin_model = model;
    }
    {
        let mut accounts = state.accounts.lock().unwrap();
        accounts.retain(|a| a.id != account.id);
        accounts.push(account.clone());
        auth::save_accounts(&accounts).map_err(err)?;
    }
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.selected_account = Some(account.id.clone());
        config::save(&cfg).map_err(err)?;
    }
    Ok(AccountView::from(&account))
}

/// 读取第三方皮肤站元数据（设置页填地址后校验用）。
#[tauri::command]
pub async fn authlib_meta(
    state: State<'_, AppState>,
    root: String,
) -> CmdResult<authlib::ServerMeta> {
    authlib::meta(&state.client, &root).await.map_err(err)
}

/// 第三方账号登录结果：多角色时先返回角色列表，由前端选择后再建账号。
#[derive(serde::Serialize)]
pub struct AuthlibLoginView {
    pub needs_selection: bool,
    pub profiles: Vec<authlib::Profile>,
    /// 站点已经绑定的角色（通常是没有 selectedProfile 时的默认角色）
    pub selected: Option<authlib::Profile>,
    pub account: Option<auth::AccountView>,
}

/// 把登录结果保存成 authlib 账号并设为当前账号。
fn save_authlib_account(
    state: &AppState,
    root: &str,
    login: &authlib::LoginResult,
) -> CmdResult<auth::AccountView> {
    let account = Account {
        id: format!("authlib-{}", login.uuid),
        kind: "authlib".into(),
        name: login.name.clone(),
        uuid: login.uuid.clone(),
        access_token: login.access_token.clone(),
        refresh_token: login.client_token.clone(),
        expires_at: u64::MAX,
        // 不写本地默认皮肤，否则会盖住皮肤站上的角色皮肤
        skin_path: None,
        skin_model: "classic".into(),
        authlib_url: Some(root.trim().trim_end_matches('/').to_string()),
        profiles: login.profiles.clone(),
    };
    {
        let mut accounts = state.accounts.lock().unwrap();
        // 同一角色重复登录时替换旧记录
        accounts.retain(|a| a.id != account.id);
        accounts.push(account.clone());
        auth::save_accounts(&accounts).map_err(err)?;
    }
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.selected_account = Some(account.id.clone());
        config::save(&cfg).map_err(err)?;
    }
    Ok(auth::AccountView::from(&account))
}

/// 让 token 绑定到指定角色；单角色账号也会走这一步，保证进服时 profile 一致。
async fn bind_profile(
    client: &reqwest::Client,
    root: &str,
    login: &mut authlib::LoginResult,
    profile: &authlib::Profile,
) -> Result<(), String> {
    let bound = authlib::select_profile(
        client,
        root,
        &login.access_token,
        &login.client_token,
        profile,
    )
    .await
    .map_err(err)?;
    login.name = bound.name;
    login.uuid = bound.uuid;
    login.access_token = bound.access_token;
    login.client_token = bound.client_token;
    login.selected = bound.selected.or_else(|| Some(profile.clone()));
    Ok(())
}

/// LittleSkin 等第三方皮肤站登录：账号密码换 accessToken，并保存为 authlib 账号。
/// 账号下有多个角色时先返回列表，由前端选择。
#[tauri::command]
pub async fn authlib_login(
    state: State<'_, AppState>,
    root: String,
    username: String,
    password: String,
) -> CmdResult<AuthlibLoginView> {
    let mut login = authlib::authenticate(&state.client, &root, &username, &password)
        .await
        .map_err(err)?;

    if login.profiles.len() > 1 {
        let profiles = login.profiles.clone();
        let selected = login.selected.clone();
        let root = root.trim().trim_end_matches('/').to_string();
        *state.authlib_pending.lock().unwrap() = Some(authlib::PendingLogin { root, login });
        return Ok(AuthlibLoginView {
            needs_selection: true,
            profiles,
            selected,
            account: None,
        });
    }

    // 只有一个角色：token 未绑定时先绑定，失败也允许保存（部分站点本来就只返回空 selectedProfile）
    if login.selected.is_none() {
        if let Some(profile) = login.profiles.first().cloned() {
            let _ = bind_profile(&state.client, &root, &mut login, &profile).await;
        }
    }
    let account = save_authlib_account(&state, &root, &login)?;
    Ok(AuthlibLoginView {
        needs_selection: false,
        profiles: login.profiles,
        selected: login.selected,
        account: Some(account),
    })
}

/// 选择角色：用登录时换到的 token 调 refresh 绑定角色，然后建账号。
#[tauri::command]
pub async fn authlib_login_select(
    state: State<'_, AppState>,
    profile_id: String,
) -> CmdResult<AuthlibLoginView> {
    let pending = state
        .authlib_pending
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| err("登录会话已过期，请重新登录"))?;
    let profile = pending
        .login
        .profiles
        .iter()
        .find(|item| item.id == profile_id)
        .cloned()
        .ok_or_else(|| err("角色不存在，请重新登录"))?;

    let mut login = pending.login.clone();
    let already_bound = login
        .selected
        .as_ref()
        .map(|item| item.id == profile.id)
        .unwrap_or(false);
    if !already_bound {
        bind_profile(&state.client, &pending.root, &mut login, &profile).await?;
    }
    // refresh 只返回当前角色，完整列表用登录时的
    login.profiles = pending.login.profiles.clone();

    let account = save_authlib_account(&state, &pending.root, &login)?;
    *state.authlib_pending.lock().unwrap() = None;
    Ok(AuthlibLoginView {
        needs_selection: false,
        profiles: login.profiles,
        selected: login.selected,
        account: Some(account),
    })
}

/// 令牌已绑定角色、皮肤站拒绝直接切换时，用邮箱密码重新认证后再绑定目标角色。
#[tauri::command]
pub async fn authlib_switch_profile_password(
    state: State<'_, AppState>,
    account_id: String,
    profile_id: String,
    username: String,
    password: String,
) -> CmdResult<auth::AccountView> {
    let account = state
        .accounts
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.id == account_id)
        .cloned()
        .ok_or_else(|| err("账号不存在"))?;
    if account.kind != "authlib" {
        return Err(err("只有第三方账号可以切换角色"));
    }
    let root = account
        .authlib_url
        .clone()
        .ok_or_else(|| err("账号缺少认证服务器地址，请重新登录"))?;
    let profile = account
        .profiles
        .iter()
        .find(|item| item.id == profile_id)
        .cloned()
        .ok_or_else(|| err("角色不存在，请重新登录后再切换"))?;
    if username.trim().is_empty() || password.is_empty() {
        return Err(err("请填写皮肤站邮箱与密码"));
    }

    // 认证成功会吊销该账号的旧令牌，必须先把新令牌落盘：
    // 即使后面绑定角色失败，账号也仍然可用，不会变成必须重新登录
    let login = authlib::authenticate(&state.client, &root, username.trim(), &password)
        .await
        .map_err(err)?;
    let mut updated = account.clone();
    updated.name = login.name.clone();
    updated.uuid = login.uuid.clone();
    updated.access_token = login.access_token.clone();
    updated.refresh_token = login.client_token.clone();
    updated.profiles = login.profiles.clone();
    persist_authlib_account(&state, &updated)?;

    let already_bound = login
        .selected
        .as_ref()
        .map(|item| item.id == profile.id)
        .unwrap_or(false);
    if !already_bound {
        let bound = authlib::select_profile(
            &state.client,
            &root,
            &login.access_token,
            &login.client_token,
            &profile,
        )
        .await
        .map_err(|error| {
            err(format!(
                "已重新登录，但未能绑定目标角色：{error}。账号现在使用皮肤站默认角色，可去皮肤站把默认角色改成目标角色后再试"
            ))
        })?;
        updated.name = bound.name;
        updated.uuid = bound.uuid;
        updated.access_token = bound.access_token;
        updated.refresh_token = bound.client_token;
        // refresh 只返回当前角色，角色列表保留登录时拿到的完整列表，
        // 否则切换一次后多角色账号会只剩一个角色
        persist_authlib_account(&state, &updated)?;
    }
    Ok(auth::AccountView::from(&updated))
}

/// 第三方账号更新后写回内存并落盘。
fn persist_authlib_account(state: &AppState, account: &Account) -> CmdResult<()> {
    let mut accounts = state.accounts.lock().unwrap();
    if let Some(slot) = accounts.iter_mut().find(|item| item.id == account.id) {
        *slot = account.clone();
    }
    auth::save_accounts(&accounts).map_err(err)
}

/// 在已保存的第三方账号里切换角色（不重新输入密码）。
#[tauri::command]
pub async fn authlib_switch_profile(
    state: State<'_, AppState>,
    account_id: String,
    profile_id: String,
) -> CmdResult<auth::AccountView> {
    let account = state
        .accounts
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.id == account_id)
        .cloned()
        .ok_or_else(|| err("账号不存在"))?;
    if account.kind != "authlib" {
        return Err(err("只有第三方账号可以切换角色"));
    }
    let root = account
        .authlib_url
        .clone()
        .ok_or_else(|| err("账号缺少认证服务器地址，请重新登录"))?;
    if account.profiles.is_empty() {
        return Err(err(
            "这个账号是旧版本保存的，没有角色列表；请移除后重新登录再切换",
        ));
    }
    let profile = account
        .profiles
        .iter()
        .find(|item| item.id == profile_id)
        .cloned()
        .ok_or_else(|| err("角色不存在，请移除账号后重新登录"))?;

    let bound = authlib::select_profile(
        &state.client,
        &root,
        &account.access_token,
        &account.refresh_token,
        &profile,
    )
    .await
    .map_err(err)?;

    let mut updated = account.clone();
    updated.name = bound.name;
    updated.uuid = bound.uuid;
    updated.access_token = bound.access_token;
    updated.refresh_token = bound.client_token;
    // 账号 id 保持不变，避免影响已选中的账号与皮肤缓存
    {
        let mut accounts = state.accounts.lock().unwrap();
        if let Some(slot) = accounts.iter_mut().find(|item| item.id == account_id) {
            *slot = updated.clone();
        }
        auth::save_accounts(&accounts).map_err(err)?;
    }
    Ok(auth::AccountView::from(&updated))
}

#[tauri::command]
pub fn remove_account(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let mut accounts = state.accounts.lock().unwrap();
    accounts.retain(|a| a.id != id);
    auth::save_accounts(&accounts).map_err(err)?;
    let mut cfg = state.config.lock().unwrap();
    if cfg.selected_account.as_deref() == Some(id.as_str()) {
        cfg.selected_account = accounts.first().map(|a| a.id.clone());
        let _ = config::save(&cfg);
    }
    Ok(())
}

#[tauri::command]
pub fn select_account(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let mut cfg = state.config.lock().unwrap();
    cfg.selected_account = Some(id);
    config::save(&cfg).map_err(err)
}

#[derive(serde::Serialize)]
pub struct AccountSkinView {
    pub data_url: String,
    pub model: String,
    pub source: String,
}

fn find_account(account_id: &str) -> CmdResult<Account> {
    auth::load_accounts()
        .into_iter()
        .find(|a| a.id == account_id)
        .ok_or_else(|| "账号不存在".into())
}

#[tauri::command]
pub async fn get_account_skin(
    state: State<'_, AppState>,
    account_id: String,
) -> CmdResult<AccountSkinView> {
    let account = find_account(&account_id)?;
    let skin = skins::load_skin(&state.client, &account).await;
    // 皮肤站/官方档案里带的模型（classic/slim）同步回账号，
    // 否则各处以登录时写死的 classic 渲染，纤细皮肤的手臂会整条取错图
    if skin.source != "local" && !skin.model.is_empty() && skin.model != account.skin_model {
        let mut accounts = auth::load_accounts();
        if let Some(item) = accounts.iter_mut().find(|item| item.id == account_id) {
            item.skin_model = skin.model.clone();
            if auth::save_accounts(&accounts).is_ok() {
                *state.accounts.lock().unwrap() = accounts;
            }
        }
    }
    Ok(AccountSkinView {
        data_url: skin.data_url,
        model: skin.model,
        source: skin.source,
    })
}

#[tauri::command]
pub fn save_account_skin(
    state: State<'_, AppState>,
    account_id: String,
    png_base64: String,
    model: String,
) -> CmdResult<AccountView> {
    let path = skins::save_local(&account_id, &png_base64).map_err(err)?;
    let mut accounts = auth::load_accounts();
    let account = accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    account.skin_path = Some(path.to_string_lossy().to_string());
    account.skin_model = model;
    let view = AccountView::from(&*account);
    auth::save_accounts(&accounts).map_err(err)?;
    *state.accounts.lock().unwrap() = accounts;
    Ok(view)
}

fn csl_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "player".into()
    } else {
        cleaned
    }
}

#[derive(serde::Serialize)]
pub struct CslSkinExport {
    pub path: String,
}

/// 把账号当前皮肤写入 CustomSkinLoader 的本地皮肤目录，供客户端皮肤 Mod 读取。
#[tauri::command]
pub fn export_skin_to_customskinloader(
    state: State<'_, AppState>,
    account_id: String,
    version_id: String,
    png_base64: Option<String>,
) -> CmdResult<CslSkinExport> {
    let cfg = state.config.lock().unwrap().clone();
    let account = state
        .accounts
        .lock()
        .unwrap()
        .iter()
        .find(|item| item.id == account_id)
        .cloned()
        .ok_or_else(|| "账号不存在".to_string())?;

    // 先确认实例存在，避免把皮肤写到不存在的版本目录里
    install::instance_context(&cfg, &version_id).map_err(err)?;

    let bytes = match png_base64.filter(|value| !value.trim().is_empty()) {
        Some(raw) => skins::decode_and_normalize(&raw).map_err(err)?,
        None => skins::current_bytes(&account)
            .ok_or_else(|| "该账号还没有本地皮肤，请先在皮肤编辑器保存".to_string())?,
    };

    let instance_dir = crate::instance::game_dir(&cfg, &version_id);
    let dir = instance_dir
        .join("CustomSkinLoader")
        .join("LocalSkin")
        .join("skins");
    std::fs::create_dir_all(&dir).map_err(err)?;
    let file = dir.join(format!("{}.png", csl_file_name(&account.name)));
    std::fs::write(&file, bytes).map_err(err)?;
    // 只写图片不够：CSL 默认把本地皮肤排在后面且会缓存「未找到」，
    // 不调整顺序并清缓存的话，游戏里仍会显示默认皮肤
    skins::prepare_customskinloader(&instance_dir, &cfg.game_root().join("assets"));
    Ok(CslSkinExport {
        path: file.to_string_lossy().to_string(),
    })
}

#[tauri::command]
pub fn clear_account_skin(
    state: State<'_, AppState>,
    account_id: String,
) -> CmdResult<AccountView> {
    let mut accounts = auth::load_accounts();
    let account = accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .ok_or_else(|| "账号不存在".to_string())?;
    if let Some(path) = account.skin_path.take() {
        let _ = std::fs::remove_file(path);
    }
    account.skin_model = "classic".into();
    let view = AccountView::from(&*account);
    auth::save_accounts(&accounts).map_err(err)?;
    *state.accounts.lock().unwrap() = accounts;
    Ok(view)
}

#[tauri::command]
pub fn export_account_skin(account_id: String, target_path: String) -> CmdResult<()> {
    let account = find_account(&account_id)?;
    skins::export_bytes(&account, &target_path).map_err(err)
}

#[tauri::command]
pub async fn upload_account_skin(
    state: State<'_, AppState>,
    account_id: String,
    png_base64: String,
    model: String,
) -> CmdResult<AccountView> {
    let mut account = find_account(&account_id)?;
    // 上传成功会返回刷新后的账号（含轮换后的令牌），一并落盘
    account = skins::upload_skin(&state.client, &account, &png_base64, &model)
        .await
        .map_err(err)?;
    let path = skins::save_local(&account_id, &png_base64).map_err(err)?;
    account.skin_path = Some(path.to_string_lossy().to_string());
    account.skin_model = model;
    let mut accounts = auth::load_accounts();
    if let Some(slot) = accounts.iter_mut().find(|a| a.id == account_id) {
        *slot = account.clone();
    }
    auth::save_accounts(&accounts).map_err(err)?;
    *state.accounts.lock().unwrap() = accounts;
    Ok(AccountView::from(&account))
}

#[tauri::command]
pub fn skin_library_list() -> Vec<skins::LibraryItemView> {
    skins::library_views()
}

/* ---------- 披风库 ---------- */

#[tauri::command]
pub fn cape_library_list() -> Vec<skins::LocalCapeView> {
    skins::list_local_capes()
}

#[tauri::command]
pub fn cape_library_save(name: String, png_base64: String) -> CmdResult<skins::LocalCapeView> {
    skins::save_local_cape(&name, &png_base64).map_err(err)
}

#[tauri::command]
pub fn cape_library_remove(name: String) -> CmdResult<()> {
    skins::remove_local_cape(&name).map_err(err)
}

#[tauri::command]
pub fn cape_import(path: String) -> CmdResult<String> {
    skins::import_cape_file(path.trim()).map_err(err)
}

#[tauri::command]
pub fn cape_export(path: String, png_base64: String) -> CmdResult<()> {
    skins::export_cape_file(path.trim(), &png_base64).map_err(err)
}

#[tauri::command]
pub async fn account_cape_upload(
    state: State<'_, AppState>,
    account_id: String,
    png_base64: String,
) -> CmdResult<()> {
    let account = find_account(&account_id)?;
    skins::upload_cape(&state.client, &account, &png_base64)
        .await
        .map_err(err)
}

#[tauri::command]
pub fn skin_library_import(
    name: String,
    model: String,
    path: String,
) -> CmdResult<skins::LibraryItemView> {
    let bytes = std::fs::read(path.trim()).map_err(err)?;
    let entry = skins::library_add(&name, &model, bytes, "import").map_err(err)?;
    skins::library_views()
        .into_iter()
        .find(|item| item.id == entry.id)
        .ok_or_else(|| "皮肤入库失败".into())
}

#[tauri::command]
pub fn skin_library_save(
    name: String,
    model: String,
    png_base64: String,
) -> CmdResult<skins::LibraryItemView> {
    let bytes = skins::decode_and_normalize(&png_base64).map_err(err)?;
    let entry = skins::library_add(&name, &model, bytes, "editor").map_err(err)?;
    skins::library_views()
        .into_iter()
        .find(|item| item.id == entry.id)
        .ok_or_else(|| "皮肤入库失败".into())
}

#[tauri::command]
pub async fn skin_library_from_account(
    state: State<'_, AppState>,
    name: String,
    account_id: String,
) -> CmdResult<skins::LibraryItemView> {
    let account = find_account(&account_id)?;
    let skin = skins::load_skin(&state.client, &account).await;
    let bytes = skins::decode_and_normalize(&skin.data_url).map_err(err)?;
    let entry = skins::library_add(&name, &skin.model, bytes, "account").map_err(err)?;
    skins::library_views()
        .into_iter()
        .find(|item| item.id == entry.id)
        .ok_or_else(|| "皮肤入库失败".into())
}

#[tauri::command]
pub async fn skin_library_from_player(
    state: State<'_, AppState>,
    name: String,
) -> CmdResult<skins::LibraryItemView> {
    let (player, bytes, model) = skins::player_skin(&state.client, &name)
        .await
        .map_err(err)?;
    let entry = skins::library_add(&player, &model, bytes, "player").map_err(err)?;
    skins::library_views()
        .into_iter()
        .find(|item| item.id == entry.id)
        .ok_or_else(|| "皮肤入库失败".into())
}

#[tauri::command]
pub fn skin_library_rename(id: String, name: String) -> CmdResult<()> {
    skins::library_rename(&id, &name).map_err(err)
}

#[tauri::command]
pub fn skin_library_remove(id: String) -> CmdResult<()> {
    skins::library_remove(&id).map_err(err)
}

#[tauri::command]
pub async fn skin_library_apply(
    state: State<'_, AppState>,
    id: String,
    account_id: String,
    upload: bool,
) -> CmdResult<AccountView> {
    let library = skins::load_library();
    let entry = library
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| "皮肤不存在".to_string())?;
    let bytes = skins::library_bytes(&id).map_err(err)?;
    let data_url = skins::to_data_url(&bytes, "image/png");
    let mut account = find_account(&account_id)?;
    if upload {
        // 上传成功会返回刷新后的账号（含轮换后的令牌），继续用它保存本地皮肤
        account = skins::upload_skin(&state.client, &account, &data_url, &entry.model)
            .await
            .map_err(err)?;
    }
    let path = skins::save_local(&account_id, &data_url).map_err(err)?;
    account.skin_path = Some(path.to_string_lossy().to_string());
    account.skin_model = entry.model.clone();
    let mut accounts = auth::load_accounts();
    if let Some(slot) = accounts.iter_mut().find(|a| a.id == account_id) {
        *slot = account.clone();
    }
    auth::save_accounts(&accounts).map_err(err)?;
    *state.accounts.lock().unwrap() = accounts;
    Ok(AccountView::from(&account))
}

#[tauri::command]
pub async fn account_capes(
    state: State<'_, AppState>,
    account_id: String,
) -> CmdResult<Vec<skins::CapeView>> {
    let account = find_account(&account_id)?;
    skins::list_capes(&state.client, &account)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn account_cape_preview(
    state: State<'_, AppState>,
    account_id: String,
) -> CmdResult<Option<String>> {
    let account = find_account(&account_id)?;
    skins::active_cape_data(&state.client, &account)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn cape_image(state: State<'_, AppState>, url: String) -> CmdResult<String> {
    skins::cape_data_url(&state.client, &url)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn cape_set_active(
    state: State<'_, AppState>,
    account_id: String,
    cape_id: Option<String>,
) -> CmdResult<()> {
    let account = find_account(&account_id)?;
    skins::set_cape(&state.client, &account, cape_id.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn ms_login_begin(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<DeviceCode> {
    let code = auth::begin_device_code(&state.client).await.map_err(err)?;
    let client = state.client.clone();
    let app_clone = app.clone();
    let code_clone = code.clone();
    tokio::spawn(async move {
        match auth::poll_device_login(app_clone.clone(), client, code_clone).await {
            Ok(account) => {
                // 由前端刷新账号列表
                let _ = app_clone.emit("ms-login-account", AccountView::from(&account));
            }
            Err(e) => {
                let _ = app_clone.emit(
                    "ms-login",
                    serde_json::json!({ "ok": false, "message": e.to_string() }),
                );
            }
        }
    });
    Ok(code)
}

#[tauri::command]
pub fn detect_java(state: State<'_, AppState>) -> Vec<JavaInfo> {
    let cfg = state.config.lock().unwrap().clone();
    java::detect(&cfg)
}

/// 手动添加 Java：接受 java.exe、javaw.exe 或 JDK/JRE 安装目录。
/// 记录到额外列表并设为优先使用，之后重复添加不会覆盖之前的条目。
#[tauri::command]
pub fn add_java(state: State<'_, AppState>, path: String) -> CmdResult<JavaInfo> {
    let info = java::inspect_manual(&path).map_err(err)?;
    let mut cfg = state.config.lock().unwrap();
    cfg.remember_java(&info.path);
    config::save(&cfg).map_err(err)?;
    Ok(info)
}

#[tauri::command]
pub async fn java_runtime_majors(
    state: State<'_, AppState>,
    source: Option<String>,
) -> CmdResult<Vec<u32>> {
    let source = source.as_deref().unwrap_or("mojang");
    let cfg = state.config.lock().unwrap().clone();
    if source == "mojang" {
        return java::available_runtime_majors(&cfg).await.map_err(err);
    }
    Ok(java::available_vendor_majors(&cfg, source).await)
}

#[tauri::command]
pub async fn install_java(
    app: AppHandle,
    state: State<'_, AppState>,
    major: u32,
    source: Option<String>,
    // 是否把新装的 Java 设为全局默认。设置页主动安装传 true；
    // 启动弹窗里的一键安装传 false——用户没要求改其他实例的运行时
    set_as_default: Option<bool>,
    job_id: Option<String>,
) -> CmdResult<JavaInfo> {
    let cfg = state.config.lock().unwrap().clone();
    let progress = begin_job(&state, job_id, "java", format!("准备安装 Java {major}…"));

    let source = source.unwrap_or_else(|| "mojang".into());
    let result =
        java::install_runtime_vendor(&app, &cfg, &source, major, progress.clone()).await;
    finish_job(&state, &app, &progress);

    match result {
        Ok(info) => {
            if set_as_default.unwrap_or(false) {
                let mut cfg = state.config.lock().unwrap();
                cfg.java_path = Some(info.path.clone());
                let _ = config::save(&cfg);
            }
            Ok(info)
        }
        Err(e) => Err(err(e)),
    }
}

/// 删除启动器下载的 Java 运行时，或忘记手动添加的 Java 条目。
/// 只允许删运行时目录内的组件，系统/PATH 里的 Java 一律拒绝，避免误删文件。
#[tauri::command]
pub async fn delete_java(state: State<'_, AppState>, path: String) -> CmdResult<bool> {
    let root = state.config.lock().unwrap().java_runtime_root();
    let exe = std::path::PathBuf::from(&path);
    let target = exe
        .parent()
        .and_then(|bin| bin.parent())
        .map(|dir| dir.to_path_buf())
        .ok_or_else(|| "无效的 Java 路径".to_string())?;

    let in_runtime = std::fs::canonicalize(&target)
        .ok()
        .map(|target| {
            let canonical_root = std::fs::canonicalize(&root).unwrap_or(root);
            target != canonical_root && target.starts_with(&canonical_root)
        })
        .unwrap_or(false);

    if in_runtime {
        let canonical_target = std::fs::canonicalize(&target)
            .map_err(|_| "Java 目录不存在或无法访问".to_string())?;
        tokio::fs::remove_dir_all(&canonical_target)
            .await
            .map_err(|e| format!("删除失败：{e}"))?;
    }

    let mut cfg = state.config.lock().unwrap();
    let before = cfg.extra_java_paths.len();
    cfg.extra_java_paths
        .retain(|item| !item.eq_ignore_ascii_case(&path));
    let dropped = cfg.extra_java_paths.len() != before;
    // 手动添加的条目只从列表里移除，不动磁盘文件；
    // 旧版本只记在 java_path 里的条目也允许清掉引用
    let selected = cfg.java_path.as_deref() == Some(path.as_str());
    if !in_runtime && !dropped && !selected {
        return Err("只能删除启动器下载的运行时，或手动添加过的 Java".to_string());
    }
    // 手动指定的正是被删的这个时回退到自动选择
    if selected {
        cfg.java_path = None;
    }
    let _ = config::save(&cfg);
    Ok(true)
}

async fn resolve_account(app: &AppHandle, state: &AppState, cfg: &Config) -> Account {
    let accounts = state.accounts.lock().unwrap().clone();
    let selected = cfg
        .selected_account
        .as_ref()
        .and_then(|id| accounts.iter().find(|a| &a.id == id).cloned())
        .or_else(|| accounts.first().cloned())
        .unwrap_or_else(|| auth::create_offline("Steve").unwrap());

    let mut account: Account = selected;
    if account.kind == "authlib" {
        // 第三方皮肤站：先续期，再预热 authlib-injector
        if let Some(root) = account.authlib_url.clone() {
            match authlib::refresh(
                &state.client,
                &root,
                &account.access_token,
                &account.refresh_token,
            )
            .await
            {
                Ok(login) => {
                    account.name = login.name;
                    account.uuid = login.uuid;
                    account.access_token = login.access_token;
                    account.refresh_token = login.client_token;
                    let mut list = state.accounts.lock().unwrap();
                    if let Some(slot) = list.iter_mut().find(|a| a.id == account.id) {
                        *slot = account.clone();
                    }
                    let _ = auth::save_accounts(&list);
                }
                Err(e) => {
                    let _ = app.emit(
                        "game-log",
                        launch::LogLine {
                            stream: "system".into(),
                            line: format!(
                                "第三方账号续期失败：{e}。若进服被踢，请到账号页重新登录。"
                            ),
                        },
                    );
                }
            }
        }
        authlib::prepare(&state.client, &account).await;
        if authlib::injector_path().is_none() {
            let _ = app.emit(
                "game-log",
                launch::LogLine {
                    stream: "system".into(),
                    line: "未能下载 authlib-injector，第三方登录可能无法生效".into(),
                },
            );
        }
        return account;
    }
    if account.kind == "microsoft" {
        match auth::refresh(&state.client, &account).await {
            Ok(refreshed) => {
                account = refreshed;
                let mut list = state.accounts.lock().unwrap();
                if let Some(slot) = list.iter_mut().find(|a| a.id == account.id) {
                    *slot = account.clone();
                } else {
                    list.push(account.clone());
                }
                let _ = auth::save_accounts(&list);
            }
            Err(e) => {
                let _ = app.emit(
                    "game-log",
                    launch::LogLine {
                        stream: "system".into(),
                        line: format!("账号刷新失败：{e}"),
                    },
                );
            }
        }
    }
    account
}

/// 启动前自检：只读检查版本清单、客户端 jar、启动库、重复 Mod、磁盘与路径。
#[tauri::command]
pub fn preflight_check(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<crate::preflight::PreflightReport> {
    let cfg = instance::apply(&state.config.lock().unwrap().clone(), &version_id);
    Ok(crate::preflight::check(&cfg, &version_id))
}

#[tauri::command]
pub async fn launch_version(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<u32> {
    // 版本级启动设置覆盖全局配置
    let cfg = instance::apply(&state.config.lock().unwrap().clone(), &version_id);
    let account = resolve_account(&app, &state, &cfg).await;
    let pid = launch::spawn(&app, &cfg, &version_id, &account, None).map_err(err)?;
    Ok(pid)
}

#[tauri::command]
pub async fn launch_server(
    app: AppHandle,
    state: State<'_, AppState>,
    version_id: String,
    address: String,
) -> CmdResult<u32> {
    let target = lan::parse_address(&address).map_err(err)?;
    let cfg = instance::apply(&state.config.lock().unwrap().clone(), &version_id);
    let account = resolve_account(&app, &state, &cfg).await;
    let pid = launch::spawn(&app, &cfg, &version_id, &account, Some(&target)).map_err(err)?;
    Ok(pid)
}

#[tauri::command]
pub fn lan_rooms() -> lan::LanView {
    lan::rooms()
}

/// 加入局域网房间前的最小连通性探测（只做 TCP 建连，不做状态握手）。
#[tauri::command]
pub async fn lan_probe(address: String) -> CmdResult<()> {
    let target = lan::parse_address(&address).map_err(err)?;
    lan::probe(&target, 1800).await.map_err(err)
}

#[tauri::command]
pub fn server_versions(state: State<'_, AppState>) -> Vec<server::ServerVersionOption> {
    let cfg = state.config.lock().unwrap().clone();
    server::versions(&cfg)
}

#[tauri::command]
pub fn server_status() -> Option<server::ServerSnapshot> {
    server::status()
}

/// 查询出口公网 IP：主备两个接口并发请求，短超时失败返回 None（不打扰开服）。
#[tauri::command]
pub async fn public_ip_lookup() -> Option<String> {
    let client = crate::http::client();
    async fn fetch(client: &reqwest::Client, url: &'static str) -> Option<String> {
        let response = client
            .get(url)
            .timeout(std::time::Duration::from_millis(2500))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let text = response.text().await.ok()?;
        lan::extract_ipv4(&text)
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let (primary, backup) = tokio::join!(
            fetch(&client, "https://myip.ipip.net"),
            fetch(&client, "https://ipinfo.io/ip")
        );
        primary.or(backup)
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
pub async fn server_pack_import(
    state: State<'_, AppState>,
    path: String,
    name: String,
    slug: String,
    game_version: Option<String>,
    loader: Option<String>,
) -> CmdResult<server::ServerPack> {
    let cfg = state.config.lock().unwrap().clone();
    // 解压可能是几百 MB，放到阻塞线程池，避免卡住界面
    tokio::task::spawn_blocking(move || {
        server::import_pack(
            &cfg,
            &path,
            &name,
            &slug,
            game_version.as_deref(),
            loader.as_deref(),
        )
    })
    .await
    .map_err(|e| format!("导入服务端包失败：{e}"))?
    .map_err(err)
}

#[tauri::command]
pub async fn server_pack_remove(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    // 服务端包可能有几百 MB，删除放到阻塞线程池，避免卡住界面
    tokio::task::spawn_blocking(move || server::remove_pack(&cfg, &id))
        .await
        .map_err(|e| format!("删除服务端包失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn server_start(
    state: State<'_, AppState>,
    version_id: String,
    options: server::ServerOptions,
) -> CmdResult<server::ServerSnapshot> {
    let cfg = instance::apply(&state.config.lock().unwrap().clone(), &version_id);
    // 服务端整合包按解压目录直接启动
    if server::load_packs()
        .iter()
        .any(|pack| pack.id == version_id)
    {
        return server::start_pack(&state.client, &cfg, &version_id, &options)
            .await
            .map_err(err);
    }
    server::start(&state.client, &cfg, &version_id, &options)
        .await
        .map_err(err)
}

#[tauri::command]
pub fn server_command(command: String) -> CmdResult<()> {
    server::send(&command).map_err(err)
}

#[tauri::command]
pub fn server_stop() -> CmdResult<()> {
    server::stop().map_err(err)
}

/// 生成可直接复制的服务端诊断报告。
#[tauri::command]
pub fn server_diagnostic(state: State<'_, AppState>) -> CmdResult<String> {
    let cfg = state.config.lock().unwrap().clone();
    server::diagnostic(&cfg).map_err(err)
}

/// 立即备份服务端世界；运行中备份会在结果里标注可能不一致。
#[tauri::command]
pub async fn server_backup_now(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<server::ServerBackup> {
    let cfg = state.config.lock().unwrap().clone();
    // 世界可能有几个 GB，压缩放到阻塞线程池
    tokio::task::spawn_blocking(move || server::backup_now(&cfg, &version_id))
        .await
        .map_err(|e| format!("备份服务端失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub fn server_backups(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<server::ServerBackup>> {
    let cfg = state.config.lock().unwrap().clone();
    Ok(server::backups(&cfg, &version_id))
}

#[tauri::command]
pub fn server_backup_delete(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    server::delete_backup(&cfg, &version_id, &path).map_err(err)
}

/// 用备份还原世界；服务端必须已停止，覆盖前会自动留一份当前世界。
#[tauri::command]
pub async fn server_restore_backup(
    state: State<'_, AppState>,
    version_id: String,
    path: String,
) -> CmdResult<server::ServerRestore> {
    let cfg = state.config.lock().unwrap().clone();
    // 解压几个 GB 的世界同样放阻塞线程池，别卡住 UI
    tokio::task::spawn_blocking(move || server::restore_backup(&cfg, &version_id, &path))
        .await
        .map_err(|e| format!("还原服务端备份失败：{e}"))?
        .map_err(err)
}

/// 对比客户端实例与服务端 mods；只列差异，不阻止进入游戏。
/// 按勾选同步客户端 / 服务端 Mod，覆盖前备份旧文件并校验 SHA-1
#[tauri::command]
pub async fn server_mod_sync(
    state: State<'_, AppState>,
    version_id: String,
    direction: String,
    files: Vec<String>,
) -> CmdResult<server::ServerModSyncResult> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || server::mod_sync(&cfg, &version_id, &direction, &files))
        .await
        .map_err(err)?
        .map_err(err)
}

#[tauri::command]
pub async fn server_mod_check(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<server::ServerModCheck> {
    let cfg = state.config.lock().unwrap().clone();
    // 逐个 jar 算 SHA-1，放阻塞线程池避免卡住界面
    tokio::task::spawn_blocking(move || server::mod_check(&cfg, &version_id))
        .await
        .map_err(|e| format!("校验 Mod 失败：{e}"))?
        .map_err(err)
}

/// 服务端 plugins 目录列表。
#[tauri::command]
pub async fn server_plugins(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<Vec<serverplugins::ServerPlugin>> {
    let cfg = state.config.lock().unwrap().clone();
    // 每个插件都要读 jar 元数据，放阻塞线程池
    tokio::task::spawn_blocking(move || serverplugins::list(&cfg, &version_id))
        .await
        .map_err(|e| format!("读取插件列表失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub fn server_plugin_toggle(
    state: State<'_, AppState>,
    version_id: String,
    file: String,
    enabled: bool,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    serverplugins::set_enabled(&cfg, &version_id, &file, enabled).map_err(err)
}

#[tauri::command]
pub fn server_plugin_remove(
    state: State<'_, AppState>,
    version_id: String,
    file: String,
) -> CmdResult<()> {
    let cfg = state.config.lock().unwrap().clone();
    serverplugins::remove(&cfg, &version_id, &file).map_err(err)
}

#[tauri::command]
pub async fn server_plugin_import(
    state: State<'_, AppState>,
    version_id: String,
    paths: Vec<String>,
) -> CmdResult<u32> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || serverplugins::import(&cfg, &version_id, &paths))
        .await
        .map_err(|e| format!("导入插件失败：{e}"))?
        .map_err(err)
}

/// 通过 Modrinth 文件哈希检查插件更新；未收录的插件会列在 unmatched 里。
#[tauri::command]
pub async fn server_plugins_updates(
    state: State<'_, AppState>,
    version_id: String,
) -> CmdResult<serverplugins::PluginUpdateReport> {
    let cfg = state.config.lock().unwrap().clone();
    serverplugins::check_updates(&state.client, &cfg, &version_id)
        .await
        .map_err(err)
}

/// 下载并替换单个插件，返回新文件名与旧插件备份位置。
#[tauri::command]
pub async fn server_plugin_update(
    state: State<'_, AppState>,
    version_id: String,
    file: String,
    url: String,
    file_name: String,
    sha1: Option<String>,
) -> CmdResult<serverplugins::PluginUpdateResult> {
    let cfg = state.config.lock().unwrap().clone();
    serverplugins::apply_update(
        &state.client,
        &cfg,
        &version_id,
        &file,
        &url,
        &file_name,
        sha1.as_deref(),
    )
    .await
    .map_err(err)
}

/// 把服务端实际加载的 Mod / 配置 / 插件导出为可分发的 zip。
#[tauri::command]
pub async fn server_pack_export(
    state: State<'_, AppState>,
    version_id: String,
    target: String,
) -> CmdResult<server::ServerPackExport> {
    let cfg = state.config.lock().unwrap().clone();
    tokio::task::spawn_blocking(move || server::export_pack(&cfg, &version_id, &target))
        .await
        .map_err(|e| format!("导出服务端包失败：{e}"))?
        .map_err(err)
}

#[tauri::command]
pub async fn terracotta_prepare(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<terracotta::TcStatus> {
    // 组件本身不大，但走国内加速源可能要几分钟，用同一条下载进度展示
    let progress = begin_job(&state, None, "terracotta", "准备陶瓦联机…");
    // 进度条刷新由这里的 ticker 负责，下载过程只更新计数与文案
    download::begin_stage(&app, &progress, "准备陶瓦联机…");

    let result = terracotta::prepare(&state.client, Some(progress.clone())).await;

    finish_job(&state, &app, &progress);
    result.map_err(err)
}

#[tauri::command]
pub async fn terracotta_status() -> terracotta::TcStatus {
    terracotta::status().await
}

#[tauri::command]
pub async fn terracotta_host(
    state: State<'_, AppState>,
    room: Option<String>,
    player: Option<String>,
) -> CmdResult<()> {
    let nodes = terracotta::parse_nodes(&state.config.lock().unwrap().terracotta_nodes);
    terracotta::host(room, player, &nodes).await.map_err(err)
}

#[tauri::command]
pub async fn terracotta_join(
    state: State<'_, AppState>,
    room: String,
    player: Option<String>,
) -> CmdResult<()> {
    let nodes = terracotta::parse_nodes(&state.config.lock().unwrap().terracotta_nodes);
    terracotta::join(room, player, &nodes).await.map_err(err)
}

#[tauri::command]
pub async fn terracotta_reset() -> CmdResult<()> {
    terracotta::reset().await.map_err(err)
}

#[tauri::command]
pub async fn terracotta_shutdown() -> CmdResult<()> {
    terracotta::shutdown().await.map_err(err)
}

#[tauri::command]
pub async fn sakurafrp_test_token(
    state: State<'_, AppState>,
    token: String,
) -> CmdResult<sakurafrp::SakuraAccount> {
    sakurafrp::account(&state.client, &token).await.map_err(err)
}

#[tauri::command]
pub async fn sakurafrp_account(
    state: State<'_, AppState>,
) -> CmdResult<sakurafrp::SakuraAccount> {
    let token = state.config.lock().unwrap().sakurafrp_token.clone();
    sakurafrp::account(&state.client, &token).await.map_err(err)
}

#[tauri::command]
pub async fn sakurafrp_nodes(
    state: State<'_, AppState>,
    public_only: bool,
) -> CmdResult<Vec<sakurafrp::SakuraNode>> {
    let token = state.config.lock().unwrap().sakurafrp_token.clone();
    let account = sakurafrp::account(&state.client, &token).await.map_err(err)?;
    sakurafrp::nodes(&state.client, &token, account.group.level, public_only)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn sakurafrp_tunnels(
    state: State<'_, AppState>,
) -> CmdResult<Vec<sakurafrp::SakuraTunnel>> {
    let (token, managed) = {
        let cfg = state.config.lock().unwrap();
        (cfg.sakurafrp_token.clone(), cfg.sakurafrp_tunnel_id)
    };
    sakurafrp::list_tunnels(&state.client, &token, managed)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn sakurafrp_start(
    app: AppHandle,
    state: State<'_, AppState>,
    node_id: Option<u32>,
    local_port: Option<u16>,
    public_server: bool,
) -> CmdResult<sakurafrp::SakuraStatus> {
    let (token, saved_id) = {
        let cfg = state.config.lock().unwrap();
        (cfg.sakurafrp_token.clone(), cfg.sakurafrp_tunnel_id)
    };
    let progress = begin_job(&state, None, "sakurafrp", "准备樱花联机…");
    download::begin_stage(&app, &progress, "准备樱花联机…");

    let result = sakurafrp::start(
        &state.client,
        &token,
        saved_id,
        node_id,
        local_port,
        public_server,
        Some(progress.clone()),
    )
    .await;

    finish_job(&state, &app, &progress);
    match result {
        Ok(started) => {
            if started.tunnel_id != saved_id {
                let snapshot = {
                    let mut cfg = state.config.lock().unwrap();
                    cfg.sakurafrp_tunnel_id = started.tunnel_id;
                    cfg.clone()
                };
                let _ = config::save(&snapshot);
            }
            Ok(started.status)
        }
        Err(error) => Err(format!("{error:#}")),
    }
}

#[tauri::command]
pub fn sakurafrp_status() -> sakurafrp::SakuraStatus {
    sakurafrp::status()
}

#[tauri::command]
pub fn sakurafrp_stop() -> sakurafrp::SakuraStatus {
    sakurafrp::stop()
}

#[tauri::command]
pub async fn sakurafrp_delete_tunnel(
    state: State<'_, AppState>,
    id: Option<u64>,
) -> CmdResult<sakurafrp::SakuraStatus> {
    if sakurafrp::status().running {
        return Err("请先停止樱花联机，再删除隧道".into());
    }
    let (token, saved_id) = {
        let cfg = state.config.lock().unwrap();
        (cfg.sakurafrp_token.clone(), cfg.sakurafrp_tunnel_id)
    };
    let target = id.or(saved_id).ok_or_else(|| "没有可删除的隧道".to_string())?;
    let (deleted, failed) = sakurafrp::delete_tunnel(&state.client, &token, target)
        .await
        .map_err(err)?;
    // 踢下线失败时隧道其实已经删除，同样要清掉本地保存的隧道 ID，
    // 否则下次启动会继续引用一条不存在的隧道
    if saved_id == Some(target)
        && (deleted.contains(&target) || deleted.is_empty() || failed.contains(&target))
    {
        let snapshot = {
            let mut cfg = state.config.lock().unwrap();
            cfg.sakurafrp_tunnel_id = None;
            cfg.clone()
        };
        let _ = config::save(&snapshot);
    }
    if failed.contains(&target) {
        return Err("隧道已删除但未能成功踢下线，请稍后重试".into());
    }
    Ok(sakurafrp::status())
}

#[tauri::command]
pub async fn sakurafrp_delete_tunnels(
    state: State<'_, AppState>,
    ids: Vec<u64>,
) -> CmdResult<Vec<sakurafrp::SakuraTunnel>> {
    if sakurafrp::status().running {
        return Err("请先停止樱花联机，再删除隧道".into());
    }
    if ids.is_empty() {
        return Err("请选择要删除的隧道".into());
    }
    let (token, saved_id) = {
        let cfg = state.config.lock().unwrap();
        (cfg.sakurafrp_token.clone(), cfg.sakurafrp_tunnel_id)
    };
    let (deleted, failed) = sakurafrp::delete_tunnels(&state.client, &token, &ids)
        .await
        .map_err(|error| format!("{error:#}"))?;
    let mut next_saved = saved_id;
    if let Some(managed) = saved_id {
        if ids.contains(&managed) && (deleted.contains(&managed) || failed.contains(&managed)) {
            next_saved = None;
            let snapshot = {
                let mut cfg = state.config.lock().unwrap();
                cfg.sakurafrp_tunnel_id = None;
                cfg.clone()
            };
            let _ = config::save(&snapshot);
        }
    }
    let list = sakurafrp::list_tunnels(&state.client, &token, next_saved)
        .await
        .map_err(|error| format!("{error:#}"))?;
    Ok(list)
}

#[tauri::command]
pub async fn sakurafrp_bind_tunnel(
    state: State<'_, AppState>,
    id: Option<u64>,
) -> CmdResult<Vec<sakurafrp::SakuraTunnel>> {
    if sakurafrp::status().running {
        return Err("请先停止樱花联机，再切换联机隧道".into());
    }
    let token = state.config.lock().unwrap().sakurafrp_token.clone();
    if let Some(target) = id {
        sakurafrp::validate_bindable(&state.client, &token, target)
            .await
            .map_err(|error| format!("{error:#}"))?;
    }
    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        cfg.sakurafrp_tunnel_id = id;
        cfg.clone()
    };
    config::save(&snapshot).map_err(err)?;
    sakurafrp::list_tunnels(&state.client, &token, id)
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub async fn sakurafrp_edit_tunnel(
    state: State<'_, AppState>,
    id: u64,
    local_port: u16,
    note: String,
    node_id: Option<u32>,
) -> CmdResult<Vec<sakurafrp::SakuraTunnel>> {
    if sakurafrp::status().running {
        return Err("请先停止樱花联机，再编辑隧道".into());
    }
    if local_port == 0 {
        return Err("本地端口必须在 1-65535 之间".into());
    }
    let (token, saved_id) = {
        let cfg = state.config.lock().unwrap();
        (cfg.sakurafrp_token.clone(), cfg.sakurafrp_tunnel_id)
    };
    sakurafrp::update_tunnel(&state.client, &token, id, local_port, &note, node_id)
        .await
        .map_err(|error| format!("{error:#}"))?;
    sakurafrp::list_tunnels(&state.client, &token, saved_id)
        .await
        .map_err(|error| format!("{error:#}"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

#[tauri::command]
pub fn remember_server(state: State<'_, AppState>, address: String) -> CmdResult<Config> {
    let target = lan::parse_address(&address).map_err(err)?;
    let normalized = target.address();
    let mut cfg = state.config.lock().unwrap();
    cfg.recent_servers
        .retain(|entry| entry.address != normalized);
    cfg.recent_servers.insert(
        0,
        config::ServerEntry {
            address: normalized,
            last_used: now_secs(),
        },
    );
    cfg.recent_servers.truncate(12);
    config::save(&cfg).map_err(err)?;
    Ok(cfg.clone())
}

#[tauri::command]
pub fn forget_server(state: State<'_, AppState>, address: String) -> CmdResult<Config> {
    let mut cfg = state.config.lock().unwrap();
    cfg.recent_servers.retain(|entry| entry.address != address);
    config::save(&cfg).map_err(err)?;
    Ok(cfg.clone())
}

#[tauri::command]
pub async fn server_ping(address: String) -> CmdResult<ServerPingResult> {
    let target = lan::parse_address(&address).map_err(err)?;
    ping::ping(&target, 5000).await.map_err(err)
}

#[tauri::command]
pub fn kill_game() -> CmdResult<()> {
    if let Some(pid) = launch::running_pid() {
        launch::kill(pid).map_err(err)?;
    }
    Ok(())
}

#[derive(serde::Serialize)]
pub struct BackgroundInfo {
    pub path: String,
    pub data_url: String,
}

fn image_mime(path: &std::path::Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

fn encode_background(path: &std::path::Path) -> CmdResult<String> {
    let meta = std::fs::metadata(path).map_err(err)?;
    if meta.len() > 24 * 1024 * 1024 {
        return Err("背景图片过大（上限 24 MB）".into());
    }
    let mime = image_mime(path).ok_or_else(|| "仅支持 PNG / JPG / WEBP / BMP / GIF 图片".to_string())?;
    let bytes = std::fs::read(path).map_err(err)?;
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

#[tauri::command]
pub fn import_background(path: String) -> CmdResult<BackgroundInfo> {
    let source = std::path::PathBuf::from(&path);
    encode_background(&source)?;
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let dir = crate::config::data_dir();
    std::fs::create_dir_all(&dir).map_err(err)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let target = dir.join(format!("background-{stamp}.{ext}"));
    std::fs::copy(&source, &target).map_err(err)?;
    let data_url = encode_background(&target)?;
    Ok(BackgroundInfo {
        path: target.to_string_lossy().to_string(),
        data_url,
    })
}

#[tauri::command]
pub fn background_data_url(path: String) -> CmdResult<String> {
    encode_background(std::path::Path::new(&path))
}

/// 从文件夹随机挑一张背景图，返回可直接编码的路径（PCL 式：每次启动换一张）。
#[tauri::command]
pub fn pick_background_random(dir: String) -> CmdResult<Option<String>> {
    let entries = std::fs::read_dir(&dir)
        .map_err(|e| format!("无法读取背景文件夹：{e}"))?;
    let images: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            // 超过 24 MB 的图片编码会失败，直接排除，避免随机到它就变成空白背景
            path.is_file()
                && image_mime(path).is_some()
                && std::fs::metadata(path)
                    .map(|meta| meta.len() <= 24 * 1024 * 1024)
                    .unwrap_or(false)
        })
        .collect();
    if images.is_empty() {
        return Ok(None);
    }
    // 用当前纳秒对长度取模选图：足够随机且不引入额外依赖
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize ^ d.as_secs() as usize)
        .unwrap_or(0);
    Ok(Some(images[nanos % images.len()].to_string_lossy().to_string()))
}

/* ---------- LittleSkin 同步 ---------- */

#[tauri::command]
pub fn littleskin_status() -> littleskin::StatusView {
    littleskin::status()
}

#[tauri::command]
pub fn littleskin_set_app(
    client_id: String,
    client_secret: String,
) -> CmdResult<littleskin::StatusView> {
    littleskin::set_app(client_id, client_secret).map_err(err)
}

#[tauri::command]
pub async fn littleskin_authorize(
    state: State<'_, AppState>,
) -> CmdResult<littleskin::StatusView> {
    littleskin::authorize(&state.client).await.map_err(err)
}

#[tauri::command]
pub fn littleskin_logout() -> CmdResult<()> {
    littleskin::logout().map_err(err)
}

#[tauri::command]
pub async fn littleskin_closet(
    state: State<'_, AppState>,
    page: Option<u32>,
) -> CmdResult<littleskin::ClosetPage> {
    littleskin::closet(&state.client, page.unwrap_or(1))
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn littleskin_players(
    state: State<'_, AppState>,
) -> CmdResult<Vec<littleskin::PlayerView>> {
    littleskin::players(&state.client).await.map_err(err)
}

#[tauri::command]
pub async fn littleskin_apply(
    state: State<'_, AppState>,
    pid: i64,
    tid: i64,
) -> CmdResult<()> {
    littleskin::apply(&state.client, pid, tid).await.map_err(err)
}
