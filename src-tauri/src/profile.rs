//! 自定义版本清单（profile）安装：给一份 `version.json`，把 jar / 库 / natives / 资源装齐。
//!
//! 与 `install_version` 的区别：那份只装原版，遇到 `inheritsFrom` 直接拒绝；
//! 这里同时支持「继承原版的加载器清单」和「不带 `inheritsFrom` 的自包含清单」，
//! 供 Cleanroom 安装包与 Prism 实例导入复用。

use crate::config::Config;
use crate::download::{self, FileTask, ProgressState};
use crate::install::{self, InstalledVersion};
use crate::models::{AssetIndexFile, DoclMeta, VersionDetail};
use anyhow::{anyhow, bail, Context, Result};
use sha1::{Digest, Sha1};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::AppHandle;

/// `version.json` 与 `install_profile.json` 这类小清单的大小上限
const META_LIMIT: u64 = 8 * 1024 * 1024;
/// 安装器内嵌单个库的大小上限，防止异常压缩包把内存撑爆
const EMBEDDED_LIBRARY_LIMIT: u64 = 128 * 1024 * 1024;

/// Cleanroom 的 GitHub release 列表（Atom 公开可用，不走会限流的 REST API）
const CLEANROOM_RELEASES: &str = "https://github.com/CleanroomMC/Cleanroom/releases.atom";

/// LiteLoader 在 Prism meta 里的组件 uid 与官方快照仓库
const LITELOADER_UID: &str = "com.mumfrey.liteloader";
const LITELOADER_SNAPSHOTS: &str =
    "https://repo.mumfrey.com/content/repositories/snapshots/com/mumfrey/liteloader/";

/// 已有文件是否真的可复用：清单给了 SHA1 就按 SHA1 校验，
/// 否则只看长度。旧版 Forge 清单里的库长度缺失，只有 SHA1 能挡住残缺文件。
async fn download_up_to_date(dest: &Path, size: u64, sha1: &str) -> bool {
    let Ok(meta) = std::fs::metadata(dest) else {
        return false;
    };
    if size > 0 && meta.len() != size {
        return false;
    }
    download::sha1_matches(dest, sha1).await
}

/// 按一份版本清单安装成可启动的版本。
///
/// 清单里的路径与下载地址都来自外部，落盘前统一校验；
/// 继承原版的清单会先确保父版本已安装，自包含清单则自己下 client jar。
pub async fn install_profile(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    detail: &VersionDetail,
    meta: &DoclMeta,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let game_root = cfg.game_root();
    let version_dir = game_root.join("versions").join(version_id);
    let json_path = version_dir.join(format!("{version_id}.json"));
    if json_path.exists() {
        bail!("版本 {version_id} 已存在，请换一个实例名");
    }
    if progress.is_cancelled() {
        bail!("安装已取消");
    }

    // 1) 先写清单：后面的步骤都按这份 json 落盘，失败时也能看出装到哪一步
    progress.set_message("正在写入版本清单…");
    let dir_existed = version_dir.exists();
    tokio::fs::create_dir_all(&version_dir).await?;
    let mut written = detail.clone();
    // 调用方可能改过版本 id（自定义 profile 安装），目录名与清单必须一致
    written.id = version_id.to_string();
    written.docl = Some(meta.clone());
    // 补写 PCL 等外部启动器识别版本所需的 clientVersion
    if written
        .client_version
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        let candidate = if !meta.game_version.trim().is_empty() {
            meta.game_version.trim().to_string()
        } else if written.inherits_from.is_none() {
            install::context_from(version_id, &written, &[]).0
        } else {
            String::new()
        };
        if install::looks_like_mc_version(&candidate) {
            written.client_version = Some(candidate);
        }
    }
    crate::config::write_atomic(&json_path, &serde_json::to_vec_pretty(&written)?)
        .with_context(|| format!("写入版本清单失败：{}", json_path.display()))?;

    let outcome =
        install_profile_files(app, client, cfg, version_id, &version_dir, detail, progress).await;
    if outcome.is_err() {
        // 失败时删掉清单：否则半成品会被当成「已安装」，重试直接命中「已存在」
        let _ = tokio::fs::remove_file(&json_path).await;
        // 本次新建的目录整个收回，避免 versions 下留下只有 jar 的残骸
        if !dir_existed {
            let _ = tokio::fs::remove_dir_all(&version_dir).await;
        }
    }
    outcome
}

