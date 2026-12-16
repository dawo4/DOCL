//! BT / 磁力下载（M6）：默认关闭，只有用户手动启用后才会创建 librqbit 会话。
//!
//! 设计边界：
//! - 只接受用户粘贴的磁力链接 / `.torrent` 直链，不做磁力搜索，不做种子管理。
//! - 一个进程共用一个会话；任务完成后立即从会话移除，避免后台继续做种。
//! - 失败只影响当前任务，不触碰启动器本体；下载完只落盘，不自动安装或执行。

use crate::config::Config;
use crate::download::{self, ProgressState};
use crate::linkdl;
use anyhow::{anyhow, bail, Context, Result};
use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use serde::Serialize;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tokio::sync::Mutex;

/// 进程级会话：同一次运行里的多个 BT 任务共享 DHT 节点与监听端口。
static SESSION: Mutex<Option<Arc<Session>>> = Mutex::const_new(None);

/// 进度轮询间隔：BT 的速度与进度变化很快，太慢会让面板看起来卡住。
const POLL_INTERVAL: Duration = Duration::from_millis(400);
/// 磁力链接获取元数据可能很久，超过这个时间给一次提示（不中断）。
const METADATA_HINT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Serialize)]
pub struct TorrentResult {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub files: u32,
}

/// BT 默认保存目录：优先 bt_download_dir，其次链接下载目录，最后数据目录的 downloads。
pub fn default_dir(cfg: &Config) -> PathBuf {
    let bt = cfg.bt_download_dir.trim();
    if !bt.is_empty() {
        return PathBuf::from(bt);
    }
    let link = cfg.link_download_dir.trim();
    if !link.is_empty() {
        return PathBuf::from(link);
    }
    crate::config::data_dir().join("downloads")
}

fn resolve_dir(cfg: &Config, dir: Option<&str>) -> PathBuf {
    match dir.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => default_dir(cfg),
    }
}

/// 配置里的 KB/s → 引擎需要的字节/秒；0（不限速）对应引擎的 None。
fn limit_bps(kbps: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(kbps.saturating_mul(1024))
}

fn limits_config(cfg: &Config) -> LimitsConfig {
    LimitsConfig {
        upload_bps: limit_bps(cfg.bt_up_limit),
        download_bps: limit_bps(cfg.bt_down_limit),
    }
}

/// librqbit 9.x 的会话级限速器用 ArcSwap 存，可在运行时直接替换；
/// 下载与上传每个请求都会过一道会话级限速器，所以改限速不需要重建会话
/// （重建会连带丢掉正在跑的任务，代价远大于动态改）。
fn apply_limits_to(session: &Session, cfg: &Config) {
    let limits = limits_config(cfg);
    session.ratelimits.set_download_bps(limits.download_bps);
    session.ratelimits.set_upload_bps(limits.upload_bps);
}

/// 设置保存后立即把新限速推给已存在的会话。
/// 这里是同步命令上下文，拿不到锁（正有任务在建会话）就跳过：
/// 下一个 BT 任务开始时还会应用一次，不会漏。
pub fn apply_limits(cfg: &Config) {
    if let Ok(guard) = SESSION.try_lock() {
        if let Some(session) = guard.as_ref() {
            apply_limits_to(session, cfg);
        }
    }
}

async fn session(dir: &Path, cfg: &Config) -> Result<Arc<Session>> {
    let mut guard = SESSION.lock().await;
    if let Some(existing) = guard.as_ref() {
        return Ok(existing.clone());
    }
    std::fs::create_dir_all(dir)
        .with_context(|| format!("无法创建 BT 下载目录：{}", dir.display()))?;
    // 默认选项：开启 DHT（磁力必须）、不做会话持久化（避免重启后后台继续做种）、不主动改路由器
    let options = SessionOptions {
        ratelimits: limits_config(cfg),
        ..Default::default()
    };
    let created = Session::new_with_opts(dir.to_path_buf(), options)
        .await
        .context("创建 BT 会话失败（端口可能被占用）")?;
    *guard = Some(created.clone());
    Ok(created)
}

fn human_bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut size = value as f64;
    let mut unit = 0usize;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn percent(done: u64, total: u64) -> String {
    if total == 0 {
        return "0%".into();
    }
    format!("{:.1}%", done as f64 * 100.0 / total as f64)
}