/// 清单写入后的安装步骤：原版底座、client jar、库、资源、日志配置与本地库。
async fn install_profile_files(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    version_dir: &Path,
    detail: &VersionDetail,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let game_root = cfg.game_root();
    // 2) 原版底座
    if let Some(parent) = detail.inherits_from.as_deref() {
        if !install::is_installed(cfg, parent) {
            progress.set_message(format!("正在安装原版 {parent}…"));
            install::install_version(app, client, cfg, parent, progress.clone()).await?;
        }
    }

    // 3) 自包含清单的 client jar
    if detail.inherits_from.is_none() {
        if let Some(dl) = detail.downloads.as_ref().and_then(|d| d.client.as_ref()) {
            let dest = version_dir.join(format!("{version_id}.jar"));
            let up_to_date = download_up_to_date(&dest, dl.size, &dl.sha1).await;
            if !up_to_date {
                progress.set_message("正在下载游戏本体…");
                download::run_tasks(
                    app,
                    client,
                    vec![FileTask {
                        alternates: Vec::new(),
                        url: dl.url.clone(),
                        dest,
                        sha1: Some(dl.sha1.clone()),
                        size: dl.size,
                        label: format!("{version_id}.jar"),
                    }],
                    1,
                    cfg.use_mirror(),
                    progress.clone(),
                )
                .await?;
            }
        }
    }

    // 4) 依赖库（含 natives classifier）
    if progress.is_cancelled() {
        bail!("安装已取消");
    }
    progress.set_message("正在准备依赖库…");
    let mut tasks: Vec<FileTask> = Vec::new();
    for lib in &detail.libraries {
        if !install::rules_allow(lib.rules.as_ref()) {
            continue;
        }
        let native = install::library_is_native(lib);
        let chosen = if native {
            install::library_native_download(lib)
        } else {
            install::library_artifact(lib)
        };
        let Some((dl, path)) = chosen else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let Some(relative) = safe_library_path(&path) else {
            bail!("库 {} 的路径不合法：{path}", lib.name);
        };
        let dest = game_root.join("libraries").join(relative);
        let up_to_date = download_up_to_date(&dest, dl.size, &dl.sha1).await;
        if up_to_date {
            continue;
        }
        // 安装器内嵌库（如 Cleanroom 主库）在清单里下载地址为空，已经由
        // extract_embedded_libraries 解出并校验过；其余非 https 地址仍然拒绝
        if !dl.url.starts_with("https://") {
            bail!("库 {} 的下载地址不是 https：{}", lib.name, dl.url);
        }
        tasks.push(FileTask {
            alternates: Vec::new(),
            url: dl.url,
            dest,
            sha1: Some(dl.sha1),
            size: dl.size,
            label: lib.name.clone(),
        });
    }
    if !tasks.is_empty() {
        download::run_tasks(
            app,
            client,
            tasks,
            cfg.concurrency as usize,
            cfg.use_mirror(),
            progress.clone(),
        )
        .await?;
    }

    // 5) 资源索引与资源文件；与 install_version 的资源下载保持一致，改一处要同步另一处
    let mut asset_failures: Vec<String> = Vec::new();
    if let Some(index_ref) = &detail.asset_index {
        if progress.is_cancelled() {
            bail!("安装已取消");
        }
        progress.set_message("正在获取资源索引…");
        let raw = download::get_bytes_race(
            client,
            &index_ref.url,
            cfg.use_mirror(),
            Some(&progress),
            3,
            1500,
        )
        .await?;
        let index: AssetIndexFile =
            serde_json::from_slice(&raw).context("解析资源索引失败")?;
        if index.objects.is_empty() {
            bail!("资源索引 {} 为空", index_ref.id);
        }
        let index_path = game_root
            .join("assets")
            .join("indexes")
            .join(format!("{}.json", index_ref.id));
        if let Some(parent) = index_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&index_path, &raw).await?;

        let mut asset_tasks = Vec::new();
        for (name, obj) in &index.objects {
            if obj.hash.len() < 2 {
                continue;
            }
            asset_tasks.push(FileTask {
                alternates: Vec::new(),
                url: format!(
                    "https://resources.download.minecraft.net/{}/{}",
                    &obj.hash[..2],
                    obj.hash
                ),
                dest: game_root
                    .join("assets")
                    .join("objects")
                    .join(&obj.hash[..2])
                    .join(&obj.hash),
                sha1: Some(obj.hash.clone()),
                size: obj.size,
                label: name.clone(),
            });
        }
        progress.set_message(format!("正在下载 {} 个资源文件…", asset_tasks.len()));
        let outcome = download::run_tasks_reporting(
            app,
            client,
            asset_tasks,
            cfg.concurrency as usize,
            cfg.use_mirror(),
            progress.clone(),
        )
        .await?;
        asset_failures = outcome.failed.into_iter().map(|(label, _)| label).collect();
    }

    // 6) 日志配置
    if let Some(logging) = detail.logging.as_ref().and_then(|l| l.client.as_ref()) {
        let name = logging
            .file
            .url
            .rsplit('/')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or("log4j.xml");
        download::run_tasks(
            app,
            client,
            vec![FileTask {
                alternates: Vec::new(),
                url: logging.file.url.clone(),
                dest: game_root
                    .join("assets")
                    .join("log_configs")
                    .join(name),
                sha1: Some(logging.file.sha1.clone()),
                size: logging.file.size,
                label: "日志配置".into(),
            }],
            1,
            cfg.use_mirror(),
            progress.clone(),
        )
        .await?;
    }

    // 7) 解压本地库
    if progress.is_cancelled() {
        bail!("安装已取消");
    }
    progress.set_message("正在解压本地库…");
    install::ensure_natives(cfg, version_id, detail)?;

    if asset_failures.is_empty() {
        progress.set_message("安装完成");
    } else {
        let sample = asset_failures
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        progress.set_message(format!(
            "安装完成，{} 个资源文件缺失（{sample}）。缺音效/贴图不影响启动",
            asset_failures.len()
        ));
    }
    progress.active.store(false, Ordering::Relaxed);
    download::emit_now(app, &progress);

    installed_from_detail(cfg, version_id)
}

/// 读压缩包根目录的 `version.json`。
///
/// 精确匹配文件名，避免命中 `META-INF/.../version.json`；
/// `id` 缺失时给出明确提示，否则 serde 的报错对用户没有意义。
pub fn read_version_json(archive_path: &Path) -> Result<VersionDetail> {
    let mut archive = crate::ziputil::open(archive_path)
        .with_context(|| format!("无法打开 {}", archive_path.display()))?;
    let mut entry = archive
        .by_name("version.json")
        .context("压缩包里没有根目录的 version.json")?;
    if entry.size() > META_LIMIT {
        bail!(
            "version.json 过大（{:.1} MB）",
            entry.size() as f64 / 1024.0 / 1024.0
        );
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes)?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).context("version.json 不是合法 JSON")?;
    let id = value
        .get("id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("");
    if id.is_empty() {
        bail!("version.json 缺少 id");
    }
    serde_json::from_value(value).context("解析 version.json 失败")
}

/// 读安装器里的 `install_profile.json` 的 `minecraft` 字段（Forge 系安装器格式）。
pub fn read_install_profile_minecraft(archive_path: &Path) -> Option<String> {
    let mut archive = crate::ziputil::open(archive_path).ok()?;
    let mut entry = archive.by_name("install_profile.json").ok()?;
    if entry.size() > META_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("minecraft")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 推断 Cleanroom 对应的原版版本号。
///
/// Cleanroom 的 `assets` 是 `1.12`、库坐标里也没有原版版本串，
/// 只能优先看安装器的 `install_profile.json`，再退回清单里的字段。
pub fn cleanroom_game_version(detail: &VersionDetail, install_profile_mc: Option<&str>) -> String {
    if let Some(value) = install_profile_mc
        .map(str::trim)
        .filter(|value| looks_like_game_version(value))
    {
        return value.to_string();
    }
    if let Some(value) = detail
        .client_version
        .as_deref()
        .map(str::trim)
        .filter(|value| looks_like_game_version(value))
    {
        return value.to_string();
    }
    if let Some(value) = detail
        .assets
        .as_deref()
        .map(str::trim)
        .filter(|value| looks_like_game_version(value))
    {
        return value.to_string();
    }
    String::new()
}

/// 读取 Cleanroom 的版本列表（来自 GitHub releases.atom）。
pub async fn cleanroom_versions(
    client: &reqwest::Client,
) -> Result<Vec<install::LoaderVersion>> {
    // GitHub 直连不稳定，竞速请求让官方与加速镜像同时跑，谁先返回用谁
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        download::get_bytes_race(client, CLEANROOM_RELEASES, true, None, 2, 800),
    )
    .await
    .map_err(|_| anyhow!("获取 Cleanroom 版本列表失败，请检查网络或代理"))?
    .map_err(|_| anyhow!("获取 Cleanroom 版本列表失败，请检查网络或代理"))?;
    let text = String::from_utf8_lossy(&bytes);
    let releases = parse_release_feed(&text);
    if releases.is_empty() {
        bail!("没有找到 Cleanroom 的正式版本");
    }
    let recommended = releases
        .iter()
        .find(|(version, _)| !is_pre_release(version))
        .map(|(version, _)| version.clone())
        .or_else(|| releases.first().map(|(version, _)| version.clone()));
    Ok(releases
        .into_iter()
        .map(|(version, _)| install::LoaderVersion {
            recommended: Some(&version) == recommended.as_ref(),
            version,
        })
        .collect())
}