/// 下载一个磁力链接 / `.torrent` 直链，阻塞到完成或取消。
pub async fn download(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    url: &str,
    dir: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<TorrentResult> {
    if !cfg.bt_enabled {
        bail!("BT 下载未启用：请到「设置 → 下载」打开 BT 下载后再试");
    }
    let target = url.trim();
    if target.is_empty() {
        bail!("请输入磁力链接或 .torrent 直链");
    }
    let is_magnet = target.to_ascii_lowercase().starts_with("magnet:?");
    // 磁力链接先做语法校验，避免把明显错误的链接交给引擎后长时间空转
    let display_name = if is_magnet {
        linkdl::parse_magnet(target)?.name
    } else {
        "BT 任务".to_string()
    };
    let output = resolve_dir(cfg, dir);
    std::fs::create_dir_all(&output)?;
    // `.torrent` 直链不能绕过下载域名黑名单与体积上限
    let source = if is_magnet {
        target.to_string()
    } else {
        linkdl::check_torrent_url(client, cfg, target).await?
    };
    let session = session(&output, cfg).await?;
    // 会话是复用的，任务开始前把当前设置里的限速同步进会话
    apply_limits_to(&session, cfg);

    download::begin_stage(app, &progress, format!("正在解析 {display_name}…"));
    let response = session
        .add_torrent(
            AddTorrent::from_url(source),
            Some(AddTorrentOptions {
                // 允许在已有文件上续传；BT 的分块校验会保证数据正确
                overwrite: true,
                // 会话是进程级单例（首个任务的目录已固定），这里必须逐任务指定，
                // 否则用户改过 BT 目录后新任务仍落到第一次的目录里
                output_folder: Some(output.to_string_lossy().to_string()),
                ..Default::default()
            }),
        )
        .await
        .context("添加 BT 任务失败")?;
    let handle = response
        .into_handle()
        .ok_or_else(|| anyhow!("这个 BT 任务已经在队列中"))?;
    let id = TorrentIdOrHash::Hash(handle.info_hash());
    let output_folder = handle.output_folder().to_path_buf();

    let result = monitor(app, &session, &handle, &progress).await;
    // 无论成功、失败还是取消，都从会话里移除：delete(false) 只停任务、保留已下载文件。
    // 失败只记日志：文件已经落盘，不能因为停不掉做种就把任务标成失败
    if let Err(err) = session.delete(id, false).await {
        eprintln!("BT 任务移除失败（可能仍在做种）：{err}");
    }
    let result = result?;
    Ok(TorrentResult {
        path: output_folder.to_string_lossy().to_string(),
        name: result.0,
        size: result.1,
        files: result.2,
    })
}

/// 等待任务结束，持续把进度写进统一任务面板。
async fn monitor(
    app: &AppHandle,
    session: &Arc<Session>,
    handle: &Arc<librqbit::ManagedTorrent>,
    progress: &Arc<ProgressState>,
) -> Result<(String, u64, u32)> {
    let started = Instant::now();
    let mut last_bytes = 0u64;
    let mut last_tick = Instant::now();
    let mut hinted = false;
    progress.begin_phase(1, 0);

    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            // 移除任务统一由 download() 收尾，这里只负责退出等待
            bail!("已取消");
        }
        let stats = handle.stats();
        if let Some(error) = stats.error.clone() {
            bail!("BT 下载失败：{error}");
        }

        let total = stats.total_bytes;
        let done = stats.progress_bytes;
        if total > 0 {
            progress.bytes_total.store(total, Ordering::Relaxed);
            progress.bytes_done.store(done, Ordering::Relaxed);
        }

        let elapsed = last_tick.elapsed().as_secs_f64();
        if elapsed >= 1.0 {
            let speed = ((done.saturating_sub(last_bytes)) as f64 / elapsed) as u64;
            last_bytes = done;
            last_tick = Instant::now();
            let message = if total == 0 {
                "正在获取种子元数据…".to_string()
            } else {
                format!(
                    "BT 下载中 · {} · {}/s · {}",
                    percent(done, total),
                    human_bytes(speed),
                    if matches!(stats.state, librqbit::TorrentStatsState::Paused) {
                        "已暂停"
                    } else {
                        "运行中"
                    }
                )
            };
            progress.set_message(message);
        }

        if total == 0 && !hinted && started.elapsed() >= METADATA_HINT {
            hinted = true;
            download::emit_now(app, progress);
            progress.set_message("还在等种子元数据：磁力链接需要时间找 peer，也可以改用 .torrent 直链");
        }

        if stats.finished {
            let name = handle.name().unwrap_or_else(|| "BT 任务".into());
            let files = stats.file_progress.len() as u32;
            progress.bytes_total.store(total, Ordering::Relaxed);
            progress.bytes_done.store(total, Ordering::Relaxed);
            progress.files_total.store(1, Ordering::Relaxed);
            progress.files_done.store(1, Ordering::Relaxed);
            progress.set_message(format!("下载完成 · {}", human_bytes(total)));
            return Ok((name, total, files));
        }

        // 复用统一下载队列的暂停/继续按钮
        let want_pause = progress.paused.load(Ordering::Relaxed);
        if want_pause && !handle.is_paused() {
            let _ = session.pause(handle).await;
        } else if !want_pause && handle.is_paused() {
            let _ = session.unpause(handle).await;
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 进程退出前主动停掉会话，避免监听端口悬挂。
#[allow(dead_code)]
pub async fn shutdown() {
    let mut guard = SESSION.lock().await;
    if let Some(session) = guard.take() {
        session.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_percent() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(percent(0, 0), "0%");
        assert_eq!(percent(1, 4), "25.0%");
    }

    /// KB/s 转字节/秒：0 表示不限速（引擎用 None），溢出按上限截断
    #[test]
    fn converts_kbps_limits() {
        assert_eq!(limit_bps(0), None);
        assert_eq!(limit_bps(1).map(NonZeroU32::get), Some(1024));
        assert_eq!(limit_bps(2048).map(NonZeroU32::get), Some(2 * 1024 * 1024));
        assert_eq!(limit_bps(u32::MAX).map(NonZeroU32::get), Some(u32::MAX));

        let mut cfg = Config::default();
        assert!(limits_config(&cfg).download_bps.is_none());
        cfg.bt_down_limit = 512;
        cfg.bt_up_limit = 64;
        let limits = limits_config(&cfg);
        assert_eq!(limits.download_bps.map(NonZeroU32::get), Some(512 * 1024));
        assert_eq!(limits.upload_bps.map(NonZeroU32::get), Some(64 * 1024));
    }

    /// 默认目录优先级：BT 目录 → 链接下载目录 → 数据目录下的 downloads
    #[test]
    fn resolves_default_directory() {
        let mut cfg = Config::default();
        assert_eq!(default_dir(&cfg), crate::config::data_dir().join("downloads"));
        cfg.link_download_dir = "D:\\link".into();
        assert_eq!(default_dir(&cfg), PathBuf::from("D:\\link"));
        cfg.bt_download_dir = "D:\\bt".into();
        assert_eq!(default_dir(&cfg), PathBuf::from("D:\\bt"));
    }
}