/* ---------- LiteLoader ---------- */

#[derive(Debug, serde::Deserialize)]
struct PrismComponentIndex {
    #[serde(default)]
    versions: Vec<PrismComponentEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct PrismComponentEntry {
    version: String,
    #[serde(default)]
    recommended: bool,
    #[serde(default)]
    requires: Vec<PrismRequirement>,
}

#[derive(Debug, serde::Deserialize)]
struct PrismRequirement {
    uid: String,
    #[serde(default)]
    equals: Option<String>,
}

/// 从 Prism 组件索引里挑出适配指定原版版本的 LiteLoader。
fn parse_liteloader_index(
    bytes: &[u8],
    game_version: &str,
) -> Result<Vec<install::LoaderVersion>> {
    let index: PrismComponentIndex =
        serde_json::from_slice(bytes).context("解析 LiteLoader 版本列表失败")?;
    let list: Vec<install::LoaderVersion> = index
        .versions
        .into_iter()
        .filter(|entry| {
            entry.requires.iter().any(|requirement| {
                requirement.uid == "net.minecraft"
                    && requirement.equals.as_deref() == Some(game_version)
            })
        })
        .map(|entry| install::LoaderVersion {
            recommended: entry.recommended,
            version: entry.version,
        })
        .collect();
    if list.is_empty() {
        bail!("LiteLoader 没有适配 {game_version} 的版本");
    }
    Ok(list)
}

pub async fn liteloader_versions(
    client: &reqwest::Client,
    game_version: &str,
) -> Result<Vec<install::LoaderVersion>> {
    let url = format!("https://meta.prismlauncher.org/v1/{LITELOADER_UID}/index.json");
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        download::get_bytes(client, &url, false),
    )
    .await
    .map_err(|_| anyhow!("获取 LiteLoader 版本列表超时，请检查网络或代理"))?
    .map_err(|_| anyhow!("获取 LiteLoader 版本列表失败，请检查网络或代理"))?;
    parse_liteloader_index(&bytes, game_version)
}

/// 读取 Prism meta 里的 LiteLoader 组件 patch。
pub async fn liteloader_patch(
    client: &reqwest::Client,
    version: &str,
) -> Result<serde_json::Value> {
    let url = format!("https://meta.prismlauncher.org/v1/{LITELOADER_UID}/{version}.json");
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        download::get_bytes(client, &url, false),
    )
    .await
    .map_err(|_| anyhow!("获取 LiteLoader 配置超时，请检查网络或代理"))?
    .map_err(|_| anyhow!("获取 LiteLoader 配置失败，请检查网络或代理"))?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).context("解析 LiteLoader 配置失败")?;
    if !value
        .get("libraries")
        .map(serde_json::Value::is_array)
        .unwrap_or(false)
    {
        bail!("LiteLoader 配置缺少依赖库列表");
    }
    Ok(value)
}

/// 快照版本的文件名：liteloader-<基础版本>-<timestamp>-<build>.jar
fn snapshot_jar_name(version: &str, timestamp: &str, build: &str) -> String {
    let base = version.trim_end_matches("-SNAPSHOT");
    format!("liteloader-{base}-{timestamp}-{build}.jar")
}

/// LiteLoader 官方仓库没有稳定的快照文件名，需要先读 maven-metadata.xml。
pub async fn liteloader_jar_url(client: &reqwest::Client, version: &str) -> Result<String> {
    if !version.ends_with("-SNAPSHOT") {
        return Ok(format!(
            "{LITELOADER_SNAPSHOTS}{version}/liteloader-{version}.jar"
        ));
    }
    let url = format!("{LITELOADER_SNAPSHOTS}{version}/maven-metadata.xml");
    let bytes = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        download::get_bytes(client, &url, false),
    )
    .await
    .map_err(|_| anyhow!("获取 LiteLoader 快照信息超时"))?
    .map_err(|_| anyhow!("获取 LiteLoader 快照信息失败，请检查网络或代理"))?;
    let text = String::from_utf8_lossy(&bytes);
    let timestamp = between(&text, "<timestamp>", "</timestamp>")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .context("LiteLoader 快照信息缺少 timestamp")?;
    let build = between(&text, "<buildNumber>", "</buildNumber>")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .context("LiteLoader 快照信息缺少 buildNumber")?;
    Ok(format!(
        "{LITELOADER_SNAPSHOTS}{version}/{}",
        snapshot_jar_name(version, &timestamp, &build)
    ))
}

/// 解析 GitHub releases.atom，返回（版本号, 更新时间），按版本号降序。
pub fn parse_release_feed(text: &str) -> Vec<(String, String)> {    let mut releases: Vec<(String, String)> = Vec::new();
    for entry in text.split("<entry>").skip(1) {
        let updated = between(entry, "<updated>", "</updated>").unwrap_or_default();
        let title = between(entry, "<title>", "</title>").unwrap_or_default();
        let id = between(entry, "<id>", "</id>").unwrap_or_default();
        let tag = [title.trim(), id.rsplit('/').next().unwrap_or("").trim()]
            .into_iter()
            .find(|value| is_release_tag(value));
        if let Some(tag) = tag {
            releases.push((
                tag.trim_start_matches('v').to_string(),
                updated.trim().to_string(),
            ));
        }
    }
    releases.sort_by_key(|(version, _)| std::cmp::Reverse(version_key(version)));
    releases
}

/// 把安装器内嵌的库解出到 `libraries`。
///
/// Forge 系安装器会把随包携带的库放在安装器内的 `maven/<maven 路径>` 下，
/// 对应的 `version.json` 条目 `downloads.artifact.url` 为空（例如 Cleanroom 的
/// `com.cleanroommc:cleanroom`）。官方安装器同样从内嵌文件复制；这里校验 SHA1
/// 后落盘，随后 `install_profile_files` 会按「已是最新」跳过下载地址检查。
fn extract_embedded_libraries(archive: &Path, cfg: &Config, detail: &VersionDetail) -> Result<()> {
    let libraries_dir = cfg.game_root().join("libraries");
    let mut opened: Option<zip::ZipArchive<std::fs::File>> = None;
    for lib in &detail.libraries {
        let Some((dl, path)) = install::library_artifact(lib) else {
            continue;
        };
        if !dl.url.is_empty() || path.is_empty() {
            continue;
        }
        let Some(relative) = safe_library_path(&path) else {
            bail!("库 {} 的路径不合法：{path}", lib.name);
        };
        let entry_name = format!("maven/{}", path.replace('\\', "/"));
        let zip = match opened.as_mut() {
            Some(zip) => zip,
            None => {
                let handle = crate::ziputil::open(archive)
                    .with_context(|| format!("无法打开 {}", archive.display()))?;
                opened.insert(handle)
            }
        };
        let mut entry = zip.by_name(&entry_name).with_context(|| {
            format!(
                "库 {} 没有下载地址，且安装器内缺少 {entry_name}",
                lib.name
            )
        })?;
        if entry.size() > EMBEDDED_LIBRARY_LIMIT {
            bail!("安装器内嵌库 {} 过大（{} 字节）", lib.name, entry.size());
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes)?;
        if !dl.sha1.is_empty() {
            let actual = format!("{:x}", Sha1::digest(&bytes));
            if !actual.eq_ignore_ascii_case(&dl.sha1) {
                bail!("安装器内嵌库 {} 校验失败，安装包可能已损坏", lib.name);
            }
        }
        let dest = libraries_dir.join(relative);
        crate::config::write_atomic(&dest, &bytes)
            .with_context(|| format!("写入内嵌库失败：{}", dest.display()))?;
    }
    Ok(())
}

/// 一键安装 Cleanroom 指定版本。
///
/// 缺少 Java 时不偷偷装（那是几十 MB 的下载），用 `NEED_JAVA:<大版本>` 交给前端弹窗。
pub async fn install_cleanroom(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version: &str,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let tag = version.trim().trim_start_matches('v');
    if tag.is_empty() {
        bail!("请选择 Cleanroom 版本");
    }
    let dir = crate::config::data_dir().join("temp").join("cleanroom");
    tokio::fs::create_dir_all(&dir).await?;
    let jar = dir.join(format!("cleanroom-{tag}-installer.jar"));
    let url = format!(
        "https://github.com/CleanroomMC/Cleanroom/releases/download/{tag}/cleanroom-{tag}-installer.jar"
    );

    progress.set_message(format!("正在下载 Cleanroom {tag} 安装包…"));
    // 先删旧文件，避免上一次的半截包被当成已完成
    let _ = tokio::fs::remove_file(&jar).await;
    download::run_tasks(
        app,
        client,
        vec![FileTask {
            alternates: Vec::new(),
            url,
            dest: jar.clone(),
            sha1: None,
            size: 0,
            label: format!("Cleanroom {tag} 安装包"),
        }],
        1,
        cfg.use_mirror(),
        progress.clone(),
    )
    .await?;
    let size = tokio::fs::metadata(&jar)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    if !(5 * 1024 * 1024..=60 * 1024 * 1024).contains(&size) {
        let _ = tokio::fs::remove_file(&jar).await;
        bail!("Cleanroom 安装包大小异常（{size} 字节），请稍后重试");
    }

    let detail = read_version_json(&jar)?;
    let id = detail.id.clone();
    if install::is_installed(cfg, &id) {
        let _ = tokio::fs::remove_file(&jar).await;
        return installed_from_detail(cfg, &id);
    }

    let required = detail.required_java();
    if crate::launch::find_java(cfg, required).is_err() {
        let _ = tokio::fs::remove_file(&jar).await;
        bail!("NEED_JAVA:{required}");
    }

    // 主库内嵌在安装器 maven/ 下（清单里 url 为空），先解出到 libraries
    if let Err(error) = extract_embedded_libraries(&jar, cfg, &detail) {
        let _ = tokio::fs::remove_file(&jar).await;
        return Err(error);
    }

    let install_mc = read_install_profile_minecraft(&jar);
    let game_version = cleanroom_game_version(&detail, install_mc.as_deref());
    let meta = DoclMeta {
        game_version,
        loader: "cleanroom".into(),
        source: Some("cleanroom".into()),
    };
    let result = install_profile(app, client, cfg, &id, &detail, &meta, progress).await;
    let _ = tokio::fs::remove_file(&jar).await;
    result
}

/// 把已安装的版本整理成版本页需要的结构。
fn installed_from_detail(cfg: &Config, version_id: &str) -> Result<InstalledVersion> {
    let merged = install::resolve_detail(cfg, version_id)?;
    let (game_version, loader) =
        install::context_from(version_id, &merged.detail, &merged.chain);
    let jar_path = cfg
        .game_root()
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.jar"));
    Ok(InstalledVersion {
        dependency: false,
        id: version_id.to_string(),
        kind: if merged.detail.kind.is_empty() {
            "release".into()
        } else {
            merged.detail.kind.clone()
        },
        jar_size: std::fs::metadata(&jar_path)
            .map(|meta| meta.len())
            .unwrap_or(0),
        has_jar: jar_path.exists(),
        last_modified: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0),
        java_major: merged.detail.required_java(),
        game_version,
        loader,
        warning: None,
    })
}

/// 库路径来自外部清单：拒绝绝对路径、盘符与 `..`，防止写到游戏目录之外。
fn safe_library_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(value) => out.push(value),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn between(text: &str, start: &str, end: &str) -> Option<String> {
    let from = text.find(start)? + start.len();
    let rest = &text[from..];
    let to = rest.find(end)?;
    Some(rest[..to].to_string())
}

/// tag 必须能解析成「数字.数字.数字」开头的版本号；`nightly` 之类丢弃。
fn is_release_tag(value: &str) -> bool {
    let version = value.trim().trim_start_matches('v');
    let core = version
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    parts
        .iter()
        .take(3)
        .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
}

fn is_pre_release(version: &str) -> bool {
    let lower = version.to_ascii_lowercase();
    lower.contains("-alpha") || lower.contains("-beta") || lower.contains("-rc")
}

/// 资源索引名形如 `1.12` / `1.12.2`；`5`、`legacy` 不算。
fn looks_like_game_version(value: &str) -> bool {
    value.contains('.') && value.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
}

fn version_key(value: &str) -> Vec<u64> {
    value
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "docl-profile-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn reads_version_json_from_root() {
        let dir = temp_path("root");
        let zip = dir.join("pack.jar");
        write_zip(
            &zip,
            &[(
                "version.json",
                br#"{"id":"Cleanroom-1.0.0","mainClass":"top.outlands.foundation.boot.Foundation"}"#
                    .to_vec(),
            )],
        );
        let detail = read_version_json(&zip).unwrap();
        assert_eq!(detail.id, "Cleanroom-1.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_version_json_in_subdir() {
        let dir = temp_path("subdir");
        let zip = dir.join("pack.jar");
        write_zip(&zip, &[("META-INF/version.json", b"{\"id\":\"x\"}".to_vec())]);
        assert!(read_version_json(&zip).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversized_version_json() {
        let dir = temp_path("huge");
        let zip = dir.join("pack.jar");
        let mut big = vec![b' '; (META_LIMIT + 1) as usize];
        big[0] = b'{';
        big[1] = b'}';
        write_zip(&zip, &[("version.json", big)]);
        assert!(read_version_json(&zip).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsafe_library_paths() {
        assert!(safe_library_path("../../x.jar").is_none());
        assert!(safe_library_path("C:\\x.jar").is_none());
        assert!(safe_library_path("/etc/x").is_none());
        assert_eq!(
            safe_library_path("com/example/a/1.0/a-1.0.jar").unwrap(),
            PathBuf::from("com/example/a/1.0/a-1.0.jar")
        );
    }

    #[test]
    fn parses_release_feed_and_drops_bad_tags() {
        let feed = r#"
            <feed>
              <entry><title>0.7.14-alpha</title><updated>2026-01-01T00:00:00Z</updated>
                <id>tag:github.com,2008:Repository/1/0.7.14-alpha</id></entry>
              <entry><title>v0.7.16-alpha</title><updated>2026-02-02T00:00:00Z</updated>
                <id>tag:github.com,2008:Repository/1/v0.7.16-alpha</id></entry>
              <entry><title>nightly</title><updated>2026-03-03T00:00:00Z</updated>
                <id>tag:github.com,2008:Repository/1/nightly</id></entry>
            </feed>
        "#;
        let releases = parse_release_feed(feed);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].0, "0.7.16-alpha");
        assert_eq!(releases[1].0, "0.7.14-alpha");
    }

    #[test]
    fn infers_cleanroom_game_version() {
        let detail: VersionDetail = serde_json::from_value(serde_json::json!({
            "id": "Cleanroom-0.7.16-alpha",
            "clientVersion": "1.12.2",
            "assets": "1.12",
        }))
        .unwrap();
        assert_eq!(cleanroom_game_version(&detail, Some("1.12.2")), "1.12.2");
        assert_eq!(cleanroom_game_version(&detail, None), "1.12.2");

        let assets_only: VersionDetail = serde_json::from_value(serde_json::json!({
            "id": "Cleanroom-0.7.16-alpha",
            "assets": "1.12",
        }))
        .unwrap();
        assert_eq!(cleanroom_game_version(&assets_only, None), "1.12");

        let empty: VersionDetail = serde_json::from_value(serde_json::json!({
            "id": "Cleanroom-0.7.16-alpha",
            "assets": "5",
        }))
        .unwrap();
        assert_eq!(cleanroom_game_version(&empty, None), "");
    }

    /// 只挑 requires 里 net.minecraft 等于目标版本的那个 LiteLoader
    #[test]
    fn parses_liteloader_index_for_game_version() {
        let index = br#"{"versions":[
            {"version":"1.12.2-SNAPSHOT","recommended":true,"requires":[{"uid":"net.minecraft","equals":"1.12.2"}]},
            {"version":"1.11.2-SNAPSHOT","requires":[{"uid":"net.minecraft","equals":"1.11.2"}]}
        ]}"#;
        let list = parse_liteloader_index(index, "1.12.2").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].version, "1.12.2-SNAPSHOT");
        assert!(list[0].recommended);
        assert!(parse_liteloader_index(index, "1.10.2").is_err());
    }

    /// 快照 jar 的文件名带 timestamp 与 buildNumber，不能直接用版本号拼
    #[test]
    fn builds_liteloader_snapshot_jar_name() {
        assert_eq!(
            snapshot_jar_name("1.12.2-SNAPSHOT", "20171128.144431", "4"),
            "liteloader-1.12.2-20171128.144431-4.jar"
        );
    }

    fn embedded_library_detail(sha1: &str, size: u64) -> VersionDetail {
        serde_json::from_value(serde_json::json!({
            "id": "Cleanroom-1.0.0",
            "libraries": [{
                "name": "com.cleanroommc:cleanroom:0.6.13-alpha",
                "downloads": {
                    "artifact": {
                        "path": "com/cleanroommc/cleanroom/0.6.13-alpha/cleanroom-0.6.13-alpha.jar",
                        "url": "",
                        "sha1": sha1,
                        "size": size
                    }
                }
            }]
        }))
        .unwrap()
    }

    /// Cleanroom 清单里主库下载地址为空，必须从安装器内嵌 maven/ 解出
    #[test]
    fn extracts_embedded_library_when_url_is_empty() {
        let dir = temp_path("embedded");
        let mut cfg = Config::default();
        cfg.game_dir = dir.join("game").to_string_lossy().to_string();
        let payload = b"embedded-cleanroom-jar".to_vec();
        let sha1 = format!("{:x}", Sha1::digest(&payload));
        let jar = dir.join("installer.jar");
        write_zip(
            &jar,
            &[
                (
                    "version.json",
                    serde_json::to_vec(&embedded_library_detail(
                        &sha1,
                        payload.len() as u64,
                    ))
                    .unwrap(),
                ),
                (
                    "maven/com/cleanroommc/cleanroom/0.6.13-alpha/cleanroom-0.6.13-alpha.jar",
                    payload.clone(),
                ),
            ],
        );
        let detail = read_version_json(&jar).unwrap();
        extract_embedded_libraries(&jar, &cfg, &detail).unwrap();
        let dest = cfg.game_root().join(
            "libraries/com/cleanroommc/cleanroom/0.6.13-alpha/cleanroom-0.6.13-alpha.jar",
        );
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 内嵌文件缺失或 SHA1 不符时必须报错，不能悄悄装一个坏库
    #[test]
    fn rejects_broken_embedded_library() {
        let dir = temp_path("embedded-bad");
        let mut cfg = Config::default();
        cfg.game_dir = dir.join("game").to_string_lossy().to_string();
        let payload = b"wrong-bytes".to_vec();

        let missing = dir.join("missing.jar");
        write_zip(
            &missing,
            &[(
                "version.json",
                serde_json::to_vec(&embedded_library_detail("", 0)).unwrap(),
            )],
        );
        let detail = read_version_json(&missing).unwrap();
        assert!(extract_embedded_libraries(&missing, &cfg, &detail).is_err());

        let corrupt = dir.join("corrupt.jar");
        write_zip(
            &corrupt,
            &[
                (
                    "version.json",
                    serde_json::to_vec(&embedded_library_detail(
                        "0000000000000000000000000000000000000000",
                        payload.len() as u64,
                    ))
                    .unwrap(),
                ),
                (
                    "maven/com/cleanroommc/cleanroom/0.6.13-alpha/cleanroom-0.6.13-alpha.jar",
                    payload.clone(),
                ),
            ],
        );
        let detail = read_version_json(&corrupt).unwrap();
        assert!(extract_embedded_libraries(&corrupt, &cfg, &detail).is_err());
        let dest = cfg.game_root().join(
            "libraries/com/cleanroommc/cleanroom/0.6.13-alpha/cleanroom-0.6.13-alpha.jar",
        );
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
