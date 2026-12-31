use crate::config::Config;
use crate::download::{self, FileTask, ProgressState};
use crate::launch;
use crate::models::*;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{copy, Write};
use std::path::{Path, PathBuf};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::AppHandle;

const MANIFEST_URL: &str = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Debug, Clone, Serialize)]
pub struct InstalledVersion {
    pub id: String,
    pub kind: String,
    pub jar_size: u64,
    pub has_jar: bool,
    pub last_modified: u64,
    pub java_major: u32,
    /// 游戏版本与加载器，自包含整合包也能显示真实值
    pub game_version: String,
    pub loader: String,
    /// 仅作为整合包父版本存在，不在版本页默认展示
    pub dependency: bool,
    /// 安装成功但后续步骤（如展开自包含清单）失败时的提示
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

pub async fn fetch_manifest(client: &reqwest::Client, use_mirror: bool) -> Result<VersionManifest> {
    // 版本清单是版本页和安装的入口，用竞速请求避免偶发卡死
    match download::get_bytes_race(client, MANIFEST_URL, use_mirror, None, 3, 250).await {
        Ok(bytes) => {
            // 镜像偶尔会返回 200 + 半截 / HTML 内容，解析失败同样退回缓存，
            // 不能因为一个坏响应把整个版本页打成「资源获取失败」
            let parsed = serde_json::from_slice::<VersionManifest>(&bytes)
                .context("解析版本清单失败");
            match parsed {
                Ok(manifest) => {
                    save_manifest_cache(&bytes);
                    Ok(manifest)
                }
                Err(error) => load_manifest_cache().ok_or(error),
            }
        }
        Err(error) => {
            // 官方与镜像同时不可用时，用上次成功获取的清单兜底
            match load_manifest_cache() {
                Some(manifest) => Ok(manifest),
                None => Err(error),
            }
        }
    }
}

fn manifest_cache_path() -> PathBuf {
    crate::config::data_dir()
        .join("cache")
        .join("version_manifest.json")
}

fn save_manifest_cache(bytes: &[u8]) {
    let path = manifest_cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 先写临时文件再改名，避免进程退出时留下半个 JSON
    let tmp = path.with_extension("json.part");
    if std::fs::write(&tmp, bytes).is_ok() {
        // Windows 上 rename 不能覆盖已有文件，先删旧缓存
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn load_manifest_cache() -> Option<VersionManifest> {
    let bytes = std::fs::read(manifest_cache_path()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 仅返回正式版版本号，供筛选下拉框在 CurseForge 接口不可用时兜底。
pub async fn manifest_version_ids(
    client: &reqwest::Client,
    use_mirror: bool,
) -> Result<Vec<String>> {
    let manifest = fetch_manifest(client, use_mirror).await?;
    let mut list: Vec<String> = manifest
        .versions
        .into_iter()
        .filter(|entry| entry.kind == "release")
        .map(|entry| entry.id)
        .collect();
    list.truncate(60);
    Ok(list)
}

pub fn list_installed(cfg: &Config) -> Vec<InstalledVersion> {
    let dir = cfg.game_root().join("versions");
    let mut result = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return result;
    };
    let versions: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| {
            let id = entry.file_name().to_string_lossy().to_string();
            (id, entry.path())
        })
        .filter(|(id, path)| path.join(format!("{id}.json")).exists())
        .collect();

    let ids: Vec<String> = versions.iter().map(|(id, _)| id.clone()).collect();
    let metas = crate::instance::all(cfg);
    let dependencies = collect_dependencies(cfg, &ids, &metas);

    for (id, path) in versions {
        let resolved = resolve_detail(cfg, &id).ok();
        let (kind, java_major) = match &resolved {
            Some(merged) => (merged.detail.kind.clone(), merged.detail.required_java()),
            None => ("unknown".into(), 8),
        };
        let (game_version, loader) = match &resolved {
            Some(merged) => context_from(&id, &merged.detail, &merged.chain),
            None => (id.clone(), "vanilla".to_string()),
        };
        let jar_path = match resolved.as_ref().and_then(|m| m.jar_id.as_ref()) {
            Some(jar_id) => dir.join(jar_id).join(format!("{jar_id}.jar")),
            None => path.join(format!("{id}.jar")),
        };
        let (jar_size, has_jar, modified) = match std::fs::metadata(&jar_path) {
            Ok(meta) => (
                meta.len(),
                true,
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
            Err(_) => (0, false, 0),
        };
        result.push(InstalledVersion {
            dependency: dependencies.contains(&id),
            id,
            kind,
            jar_size,
            has_jar,
            last_modified: modified,
            java_major,
            game_version,
            loader,
            warning: None,
        });
    }
    result.sort_by(|a, b| b.last_modified.cmp(&a.last_modified));
    result
}

/// 版本页需要折叠的父版本：
/// 1. 整合包导入 / 更新时由启动器新建的依赖（`owned_deps`，自包含清单后继承链已断开）；
/// 2. 非自包含整合包实例的整条继承链。
fn collect_dependencies(
    cfg: &Config,
    ids: &[String],
    metas: &HashMap<String, crate::instance::InstanceMeta>,
) -> HashSet<String> {
    let mut dependencies: HashSet<String> = HashSet::new();
    for (id, meta) in metas {
        if let Some(owned) = &meta.owned_deps {
            for dep in owned {
                if dep != id {
                    dependencies.insert(dep.clone());
                }
            }
        }
    }
    for id in ids {
        let is_modpack = metas
            .get(id)
            .map(|meta| meta.category == "modpack")
            .unwrap_or(false);
        if !is_modpack {
            continue;
        }
        if let Ok(merged) = resolve_detail(cfg, id) {
            for part in merged.chain {
                if &part != id {
                    dependencies.insert(part);
                }
            }
        }
    }
    dependencies
}

/// 依赖版本只要还有别的版本在用就保留，避免误删共享的原版 / 加载器。
/// chain 含实例自身（chain[0] 就是 id），必须排除，否则"自己引用自己"恒真。
pub fn is_referenced(cfg: &Config, target: &str, excluded: &[String]) -> bool {
    let dir = cfg.game_root().join("versions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            return false;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        if !dir.join(&id).join(format!("{id}.json")).exists() || excluded.contains(&id) {
            return false;
        }
        resolve_detail(cfg, &id)
            .map(|merged| {
                merged
                    .chain
                    .iter()
                    .any(|part| part == target && part != &id)
            })
            .unwrap_or(false)
    })
}

/// 继承链里在导入前不存在的父版本，即本次导入新建的依赖。
/// 删除实例时只清理这些，避免把用户自己装的原版 / 加载器一起删掉。
pub fn owned_parents(
    chain: &[String],
    existing: &HashSet<String>,
    instance_id: &str,
) -> Vec<String> {
    chain
        .iter()
        .filter(|id| id.as_str() != instance_id && !existing.contains(*id))
        .cloned()
        .collect()
}

fn rule_matches(rule: &Rule) -> bool {
    if let Some(os) = &rule.os {
        if let Some(name) = &os.name {
            if name != "windows" {
                return false;
            }
        }
        if let Some(arch) = &os.arch {
            // 当前仅支持 64 位 JVM
            if arch == "x86" {
                return false;
            }
        }
    }
    if let Some(features) = &rule.features {
        for (key, expected) in features {
            let actual = match key.as_str() {
                "has_custom_resolution" => true,
                "is_demo_user" => false,
                "has_quick_plays_support" => false,
                "is_quick_play_singleplayer" => false,
                "is_quick_play_multiplayer" => false,
                "is_quick_play_realms" => false,
                _ => false,
            };
            if actual != *expected {
                return false;
            }
        }
    }
    true
}

pub fn rules_allow(rules: Option<&Vec<Rule>>) -> bool {
    match rules {
        None => true,
        Some(list) => {
            let mut allowed = false;
            for rule in list {
                if rule_matches(rule) {
                    allowed = rule.action == "allow";
                }
            }
            allowed
        }
    }
}

pub(crate) fn maven_parts(name: &str) -> Option<(String, String, String, Option<String>, String)> {
    let (coords, ext) = match name.split_once('@') {
        Some((c, e)) => (c, e.to_string()),
        None => (name, "jar".to_string()),
    };
    let parts: Vec<&str> = coords.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group = parts[0].to_string();
    let artifact = parts[1].to_string();
    let version = parts[2].to_string();
    let classifier = parts.get(3).map(|s| s.to_string());
    Some((group, artifact, version, classifier, ext))
}

pub(crate) fn maven_path(name: &str) -> Option<String> {
    let (group, artifact, version, classifier, ext) = maven_parts(name)?;
    let file = match classifier {
        Some(c) => format!("{artifact}-{version}-{c}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    Some(format!(
        "{}/{}/{}/{}",
        group.replace('.', "/"),
        artifact,
        version,
        file
    ))
}

pub(crate) fn library_is_native(lib: &Library) -> bool {
    // 旧版清单用 natives 映射 + extract 表示需要解压；
    // 1.19 之后 natives 作为普通 classifier 库，直接进 classpath。
    lib.natives
        .as_ref()
        .map(|n| n.contains_key("windows"))
        .unwrap_or(false)
        || lib.extract.is_some()
}

pub(crate) fn library_artifact(lib: &Library) -> Option<(DownloadRef, String)> {
    if let Some(downloads) = &lib.downloads {
        if let Some(artifact) = &downloads.artifact {
            let path = artifact
                .path
                .clone()
                .or_else(|| maven_path(&lib.name))
                .unwrap_or_default();
            return Some((artifact.clone(), path));
        }
    }
    // Fabric / Quilt：name + url 形式
    if let Some(base) = &lib.url {
        let path = maven_path(&lib.name)?;
        let url = format!("{}/{}", base.trim_end_matches('/'), path);
        return Some((
            DownloadRef {
                sha1: lib.sha1.clone().unwrap_or_default(),
                size: lib.size.unwrap_or(0),
                url,
                path: Some(path.clone()),
            },
            path,
        ));
    }
    None
}

pub(crate) fn library_native_download(lib: &Library) -> Option<(DownloadRef, String)> {
    let downloads = lib.downloads.as_ref()?;
    let (group, artifact, version, name_classifier, _) = maven_parts(&lib.name)?;
    let classifier = lib
        .natives
        .as_ref()
        .and_then(|n| n.get("windows").cloned())
        .or_else(|| name_classifier.filter(|c| c.starts_with("natives")))?;
    if let Some(classifiers) = &downloads.classifiers {
        if let Some(dl) = classifiers.get(&classifier) {
            let file = format!("{artifact}-{version}-{classifier}.jar");
            let path = format!(
                "{}/{}/{}/{}",
                group.replace('.', "/"),
                artifact,
                version,
                file
            );
            return Some((dl.clone(), path));
        }
    }
    // 新版清单里 natives 直接作为 artifact 提供
    downloads.artifact.as_ref().map(|dl| {
        let path = dl
            .path
            .clone()
            .or_else(|| maven_path(&lib.name))
            .unwrap_or_default();
        (dl.clone(), path)
    })
}

pub(crate) fn extract_natives(jar: &Path, dest: &Path, exclude: &[String]) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let file = File::open(jar).with_context(|| format!("无法打开 {}", jar.display()))?;
    let mut archive = zip::ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let rel = rel.to_path_buf();
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if exclude.iter().any(|ex| {
            let ex = ex.trim_end_matches('/');
            rel_str == ex || rel_str.starts_with(&format!("{ex}/"))
        }) {
            continue;
        }
        let out_path = dest.join(&rel);
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&out_path)?;
        copy(&mut entry, &mut out)?;
    }
    Ok(())
}

pub async fn install_version(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let use_mirror = cfg.use_mirror();
    let game_root = cfg.game_root();
    let version_dir = game_root.join("versions").join(version_id);
    tokio::fs::create_dir_all(&version_dir).await?;

    progress.set_message("正在获取版本信息…");
    let manifest = fetch_manifest(client, use_mirror).await?;
    let entry = manifest
        .versions
        .iter()
        .find(|v| v.id == version_id)
        .ok_or_else(|| anyhow!("版本 {version_id} 不存在"))?;

    let raw = download::get_bytes(client, &entry.url, use_mirror).await?;
    let detail: VersionDetail = serde_json::from_slice(&raw).context("解析版本 JSON 失败")?;
    if let Some(parent) = &detail.inherits_from {
        bail!("当前版本依赖 {parent}，原版安装暂不支持继承版本");
    }

    let version_json = version_dir.join(format!("{version_id}.json"));
    tokio::fs::write(&version_json, &raw).await?;

    // 1) 客户端 jar、依赖库、本地库
    let mut tasks: Vec<FileTask> = Vec::new();
    if let Some(client_dl) = detail.downloads.as_ref().and_then(|d| d.client.as_ref()) {
        tasks.push(FileTask {
            alternates: Vec::new(),
            url: client_dl.url.clone(),
            dest: version_dir.join(format!("{version_id}.jar")),
            sha1: Some(client_dl.sha1.clone()),
            size: client_dl.size,
            label: format!("{version_id}.jar"),
        });
    }

    let mut native_jars: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for lib in &detail.libraries {
        if !rules_allow(lib.rules.as_ref()) {
            continue;
        }
        let native = library_is_native(lib);
        let chosen = if native {
            library_native_download(lib)
        } else {
            library_artifact(lib)
        };
        if let Some((dl, path)) = chosen {
            if path.is_empty() {
                continue;
            }
            let dest = game_root.join("libraries").join(path.replace('/', "\\"));
            tasks.push(FileTask {
                alternates: Vec::new(),
                url: dl.url,
                dest: dest.clone(),
                sha1: Some(dl.sha1),
                size: dl.size,
                label: dest
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
            });
            if native {
                let exclude = lib
                    .extract
                    .as_ref()
                    .and_then(|e| e.exclude.clone())
                    .unwrap_or_else(|| vec!["META-INF/".to_string()]);
                native_jars.push((dest, exclude));
            }
        }
    }

    progress.set_message("正在下载游戏核心与依赖库…");
    download::run_tasks(
        app,
        client,
        tasks,
        // 并发统一由设置页的「并发下载数」决定，全局闸门也按同一个值封顶
        cfg.concurrency as usize,
        use_mirror,
        progress.clone(),
    )
    .await?;

    // 2) 资源索引与资源文件
    // 资源文件缺一两个只会少音效/贴图，不该让整个安装失败，失败项单独汇总
    let mut asset_failures: Vec<String> = Vec::new();
    if let Some(index_ref) = &detail.asset_index {
        progress.set_message("正在获取资源索引…");
        // 索引体积大且是后续全部下载的前置，卡在这里最常见，用竞速请求；
        // 补位放宽到 1.5 秒，避免正常网络下白白多下一份
        let raw = download::get_bytes_race(
            client,
            &index_ref.url,
            use_mirror,
            Some(&progress),
            3,
            1500,
        )
        .await?;
        let index: AssetIndexFile =
            serde_json::from_slice(&raw).context("解析资源索引失败")?;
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
            let dest = game_root
                .join("assets")
                .join("objects")
                .join(&obj.hash[..2])
                .join(&obj.hash);
            asset_tasks.push(FileTask {
                alternates: Vec::new(),
                url: format!(
                    "https://resources.download.minecraft.net/{}/{}",
                    &obj.hash[..2],
                    obj.hash
                ),
                dest,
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
            // 资源文件是几千个小文件，并发跟着设置走
            cfg.concurrency as usize,
            use_mirror,
            progress.clone(),
        )
        .await?;
        if !outcome.failed.is_empty() {
            asset_failures = outcome
                .failed
                .into_iter()
                .map(|(label, _)| label)
                .collect();
        }
    }

    // 3) 日志配置
    if let Some(logging) = detail.logging.as_ref().and_then(|l| l.client.as_ref()) {
        let dest = game_root
            .join("assets")
            .join("log_configs")
            .join(&logging.file.url.rsplit('/').next().unwrap_or("log4j.xml"));
        let tasks = vec![FileTask {
            alternates: Vec::new(),
            url: logging.file.url.clone(),
            dest,
            sha1: Some(logging.file.sha1.clone()),
            size: logging.file.size,
            label: "日志配置".into(),
        }];
        download::run_tasks(app, client, tasks, 1, use_mirror, progress.clone()).await?;
    }

    // 4) 解压旧版本地库；新版 natives 直接走 classpath
    progress.set_message("正在准备本地库…");
    let natives_dir = version_dir.join("natives");
    if natives_dir.exists() {
        let _ = std::fs::remove_dir_all(&natives_dir);
    }
    tokio::fs::create_dir_all(&natives_dir).await?;
    for sub in ["java", "jna", "lwjgl", "netty"] {
        tokio::fs::create_dir_all(natives_dir.join(sub)).await?;
    }
    if !native_jars.is_empty() {
        for (jar, exclude) in &native_jars {
            let jar = jar.clone();
            let jar_label = jar.clone();
            let dest = natives_dir.clone();
            let exclude = exclude.clone();
            tokio::task::spawn_blocking(move || extract_natives(&jar, &dest, &exclude))
                .await?
                .with_context(|| format!("解压本地库失败：{}", jar_label.display()))?;
        }
    }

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
            "安装完成，{} 个资源文件缺失（{}）。缺音效/贴图不影响启动，可稍后重新安装补齐",
            asset_failures.len(),
            sample
        ));
    }
    progress.active.store(false, Ordering::Relaxed);
    download::emit_now(app, &progress);

    let jar_path = version_dir.join(format!("{version_id}.jar"));
    let kind = detail.kind.clone();
    let java_major = detail.required_java();
    let (game_version, loader) = context_from(&version_id, &detail, &[version_id.to_string()]);
    Ok(InstalledVersion {
        dependency: false,
        id: version_id.to_string(),
        kind,
        jar_size: std::fs::metadata(&jar_path).map(|m| m.len()).unwrap_or(0),
        has_jar: jar_path.exists(),
        last_modified: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        java_major,
        game_version,
        loader,
        warning: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        alternate_installer_mirror, cernet_installer_mirror, clean_partial_loader_dir,
        component_compatibility, context_from, copy_instance_content, copy_loader_backup,
        failure_message, liteloader_arguments, loader_version_from_detail,
        loader_version_from_id, neoforge_matches_game, official_installer_url, owned_parents,
        restore_loader_backup_files, vanilla_component_compatibility,
    };
    use crate::models::VersionDetail;
    use std::collections::HashSet;

    fn parse(value: serde_json::Value) -> VersionDetail {
        serde_json::from_value(value).unwrap()
    }

    /// 组件页的加载器兼容矩阵：互斥组合与 1.12.2 特例
    #[test]
    fn component_compatibility_matrix() {
        assert_eq!(
            component_compatibility("neoforge", "forge", "1.21.1", false).0,
            "incompatible"
        );
        assert_eq!(
            component_compatibility("forge", "liteloader", "1.12.2", false).0,
            "available"
        );
        assert_eq!(
            component_compatibility("forge", "liteloader", "1.20.1", false).0,
            "unsupported"
        );
        assert_eq!(
            component_compatibility("forge", "optifine", "1.20.1", false).0,
            "unsupported"
        );
        assert_eq!(
            component_compatibility("neoforge", "fabric", "1.21.1", false).0,
            "incompatible"
        );
        assert_eq!(
            component_compatibility("neoforge", "forge", "1.21.1", true).0,
            "incompatible"
        );
    }

    /// 原版实例的加载器安装矩阵：OptiFine 与 1.12.2 以外的 LiteLoader / Cleanroom 不可装
    #[test]
    fn vanilla_component_compatibility_matrix() {
        assert_eq!(vanilla_component_compatibility("forge", "1.21.1").0, "available");
        assert_eq!(vanilla_component_compatibility("neoforge", "1.21.1").0, "available");
        assert_eq!(vanilla_component_compatibility("optifine", "1.21.1").0, "unsupported");
        assert_eq!(vanilla_component_compatibility("liteloader", "1.21.1").0, "unsupported");
        assert_eq!(vanilla_component_compatibility("liteloader", "1.12.2").0, "available");
        assert_eq!(vanilla_component_compatibility("cleanroom", "1.12.2").0, "available");
    }

    /// 更新加载器前的备份能完整还原清单、补丁 jar 与 natives
    #[test]
    fn loader_backup_roundtrip() {
        let root = std::env::temp_dir().join(format!(
            "docl-loader-backup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let version_id = "1.21.1-forge-47.4.20";
        let version_dir = root.join("versions").join(version_id);
        std::fs::create_dir_all(version_dir.join("natives")).unwrap();
        std::fs::write(version_dir.join(format!("{version_id}.json")), b"old-json").unwrap();
        std::fs::write(version_dir.join(format!("{version_id}.jar")), b"old-jar").unwrap();
        std::fs::write(version_dir.join("natives").join("a.dll"), b"old-native").unwrap();

        let backup = root.join("backup");
        copy_loader_backup(&version_dir, version_id, &backup).unwrap();
        // 模拟更新中途写坏
        std::fs::write(version_dir.join(format!("{version_id}.json")), b"new-json").unwrap();
        std::fs::write(version_dir.join(format!("{version_id}.jar")), b"new-jar").unwrap();
        std::fs::write(version_dir.join("natives").join("a.dll"), b"new-native").unwrap();

        restore_loader_backup_files(&version_dir, version_id, &backup).unwrap();
        assert_eq!(
            std::fs::read(version_dir.join(format!("{version_id}.json"))).unwrap(),
            b"old-json"
        );
        assert_eq!(
            std::fs::read(version_dir.join(format!("{version_id}.jar"))).unwrap(),
            b"old-jar"
        );
        assert_eq!(
            std::fs::read(version_dir.join("natives").join("a.dll")).unwrap(),
            b"old-native"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 升级游戏版本时只迁移用户内容，不复制启动文件
    #[test]
    fn copies_instance_content() {
        let root = std::env::temp_dir().join(format!(
            "docl-copy-content-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = root.join("source");
        let dest = root.join("dest");
        std::fs::create_dir_all(source.join("mods")).unwrap();
        std::fs::create_dir_all(source.join("saves").join("world")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(source.join("mods").join("a.jar"), b"mod").unwrap();
        std::fs::write(source.join("saves").join("world").join("level.dat"), b"save").unwrap();
        std::fs::write(source.join("options.txt"), b"opts").unwrap();
        std::fs::create_dir_all(source.join("versions")).unwrap();
        std::fs::write(source.join("versions").join("x.json"), b"no").unwrap();

        copy_instance_content(&source, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("mods").join("a.jar")).unwrap(), b"mod");
        assert_eq!(
            std::fs::read(dest.join("saves").join("world").join("level.dat")).unwrap(),
            b"save"
        );
        assert_eq!(std::fs::read(dest.join("options.txt")).unwrap(), b"opts");
        assert!(!dest.join("versions").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 只有 json、没有客户端 jar 的半成品原版不能算可用
    #[test]
    fn vanilla_ready_requires_client_jar() {
        let root = std::env::temp_dir().join(format!(
            "docl-vanilla-ready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg = crate::config::Config {
            game_dir: root.to_string_lossy().to_string(),
            ..Default::default()
        };
        let dir = root.join("versions").join("1.21.1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1.21.1.json"), "{}").unwrap();
        assert!(!super::vanilla_client_ready(&cfg, "1.21.1"));
        std::fs::write(dir.join("1.21.1.jar"), b"x").unwrap();
        assert!(super::vanilla_client_ready(&cfg, "1.21.1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 只把导入时新建的父版本算作自己的依赖；原本已装的版本不能跟着实例一起删
    #[test]
    fn owned_parents_skip_preexisting_versions() {
        let chain = vec![
            "我的整合包".to_string(),
            "1.20.1-forge-47.4.20".to_string(),
            "1.20.1".to_string(),
        ];
        let existing: HashSet<String> = ["1.20.1".to_string()].into_iter().collect();
        assert_eq!(
            owned_parents(&chain, &existing, "我的整合包"),
            vec!["1.20.1-forge-47.4.20".to_string()]
        );

        let all_existing: HashSet<String> = chain.iter().cloned().collect();
        assert!(owned_parents(&chain, &all_existing, "我的整合包").is_empty());
    }

    /// 自包含整合包没有继承链，导入时新建的父版本要靠 owned_deps 折叠
    #[test]
    fn owned_dependencies_are_hidden_from_version_list() {
        let cfg = crate::config::Config::default();
        let mut metas: std::collections::HashMap<String, crate::instance::InstanceMeta> =
            std::collections::HashMap::new();
        metas.insert(
            "GTNH-2.9.2".into(),
            crate::instance::InstanceMeta {
                category: "modpack".into(),
                owned_deps: Some(vec![
                    "1.7.10-Forge10.13.4.1614-1.7.10".into(),
                    "1.7.10".into(),
                ]),
                ..Default::default()
            },
        );
        let deps = super::collect_dependencies(&cfg, &[], &metas);
        assert!(deps.contains("1.7.10-Forge10.13.4.1614-1.7.10"));
        assert!(deps.contains("1.7.10"));
        assert!(!deps.contains("GTNH-2.9.2"));
    }

    /// 父版本被别的版本继承时不能删；把继承者排除后才允许清理
    #[test]
    fn is_referenced_respects_excluded_versions() {
        let root = std::env::temp_dir().join(format!(
            "docl-is-referenced-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cfg = crate::config::Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();

        let vanilla = "1.20.1";
        let forge = "1.20.1-forge-47.4.20";
        std::fs::create_dir_all(root.join("versions").join(vanilla)).unwrap();
        std::fs::write(
            root.join("versions").join(vanilla).join(format!("{vanilla}.json")),
            br#"{"id":"1.20.1","type":"release"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("versions").join(forge)).unwrap();
        std::fs::write(
            root.join("versions").join(forge).join(format!("{forge}.json")),
            br#"{"id":"1.20.1-forge-47.4.20","inheritsFrom":"1.20.1","mainClass":"x"}"#,
        )
        .unwrap();

        // 被 Forge 继承时原版必须保留
        assert!(super::is_referenced(&cfg, vanilla, &[]));
        // 排除继承者后才允许清理（升级/移除加载器时的场景）
        assert!(!super::is_referenced(
            &cfg,
            vanilla,
            &[forge.to_string()]
        ));
        // 没有版本继承 Forge 自己
        assert!(!super::is_referenced(&cfg, forge, &[]));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 年份版本 26.1 不能误配到 26.1.2 的 NeoForge
    #[test]
    fn neoforge_version_matches_game_prefix() {
        assert!(neoforge_matches_game("21.1.259", "1.21.1"));
        assert!(!neoforge_matches_game("21.1.259", "1.21"));
        // 1.21 对应 21.0.x
        assert!(neoforge_matches_game("21.0.167", "1.21"));
        assert!(!neoforge_matches_game("21.0.167", "1.21.1"));
        // beta 只看数字前缀，四段不跨版本误收
        assert!(neoforge_matches_game("21.1.0-beta", "1.21.1"));
        assert!(!neoforge_matches_game("21.1.0.5", "1.21.1"));
        assert!(neoforge_matches_game("26.1.130", "26.1"));
        assert!(neoforge_matches_game("26.1.2.130", "26.1.2"));
        assert!(!neoforge_matches_game("26.1.2.130", "26.1"));
        assert!(!neoforge_matches_game("1.0.0-beta", "26.1"));
    }

    /// LiteLoader 的 tweaker 必须排在 Forge 的 FMLTweaker 之后，且不能重复追加
    #[test]
    fn liteloader_arguments_keep_fml_first() {
        let base = "--tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker";
        let args = liteloader_arguments(base);
        let fml = args.find("FMLTweaker").unwrap();
        let lite = args.find("LiteLoaderTweaker").unwrap();
        assert!(fml < lite, "{args}");
        assert_eq!(liteloader_arguments(&args), args);
    }

    /// 自包含整合包没有继承链：真实数据的 assets 是 `5`，
    /// 版本号只能靠 clientVersion 与库坐标还原
    #[test]
    fn self_contained_recovers_version_and_loader() {
        let detail = parse(serde_json::json!({
            "id": "Immersive Fight 4.2.1",
            "clientVersion": "1.20.1",
            "assets": "5",
            "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
            "libraries": [{ "name": "net.minecraftforge:fmlloader:1.20.1-47.4.6" }],
        }));
        let chain = vec!["Immersive Fight 4.2.1".to_string()];
        assert_eq!(
            context_from("Immersive Fight 4.2.1", &detail, &chain),
            ("1.20.1".to_string(), "forge".to_string())
        );
    }

    /// 没有 clientVersion 时退回库坐标里的版本号
    #[test]
    fn library_coordinate_yields_game_version() {
        let detail = parse(serde_json::json!({
            "id": "Pack",
            "assets": "5",
            "libraries": [{ "name": "net.minecraftforge:forge:1.12.2-14.23.5.2860" }],
        }));
        let chain = vec!["Pack".to_string()];
        assert_eq!(
            context_from("Pack", &detail, &chain),
            ("1.12.2".to_string(), "forge".to_string())
        );
    }

    /// 导入时写入的元信息优先级最高
    #[test]
    fn docl_meta_takes_precedence() {
        let detail = parse(serde_json::json!({
            "id": "Pack",
            "assets": "1.20.1",
            "_docl": { "game_version": "1.21.1", "loader": "neoforge" },
        }));
        let chain = vec!["Pack".to_string()];
        assert_eq!(
            context_from("Pack", &detail, &chain),
            ("1.21.1".to_string(), "neoforge".to_string())
        );
    }

    #[test]
    fn loader_version_from_standard_ids() {
        assert_eq!(
            loader_version_from_id("1.20.1-forge-47.4.28", "forge", "1.20.1").as_deref(),
            Some("47.4.28")
        );
        assert_eq!(
            loader_version_from_id("1.12.2-forge1.12.2-14.23.5.2860", "forge", "1.12.2")
                .as_deref(),
            Some("14.23.5.2860")
        );
        assert_eq!(
            loader_version_from_id("neoforge-21.1.259", "neoforge", "1.21.1").as_deref(),
            Some("21.1.259")
        );
        assert_eq!(
            loader_version_from_id("1.20.1-forge-47.1.106", "neoforge", "1.20.1").as_deref(),
            Some("47.1.106")
        );
        assert_eq!(
            loader_version_from_id("fabric-loader-0.16.9-1.21.1", "fabric", "1.21.1").as_deref(),
            Some("0.16.9")
        );
        assert_eq!(loader_version_from_id("自定义整合包", "forge", "1.20.1"), None);
    }

    /// 旧版 Forge 的库坐标版本会再带一次游戏版本后缀，识别时要剥掉
    #[test]
    fn loader_version_from_legacy_forge_coordinate() {
        let detail = parse(serde_json::json!({
            "id": "1.7.10-Forge10.13.4.1614-1.7.10",
            "libraries": [
                { "name": "net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10" }
            ],
        }));
        assert_eq!(
            loader_version_from_detail(&detail, "forge", "1.7.10").as_deref(),
            Some("10.13.4.1614")
        );
    }

    #[test]
    fn loader_version_match_is_exact() {
        // contains 会把 47.4.2 当成 47.4.28，更新加载器时会静默复用旧实例
        assert!(!super::version_matches_request(
            Some("47.4.28"),
            "1.20.1",
            "47.4.2"
        ));
        assert!(super::version_matches_request(
            Some("47.4.28"),
            "1.20.1",
            "47.4.28"
        ));
        // 清单里带游戏版本前缀的写法也要能对上
        assert!(super::version_matches_request(
            Some("47.1.106"),
            "1.20.1",
            "1.20.1-47.1.106"
        ));
        assert!(super::version_matches_request(
            Some("0.16.9"),
            "1.21.1",
            "0.16.9"
        ));
        // 认不出实际版本时不复用
        assert!(!super::version_matches_request(None, "1.20.1", "47.4.28"));
    }

    /// Forge 1.17+ 的补丁客户端只留在 libraries，版本目录不应再复制一份当版本 jar
    #[test]
    fn verify_accepts_forge_manifest_without_patched_version_jar() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join(format!(
            "docl-patched-client-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        cfg.game_dir = root.to_string_lossy().to_string();
        let id = "1.20.4-forge-49.2.13";
        let version_dir = root.join("versions").join(id);
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(
            version_dir.join(format!("{id}.json")),
            serde_json::json!({
                "id": id,
                "inheritsFrom": "1.20.4",
                "libraries": [
                    { "name": "net.minecraftforge:fmlloader:1.20.4-49.2.13" }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let lib_dir = root
            .join("libraries")
            .join("net")
            .join("minecraftforge")
            .join("forge")
            .join("1.20.4-49.2.13");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::write(
            lib_dir.join("forge-1.20.4-49.2.13-client.jar"),
            b"patched-client",
        )
        .unwrap();

        super::verify_loader_manifest(&cfg, id, "forge", "1.20.4").unwrap();
        assert!(!version_dir.join(format!("{id}.jar")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 自包含合并时，旧版本误复制的补丁 jar 要按原版 SHA1 换成原版客户端
    #[test]
    fn make_self_contained_replaces_wrong_version_jar() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join(format!(
            "docl-replace-wrong-jar-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        cfg.game_dir = root.to_string_lossy().to_string();
        let vanilla_id = "99.99.98";
        let vanilla = root.join("versions").join(vanilla_id);
        std::fs::create_dir_all(&vanilla).unwrap();
        let vanilla_bytes = b"vanilla-client";
        let sha1 = {
            use sha1::{Digest, Sha1};
            format!("{:x}", Sha1::digest(vanilla_bytes))
        };
        std::fs::write(
            vanilla.join(format!("{vanilla_id}.json")),
            serde_json::json!({
                "id": vanilla_id,
                "type": "release",
                "mainClass": "net.minecraft.client.main.Main",
                "downloads": { "client": { "url": "https://example.com/client.jar", "sha1": sha1, "size": vanilla_bytes.len() } },
                "libraries": []
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(vanilla.join(format!("{vanilla_id}.jar")), vanilla_bytes).unwrap();

        let loader_id = "99.99.98-forge-51.0.1";
        let loader = root.join("versions").join(loader_id);
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            serde_json::json!({
                "id": loader_id,
                "inheritsFrom": vanilla_id,
                "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
                "libraries": [{ "name": "net.minecraftforge:fmlloader:99.99.98-51.0.1" }]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(loader.join(format!("{loader_id}.jar")), b"patched-client").unwrap();

        super::make_self_contained(&cfg, loader_id).unwrap();
        assert_eq!(
            std::fs::read(loader.join(format!("{loader_id}.jar"))).unwrap(),
            vanilla_bytes
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Forge 1.16.5 及更早的版本 jar 本身就是补丁客户端，不能用原版客户端覆盖
    #[test]
    fn make_self_contained_keeps_legacy_forge_patched_jar() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join(format!(
            "docl-legacy-forge-jar-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        cfg.game_dir = root.to_string_lossy().to_string();
        let vanilla_id = "1.16.5";
        let vanilla = root.join("versions").join(vanilla_id);
        std::fs::create_dir_all(&vanilla).unwrap();
        let vanilla_bytes = b"vanilla-client";
        let sha1 = {
            use sha1::{Digest, Sha1};
            format!("{:x}", Sha1::digest(vanilla_bytes))
        };
        std::fs::write(
            vanilla.join(format!("{vanilla_id}.json")),
            serde_json::json!({
                "id": vanilla_id,
                "type": "release",
                "mainClass": "net.minecraft.client.main.Main",
                "downloads": { "client": { "url": "https://example.com/client.jar", "sha1": sha1, "size": vanilla_bytes.len() } },
                "libraries": []
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(vanilla.join(format!("{vanilla_id}.jar")), vanilla_bytes).unwrap();

        let loader_id = "1.16.5-forge-36.2.39";
        let loader = root.join("versions").join(loader_id);
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            serde_json::json!({
                "id": loader_id,
                "inheritsFrom": vanilla_id,
                "mainClass": "net.minecraftforge.fml.common.launcher.FMLClientHandler",
                "libraries": [{ "name": "net.minecraftforge:forge:1.16.5-36.2.39" }]
            })
            .to_string(),
        )
        .unwrap();
        let patched = b"patched-client";
        std::fs::write(loader.join(format!("{loader_id}.jar")), patched).unwrap();

        // 继承形态下版本 jar 选补丁客户端，而不是链尾原版
        let before = super::resolve_detail(&cfg, loader_id).unwrap();
        assert_eq!(before.jar_id.as_deref(), Some(loader_id));

        super::make_self_contained(&cfg, loader_id).unwrap();
        assert_eq!(
            std::fs::read(loader.join(format!("{loader_id}.jar"))).unwrap(),
            patched
        );
        // 补丁 jar 不能保留原版下载信息，否则一键修复会拿原版覆盖
        let merged = super::resolve_detail(&cfg, loader_id).unwrap();
        assert!(merged.detail.downloads.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 1.17+ Forge / NeoForge 的版本 jar 是原版，旧版 Forge / Cleanroom 是补丁客户端
    #[test]
    fn splits_client_jar_by_loader_and_version() {
        assert!(super::uses_patched_client_jar("1.16.5", "forge"));
        assert!(!super::uses_split_client_loader("1.16.5", "forge"));
        assert!(super::uses_split_client_loader("1.17", "forge"));
        assert!(!super::uses_patched_client_jar("1.20.1", "forge"));
        assert!(super::uses_split_client_loader("1.20.1", "neoforge"));
        assert!(super::uses_split_client_loader("26.1.2", "forge"));
        assert!(!super::uses_split_client_loader("1.20.1", "fabric"));
        assert!(super::uses_patched_client_jar("1.12.2", "cleanroom"));
        // 未知加载器（自定义客户端 jar）不能按原版 SHA1 覆盖
        assert!(!super::expects_vanilla_client_jar("1.20.1", "unknown"));
        assert!(!super::expects_vanilla_client_jar("1.20.1", ""));
        assert!(!super::expects_vanilla_client_jar("1.16.5", "forge"));
        assert!(super::expects_vanilla_client_jar("1.20.1", "forge"));
        assert!(super::expects_vanilla_client_jar("1.20.1", "fabric"));
    }

    #[test]
    fn installed_version_prefers_manifest_over_directory_name() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-installed-loader-version-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();
        let dir = root.join("versions").join("1.20.1-forge-47.2.0");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("1.20.1-forge-47.2.0.json"),
            br#"{
                "id": "1.20.1-forge-47.2.0",
                "inheritsFrom": "1.20.1",
                "libraries": [{ "name": "net.minecraftforge:fmlloader:1.20.1-47.4.28" }]
            }"#,
        )
        .unwrap();

        // 目录名是 47.2.0，清单实际已是 47.4.28
        assert_eq!(
            super::installed_loader_version(&cfg, "1.20.1-forge-47.2.0", "forge", "1.20.1")
                .as_deref(),
            Some("47.4.28")
        );
        // 清单缺失时退回目录名
        assert_eq!(
            super::installed_loader_version(&cfg, "1.20.1-forge-47.5.0", "forge", "1.20.1")
                .as_deref(),
            Some("47.5.0")
        );
        // 整合包的改名目录即使带加载器库，也不能被当成标准加载器目录
        let pack = root.join("versions").join("GTO");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(
            pack.join("GTO.json"),
            br#"{
                "id": "GTO",
                "inheritsFrom": "1.20.1",
                "libraries": [{ "name": "net.minecraftforge:fmlloader:1.20.1-47.2.0" }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            super::installed_loader_version(&cfg, "GTO", "forge", "1.20.1"),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// PCL 等启动器会把 Forge 清单合并成自包含版本（没有 inheritsFrom），
    /// 这种目录也要允许原地更新/重装加载器；没有加载器库的普通自包含版本仍然拒绝
    #[test]
    fn updatable_loader_version_accepts_self_contained_profiles() {
        let forge: crate::models::VersionDetail = serde_json::from_str(
            r#"{
                "id": "DeceasedCraft_Beta",
                "type": "release",
                "mainClass": "cpw.mods.bootstraplauncher.BootstrapLauncher",
                "clientVersion": "1.20.1",
                "libraries": [{ "name": "net.minecraftforge:fmlloader:1.20.1-47.4.0" }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            super::updatable_loader_version(&forge, "forge", "1.20.1", "DeceasedCraft_Beta")
                .as_deref(),
            Some("47.4.0")
        );

        // 标准子清单
        let child: crate::models::VersionDetail = serde_json::from_str(
            r#"{
                "id": "1.20.1-forge-47.2.0",
                "inheritsFrom": "1.20.1",
                "libraries": [{ "name": "net.minecraftforge:fmlloader:1.20.1-47.2.0" }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            super::updatable_loader_version(&child, "forge", "1.20.1", "1.20.1-forge-47.2.0")
                .as_deref(),
            Some("47.2.0")
        );

        // 自包含但没有加载器库：普通版本 / 自包含整合包，不能动
        let plain: crate::models::VersionDetail = serde_json::from_str(
            r#"{
                "id": "MyPack",
                "mainClass": "net.minecraft.client.main.Main",
                "libraries": [{ "name": "com.example:custom:1.0" }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            super::updatable_loader_version(&plain, "forge", "1.20.1", "MyPack"),
            None
        );
    }

    #[test]
    fn loader_version_from_detail_reads_library_coordinate() {
        let detail: crate::models::VersionDetail = serde_json::from_str(
            r#"{
                "id": "1.20.1-forge-47.2.0",
                "libraries": [
                    { "name": "net.minecraftforge:fmlloader:1.20.1-47.4.28" }
                ]
            }"#,
        )
        .unwrap();
        // 目录名还是 47.2.0，实际装的已是 47.4.28
        assert_eq!(
            super::loader_version_from_detail(&detail, "forge", "1.20.1").as_deref(),
            Some("47.4.28")
        );
        let fabric: crate::models::VersionDetail = serde_json::from_str(
            r#"{
                "id": "fabric-loader-0.16.9-1.21.1",
                "libraries": [
                    { "name": "net.fabricmc:fabric-loader:0.16.9" }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(
            super::loader_version_from_detail(&fabric, "fabric", "1.21.1").as_deref(),
            Some("0.16.9")
        );
        // 没有对应库坐标时返回 None，由目录名兜底
        assert_eq!(
            super::loader_version_from_detail(&fabric, "forge", "1.21.1"),
            None
        );
    }

    /// 1.7.10 / 1.8.x 的 Forge 安装器坐标要再带一次游戏版本，否则 404
    #[test]
    fn forge_installer_uses_legacy_coordinate() {
        let (_, old, file) = super::forge_installer_for("1.7.10", "10.13.4.1614");
        assert_eq!(
            old,
            "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/1.7.10-10.13.4.1614-1.7.10/forge-1.7.10-10.13.4.1614-1.7.10-installer.jar"
        );
        assert_eq!(file, "forge-1.7.10-10.13.4.1614-1.7.10-installer.jar");
        let (_, modern, _) = super::forge_installer_for("1.9.4", "12.17.0.2051");
        assert!(modern.contains("/1.9.4-12.17.0.2051/forge-1.9.4-12.17.0.2051-installer.jar"));
    }

    #[test]
    fn official_installer_url_rewrites_mirror_hosts() {
        assert_eq!(
            official_installer_url(
                "forge",
                "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/1.20.1-47.4.28/forge-1.20.1-47.4.28-installer.jar"
            )
            .as_deref(),
            Some("https://maven.minecraftforge.net/releases/net/minecraftforge/forge/1.20.1-47.4.28/forge-1.20.1-47.4.28-installer.jar")
        );
        // 旧域名入口也要能还原官方地址
        assert_eq!(
            official_installer_url(
                "forge",
                "https://bmclapi.bangbang93.com/maven/net/minecraftforge/forge/1.20.1-47.4.28/forge-1.20.1-47.4.28-installer.jar"
            )
            .as_deref(),
            Some("https://maven.minecraftforge.net/releases/net/minecraftforge/forge/1.20.1-47.4.28/forge-1.20.1-47.4.28-installer.jar")
        );
        assert_eq!(
            official_installer_url(
                "neoforge",
                "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/21.1.259/neoforge-21.1.259-installer.jar"
            )
            .as_deref(),
            Some("https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.259/neoforge-21.1.259-installer.jar")
        );
        assert_eq!(official_installer_url("forge", "https://example.com/x.jar"), None);
    }

    #[test]
    fn alternate_installer_mirror_swaps_domains() {
        assert_eq!(
            alternate_installer_mirror(
                "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/x.jar"
            )
            .as_deref(),
            Some("https://bmclapi.bangbang93.com/maven/net/minecraftforge/forge/x.jar")
        );
        assert_eq!(
            alternate_installer_mirror(
                "https://bmclapi.bangbang93.com/maven/net/minecraftforge/forge/x.jar"
            )
            .as_deref(),
            Some("https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/x.jar")
        );
        assert!(alternate_installer_mirror("https://example.com/x.jar").is_none());
    }

    #[test]
    fn cernet_mirror_maps_installer_url() {
        assert_eq!(
            cernet_installer_mirror(
                "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/21.1.234/neoforge-21.1.234-installer.jar"
            )
            .as_deref(),
            Some("https://mirrors.cernet.edu.cn/bmclapi/net/neoforged/neoforge/21.1.234/neoforge-21.1.234-installer.jar")
        );
        assert_eq!(
            cernet_installer_mirror(
                "https://bmclapi.bangbang93.com/maven/net/minecraftforge/forge/1.20.1-47.4.20/forge-1.20.1-47.4.20-installer.jar"
            )
            .as_deref(),
            Some("https://mirrors.cernet.edu.cn/bmclapi/net/minecraftforge/forge/1.20.1-47.4.20/forge-1.20.1-47.4.20-installer.jar")
        );
        assert!(cernet_installer_mirror("https://example.com/x.jar").is_none());
    }

    /// 竞速下载：坏源和好源同时跑，好源给出完整安装器后立即采用，并清掉临时文件
    #[tokio::test]
    async fn installer_race_prefers_the_complete_source() {
        use std::io::Write as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        /// 极简 HTTP 服务：读一次请求，返回固定响应后断开
        async fn serve(response: Vec<u8>) -> std::net::SocketAddr {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let response = response.clone();
                    tokio::spawn(async move {
                        let mut buffer = [0u8; 4096];
                        let _ = socket.read(&mut buffer).await;
                        let _ = socket.write_all(&response).await;
                        let _ = socket.flush().await;
                    });
                }
            });
            addr
        }

        // 坏源固定 500
        let bad_addr = serve(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )
        .await;

        // 好源返回带 install_profile.json 的压缩包
        let mut zip = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut zip));
            writer
                .start_file(
                    "install_profile.json",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(&vec![b' '; 512]).unwrap();
            writer.finish().unwrap();
        }
        let mut good = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            zip.len()
        )
        .into_bytes();
        good.extend_from_slice(&zip);
        let good_addr = serve(good).await;

        let dir = std::env::temp_dir().join("docl-installer-race-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("forge-1.20.1-47.4.22-installer.jar");
        let progress = crate::download::ProgressState::new("install");
        let candidates = [
            format!("http://{bad_addr}/installer.jar"),
            format!("http://{good_addr}/installer.jar"),
        ];

        super::race_installer(
            &reqwest::Client::new(),
            "forge",
            &candidates,
            &target,
            &progress,
        )
        .await
        .unwrap();

        assert!(crate::forge_native::installer_usable(&target));
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".race-"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_loader_files_keeps_instance_content() {
        let dir = std::env::temp_dir().join("docl-clear-loader-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pack.json"), b"{}").unwrap();
        std::fs::write(dir.join("pack.jar"), b"jar").unwrap();
        std::fs::create_dir_all(dir.join("natives")).unwrap();
        std::fs::write(dir.join("natives").join("x.dll"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("mods").join("a.jar"), b"mod").unwrap();
        std::fs::create_dir_all(dir.join("saves").join("world")).unwrap();
        std::fs::write(dir.join("saves").join("world").join("level.dat"), b"data").unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config").join("a.toml"), b"cfg").unwrap();

        super::clear_loader_version_dir(&dir, "pack");
        assert!(!dir.join("pack.json").exists());
        assert!(!dir.join("pack.jar").exists());
        assert!(!dir.join("natives").exists());
        // 实例内容必须保留
        assert!(dir.join("mods").join("a.jar").exists());
        assert!(dir.join("saves").join("world").join("level.dat").exists());
        assert!(dir.join("config").join("a.toml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_partial_loader_dir_only_removes_target() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-clean-partial-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();
        let target = root.join("versions").join("1.20.1-forge-47.4.28");
        let other = root.join("versions").join("1.20.1");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(target.join("1.20.1-forge-47.4.28.json"), b"{}").unwrap();
        std::fs::create_dir_all(target.join("mods")).unwrap();
        std::fs::write(target.join("mods").join("a.jar"), b"mod").unwrap();

        clean_partial_loader_dir(&cfg, Some("1.20.1-forge-47.4.28"));
        assert!(!target.join("1.20.1-forge-47.4.28.json").exists());
        // 实例内容必须保留，只清理加载器清单
        assert!(target.join("mods").join("a.jar").exists());
        assert!(other.exists());

        clean_partial_loader_dir(&cfg, None);
        assert!(other.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopt_loader_profile_rewrites_id_and_replaces_jar() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-adopt-loader-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();
        let versions = root.join("versions");
        let from = versions.join("1.20.1-forge-47.4.28");
        let to = versions.join("1.20.1-forge-47.2.0");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(
            from.join("1.20.1-forge-47.4.28.json"),
            br#"{"id":"1.20.1-forge-47.4.28","inheritsFrom":"1.20.1","libraries":[]}"#,
        )
        .unwrap();
        std::fs::write(from.join("1.20.1-forge-47.4.28.jar"), b"new jar").unwrap();
        std::fs::write(
            to.join("1.20.1-forge-47.2.0.json"),
            br#"{"id":"1.20.1-forge-47.2.0","inheritsFrom":"1.20.1","libraries":[]}"#,
        )
        .unwrap();
        std::fs::write(to.join("1.20.1-forge-47.2.0.jar"), b"old jar").unwrap();

        super::adopt_loader_profile(&cfg, "1.20.1-forge-47.4.28", "1.20.1-forge-47.2.0")
            .unwrap();

        let text = std::fs::read_to_string(to.join("1.20.1-forge-47.2.0.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["id"], "1.20.1-forge-47.2.0");
        assert_eq!(value["inheritsFrom"], "1.20.1");
        assert_eq!(
            std::fs::read(to.join("1.20.1-forge-47.2.0.jar")).unwrap(),
            b"new jar"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopt_loader_profile_drops_stale_jar_when_new_one_missing() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-adopt-loader-nojar-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();
        let versions = root.join("versions");
        let from = versions.join("1.12.2-forge-14.23.5.2860");
        let to = versions.join("1.12.2-forge-14.23.5.2859");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("1.12.2-forge-14.23.5.2860.json"), b"{}").unwrap();
        std::fs::write(to.join("1.12.2-forge-14.23.5.2859.json"), b"{}").unwrap();
        std::fs::write(to.join("1.12.2-forge-14.23.5.2859.jar"), b"stale").unwrap();

        super::adopt_loader_profile(&cfg, "1.12.2-forge-14.23.5.2860", "1.12.2-forge-14.23.5.2859")
            .unwrap();

        // 旧补丁 jar 绑着旧加载器版本，不能留在原实例目录里
        assert!(!to.join("1.12.2-forge-14.23.5.2859.jar").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pristine_loader_dir_is_removed_instance_dir_is_kept() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-pristine-loader-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();
        let versions = root.join("versions");
        let pristine = versions.join("1.20.1-forge-47.4.28");
        let instance = versions.join("1.20.1-forge-47.4.27");
        std::fs::create_dir_all(pristine.join("natives")).unwrap();
        std::fs::write(pristine.join("1.20.1-forge-47.4.28.json"), b"{}").unwrap();
        std::fs::write(pristine.join("1.20.1-forge-47.4.28.jar"), b"jar").unwrap();
        std::fs::create_dir_all(instance.join("mods")).unwrap();
        std::fs::write(instance.join("1.20.1-forge-47.4.27.json"), b"{}").unwrap();
        std::fs::write(instance.join("mods").join("a.jar"), b"mod").unwrap();

        super::remove_pristine_loader_dir(&cfg, "1.20.1-forge-47.4.28");
        super::remove_pristine_loader_dir(&cfg, "1.20.1-forge-47.4.27");

        assert!(!pristine.exists());
        // 有用户内容的目录必须原样保留
        assert!(instance.join("mods").join("a.jar").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failure_message_carries_native_error_and_output() {
        let message = failure_message(
            "Forge 安装器退出码：1".into(),
            "processor failed",
            &None,
            &Some("原生处理器退出 1".into()),
        );
        assert!(message.contains("Forge 安装器退出码：1"));
        assert!(message.contains("安装器输出：processor failed"));
        assert!(message.contains("原生安装失败：原生处理器退出 1"));
        assert_eq!(failure_message("head".into(), "", &None, &None), "head");
    }

    /// PCL 生成的清单会把同一个库列两遍，重复路径会让 BootstrapLauncher 构建
    /// union 文件系统时抛 Duplicate key 直接启动失败，必须在 classpath 里折叠
    #[test]
    fn duplicate_libraries_are_collapsed() {
        let cfg = crate::config::Config::default();
        let detail = parse(serde_json::json!({
            "id": "Pack",
            "libraries": [
                { "name": "com.google.code.gson:gson:2.10.1" },
                { "name": "com.google.code.gson:gson:2.10.1" },
                { "name": "com.google.guava:guava:32.1.2-jre" },
            ],
        }));
        assert_eq!(super::library_file_paths(&cfg, &detail).len(), 2);
    }

    /// PCL / 加载器合并后可能同时留下 asm 9.6 和 9.8；Fabric 会因 classpath
    /// 上的重复类直接拒绝启动，所以必须只保留版本更高的那个。
    #[test]
    fn newer_duplicate_library_version_wins() {
        let cfg = crate::config::Config::default();
        let detail = parse(serde_json::json!({
            "id": "Pack",
            "libraries": [
                { "name": "org.ow2.asm:asm:9.6" },
                { "name": "org.ow2.asm:asm:9.8" },
                { "name": "org.ow2.asm:asm-analysis:9.8" },
            ],
        }));
        let paths = super::library_file_paths(&cfg, &detail);
        assert_eq!(paths.len(), 2);
        assert!(paths
            .iter()
            .any(|path| path.to_string_lossy().contains("asm-9.8.jar")));
        assert!(!paths
            .iter()
            .any(|path| path.to_string_lossy().contains("asm-9.6.jar")));
    }

    #[test]
    fn mc_version_validation_accepts_release_and_snapshot() {
        assert!(super::looks_like_mc_version("1.21.1"));
        assert!(super::looks_like_mc_version("1.7.10"));
        assert!(super::looks_like_mc_version("24w14a"));
        assert!(super::looks_like_mc_version("1.20.1-pre1"));
        assert!(!super::looks_like_mc_version(""));
        assert!(!super::looks_like_mc_version("Integrate-Boogaloo"));
        assert!(!super::looks_like_mc_version("legacy"));
    }

    /// 有继承链时链根就是原版版本号
    #[test]
    fn chain_root_wins_over_assets() {
        let detail = parse(serde_json::json!({
            "id": "1.20.1-forge-47.2.0",
            "assets": "1.20.1",
        }));
        let chain = vec![
            "1.20.1-forge-47.2.0".to_string(),
            "1.20.1".to_string(),
        ];
        assert_eq!(
            context_from("1.20.1-forge-47.2.0", &detail, &chain),
            ("1.20.1".to_string(), "forge".to_string())
        );
    }

    fn profile(id: &str, main_class: &str, libraries: &[&str]) -> (VersionDetail, Vec<String>) {
        let mut json = serde_json::json!({ "id": id, "mainClass": main_class });
        if !libraries.is_empty() {
            json["libraries"] = libraries
                .iter()
                .map(|name| serde_json::json!({ "name": name }))
                .collect();
        }
        (
            parse(json),
            vec![id.to_string()],
        )
    }

    /// 认不出的加载器要报出真名，不能悄悄当成原版
    #[test]
    fn detects_unsupported_loaders_by_main_class() {
        let (cleanroom, chain) = profile(
            "Cleanroom",
            "top.outlands.foundation.boot.Foundation",
            &["com.cleanroommc:cleanroom-loader:0.7.14-alpha"],
        );
        assert_eq!(context_from("Cleanroom", &cleanroom, &chain).1, "cleanroom");

        let (liteloader, chain) = profile(
            "1.12.2-LiteLoader",
            "com.mumfrey.liteloader.launch.LiteLoaderTweaker",
            &["com.mumfrey:liteloader:1.12.2-SNAPSHOT"],
        );
        assert_eq!(context_from("1.12.2-LiteLoader", &liteloader, &chain).1, "liteloader");
    }

    /// 主类不是原版的、又对不上已知加载器：归为 unknown，留给界面提示
    #[test]
    fn foreign_main_class_is_unknown_not_vanilla() {
        let (detail, chain) = profile("Weird Pack", "com.example.launch.Boot", &[]);
        assert_eq!(context_from("Weird Pack", &detail, &chain).1, "unknown");
    }

    /// 原版主类（含老版本）与常见加载器的判定不能被上面的改动影响
    #[test]
    fn vanilla_and_common_loaders_keep_working() {
        for main in ["net.minecraft.client.main.Main", "net.minecraft.client.Minecraft"] {
            let (detail, chain) = profile("1.20.1", main, &[]);
            assert_eq!(context_from("1.20.1", &detail, &chain).1, "vanilla");
        }
        let (knot, chain) = profile("Pack", "net.fabricmc.loader.impl.game.minecraft.knot.KnotClient", &[]);
        assert_eq!(context_from("Pack", &knot, &chain).1, "fabric");

        // Forge + LiteLoader 组合仍按 Forge 处理
        let (combo, chain) = profile(
            "Pack",
            "net.minecraft.launchwrapper.Launch",
            &["com.mumfrey:liteloader:1.12.2-SNAPSHOT", "net.minecraftforge:forge:1.12.2-14.23.5.2860"],
        );
        assert_eq!(context_from("Pack", &combo, &chain).1, "forge");

        assert!(super::is_supported_loader("forge"));
        assert!(super::is_supported_loader("vanilla"));
        // Cleanroom / LiteLoader 现在都能一键安装
        assert!(super::is_supported_loader("cleanroom"));
        assert!(super::is_supported_loader("liteloader"));
        assert!(!super::is_supported_loader("unknown"));
        assert_eq!(super::loader_display_name("cleanroom"), "Cleanroom");
        assert_eq!(super::loader_display_name("vanilla"), "原版");
    }

    /// 加载器安装后应合并成自包含版本：原版库、jar、natives 与实例内容
    /// 全部进入加载器目录，随后原版目录删除，不再有继承依赖
    #[test]
    fn make_self_contained_merges_loader_and_vanilla() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-self-contained-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();

        let vanilla_id = "99.99.99";
        let vanilla = root.join("versions").join(vanilla_id);
        std::fs::create_dir_all(vanilla.join("natives")).unwrap();
        std::fs::create_dir_all(vanilla.join("mods")).unwrap();
        std::fs::create_dir_all(vanilla.join("saves").join("world")).unwrap();
        std::fs::write(
            vanilla.join(format!("{vanilla_id}.json")),
            br#"{"id":"99.99.99","type":"release","mainClass":"net.minecraft.client.main.Main","assets":"99.99.99","releaseTime":"2024-06-13T08:24:03+00:00","time":"2024-06-13T08:24:03+00:00","downloads":{"client":{"url":"https://example.com/client.jar","sha1":"","size":6}},"libraries":[{"name":"com.example:vanilla:1.0"}]}"#,
        )
        .unwrap();
        std::fs::write(vanilla.join(format!("{vanilla_id}.jar")), b"client").unwrap();
        std::fs::write(vanilla.join("natives").join("lwjgl.dll"), b"dll").unwrap();
        std::fs::write(vanilla.join("mods").join("a.jar"), b"mod").unwrap();
        std::fs::write(vanilla.join("saves").join("world").join("level.dat"), b"save").unwrap();

        let loader_id = "99.99.99-forge-51.0.0";
        let loader = root.join("versions").join(loader_id);
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            br#"{"id":"99.99.99-forge-51.0.0","inheritsFrom":"99.99.99","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[{"name":"net.minecraftforge:forge:99.99.99-51.0.0"}]}"#,
        )
        .unwrap();

        super::make_self_contained(&cfg, loader_id).unwrap();

        let text = std::fs::read_to_string(loader.join(format!("{loader_id}.json"))).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(value.get("inheritsFrom").is_none());
        assert_eq!(value["mainClass"], "cpw.mods.bootstraplauncher.BootstrapLauncher");
        assert_eq!(value["clientVersion"], vanilla_id);
        // 保留原始发布时间，PCL 等外部启动器靠它排序与识别老版本
        assert_eq!(value["releaseTime"], "2024-06-13T08:24:03+00:00");
        assert_eq!(value["time"], "2024-06-13T08:24:03+00:00");
        assert_eq!(value["_docl"]["game_version"], vanilla_id);
        assert_eq!(value["_docl"]["loader"], "forge");
        let libs = value["libraries"].as_array().unwrap();
        assert!(libs.iter().any(|lib| lib["name"] == "com.example:vanilla:1.0"));
        assert!(libs
            .iter()
            .any(|lib| lib["name"] == "net.minecraftforge:forge:99.99.99-51.0.0"));

        assert_eq!(
            std::fs::read(loader.join(format!("{loader_id}.jar"))).unwrap(),
            b"client"
        );
        assert!(loader.join("natives").join("lwjgl.dll").exists());
        assert!(loader.join("mods").join("a.jar").exists());
        assert!(loader.join("saves").join("world").join("level.dat").exists());
        assert!(!vanilla.exists());

        // 模拟旧自包含实例：删掉 clientVersion 后再次修复，应自动补回，
        // 且未建模字段（jar、releaseTime 等）不能被重写清单时丢掉
        let mut missing: serde_json::Value = serde_json::from_str(&text).unwrap();
        let object = missing.as_object_mut().unwrap();
        object.remove("clientVersion");
        object.insert("jar".into(), serde_json::json!("99.99.99"));
        object.insert(
            "releaseTime".into(),
            serde_json::json!("2024-01-01T00:00:00+00:00"),
        );
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            serde_json::to_vec(&missing).unwrap(),
        )
        .unwrap();
        super::make_self_contained(&cfg, loader_id).unwrap();
        let restored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(loader.join(format!("{loader_id}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["clientVersion"], vanilla_id);
        assert_eq!(restored["jar"], "99.99.99");
        assert_eq!(restored["releaseTime"], "2024-01-01T00:00:00+00:00");

        // 再次合并不应破坏已经自包含的清单
        super::make_self_contained(&cfg, loader_id).unwrap();
        assert!(loader.join(format!("{loader_id}.json")).exists());

        let _ = crate::instance::remove(&cfg, loader_id);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 原版还被其他版本继承时保留，避免合并一个加载器把别人的底座删掉
    #[test]
    fn make_self_contained_keeps_referenced_vanilla() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-self-contained-shared-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();

        let vanilla_id = "98.98.98";
        let vanilla = root.join("versions").join(vanilla_id);
        std::fs::create_dir_all(&vanilla).unwrap();
        std::fs::write(
            vanilla.join(format!("{vanilla_id}.json")),
            br#"{"id":"98.98.98","type":"release","mainClass":"net.minecraft.client.main.Main","libraries":[]}"#,
        )
        .unwrap();
        std::fs::write(vanilla.join(format!("{vanilla_id}.jar")), b"client").unwrap();

        // 旧版加载器仍然继承原版
        let old_id = "98.98.98-forge-50.0.0";
        let old = root.join("versions").join(old_id);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(
            old.join(format!("{old_id}.json")),
            br#"{"id":"98.98.98-forge-50.0.0","inheritsFrom":"98.98.98","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#,
        )
        .unwrap();

        let loader_id = "98.98.98-forge-51.0.0";
        let loader = root.join("versions").join(loader_id);
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            br#"{"id":"98.98.98-forge-51.0.0","inheritsFrom":"98.98.98","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#,
        )
        .unwrap();

        super::make_self_contained(&cfg, loader_id).unwrap();

        assert!(vanilla.exists(), "原版仍被旧加载器引用，不能删除");
        let text = std::fs::read_to_string(loader.join(format!("{loader_id}.json"))).unwrap();
        assert!(!text.contains("inheritsFrom"));

        let _ = crate::instance::remove(&cfg, loader_id);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Forge + LiteLoader 叠加：父版本是加载器而不是原版，合并后保留它
    #[test]
    fn make_self_contained_keeps_loader_parent() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-self-contained-combo-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();

        let forge_id = "97.97.97-forge-50.0.0";
        let forge = root.join("versions").join(forge_id);
        std::fs::create_dir_all(&forge).unwrap();
        std::fs::write(
            forge.join(format!("{forge_id}.json")),
            br#"{"id":"97.97.97-forge-50.0.0","type":"release","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#,
        )
        .unwrap();
        std::fs::write(forge.join(format!("{forge_id}.jar")), b"forge").unwrap();

        let lite_id = "97.97.97-forge-50.0.0-liteloader-1.0";
        let lite = root.join("versions").join(lite_id);
        std::fs::create_dir_all(&lite).unwrap();
        std::fs::write(
            lite.join(format!("{lite_id}.json")),
            br#"{"id":"97.97.97-forge-50.0.0-liteloader-1.0","inheritsFrom":"97.97.97-forge-50.0.0","mainClass":"net.minecraft.launchwrapper.Launch","libraries":[{"name":"com.mumfrey:liteloader:1.0"}]}"#,
        )
        .unwrap();

        super::make_self_contained(&cfg, lite_id).unwrap();

        assert!(forge.exists(), "父版本是 Forge，叠加 LiteLoader 时不能删除");
        assert_eq!(
            std::fs::read(lite.join(format!("{lite_id}.jar"))).unwrap(),
            b"forge"
        );
        let text = std::fs::read_to_string(lite.join(format!("{lite_id}.json"))).unwrap();
        assert!(!text.contains("inheritsFrom"));

        let _ = crate::instance::remove(&cfg, lite_id);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 下载页安装：加载器展开成自包含版本，但原版条目和文件必须保留
    #[test]
    fn make_self_contained_keeping_parent_keeps_vanilla() {
        let mut cfg = crate::config::Config::default();
        let root = std::env::temp_dir().join("docl-self-contained-keep-parent-test");
        let _ = std::fs::remove_dir_all(&root);
        cfg.game_dir = root.to_string_lossy().to_string();

        let vanilla_id = "96.96.96";
        let vanilla = root.join("versions").join(vanilla_id);
        std::fs::create_dir_all(vanilla.join("natives")).unwrap();
        std::fs::write(
            vanilla.join(format!("{vanilla_id}.json")),
            br#"{"id":"96.96.96","type":"release","mainClass":"net.minecraft.client.main.Main","libraries":[{"name":"com.example:vanilla:1.0"}]}"#,
        )
        .unwrap();
        std::fs::write(vanilla.join(format!("{vanilla_id}.jar")), b"client").unwrap();
        std::fs::write(vanilla.join("natives").join("lwjgl.dll"), b"dll").unwrap();

        let loader_id = "96.96.96-fabric-0.15.0";
        let loader = root.join("versions").join(loader_id);
        std::fs::create_dir_all(&loader).unwrap();
        std::fs::write(
            loader.join(format!("{loader_id}.json")),
            br#"{"id":"96.96.96-fabric-0.15.0","inheritsFrom":"96.96.96","mainClass":"net.fabricmc.loader.impl.launch.knot.KnotClient","libraries":[{"name":"net.fabricmc:fabric-loader:0.15.0"}]}"#,
        )
        .unwrap();

        super::make_self_contained_keeping_parent(&cfg, loader_id).unwrap();

        // 原版条目和文件都还在
        assert!(vanilla.join(format!("{vanilla_id}.json")).exists());
        assert_eq!(
            std::fs::read(vanilla.join(format!("{vanilla_id}.jar"))).unwrap(),
            b"client"
        );
        // 加载器版本已展开，复制了原版 jar 与 natives
        let text = std::fs::read_to_string(loader.join(format!("{loader_id}.json"))).unwrap();
        assert!(!text.contains("inheritsFrom"));
        assert_eq!(
            std::fs::read(loader.join(format!("{loader_id}.jar"))).unwrap(),
            b"client"
        );
        assert!(loader.join("natives").join("lwjgl.dll").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// ensure_natives 建的空壳子目录不算已有 natives
    #[test]
    fn empty_natives_subdirs_do_not_count_as_files() {
        let root = std::env::temp_dir().join(format!(
            "docl-natives-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("java")).unwrap();
        std::fs::create_dir_all(root.join("lwjgl")).unwrap();
        assert!(!super::dir_has_files(&root));
        std::fs::write(root.join("java").join("lwjgl.dll"), b"dll").unwrap();
        assert!(super::dir_has_files(&root));
        let _ = std::fs::remove_dir_all(&root);
    }
}

pub fn is_installed(cfg: &Config, version_id: &str) -> bool {
    cfg.game_root()
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.json"))
        .exists()
}

/// 原版客户端是否真的可用：只有 json 不够，下载失败时 jar 可能缺失，
/// 此时 Forge / NeoForge 的原生补丁会报「缺少原版客户端」。
pub fn vanilla_client_ready(cfg: &Config, version_id: &str) -> bool {
    let dir = cfg.game_root().join("versions").join(version_id);
    if !dir.join(format!("{version_id}.json")).exists() {
        return false;
    }
    std::fs::metadata(dir.join(format!("{version_id}.jar")))
        .map(|meta| meta.len() > 0)
        .unwrap_or(false)
}

/// 供启动流程复用：读取已安装版本的详情
pub fn read_installed_detail(cfg: &Config, version_id: &str) -> Result<VersionDetail> {
    let path = cfg
        .game_root()
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.json"));
    let bytes = std::fs::read(&path)?;
    let detail = serde_json::from_slice::<VersionDetail>(&bytes)?;
    Ok(detail)
}

#[derive(Debug, Clone)]
pub struct MergedDetail {
    pub detail: VersionDetail,
    pub jar_id: Option<String>,
    /// 子版本 → 根版本
    pub chain: Vec<String>,
}

fn merge_child(base: &mut VersionDetail, child: &VersionDetail) {
    if !child.kind.is_empty() {
        base.kind = child.kind.clone();
    }
    if let Some(main_class) = &child.main_class {
        base.main_class = Some(main_class.clone());
    }
    if let Some(index) = &child.asset_index {
        base.asset_index = Some(index.clone());
    }
    if let Some(downloads) = &child.downloads {
        base.downloads = Some(downloads.clone());
    }
    if let Some(java) = &child.java_version {
        base.java_version = Some(java.clone());
    }
    if let Some(logging) = &child.logging {
        base.logging = Some(logging.clone());
    }
    if let Some(assets) = &child.assets {
        base.assets = Some(assets.clone());
    }
    if let Some(client) = &child.client_version {
        base.client_version = Some(client.clone());
    }
    if let Some(docl) = &child.docl {
        base.docl = Some(docl.clone());
    }
    if child.release_time.is_some() {
        base.release_time = child.release_time.clone();
    }
    if child.time.is_some() {
        base.time = child.time.clone();
    }

    for lib in &child.libraries {
        if let Some(pos) = base.libraries.iter().position(|l| l.name == lib.name) {
            base.libraries[pos] = lib.clone();
        } else {
            base.libraries.push(lib.clone());
        }
    }

    // 新式参数：子版本（ModLoader）的参数排在父版本之前，与官方 launch 语义一致
    let mut args = base.arguments.take().unwrap_or(Arguments {
        game: Vec::new(),
        jvm: Vec::new(),
    });
    if let Some(child_args) = &child.arguments {
        let mut game = child_args.game.clone();
        game.extend(args.game);
        let mut jvm = child_args.jvm.clone();
        jvm.extend(args.jvm);
        args.game = game;
        args.jvm = jvm;
    }
    if !args.game.is_empty() || !args.jvm.is_empty() {
        base.arguments = Some(args);
    }
    // 旧式参数：Forge 等清单给出的是完整超集（含自己的 tweakClass），
    // 必须整体覆盖父版本；保留父版本会丢 FML tweak class，
    // 游戏会以 VanillaTweaker 启动并报 ClassNotFoundException
    if let Some(args) = &child.minecraft_arguments {
        base.minecraft_arguments = Some(args.clone());
    }
}

pub fn resolve_detail(cfg: &Config, version_id: &str) -> Result<MergedDetail> {
    let mut chain: Vec<VersionDetail> = Vec::new();
    let mut visited: Vec<String> = Vec::new();
    let mut current = Some(version_id.to_string());
    let mut jar_candidates: Vec<(String, bool)> = Vec::new();

    while let Some(id) = current {
        if visited.contains(&id) {
            bail!("版本继承出现循环：{id}");
        }
        visited.push(id.clone());
        let detail = read_installed_detail(cfg, &id)?;
        let own_jar = cfg
            .game_root()
            .join("versions")
            .join(&id)
            .join(format!("{id}.jar"));
        let has_jar = own_jar.exists()
            || detail
                .downloads
                .as_ref()
                .and_then(|d| d.client.as_ref())
                .is_some();
        jar_candidates.push((id.clone(), has_jar));
        current = detail.inherits_from.clone();
        chain.push(detail);
    }

    let mut merged = chain
        .last()
        .cloned()
        .ok_or_else(|| anyhow!("版本 {version_id} 内容为空"))?;
    for child in chain.iter().rev().skip(1) {
        merge_child(&mut merged, child);
    }
    merged.id = version_id.to_string();
    merged.inherits_from = None;
    let ids: Vec<String> = chain.into_iter().map(|d| d.id).collect();
    let (game_version, loader) = context_from(version_id, &merged, &ids);
    // Forge 1.17+ / NeoForge 的补丁客户端只留在 libraries 由 FML 加载，
    // 版本 jar 取继承链最底层的原版客户端，否则 minecraft 模块会导出命名包，
    // 与 CustomSkinLoader / Fabric API 冲突；更早的 Forge 版本目录 jar
    // 本身就是补丁后的客户端，必须优先链上第一份 jar，不能用原版覆盖。
    let jar_id = if uses_split_client_loader(&game_version, &loader) {
        jar_candidates
            .iter()
            .rev()
            .find(|(_, has)| *has)
            .map(|(id, _)| id.clone())
    } else {
        jar_candidates
            .iter()
            .find(|(_, has)| *has)
            .map(|(id, _)| id.clone())
    };
    Ok(MergedDetail {
        detail: merged,
        jar_id,
        chain: ids,
    })
}

/// 1.17 起 Forge 核心库改为 fmlloader 引导；26.x 起游戏版本改用年份号，按首个数字段兼容
fn uses_split_client(game_version: &str) -> bool {
    let parts: Vec<u32> = game_version
        .split('.')
        .take(2)
        .filter_map(|value| value.parse::<u32>().ok())
        .collect();
    match parts.as_slice() {
        [major, _] if *major >= 26 => true,
        [_, minor] => *minor >= 17,
        _ => false,
    }
}

/// 版本 jar 是否应为原版客户端（补丁客户端留在 libraries 由 FML 加载）。
/// NeoForge 全部如此；Forge 从 1.17 起如此，更早版本的版本 jar 是补丁后的客户端。
pub(crate) fn uses_split_client_loader(game_version: &str, loader: &str) -> bool {
    match loader {
        "neoforge" => true,
        "forge" => uses_split_client(game_version),
        _ => false,
    }
}

/// 版本 jar 是否是加载器打过补丁的客户端（旧版 Forge / Cleanroom），
/// 这种 jar 不能用原版 SHA1 校验或覆盖。
pub(crate) fn uses_patched_client_jar(game_version: &str, loader: &str) -> bool {
    matches!(loader, "forge" | "cleanroom") && !uses_split_client_loader(game_version, loader)
}

/// 版本 jar 是否应与原版客户端一致（才能按原版 SHA1 校验 / 替换）。
/// 补丁客户端型加载器和无法识别的自定义加载器都不能被原版 jar 覆盖。
pub(crate) fn expects_vanilla_client_jar(game_version: &str, loader: &str) -> bool {
    if uses_patched_client_jar(game_version, loader) {
        return false;
    }
    matches!(
        loader,
        "vanilla" | "fabric" | "quilt" | "liteloader" | "forge" | "neoforge"
    )
}

/// 解析 Maven 坐标（group:artifact:version[:classifier][@ext]），
/// 用于识别「同一个库的不同版本」，例如 asm 9.6 与 asm 9.8。
pub(crate) fn maven_key_version(name: &str) -> Option<(String, String)> {
    let coordinate = name.split('@').next().unwrap_or(name);
    let parts: Vec<&str> = coordinate.split(':').collect();
    if parts.len() < 3 || parts[0].is_empty() || parts[1].is_empty() || parts[2].is_empty() {
        return None;
    }
    let key = if parts.len() >= 4 && !parts[3].is_empty() {
        format!("{}:{}:{}", parts[0], parts[1], parts[3])
    } else {
        format!("{}:{}", parts[0], parts[1])
    };
    Some((key.to_ascii_lowercase(), parts[2].to_string()))
}

/// 比较 Maven 版本号：数字段按数值比，非数字段按字典序。
/// 只需要覆盖 asm 9.6 / 9.8 这类常见重复，不追求完整的 Maven 版本语义。
pub(crate) fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(value: &str) -> Vec<String> {
        value
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .map(|part| part.to_ascii_lowercase())
            .collect()
    }
    let left_parts = parts(a);
    let right_parts = parts(b);
    for index in 0..left_parts.len().max(right_parts.len()) {
        let Some(left) = left_parts.get(index) else {
            return std::cmp::Ordering::Less;
        };
        let Some(right) = right_parts.get(index) else {
            return std::cmp::Ordering::Greater;
        };
        let order = match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(left), Ok(right)) => left.cmp(&right),
            _ => left.cmp(right),
        };
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    std::cmp::Ordering::Equal
}

/// 从 JVM 参数里取 `-Djava.system.class.loader=` 指定的类名。
pub(crate) fn system_class_loader_from_args(args: impl IntoIterator<Item = String>) -> Option<String> {
    args.into_iter().find_map(|arg| {
        arg.strip_prefix("-Djava.system.class.loader=")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

/// classpath 里是否真的存在这个类：逐个 jar 查中央目录，目录形式的 classpath 直接看文件。
pub(crate) fn classpath_contains_class(entries: &[PathBuf], class: &str) -> bool {
    let entry = format!("{}.class", class.replace('.', "/"));
    for path in entries {
        if path.is_dir() {
            if path.join(&entry).is_file() {
                return true;
            }
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            continue;
        };
        if archive.by_name(&entry).is_ok() {
            return true;
        }
    }
    false
}

/// 自定义系统类加载器缺失时的说明：GTNH 的 RFB 就属于这种情况。
pub(crate) fn system_class_loader_error(class: &str) -> String {
    format!(
        "启动参数要求系统类加载器 {class}，但 classpath 里没有任何 jar 提供它。\n\
         这通常是 Prism / GTNH 实例缺少包内自带的本地库（libraries/lwjgl3ify-*-forgePatches.jar）。\n\
         请用 1.7.9 或更新版本重新导入整合包；已经导入过的旧实例请删除后重新导入。\n\
         手动修复：把整合包里的 lwjgl3ify-*-forgePatches.jar 放到 \
         <游戏目录>/libraries/com/github/GTNewHorizons/lwjgl3ify/<版本>/ 下。"
    )
}

pub fn library_file_paths(cfg: &Config, detail: &VersionDetail) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut versions: Vec<Option<String>> = Vec::new();
    let mut chosen: HashMap<String, usize> = HashMap::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    for lib in &detail.libraries {
        if !rules_allow(lib.rules.as_ref()) || library_is_native(lib) {
            continue;
        }
        let path = lib
            .downloads
            .as_ref()
            .and_then(|d| d.artifact.as_ref())
            .and_then(|a| a.path.clone())
            .or_else(|| maven_path(&lib.name));
        if let Some(rel) = path {
            let full = cfg.game_root().join("libraries").join(rel.replace('/', "\\"));
            // 外部启动器生成的清单可能把同一个库列两遍（PCL 的整合包清单很常见），
            // 重复路径会让 BootstrapLauncher 构建 union 文件系统时因重复键直接崩溃：
            // Duplicate key .../gson-2.10.1.jar。这里按最终文件路径去重。
            let path_key = full.to_string_lossy().to_lowercase();
            if !seen_paths.insert(path_key.clone()) {
                continue;
            }
            let parsed = maven_key_version(&lib.name);
            let key = parsed
                .as_ref()
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| format!("path:{path_key}"));
            match chosen.get(&key).copied() {
                Some(index) => {
                    // PCL / 加载器合并时可能同时留下 asm 9.6 和 9.8，
                    // Fabric 的 verifyClasspath 发现重复类会直接拒绝启动，
                    // 这里折叠为版本更高的那一个。
                    let Some((_, version)) = &parsed else {
                        continue;
                    };
                    let newer = versions[index]
                        .as_deref()
                        .map(|current| {
                            compare_versions(version, current) == std::cmp::Ordering::Greater
                        })
                        .unwrap_or(false);
                    if newer {
                        paths[index] = full;
                        versions[index] = Some(version.clone());
                    }
                }
                None => {
                    chosen.insert(key, paths.len());
                    paths.push(full);
                    versions.push(parsed.map(|(_, version)| version));
                }
            }
        }
    }
    paths
}

pub fn merged_classpath_entries(
    cfg: &Config,
    detail: &VersionDetail,
    jar_id: Option<&str>,
) -> Vec<PathBuf> {
    let mut entries = library_file_paths(cfg, detail);
    if let Some(jar) = jar_id {
        let jar_path = cfg
            .game_root()
            .join("versions")
            .join(jar)
            .join(format!("{jar}.jar"));
        let key = jar_path.to_string_lossy().to_lowercase();
        let duplicated = entries
            .iter()
            .any(|p| p.to_string_lossy().to_lowercase() == key);
        if !duplicated {
            entries.push(jar_path);
        }
    }
    entries
}

pub fn resolve_version_dir(cfg: &Config, version_id: &str) -> PathBuf {
    cfg.game_root().join("versions").join(version_id)
}

/// PCL 式合并：把加载器版本展开成不再继承父版本的自包含清单。
/// 库、启动参数、client jar 与 natives 全部落到加载器目录；
/// 把加载器版本展开成自包含清单，迁移实例内容后删除无人引用的原版，
/// 版本列表只留一个能独立启动的加载器版本（实例「自动安装」页使用）。
pub fn make_self_contained(cfg: &Config, version_id: &str) -> Result<()> {
    make_self_contained_inner(cfg, version_id, false)
}

/// 下载页安装加载器：复制原版 jar / natives 并展开清单做成独立版本，
/// 但保留原版条目，两个版本互不依赖。
pub fn make_self_contained_keeping_parent(cfg: &Config, version_id: &str) -> Result<()> {
    make_self_contained_inner(cfg, version_id, true)
}

fn make_self_contained_inner(
    cfg: &Config,
    version_id: &str,
    keep_parent: bool,
) -> Result<()> {
    let merged = resolve_detail(cfg, version_id)?;
    // 独立版本，或之前已经合并过；旧实例可能缺 clientVersion，顺手补上
    if merged.chain.len() <= 1 {
        if merged.detail.client_version.is_none() {
            let (game_version, _) = context_from(version_id, &merged.detail, &merged.chain);
            if !game_version.is_empty() {
                let json_path =
                    resolve_version_dir(cfg, version_id).join(format!("{version_id}.json"));
                // 只改原始 JSON 的一个键，避免把 VersionDetail 未建模的字段
                //（jar、releaseTime 等）整体重写时丢掉
                let bytes = std::fs::read(&json_path).with_context(|| {
                    format!("读取自包含清单失败：{}", json_path.display())
                })?;
                let mut value: serde_json::Value =
                    serde_json::from_slice(&bytes).context("解析自包含清单失败")?;
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "clientVersion".into(),
                        serde_json::Value::String(game_version),
                    );
                }
                crate::config::write_atomic(&json_path, &serde_json::to_vec_pretty(&value)?)
                    .with_context(|| format!("补写自包含清单失败：{}", json_path.display()))?;
            }
        }
        return Ok(());
    }
    let version_dir = resolve_version_dir(cfg, version_id);
    std::fs::create_dir_all(&version_dir)?;
    let (game_version, loader) = context_from(version_id, &merged.detail, &merged.chain);

    // jar 必须在写清单前就位，否则自包含后会找不到游戏本体。
    // 目标 jar 可能是旧版本错误复制进来的 Forge 补丁客户端，必须按原版 SHA1 校验后替换；
    // 但旧版 Forge / Cleanroom 的版本 jar 本身就是补丁客户端，不能用原版 SHA1 覆盖
    let patched_jar = uses_patched_client_jar(&game_version, &loader);
    if let Some(jar_id) = merged.jar_id.as_deref() {
        if jar_id != version_id {
            let target = version_dir.join(format!("{version_id}.jar"));
            let expected_sha1 = if expects_vanilla_client_jar(&game_version, &loader) {
                merged
                    .detail
                    .downloads
                    .as_ref()
                    .and_then(|downloads| downloads.client.as_ref())
                    .map(|client| client.sha1.clone())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let needs_copy = !target.exists()
                || (!expected_sha1.is_empty() && !sha1_file_matches(&target, &expected_sha1));
            if needs_copy {
                if let Some(source) =
                    resolve_client_jar_source(cfg, jar_id, &expected_sha1, &game_version)
                {
                    if source != target {
                        std::fs::copy(&source, &target).with_context(|| {
                            format!("合并原版 jar 失败：{}", source.display())
                        })?;
                    }
                }
            }
        }
    }

    // 原版 natives 一并搬过来，删除原版后仍能启动
    if let Some(parent) = merged.chain.last() {
        copy_missing_tree(&natives_dir(cfg, parent), &natives_dir(cfg, version_id))?;
    }

    // jar 来自加载器自己（Forge 补丁）时不能保留原版下载信息，
    // 否则一键修复会拿原版 jar 覆盖补丁 jar
    let jar_is_own = merged.jar_id.as_deref() == Some(version_id) || patched_jar;
    let mut detail = merged.detail;
    detail.id = version_id.to_string();
    detail.inherits_from = None;
    // 自包含清单必须保留原版版本号：CustomSkinLoader 等 Mod 会读 clientVersion，
    // 缺失时会退回 Legacy 分支并把 IImageBuffer 塞进 net.minecraft.client.renderer，
    // 和 Forge 的 minecraft 模块产生导出冲突。
    if !game_version.is_empty() {
        detail.client_version = Some(game_version.clone());
    }
    if jar_is_own {
        detail.downloads = None;
    }
    let source = detail.docl.as_ref().and_then(|meta| meta.source.clone());
    detail.docl = Some(DoclMeta {
        game_version,
        loader,
        source,
    });
    let json_path = version_dir.join(format!("{version_id}.json"));
    crate::config::write_atomic(&json_path, &serde_json::to_vec_pretty(&detail)?)
        .with_context(|| format!("写入自包含清单失败：{}", json_path.display()))?;

    // 下载页安装：只把原版文件复制过来，原版条目必须保留
    if keep_parent {
        return Ok(());
    }
    // 根版本没人引用才删；被整合包或旧版加载器继承时保留
    let parent = merged.chain.last().cloned().unwrap_or_default();
    if parent.is_empty()
        || parent == version_id
        || is_referenced(cfg, &parent, &[version_id.to_string()])
    {
        return Ok(());
    }
    // 只清理真正的原版底座；Forge + LiteLoader 这类叠加安装保留父加载器
    let vanilla = read_installed_detail(cfg, &parent)
        .map(|detail| detect_loader(&parent, &detail) == "vanilla")
        .unwrap_or(false);
    if !vanilla {
        return Ok(());
    }
    let parent_dir = resolve_version_dir(cfg, &parent);
    adopt_parent_meta(cfg, version_id, &parent);
    // 迁移失败就保留原版目录：宁可多占一份磁盘，也不能把用户的存档/配置删掉
    if move_instance_content(&parent_dir, &version_dir, &parent).is_err() {
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(&parent_dir);
    let _ = crate::instance::remove(cfg, &parent);
    Ok(())
}

/// 原版实例的用户设置（名称、图标、内存等）带到合并后的加载器版本，
/// 新版本已有设置优先；分类不会被原版的「原版」覆盖。
fn adopt_parent_meta(cfg: &Config, version_id: &str, parent: &str) {
    let parent_meta = crate::instance::get(cfg, parent);
    let mut meta = crate::instance::get(cfg, version_id);
    if meta.display_name.is_none() {
        meta.display_name = parent_meta.display_name;
    }
    if meta.description.is_empty() {
        meta.description = parent_meta.description;
    }
    if meta.icon.is_empty() {
        meta.icon = parent_meta.icon;
    }
    if meta.category.is_empty() {
        meta.category = if parent_meta.category.is_empty() || parent_meta.category == "vanilla" {
            "modded".into()
        } else {
            parent_meta.category
        };
    }
    meta.favorite |= parent_meta.favorite;
    meta.isolated = meta.isolated.or(parent_meta.isolated);
    meta.memory_mb = meta.memory_mb.or(parent_meta.memory_mb);
    meta.memory_mode = meta.memory_mode.or(parent_meta.memory_mode);
    meta.java_path = meta.java_path.or(parent_meta.java_path);
    meta.java_args = meta.java_args.or(parent_meta.java_args);
    meta.game_args = meta.game_args.or(parent_meta.game_args);
    meta.pre_launch = meta.pre_launch.or(parent_meta.pre_launch);
    meta.disable_launch_wrapper = meta.disable_launch_wrapper.or(parent_meta.disable_launch_wrapper);
    meta.disable_lwjgl_unsafe = meta.disable_lwjgl_unsafe.or(parent_meta.disable_lwjgl_unsafe);
    meta.prefer_gpu = meta.prefer_gpu.or(parent_meta.prefer_gpu);
    meta.window_width = meta.window_width.or(parent_meta.window_width);
    meta.window_height = meta.window_height.or(parent_meta.window_height);
    meta.fullscreen = meta.fullscreen.or(parent_meta.fullscreen);
    let _ = crate::instance::save(cfg, version_id, &meta);
}

/// 逐文件补齐目录：目标已有的文件保留，不覆盖用户数据。
fn copy_missing_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_missing_tree(&entry.path(), &dest)?;
        } else if !dest.exists() {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// 把父版本目录里的实例内容（存档、配置、模组等）搬到合并后的目录，
/// 只留下清单、jar 与 natives 随父版本一起删除。
fn move_instance_content(source: &Path, target: &Path, parent_id: &str) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(source) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == format!("{parent_id}.json")
            || name == format!("{parent_id}.jar")
            || name.starts_with("natives")
        {
            continue;
        }
        let dest = target.join(&name);
        let is_dir = entry.file_type()?.is_dir();
        if is_dir {
            // 目录已存在时逐文件合并，不能整段跳过
            if std::fs::rename(entry.path(), &dest).is_err() {
                copy_missing_tree(&entry.path(), &dest)?;
            }
        } else if !dest.exists() {
            if std::fs::rename(entry.path(), &dest).is_err() {
                std::fs::copy(entry.path(), &dest)?;
            }
        }
    }
    Ok(())
}

/// 清理加载器自身产物，保留实例内容（mods/saves/config/resourcepacks）。
/// 版本隔离开启时 versions/<id> 同时是实例游戏目录，绝不能整目录删除。
pub(crate) fn clear_loader_version_dir(dir: &Path, version_id: &str) {
    let _ = std::fs::remove_file(dir.join(format!("{version_id}.json")));
    let _ = std::fs::remove_file(dir.join(format!("{version_id}.jar")));
    let _ = std::fs::remove_dir_all(dir.join("natives"));
}

pub(crate) fn clear_loader_version(cfg: &Config, version_id: &str) {
    clear_loader_version_dir(&resolve_version_dir(cfg, version_id), version_id);
}

pub fn natives_dir(cfg: &Config, version_id: &str) -> PathBuf {
    resolve_version_dir(cfg, version_id).join("natives")
}

/// 目录里是否有真实文件；`ensure_natives` 会先建空子目录，
/// 只判断目录项数量会把「只有空壳目录」误当成已解压。
pub(crate) fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if dir_has_files(&path) {
                return true;
            }
        } else {
            return true;
        }
    }
    false
}

/// 启动前的本地库自愈：PCL 等外部启动器导入的实例没有 natives 目录，
/// 这里按版本清单补建目录并解压本地库；新版清单没有 natives jar，空目录即可。
pub fn ensure_natives(cfg: &Config, version_id: &str, detail: &VersionDetail) -> Result<()> {
    let natives_dir = natives_dir(cfg, version_id);
    std::fs::create_dir_all(&natives_dir)?;
    for sub in ["java", "jna", "lwjgl", "netty"] {
        std::fs::create_dir_all(natives_dir.join(sub))?;
    }
    let game_root = cfg.game_root();
    for lib in &detail.libraries {
        if !rules_allow(lib.rules.as_ref()) || !library_is_native(lib) {
            continue;
        }
        let Some((_, path)) = library_native_download(lib) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let jar = game_root.join("libraries").join(path.replace('/', "\\"));
        if !jar.exists() {
            continue;
        }
        let exclude = lib
            .extract
            .as_ref()
            .and_then(|e| e.exclude.clone())
            .unwrap_or_else(|| vec!["META-INF/".to_string()]);
        extract_natives(&jar, &natives_dir, &exclude)
            .with_context(|| format!("解压本地库失败：{}", jar.display()))?;
    }
    Ok(())
}

/* ---------- 模组加载器 ---------- */

#[derive(Debug, Clone, Serialize)]
pub struct LoaderOption {
    pub loader: String,
    pub label: String,
    pub version: Option<String>,
    pub installed: bool,
    pub installed_id: Option<String>,
    pub supported: bool,
    pub note: String,
}

/// 实例组件页的一行：Minecraft、当前加载器，以及其他加载器的兼容状态。
#[derive(Debug, Clone, Serialize)]
pub struct InstanceComponent {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub version: String,
    pub status: String,
    pub note: String,
    pub action: String,
}

/// 只读本地信息，不发起网络请求；加载器版本列表在点「更新」时再取。
pub fn instance_components(cfg: &Config, version_id: &str) -> Result<Vec<InstanceComponent>> {
    let info = crate::instance::info(cfg, version_id)?;
    let mut list = vec![InstanceComponent {
        id: "minecraft".into(),
        label: "Minecraft".into(),
        kind: "minecraft".into(),
        version: info.game_version.clone(),
        status: "ok".into(),
        note: String::new(),
        action: "recheck".into(),
    }];

    let managed = info.category == "modpack";
    let current = info.loader.trim();
    if current.is_empty() || current == "vanilla" {
        if managed {
            list.push(InstanceComponent {
                id: "loader".into(),
                label: "加载器".into(),
                kind: "loader".into(),
                version: String::new(),
                status: "managed".into(),
                note: "由整合包管理，更新请使用新版整合包".into(),
                action: "update_pack".into(),
            });
            return Ok(list);
        }
        // 原版实例同样列出全部加载器，保持与已有加载器实例一致的组件列表格式；
        // 已作为独立版本装过的加载器不再给安装入口，避免重复覆盖
        let installable = info.id == info.game_version;
        let installed = installed_loaders(cfg, &info.game_version);
        for (id, label) in [
            ("forge", "Forge"),
            ("neoforge", "NeoForge"),
            ("fabric", "Fabric"),
            ("quilt", "Quilt"),
            ("optifine", "OptiFine"),
            ("liteloader", "LiteLoader"),
            ("cleanroom", "Cleanroom"),
        ] {
            let existing = installed
                .iter()
                .find(|(loader, _)| loader.as_str() == id)
                .map(|(_, installed_id)| installed_id);
            let (status, note, action) = match existing {
                Some(installed_id) => (
                    "ok",
                    format!("已安装为独立版本：{installed_id}"),
                    "none",
                ),
                None if !installable => (
                    "unsupported",
                    "该版本目录名不是标准游戏版本号，请先在下载页安装加载器".to_string(),
                    "none",
                ),
                None => {
                    let (status, note) = vanilla_component_compatibility(id, &info.game_version);
                    (
                        status,
                        note.to_string(),
                        if status == "available" {
                            "install_loader"
                        } else {
                            "none"
                        },
                    )
                }
            };
            list.push(InstanceComponent {
                id: id.into(),
                label: label.into(),
                kind: "loader".into(),
                version: String::new(),
                status: status.into(),
                note,
                action: action.into(),
            });
        }
        return Ok(list);
    }

    let updatable = !managed && matches!(current, "forge" | "neoforge" | "fabric" | "quilt");
    list.push(InstanceComponent {
        id: current.to_string(),
        label: loader_display_name(current),
        kind: "loader".into(),
        version: info.loader_version.clone(),
        status: if managed { "managed" } else { "ok" }.into(),
        note: if managed {
            "由整合包管理，更新请使用新版整合包".into()
        } else if info.loader_version.trim().is_empty() {
            "非标准加载器目录，建议重新导入或重装".into()
        } else {
            String::new()
        },
        action: if managed {
            "update_pack".into()
        } else if updatable {
            "update".into()
        } else {
            "none".into()
        },
    });

    for (id, label) in [
        ("forge", "Forge"),
        ("neoforge", "NeoForge"),
        ("fabric", "Fabric"),
        ("quilt", "Quilt"),
        ("optifine", "OptiFine"),
        ("liteloader", "LiteLoader"),
        ("cleanroom", "Cleanroom"),
    ] {
        if id == current {
            continue;
        }
        let (status, note) = component_compatibility(current, id, &info.game_version, managed);
        list.push(InstanceComponent {
            id: id.into(),
            label: label.into(),
            kind: "loader".into(),
            version: String::new(),
            status: status.into(),
            note: note.into(),
            action: "none".into(),
        });
    }
    Ok(list)
}

/// 原版实例上某个加载器能否直接安装；OptiFine 与 1.12.2 以外的 LiteLoader /
/// Cleanroom 仍只能提示暂不支持。
fn vanilla_component_compatibility(
    candidate: &str,
    game_version: &str,
) -> (&'static str, &'static str) {
    if candidate == "optifine" {
        return ("unsupported", "暂未支持在启动器内安装");
    }
    if matches!(candidate, "liteloader" | "cleanroom") && game_version != "1.12.2" {
        return ("unsupported", "仅支持 1.12.2");
    }
    ("available", "可直接安装，安装后与原版合并")
}

/// 当前实例已有加载器时，另一个加载器能否再加入。
/// 只用于组件页的状态提示，不参与安装决策。
fn component_compatibility(
    current: &str,
    candidate: &str,
    game_version: &str,
    managed: bool,
) -> (&'static str, &'static str) {
    if managed {
        return ("incompatible", "由整合包管理，不能单独添加加载器");
    }
    if matches!(candidate, "liteloader" | "cleanroom") && game_version != "1.12.2" {
        return ("unsupported", "仅支持 1.12.2");
    }
    if candidate == "optifine" {
        return ("unsupported", "暂未支持在启动器内安装");
    }
    // LiteLoader 可以与 1.12.2 的 Forge / NeoForge 叠加
    if candidate == "liteloader"
        && game_version == "1.12.2"
        && matches!(current, "forge" | "neoforge")
    {
        return ("available", "可在下载页叠加安装");
    }
    if current == "liteloader"
        && game_version == "1.12.2"
        && matches!(candidate, "forge" | "neoforge")
    {
        return ("incompatible", "当前实例已包含 Forge / NeoForge");
    }
    let forge_like = |value: &str| matches!(value, "forge" | "neoforge" | "cleanroom");
    let fabric_like = |value: &str| matches!(value, "fabric" | "quilt");
    if (current == "forge" && candidate == "neoforge")
        || (current == "neoforge" && candidate == "forge")
    {
        return ("incompatible", "Forge 与 NeoForge 不能同时安装");
    }
    if fabric_like(current) && fabric_like(candidate) {
        return ("incompatible", "Fabric 与 Quilt 不能同时安装");
    }
    if (forge_like(current) && fabric_like(candidate))
        || (fabric_like(current) && forge_like(candidate))
    {
        return ("incompatible", "Forge 系与 Fabric 系不能同时安装");
    }
    if current == "liteloader" || candidate == "liteloader" {
        return ("incompatible", "LiteLoader 只能与 1.12.2 的 Forge / NeoForge 叠加");
    }
    if current == "cleanroom" || candidate == "cleanroom" {
        return ("incompatible", "Cleanroom 是独立的 1.12.2 加载器");
    }
    ("incompatible", "与当前加载器不能同时安装")
}

#[derive(Debug, Clone, Deserialize)]
struct BmclForgePromo {
    name: String,
    build: BmclForgeBuild,
}

#[derive(Debug, Clone, Deserialize)]
struct BmclForgeBuild {
    version: String,
}

async fn forge_recommended(
    client: &reqwest::Client,
    game_version: &str,
) -> Result<String> {
    let list: Vec<BmclForgePromo> = download::get_json(
        client,
        "https://bmclapi2.bangbang93.com/forge/promos",
        false,
    )
    .await?;
    let recommended = format!("{game_version}-recommended");
    let latest = format!("{game_version}-latest");
    list.iter()
        .find(|entry| entry.name == recommended)
        .or_else(|| list.iter().find(|entry| entry.name == latest))
        .map(|entry| entry.build.version.clone())
        .ok_or_else(|| anyhow!("Forge 没有适配 {game_version} 的版本"))
}

fn xml_versions(text: &str) -> Vec<String> {
    text.split("<version>")
        .skip(1)
        .filter_map(|chunk| chunk.split("</version>").next())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn version_key(value: &str) -> Vec<u64> {
    value
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct LoaderVersion {
    pub version: String,
    pub recommended: bool,
}

async fn fetch_maven_metadata(
    client: &reqwest::Client,
    path: &str,
    official_base: &str,
) -> Result<Vec<String>> {
    let mirrors = [
        // CERNET 静态镜像最稳，其次 BMCLAPI 新旧入口，最后官方源
        format!("https://mirrors.cernet.edu.cn/bmclapi/{path}"),
        format!("https://bmclapi2.bangbang93.com/maven/{path}"),
        format!("https://bmclapi.bangbang93.com/maven/{path}"),
        format!("{official_base}{path}"),
    ];
    for url in mirrors {
        if let Ok(bytes) = download::get_bytes(client, &url, false).await {
            let text = String::from_utf8_lossy(&bytes);
            let versions = xml_versions(&text);
            if !versions.is_empty() {
                return Ok(versions);
            }
        }
    }
    bail!("无法获取加载器版本列表")
}

pub(crate) fn forge_installer_for(game_version: &str, version: &str) -> (String, String, String) {
    // 1.7.10 / 1.8.x 的 Forge Maven 坐标会再带一次游戏版本：
    // 1.7.10-10.13.4.1614-1.7.10；1.9+ 才是 1.9.4-12.17.0.2051
    let coordinate = if game_version == "1.7.10" || game_version.starts_with("1.8") {
        format!("{game_version}-{version}-{game_version}")
    } else {
        format!("{game_version}-{version}")
    };
    let file = format!("forge-{coordinate}-installer.jar");
    (
        version.to_string(),
        format!("https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/{coordinate}/{file}"),
        file,
    )
}

pub(crate) fn neoforge_installer_for(game_version: &str, version: &str) -> (String, String, String) {
    if game_version == "1.20.1" {
        let coordinate = format!("1.20.1-{version}");
        let file = format!("forge-{coordinate}-installer.jar");
        return (
            version.to_string(),
            format!("https://bmclapi2.bangbang93.com/maven/net/neoforged/forge/{coordinate}/{file}"),
            file,
        );
    }
    let file = format!("neoforge-{version}-installer.jar");
    (
        version.to_string(),
        format!("https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/{version}/{file}"),
        file,
    )
}

/// NeoForge 版本号最后一段是构建号，前面部分对应 Minecraft 版本。
/// 1.x 时代省略了开头的 1.（1.21.1 → 21.1.259），26.x 年份版本保留完整前缀
/// （26.1 → 26.1.130、26.1.2 → 26.1.2.130）。不能简单用 `26.1.` 前缀，
/// 否则 26.1 会误配到 26.1.2 的 NeoForge。
fn neoforge_matches_game(version: &str, game_version: &str) -> bool {
    // beta / pre 版本形如 21.1.0-beta，比较时只看前面的数字部分
    let base = version.split('-').next().unwrap_or(version);
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() < 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let mc = parts[..parts.len() - 1].join(".");
    match game_version.strip_prefix("1.") {
        Some(rest) => {
            if mc == rest {
                return true;
            }
            // 1.21 的 NeoForge 版本是 21.0.x；只有两段游戏版本才做这个回退，
            // 避免 1.21.1 误收 21.1.0.x
            game_version.matches('.').count() == 1
                && mc
                    .strip_suffix(".0")
                    .map(|value| value == rest)
                    .unwrap_or(false)
        }
        None => mc == game_version,
    }
}

async fn neoforge_installer(
    client: &reqwest::Client,
    game_version: &str,
) -> Result<(String, String, String)> {
    if game_version == "1.20.1" {
        let versions = fetch_maven_metadata(
            client,
            "net/neoforged/forge/maven-metadata.xml",
            "https://maven.neoforged.net/releases/",
        )
        .await?;
        let pick = versions
            .iter()
            .filter(|v| v.starts_with("1.20.1-") && !v.contains("beta"))
            .max_by_key(|v| version_key(v))
            .ok_or_else(|| anyhow!("NeoForge 没有适配 1.20.1 的版本"))?
            .clone();
        let short = pick.trim_start_matches("1.20.1-").to_string();
        return Ok(neoforge_installer_for(game_version, &short));
    }

    let mut versions = fetch_maven_metadata(
        client,
        "net/neoforged/neoforge/maven-metadata.xml",
        "https://maven.neoforged.net/releases/",
    )
    .await?;
    versions.retain(|v| !v.contains('-') && neoforge_matches_game(v, game_version));
    let pick = versions
        .into_iter()
        .max_by_key(|v| version_key(v))
        .ok_or_else(|| anyhow!("NeoForge 没有适配 {game_version} 的版本"))?;
    Ok(neoforge_installer_for(game_version, &pick))
}

async fn forge_installer(
    client: &reqwest::Client,
    game_version: &str,
) -> Result<(String, String, String)> {
    let version = forge_recommended(client, game_version).await?;
    Ok(forge_installer_for(game_version, &version))
}

/// 从已解析的版本信息推断「游戏版本 + 加载器」。
///
/// 自包含整合包合并后没有继承链，`chain.last()` 只能是包名，因此按以下顺序兜底：
/// 1. 导入时写进 json 的 `_docl`；
/// 2. 继承链的链根（原版版本号）；
/// 3. Forge / NeoForge 安装器留下的 `clientVersion`；
/// 4. 库坐标里的版本号（如 `fmlloader:1.20.1-47.4.6`）；
/// 5. 资源索引名（部分整合包的 `assets` 是 `5` 这类旧索引，只有形如版本号才采用）。
pub fn context_from(version_id: &str, detail: &VersionDetail, chain: &[String]) -> (String, String) {
    if let Some(meta) = &detail.docl {
        if !meta.game_version.is_empty() {
            return (meta.game_version.clone(), meta.loader.clone());
        }
    }

    let game_version = chain
        .last()
        .cloned()
        .filter(|value| value != version_id)
        .or_else(|| {
            detail
                .client_version
                .as_deref()
                .filter(|value| looks_like_game_version(value))
                .map(str::to_string)
        })
        .or_else(|| game_version_from_libraries(detail))
        .or_else(|| {
            detail
                .assets
                .as_deref()
                .filter(|value| looks_like_game_version(value))
                .map(str::to_string)
        })
        .unwrap_or_else(|| version_id.to_string());

    (game_version, detect_loader(version_id, detail))
}

/// 资源索引名形如 `1.20.1`；`pre-1.6`、`legacy`、`5` 这类不算。
fn looks_like_game_version(value: &str) -> bool {
    value.contains('.') && value.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// 是否像 Minecraft 版本号（含快照 / 预发布），用于补写 clientVersion 前的兜底校验。
pub(crate) fn looks_like_mc_version(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    if looks_like_game_version(value) {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    value.chars().any(|c| c.is_ascii_digit())
        && (lower.contains('w')
            || lower.contains("pre")
            || lower.contains("rc")
            || lower.contains("snapshot"))
}

/// Forge 的 `fmlloader:1.20.1-47.4.6`、`forge:1.12.2-14.23.5` 自带原版版本号。
fn game_version_from_libraries(detail: &VersionDetail) -> Option<String> {
    for lib in &detail.libraries {
        let lower = lib.name.to_ascii_lowercase();
        if lower.starts_with("net.minecraftforge:forge:")
            || lower.starts_with("net.minecraftforge:fmlloader:")
        {
            let version = lib.name.rsplit(':').next()?;
            let candidate = version.split('-').next()?;
            if looks_like_game_version(candidate) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

/// 版本 id 优先（DOCL 自己安装的加载器版本 id 带名字），
/// 自包含实例的 id 是包名，改看库坐标与主类。
fn detect_loader(version_id: &str, detail: &VersionDetail) -> String {
    let lower = version_id.to_ascii_lowercase();
    if lower.contains("neoforge") {
        return "neoforge".into();
    }
    if lower.contains("forge") {
        return "forge".into();
    }
    if lower.contains("quilt") {
        return "quilt".into();
    }
    if lower.contains("fabric") {
        return "fabric".into();
    }
    loader_of_profile(detail.main_class.as_deref(), |prefix| {
        detail
            .libraries
            .iter()
            .any(|lib| lib.name.to_ascii_lowercase().starts_with(prefix))
    })
}

/// 只凭版本清单内容判断加载器，不看版本 id。
/// 库坐标用谓词传入：整合包导入时手里只有一段 JSON，不必构造完整清单。
pub(crate) fn loader_of_profile(
    main_class: Option<&str>,
    has_library: impl Fn(&str) -> bool,
) -> String {
    if let Some(loader) = loader_from_profile(main_class, has_library) {
        return loader;
    }
    // 主类不是原版的、又对不上任何已知加载器：标成 unknown，
    // 不能伪装成原版，否则导入后报「原版」却在启动时莫名失败
    if let Some(main) = main_class.map(str::to_ascii_lowercase) {
        if !main.is_empty() && !main.starts_with("net.minecraft.") {
            return "unknown".into();
        }
    }
    "vanilla".into()
}

/// 启动器能自动安装的加载器；其余的只识别、不安装，导入时给出提示。
pub fn is_supported_loader(loader: &str) -> bool {
    loader.is_empty()
        || matches!(
            loader,
            "vanilla" | "forge" | "neoforge" | "fabric" | "quilt" | "cleanroom" | "liteloader"
        )
}

/// 加载器在界面上的名字：`vanilla` → 原版，`cleanroom` → Cleanroom。
pub fn loader_display_name(loader: &str) -> String {
    match loader {
        "" | "vanilla" => "原版".into(),
        "forge" => "Forge".into(),
        "neoforge" => "NeoForge".into(),
        "fabric" => "Fabric".into(),
        "quilt" => "Quilt".into(),
        "cleanroom" => "Cleanroom".into(),
        "liteloader" => "LiteLoader".into(),
        "unknown" => "未知加载器".into(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// 按库坐标前缀识别加载器。Forge 排在最前：「Forge + LiteLoader」组合仍然算 Forge，
/// 否则后续按 Forge 规则解析模组前置会全部落空。
const LOADERS_BY_LIBRARY: &[(&str, &str)] = &[
    ("net.neoforged:", "neoforge"),
    ("net.minecraftforge:", "forge"),
    ("org.quiltmc:quilt-loader", "quilt"),
    ("net.fabricmc:fabric-loader", "fabric"),
    ("com.mumfrey:liteloader", "liteloader"),
    ("top.outlands:", "cleanroom"),
    ("com.cleanroommc:", "cleanroom"),
];

/// 从版本清单的主类与库坐标识别加载器，认不出返回 None。
/// 库坐标用谓词传入，调用方不必为此构造完整清单。
fn loader_from_profile(
    main_class: Option<&str>,
    has_library: impl Fn(&str) -> bool,
) -> Option<String> {
    let main = main_class.map(str::to_ascii_lowercase).unwrap_or_default();
    // 主类是最明确的信号：Cleanroom / LiteLoader 会沿用 Forge 的库，先看主类才不会被盖掉
    if main.contains("outlands") || main.contains("cleanroom") {
        return Some("cleanroom".into());
    }
    if main.contains("liteloader") {
        return Some("liteloader".into());
    }
    if let Some((_, name)) = LOADERS_BY_LIBRARY.iter().find(|(prefix, _)| has_library(prefix)) {
        return Some((*name).to_string());
    }
    if main.contains("bootstraplauncher") {
        return Some("forge".into());
    }
    if main.contains("quilt") {
        return Some("quilt".into());
    }
    if main.contains("knot") {
        return Some("fabric".into());
    }
    None
}

pub fn instance_context(cfg: &Config, version_id: &str) -> Result<(String, String)> {
    let merged = resolve_detail(cfg, version_id)?;
    Ok(context_from(version_id, &merged.detail, &merged.chain))
}

pub async fn loader_versions(
    client: &reqwest::Client,
    cfg: &Config,
    game_version: &str,
    loader: &str,
) -> Result<Vec<LoaderVersion>> {
    if loader == "cleanroom" {
        return crate::profile::cleanroom_versions(client).await;
    }
    if loader == "liteloader" {
        return crate::profile::liteloader_versions(client, game_version).await;
    }
    if loader == "fabric" || loader == "quilt" {
        let url = loader_list_url(loader, game_version)
            .ok_or_else(|| anyhow!("不支持的加载器：{loader}"))?;
        let list: Vec<FabricLoaderEntry> =
            download::get_json(client, &url, cfg.use_mirror()).await?;
        let recommended = list
            .iter()
            .find(|entry| entry.loader.stable)
            .map(|entry| entry.loader.version.clone());
        let versions = list
            .into_iter()
            .map(|entry| LoaderVersion {
                recommended: Some(&entry.loader.version) == recommended.as_ref(),
                version: entry.loader.version,
            })
            .collect();
        return Ok(versions);
    }

    if loader == "forge" {
        let all = fetch_maven_metadata(
            client,
            "net/minecraftforge/forge/maven-metadata.xml",
            "https://maven.minecraftforge.net/releases/",
        )
        .await?;
        let prefix = format!("{game_version}-");
        let recommended = forge_recommended(client, game_version).await.ok();
        let mut versions: Vec<String> = all
            .into_iter()
            .filter_map(|coordinate| {
                coordinate
                    .strip_prefix(&prefix)
                    .map(|value| value.to_string())
            })
            .collect();
        versions.sort_by_key(|value| std::cmp::Reverse(version_key(value)));
        versions.truncate(80);
        return Ok(versions
            .into_iter()
            .map(|version| LoaderVersion {
                recommended: Some(&version) == recommended.as_ref(),
                version,
            })
            .collect());
    }

    if loader == "neoforge" {
        let recommended = neoforge_installer(client, game_version)
            .await
            .ok()
            .map(|(version, _, _)| version);
        let mut versions: Vec<String> = if game_version == "1.20.1" {
            fetch_maven_metadata(
                client,
                "net/neoforged/forge/maven-metadata.xml",
                "https://maven.neoforged.net/releases/",
            )
            .await?
            .into_iter()
            .filter(|v| v.starts_with("1.20.1-") && !v.contains("beta"))
            .map(|v| v.trim_start_matches("1.20.1-").to_string())
            .collect()
        } else {
            fetch_maven_metadata(
                client,
                "net/neoforged/neoforge/maven-metadata.xml",
                "https://maven.neoforged.net/releases/",
            )
            .await?
            .into_iter()
            .filter(|v| !v.contains('-') && neoforge_matches_game(v, game_version))
            .collect()
        };
        versions.sort_by_key(|value| std::cmp::Reverse(version_key(value)));
        versions.truncate(80);
        return Ok(versions
            .into_iter()
            .map(|version| LoaderVersion {
                recommended: Some(&version) == recommended.as_ref(),
                version,
            })
            .collect());
    }

    bail!("不支持的加载器：{loader}")
}

/// 同步校验文件 SHA1，用于判断版本 jar 是否仍为原版客户端（空期望值返回 false）。
pub(crate) fn sha1_file_matches(path: &Path, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    use sha1::{Digest, Sha1};
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return false,
        }
    }
    format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected)
}

/// 选出版本目录应使用的原版客户端 jar 来源。
/// 优先 `preferred_id` 的 jar；若它其实是旧版 DOCL 误复制的 Forge 补丁客户端，
/// 则回退到 `versions/<game_version>/<game_version>.jar`，避免继续传播错误 jar。
pub(crate) fn resolve_client_jar_source(
    cfg: &Config,
    preferred_id: &str,
    expected_sha1: &str,
    game_version: &str,
) -> Option<PathBuf> {
    let root = cfg.game_root();
    let preferred = root
        .join("versions")
        .join(preferred_id)
        .join(format!("{preferred_id}.jar"));
    if preferred.is_file()
        && (expected_sha1.is_empty() || sha1_file_matches(&preferred, expected_sha1))
    {
        return Some(preferred);
    }
    if !game_version.is_empty() {
        let vanilla = root
            .join("versions")
            .join(game_version)
            .join(format!("{game_version}.jar"));
        if vanilla.is_file()
            && (expected_sha1.is_empty() || sha1_file_matches(&vanilla, expected_sha1))
        {
            return Some(vanilla);
        }
    }
    None
}

/// 安装器中途被打断时仍会返回成功码，但写出的清单缺少核心库条目，
/// 启动阶段会抛 module ResolutionException，所以装完必须校验一次。
pub(crate) fn verify_loader_manifest(
    cfg: &Config,
    id: &str,
    loader: &str,
    game_version: &str,
) -> Result<()> {
    let path = cfg
        .game_root()
        .join("versions")
        .join(id)
        .join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("安装器已结束，但没有生成 {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let names: Vec<&str> = value
        .get("libraries")
        .and_then(|list| list.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|lib| lib.get("name").and_then(|name| name.as_str()))
                .collect()
        })
        .unwrap_or_default();

    let mut missing = Vec::new();
    // 1.17 起核心库改为 fmlloader 引导；补丁客户端留在 libraries 由 FML 加载，
    // 版本 jar 继续用原版客户端（或继承原版 jar），清单里不再有 forge universal 条目
    // 26.x 起游戏版本改用年份号，判断逻辑按首个数字段兼容
    let split_client = uses_split_client(game_version);

    if loader == "neoforge" {
        if !names.iter().any(|name| {
            name.contains("neoforged") || name.starts_with("net.minecraftforge:fmlloader:")
        }) {
            missing.push("NeoForge 引导库");
        }
    } else if split_client {
        if !names
            .iter()
            .any(|name| name.starts_with("net.minecraftforge:fmlloader:"))
        {
            missing.push("Forge 引导库");
        }
    } else if !names
        .iter()
        .any(|name| name.starts_with("net.minecraftforge:forge:"))
    {
        missing.push("Forge 核心库");
    }
    // 加载器本体与补丁客户端由 FML 在生产模式下按 libraryDirectory 自行定位，
    // 版本清单里本来就不会列出（官方安装器同样不列），版本目录也不需要有 jar：
    // 继承原版时用原版 jar，自包含合并时再从原版复制。
    if missing.is_empty() {
        return Ok(());
    }

    // 半成品清单留着只会让游戏静默退出，清掉加载器产物让用户重装；
    // 实例的 mods/存档不能被一起删掉
    clear_loader_version(cfg, id);
    bail!(
        "{loader} 安装器提前结束，清单缺少{}，已清理加载器文件。请重新安装 {loader}",
        missing.join("、")
    );
}

/// 已安装实例的真实加载器版本：清单里的库坐标优先，目录名兜底。
/// 只认标准加载器目录名，避免把整合包的改名目录当成可复用 / 可重装的加载器。
fn installed_loader_version(
    cfg: &Config,
    id: &str,
    loader: &str,
    game_version: &str,
) -> Option<String> {
    let from_id = loader_version_from_id(id, loader, game_version)?;
    read_installed_detail(cfg, id)
        .ok()
        .and_then(|detail| loader_version_from_detail(&detail, loader, game_version))
        .or(Some(from_id))
}

/// 判断一个版本能否原地更新 / 重装加载器，返回当前加载器版本。
///
/// 标准子清单（`inheritsFrom` 指向原版）直接可以；
/// 自包含清单（PCL 等启动器会把 Forge 清单合并进版本 json，没有 `inheritsFrom`）
/// 只要确实带着对应加载器的库坐标也认，避免把普通整合包误判成加载器。
fn updatable_loader_version(
    detail: &VersionDetail,
    loader: &str,
    game_version: &str,
    version_id: &str,
) -> Option<String> {
    let derived = loader_version_from_detail(detail, loader, game_version);
    let standard = detail.inherits_from.as_deref() == Some(game_version);
    let self_contained = detail.inherits_from.is_none() && derived.is_some();
    if !standard && !self_contained {
        return None;
    }
    derived.or_else(|| loader_version_from_id(version_id, loader, game_version))
}

/// 加载器版本精确匹配：`contains` 会把 47.4.2 当成 47.4.28 复用旧实例。
/// 清单里偶尔带游戏版本前缀（如 NeoForge 的 `1.20.1-47.1.106`），比对前先剥掉。
fn version_matches_request(actual: Option<&str>, game_version: &str, requested: &str) -> bool {
    let requested = requested
        .strip_prefix(&format!("{game_version}-"))
        .unwrap_or(requested);
    actual == Some(requested)
}

/// 安装器见到已存在的版本目录会跳过重写直接返回成功码，残缺清单会一直
/// 留在盘上。所以装前先体检：完整的同名加载器直接复用，残缺的当场删掉。
fn check_existing_loader(
    cfg: &Config,
    game_version: &str,
    loader: &str,
    requested: Option<&str>,
) -> Option<String> {
    let mut reuse: Option<String> = None;
    for (name, id) in installed_loaders(cfg, game_version) {
        if name != loader {
            continue;
        }
        let version_matches = requested
            .map(|version| {
                let actual = installed_loader_version(cfg, &id, loader, game_version);
                version_matches_request(actual.as_deref(), game_version, version)
            })
            .unwrap_or(true);
        if verify_loader_manifest(cfg, &id, loader, game_version).is_ok() {
            if version_matches && reuse.is_none() {
                reuse = Some(id);
            }
            continue;
        }
        // 自包含实例的清单 / jar 就是唯一启动文件，不能当半成品清掉
        if read_installed_detail(cfg, &id)
            .map(|detail| detail.inherits_from.is_some())
            .unwrap_or(false)
        {
            clear_loader_version(cfg, &id);
        }
    }
    reuse
}

/// 加载器装好后的统一收尾：复制父版本 natives、汇总版本信息
fn finish_loader_install(
    cfg: &Config,
    game_version: &str,
    target: &str,
) -> Result<InstalledVersion> {
    if let Some(parent_natives) = {
        let path = natives_dir(cfg, game_version);
        path.exists().then_some(path)
    } {
        let dest = natives_dir(cfg, target);
        // ensure_natives 会先建一个空目录，只有「不存在或没有真实文件」才从父版本补，
        // 否则旧版 Forge 这类没有 natives 的加载器会启动时缺 DLL
        if !dir_has_files(&dest) {
            std::fs::create_dir_all(&dest)?;
            copy_dir_all(&parent_natives, &dest)?;
        }
    }
    let detail = resolve_detail(cfg, target)?;
    let jar_size = detail
        .jar_id
        .as_ref()
        .and_then(|jar_id| {
            std::fs::metadata(
                cfg.game_root()
                    .join("versions")
                    .join(jar_id)
                    .join(format!("{jar_id}.jar")),
            )
            .ok()
        })
        .map(|m| m.len())
        .unwrap_or(0);
    let (game_version, loader) = context_from(&target, &detail.detail, &detail.chain);
    Ok(InstalledVersion {
        dependency: false,
        id: target.to_string(),
        kind: "modded".into(),
        jar_size,
        has_jar: true,
        last_modified: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        java_major: detail.detail.required_java(),
        game_version,
        loader,
        warning: None,
    })
}

/// 加载器安装日志：安装器的 stdout/stderr 原样留档，
/// 失败时把日志路径带回错误，用户可以直接发回排查。
struct InstallLog {
    path: PathBuf,
    file: Arc<std::sync::Mutex<std::fs::File>>,
}

impl InstallLog {
    fn create(
        loader: &str,
        game_version: &str,
        java_path: &str,
        installer: &Path,
        native_error: Option<&str>,
    ) -> Option<Self> {
        let dir = crate::config::data_dir().join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        let path = dir.join(format!("loader-{loader}-{game_version}-{stamp}.log"));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        let _ = writeln!(file, "loader: {loader}");
        let _ = writeln!(file, "game_version: {game_version}");
        let _ = writeln!(file, "java: {java_path}");
        let _ = writeln!(file, "installer: {}", installer.display());
        if let Some(err) = native_error {
            let _ = writeln!(file, "native_error: {err}");
        }
        let _ = writeln!(
            file,
            "------------------------------------------------------------"
        );
        Some(Self {
            path,
            file: Arc::new(std::sync::Mutex::new(file)),
        })
    }

    fn writer(&self) -> Arc<std::sync::Mutex<std::fs::File>> {
        self.file.clone()
    }

    fn append(&self, text: &str) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{text}");
        }
    }
}

fn append_log(file: &Option<Arc<std::sync::Mutex<std::fs::File>>>, text: &str) {
    if let Some(file) = file {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{text}");
        }
    }
}

/// 失败时带回原生安装原因和日志路径，避免只剩「退出码 1」。
fn extra_context(log: &Option<InstallLog>, native_error: &Option<String>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(err) = native_error {
        parts.push(format!("原生安装失败：{err}"));
    }
    if let Some(log) = log {
        parts.push(format!("完整日志：{}", log.path.display()));
    }
    parts.join("；")
}

fn failure_message(
    headline: String,
    detail: &str,
    log: &Option<InstallLog>,
    native_error: &Option<String>,
) -> String {
    let mut parts = vec![headline];
    if !detail.is_empty() {
        parts.push(format!("安装器输出：{detail}"));
    }
    let extra = extra_context(log, native_error);
    if !extra.is_empty() {
        parts.push(extra);
    }
    parts.join("。")
}

/// 安装器退出前最后一段输出往往没有换行符，补记一次避免丢失关键报错。
fn flush_tail(
    pending: &str,
    progress: &ProgressState,
    tail: &std::sync::Mutex<Vec<String>>,
    log_file: &Option<Arc<std::sync::Mutex<std::fs::File>>>,
) {
    let text = pending.rsplit(['\r', '\n']).next().unwrap_or("").trim();
    if text.is_empty() {
        return;
    }
    progress.set_detail(text.chars().take(120).collect::<String>());
    append_log(log_file, text);
    if let Ok(mut log) = tail.lock() {
        log.push(text.chars().take(160).collect::<String>());
        if log.len() > 8 {
            log.remove(0);
        }
    }
}

/// 安装器下载地址的官方备用源（镜像地址被改写前的原始主机）
fn official_installer_url(loader: &str, mirror_url: &str) -> Option<String> {
    let rest = mirror_url
        .strip_prefix("https://bmclapi2.bangbang93.com/maven/")
        .or_else(|| mirror_url.strip_prefix("https://bmclapi.bangbang93.com/maven/"))?;
    Some(if loader == "neoforge" {
        format!("https://maven.neoforged.net/releases/{rest}")
    } else {
        // Forge 的规范路径是 /releases/：files.minecraftforge.net 也是 301 到这里，
        // 根路径的 maven-metadata.xml 在国内经常超时
        format!("https://maven.minecraftforge.net/releases/{rest}")
    })
}

/// BMCLAPI 的新旧两个入口，其中一个被网络挡住时换另一个试试。
fn alternate_installer_mirror(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("https://bmclapi2.bangbang93.com/") {
        return Some(format!("https://bmclapi.bangbang93.com/{rest}"));
    }
    let rest = url.strip_prefix("https://bmclapi.bangbang93.com/")?;
    Some(format!("https://bmclapi2.bangbang93.com/{rest}"))
}

/// CERNET 的 BMCLAPI 静态镜像：路径把 `/maven/` 换成 `/bmclapi/`。
/// BMCLAPI 的 302 会随机落到 sakura/hurtmc 等 CDN 节点，国内部分网络连不上；
/// CERNET 是稳定的教育网镜像，实测 Forge / NeoForge 安装器都能直接下载。
fn cernet_installer_mirror(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://bmclapi2.bangbang93.com/maven/")
        .or_else(|| url.strip_prefix("https://bmclapi.bangbang93.com/maven/"))?;
    Some(format!("https://mirrors.cernet.edu.cn/bmclapi/{rest}"))
}

/// 安装器下载串行化：两个任务同时需要同一版本的安装器时，后到的等前一个下完
/// 直接命中缓存，避免两边抢同一组竞速临时文件。
fn installer_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 确保安装器缓存完整可用：坏包直接删掉重下。
/// 镜像与官方源并发竞速，谁先给出完整安装器就用谁。
/// 只看文件存在就复用会把损坏的安装器交给官方流程，最终只报退出码 1。
async fn ensure_installer(
    app: &AppHandle,
    client: &reqwest::Client,
    loader: &str,
    mirror_url: &str,
    file_name: &str,
    progress: &Arc<ProgressState>,
) -> Result<PathBuf> {
    let _guard = installer_lock().lock().await;
    let cache = crate::config::data_dir().join("installers");
    tokio::fs::create_dir_all(&cache).await?;
    let path = cache.join(file_name);
    if crate::forge_native::installer_usable(&path) {
        return Ok(path);
    }
    let _ = tokio::fs::remove_file(&path).await;
    let _ = tokio::fs::remove_file(format!("{}.part", path.display())).await;

    // 国内优先走 CERNET 静态镜像，再接 BMCLAPI 新旧入口，最后回退官方源
    let mut candidates = Vec::new();
    if let Some(cernet) = cernet_installer_mirror(mirror_url) {
        candidates.push(cernet);
    }
    candidates.push(mirror_url.to_string());
    if let Some(alternate) = alternate_installer_mirror(mirror_url) {
        candidates.push(alternate);
    }
    if let Some(official) = official_installer_url(loader, mirror_url) {
        if crate::sources::files_official_first() {
            candidates.insert(0, official);
        } else {
            candidates.push(official);
        }
    }
    candidates.dedup();

    // 并发竞速：所有源同时下载，第一个拿到完整安装器的胜出，其余连接立即取消。
    // 逐个源串行等待时，一个坏节点要拖满连接超时才会轮到下一个。
    let mut last_error: Option<anyhow::Error> = None;
    for round in 0..2 {
        progress.files_total.store(1, Ordering::Relaxed);
        progress.files_done.store(0, Ordering::Relaxed);
        progress.bytes_done.store(0, Ordering::Relaxed);
        progress.bytes_total.store(0, Ordering::Relaxed);
        download::begin_stage(
            app,
            progress,
            if round == 0 {
                format!("正在并发下载 {loader} 安装器…")
            } else {
                format!("{loader} 安装器下载失败，正在重新竞速…")
            },
        );

        match race_installer(client, loader, &candidates, &path, progress).await {
            Ok(()) => {
                progress.files_done.store(1, Ordering::Relaxed);
                download::emit_now(app, progress);
                return Ok(path);
            }
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("下载 {loader} 安装器失败")))
}

/// 单路竞速下载的结果：成功时带回（源地址, 临时文件），失败时带回（源地址, 原因）。
type RaceResult = Result<(String, PathBuf), (String, anyhow::Error)>;
/// 一路竞速下载任务，放进 `select_all` 里等第一个完成的。
type RaceTask = std::pin::Pin<Box<dyn std::future::Future<Output = RaceResult> + Send>>;

/// 多源并发竞速下载安装器：每个源写自己的临时文件，第一个下完且校验通过的胜出，
/// 其余下载在胜出瞬间丢弃（连接随之关闭）。失败原因按主机汇总给界面。
async fn race_installer(
    client: &reqwest::Client,
    loader: &str,
    candidates: &[String],
    path: &Path,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    let cache = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "installer.jar".to_string());

    let mut temps: Vec<PathBuf> = Vec::new();
    let mut tasks: Vec<RaceTask> = Vec::new();
    for (index, url) in candidates.iter().enumerate() {
        // 每个源用独立临时文件，避免抢同一个 .part
        let dest = cache.join(format!("{file_name}.race-{index}"));
        let part = PathBuf::from(format!("{}.part", dest.display()));
        let _ = std::fs::remove_file(&dest);
        let _ = std::fs::remove_file(&part);
        temps.push(dest.clone());
        temps.push(part);
        let client = client.clone();
        let url = url.clone();
        let progress = progress.clone();
        tasks.push(Box::pin(async move {
            let mut on_progress = |done: u64, total: u64| {
                // 多路同时报进度，界面展示跑得最快的那一路
                progress.bytes_done.fetch_max(done, Ordering::Relaxed);
                if total > 0 {
                    progress.bytes_total.fetch_max(total, Ordering::Relaxed);
                }
            };
            match download::download_stream(
                &client,
                std::slice::from_ref(&url),
                &dest,
                &mut on_progress,
            )
            .await
            {
                Ok(()) if crate::forge_native::installer_usable(&dest) => Ok((url, dest)),
                Ok(()) => {
                    let _ = std::fs::remove_file(&dest);
                    Err((url, anyhow!("返回的安装器包不完整")))
                }
                Err(err) => Err((url, err)),
            }
        }));
    }

    let mut pending = tasks;
    let mut errors: Vec<String> = Vec::new();
    while !pending.is_empty() {
        let (result, _finished, rest) = futures::future::select_all(pending).await;
        pending = rest;
        match result {
            Ok((_url, temp)) => {
                // 其余源还在下载，丢弃 future 直接关闭连接
                pending.clear();
                if std::fs::rename(&temp, path).is_err() {
                    // Windows 上 rename 不能覆盖已有文件，退回复制
                    let _ = std::fs::copy(&temp, path);
                    let _ = std::fs::remove_file(&temp);
                    if !crate::forge_native::installer_usable(path) {
                        cleanup_race_files(&temps);
                        return Err(anyhow!("保存 {loader} 安装器失败"));
                    }
                }
                cleanup_race_files(&temps);
                return Ok(());
            }
            Err((url, err)) => {
                let text: String = err.to_string().chars().take(120).collect();
                errors.push(format!("{}：{text}", url_host(&url)));
            }
        }
    }

    cleanup_race_files(&temps);
    let mut unique: Vec<String> = Vec::new();
    for item in errors {
        if !unique.contains(&item) {
            unique.push(item);
        }
        if unique.len() >= 4 {
            break;
        }
    }
    Err(anyhow!("下载 {loader} 安装器失败：{}", unique.join("；")))
}

/// 清掉竞速下载留下的临时文件。
fn cleanup_race_files(files: &[PathBuf]) {
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}

/// 取 URL 的主机名，失败原因里只展示这一段，别把整条地址铺满界面。
fn url_host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or(url)
}

/// 清掉安装器声明版本对应的加载器产物：残缺清单留着会让下一次安装直接复用。
fn clean_partial_loader_dir(cfg: &Config, profile_id: Option<&str>) {
    let Some(id) = profile_id else {
        return;
    };
    clear_loader_version(cfg, id);
}

struct OfficialRun {
    success: bool,
    code: i32,
    detail: String,
}

/// 官方安装器单次执行。输出同时写入日志和进度详情，返回值只描述本次结果，
/// 哪次重试、为何失败交给调用方决定。
async fn run_official_installer(
    app: &AppHandle,
    cfg: &Config,
    installer_path: &Path,
    java_path: &str,
    progress: &Arc<ProgressState>,
    log: Option<&InstallLog>,
) -> Result<OfficialRun> {
    // Forge 安装器会检查目标目录里的启动器配置文件，没有就直接报错退出
    let profiles = cfg.game_root().join("launcher_profiles.json");
    if !profiles.exists() {
        let _ = std::fs::write(
            &profiles,
            br#"{"profiles":{},"settings":{"language":"zh_cn"},"version":3}"#,
        );
    }

    let mut command = tokio::process::Command::new(java_path);
    // JVM 参数必须写在 -jar 之前，否则会被当成安装器自己的参数直接报错退出
    if let Some(proxy) = crate::http::usable_system_proxy() {
        let address = proxy
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        if let Some((host, port)) = address.rsplit_once(':') {
            command
                .arg(format!("-Dhttp.proxyHost={host}"))
                .arg(format!("-Dhttp.proxyPort={port}"))
                .arg(format!("-Dhttps.proxyHost={host}"))
                .arg(format!("-Dhttps.proxyPort={port}"));
        }
    }
    command
        .arg("-jar")
        .arg(installer_path)
        .arg("--installClient")
        .arg(cfg.game_root());
    if cfg.use_mirror() {
        command
            .arg("--mirror")
            .arg("https://bmclapi2.bangbang93.com/maven");
    }
    command
        .current_dir(cfg.game_root())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().context("启动 Forge/NeoForge 安装器失败")?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // 保留最近几行安装器输出，失败时直接写进报错里
    let tail: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    // 安装器用 \r 刷新进度条而不是换行，按行读会一直读不到东西
    let read_stream = |stream: Option<tokio::process::ChildStdout>,
                       progress: Arc<ProgressState>,
                       tail: Arc<std::sync::Mutex<Vec<String>>>,
                       log_file: Option<Arc<std::sync::Mutex<std::fs::File>>>| async move {
        if let Some(mut stream) = stream {
            use tokio::io::AsyncReadExt;
            let mut buffer = [0u8; 4096];
            let mut pending = String::new();
            loop {
                match stream.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(read) => {
                        pending.push_str(&String::from_utf8_lossy(&buffer[..read]));
                        if let Some(position) = pending.rfind(['\r', '\n']) {
                            let last = pending[..position].rsplit(['\r', '\n']).next().unwrap_or("");
                            let text = last.trim();
                            if !text.is_empty() {
                                progress.set_detail(text.chars().take(120).collect::<String>());
                                append_log(&log_file, text);
                                if let Ok(mut log) = tail.lock() {
                                    log.push(text.chars().take(160).collect::<String>());
                                    if log.len() > 8 {
                                        log.remove(0);
                                    }
                                }
                            }
                            pending = pending[position + 1..].to_string();
                        }
                        if pending.len() > 4096 {
                            pending.clear();
                        }
                    }
                    Err(_) => break,
                }
            }
            flush_tail(&pending, &progress, &tail, &log_file);
        }
    };
    let read_err = |stream: Option<tokio::process::ChildStderr>,
                    progress: Arc<ProgressState>,
                    tail: Arc<std::sync::Mutex<Vec<String>>>,
                    log_file: Option<Arc<std::sync::Mutex<std::fs::File>>>| async move {
        if let Some(mut stream) = stream {
            use tokio::io::AsyncReadExt;
            let mut buffer = [0u8; 4096];
            let mut pending = String::new();
            loop {
                match stream.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(read) => {
                        pending.push_str(&String::from_utf8_lossy(&buffer[..read]));
                        if let Some(position) = pending.rfind(['\r', '\n']) {
                            let last = pending[..position].rsplit(['\r', '\n']).next().unwrap_or("");
                            let text = last.trim();
                            if !text.is_empty() {
                                progress.set_detail(text.chars().take(120).collect::<String>());
                                append_log(&log_file, text);
                                if let Ok(mut log) = tail.lock() {
                                    log.push(text.chars().take(160).collect::<String>());
                                    if log.len() > 8 {
                                        log.remove(0);
                                    }
                                }
                            }
                            pending = pending[position + 1..].to_string();
                        }
                        if pending.len() > 4096 {
                            pending.clear();
                        }
                    }
                    Err(_) => break,
                }
            }
            flush_tail(&pending, &progress, &tail, &log_file);
        }
    };

    let out_log = log.map(|value| value.writer());
    let err_log = log.map(|value| value.writer());
    let out_task = tokio::spawn(read_stream(stdout, progress.clone(), tail.clone(), out_log));
    let err_task = tokio::spawn(read_err(stderr, progress.clone(), tail.clone(), err_log));

    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_secs(900);
    let mut last_tick = started;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if progress.is_cancelled() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = out_task.await;
            let _ = err_task.await;
            bail!("已取消安装");
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = out_task.await;
            let _ = err_task.await;
            bail!("安装器运行超过 15 分钟，已停止");
        }
        // 安装器首次运行要下载依赖且几乎不打印进度，定期刷新已用时间，
        // 避免界面长时间静止被当成卡死
        if last_tick.elapsed() >= std::time::Duration::from_secs(10) {
            last_tick = std::time::Instant::now();
            progress.set_detail(format!(
                "安装器运行中，已用 {} 秒…",
                started.elapsed().as_secs()
            ));
            download::emit_now(app, progress);
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    };
    let _ = out_task.await;
    let _ = err_task.await;
    let detail = tail.lock().map(|log| log.join("；")).unwrap_or_default();
    Ok(OfficialRun {
        success: status.success(),
        code: status.code().unwrap_or(-1),
        detail,
    })
}

async fn install_forge_like(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    game_version: &str,
    loader: &str,
    requested: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    // 清单完整的同名加载器不必重装，直接复用（重复导入整合包时秒过）
    if let Some(existing) = check_existing_loader(cfg, game_version, loader, requested) {
        download::begin_stage(app, &progress, format!("{loader} 已安装，直接复用"));
        progress.files_total.store(1, Ordering::Relaxed);
        progress.files_done.store(1, Ordering::Relaxed);
        download::emit_now(app, &progress);
        return finish_loader_install(cfg, game_version, &existing);
    }

    let required = read_installed_detail(cfg, game_version)?.required_java();
    // 安装器优先精确大版本：手动指定 Java 21 跑 1.18 的处理器很容易退出 1
    let java = match launch::find_java_exact(cfg, required) {
        Some(info) => info,
        None => launch::find_java(cfg, required)?,
    };

    progress.set_message(format!("正在获取 {loader} 安装器地址…"));
    let (_, url, file_name) = if let Some(version) = requested {
        if loader == "neoforge" {
            // 指定版本可能来自整合包清单或旧缓存，装错版本会一直卡在
            // 「安装器目标版本与当前游戏版本不符」，提前拦下
            if game_version != "1.20.1" && !neoforge_matches_game(version, game_version) {
                bail!(
                    "NeoForge {version} 对应的是其他 Minecraft 版本，请为 {game_version} 选择匹配的 NeoForge 版本"
                );
            }
            neoforge_installer_for(game_version, version)
        } else {
            forge_installer_for(game_version, version)
        }
    } else if loader == "neoforge" {
        neoforge_installer(client, game_version).await?
    } else {
        forge_installer(client, game_version).await?
    };

    let installer_path = ensure_installer(app, client, loader, &url, &file_name, &progress).await?;

    // 旧版 Forge 安装器（1.7.10 / 1.8.x 等）只支持 --installServer，
    // 客户端安装只能在 GUI 里点，传 --installClient 会直接报未知选项。
    // 直接按安装器内嵌的 versionInfo 装库和清单；带 processors 的新版安装器
    // 仍走下面的原生安装，不受影响。
    if !crate::forge_native::supports_native(&installer_path) {
        if let Some(legacy) = crate::forge_native::legacy_profile(&installer_path) {
            if legacy.game_version != game_version {
                bail!(
                    "安装器目标版本 {} 与当前游戏版本 {game_version} 不符",
                    legacy.game_version
                );
            }
            let target = legacy.detail.id.clone();
            clean_partial_loader_dir(cfg, Some(&target));
            // universal jar 在仓库里带 -universal 后缀，旧清单坐标没有 classifier；
            // 官方安装器也是从自己包里复制，这里照做，避免下载 404
            if let (Some(entry), Some(lib)) = (
                legacy.embedded_jar.as_deref(),
                legacy
                    .detail
                    .libraries
                    .iter()
                    .find(|lib| lib.name.starts_with("net.minecraftforge:forge:")),
            ) {
                if let Some((_, path)) = library_artifact(lib) {
                    let dest = cfg.game_root().join("libraries").join(path);
                    crate::forge_native::extract_embedded_jar(&installer_path, entry, &dest)
                        .context("从安装器提取 Forge universal jar 失败")?;
                }
            }
            let meta = DoclMeta {
                game_version: game_version.to_string(),
                loader: loader.to_string(),
                source: Some("installer".into()),
            };
            crate::profile::install_profile(
                app,
                client,
                cfg,
                &target,
                &legacy.detail,
                &meta,
                progress.clone(),
            )
            .await?;
            return finish_loader_install(cfg, game_version, &target);
        }
    }

    // 带内嵌清单的安装器优先原生安装：库走启动器镜像，不受安装器自身联网限制。
    // 原生流程失败时回退官方安装器，避免个别清单差异导致装不上；
    // 原生错误必须保留下来，否则最终只剩一个没有上下文的「退出码 1」。
    let mut native_error: Option<String> = None;
    if crate::forge_native::supports_native(&installer_path) {
        match crate::forge_native::install(
            app,
            client,
            cfg,
            &installer_path,
            loader,
            game_version,
            &java.path,
            progress.clone(),
        )
        .await
        {
            Ok(target) => return finish_loader_install(cfg, game_version, &target),
            Err(err) => {
                let text = format!("{err:#}");
                progress.set_message(format!("原生安装未完成，改用官方安装器：{text}"));
                download::emit_now(app, &progress);
                native_error = Some(text);
            }
        }
    }

    // 回退官方安装器前先清掉半成品版本目录，避免它继续复用残缺清单
    let profile_id = crate::forge_native::profile_version(&installer_path);
    clean_partial_loader_dir(cfg, profile_id.as_deref());

    let log = InstallLog::create(
        loader,
        game_version,
        &java.path,
        &installer_path,
        native_error.as_deref(),
    );

    let mut last_failure: Option<String> = None;
    for attempt in 0..2 {
        progress.files_total.store(1, Ordering::Relaxed);
        progress.files_done.store(0, Ordering::Relaxed);
        // 上一阶段（整合包下载）的字节数不能带进来，否则进度会直接显示 100%
        progress.bytes_done.store(0, Ordering::Relaxed);
        progress.bytes_total.store(0, Ordering::Relaxed);
        download::begin_stage(
            app,
            &progress,
            if attempt == 0 {
                format!("正在运行 {loader} 安装器（可能需要几分钟）…")
            } else {
                format!("首次未完成，清理残留后重试 {loader} 安装器…")
            },
        );

        let run = run_official_installer(
            app,
            cfg,
            &installer_path,
            &java.path,
            &progress,
            log.as_ref(),
        )
        .await?;
        if let Some(log) = &log {
            log.append(&format!("attempt {} exit code: {}", attempt + 1, run.code));
        }

        if !run.success {
            let message = failure_message(
                format!("{loader} 安装器退出码：{}", run.code),
                &run.detail,
                &log,
                &native_error,
            );
            if attempt == 0 {
                last_failure = Some(message);
                clean_partial_loader_dir(cfg, profile_id.as_deref());
                continue;
            }
            return Err(anyhow!(message));
        }

        progress.files_done.store(1, Ordering::Relaxed);
        progress.set_message(format!("{loader} 安装完成"));
        download::emit_now(app, &progress);

        let Some(target) = installed_loaders(cfg, game_version)
            .into_iter()
            .find(|(name, _)| name == loader)
            .map(|(_, id)| id)
        else {
            let message = failure_message(
                format!("安装器已结束，但没有找到 {loader} 版本"),
                &run.detail,
                &log,
                &native_error,
            );
            if attempt == 0 {
                last_failure = Some(message);
                clean_partial_loader_dir(cfg, profile_id.as_deref());
                continue;
            }
            return Err(anyhow!(message));
        };

        // 安装器中途退出也会返回成功码，但清单不完整，启动时会直接崩。
        // 校验失败时把安装器最后几行输出、原生失败原因和日志路径一并带回
        if let Err(err) = verify_loader_manifest(cfg, &target, loader, game_version) {
            let message =
                failure_message(format!("{err:#}"), &run.detail, &log, &native_error);
            if attempt == 0 {
                last_failure = Some(message);
                clean_partial_loader_dir(cfg, profile_id.as_deref());
                continue;
            }
            return Err(anyhow!(message));
        }

        if let Some(log) = log {
            // Windows 上文件句柄未关闭时删不掉，先取出路径并释放句柄
            let path = log.path.clone();
            drop(log);
            let _ = std::fs::remove_file(path);
        }
        return finish_loader_install(cfg, game_version, &target);
    }

    Err(anyhow!(
        last_failure.unwrap_or_else(|| format!("{loader} 安装失败"))
    ))
}

#[derive(Debug, Clone, Deserialize)]
struct FabricLoaderEntry {
    loader: FabricLoaderVersion,
}

#[derive(Debug, Clone, Deserialize)]
struct FabricLoaderVersion {
    version: String,
    #[serde(default)]
    stable: bool,
}

fn loader_list_url(loader: &str, game_version: &str) -> Option<String> {
    match loader {
        "fabric" => Some(format!(
            "https://meta.fabricmc.net/v2/versions/loader/{game_version}"
        )),
        "quilt" => Some(format!(
            "https://meta.quiltmc.org/v3/versions/loader/{game_version}"
        )),
        _ => None,
    }
}

fn loader_profile_url(loader: &str, game_version: &str, loader_version: &str) -> Option<String> {
    match loader {
        "fabric" => Some(format!(
            "https://meta.fabricmc.net/v2/versions/loader/{game_version}/{loader_version}/profile/json"
        )),
        "quilt" => Some(format!(
            "https://meta.quiltmc.org/v3/versions/loader/{game_version}/{loader_version}/profile/json"
        )),
        _ => None,
    }
}

async fn pick_loader_version(
    client: &reqwest::Client,
    cfg: &Config,
    loader: &str,
    game_version: &str,
) -> Result<String> {
    if loader == "forge" {
        return forge_recommended(client, game_version).await;
    }
    if loader == "neoforge" {
        let (version, _, _) = neoforge_installer(client, game_version).await?;
        return Ok(version);
    }
    let url = loader_list_url(loader, game_version)
        .ok_or_else(|| anyhow!("不支持的加载器：{loader}"))?;
    let list: Vec<FabricLoaderEntry> =
        download::get_json(client, &url, cfg.use_mirror()).await?;
    let stable = list.iter().find(|entry| entry.loader.stable);
    let pick = stable.or_else(|| list.first());
    pick.map(|entry| entry.loader.version.clone())
        .ok_or_else(|| anyhow!("{loader} 没有适配 {game_version} 的加载器版本"))
}

fn installed_loaders(cfg: &Config, game_version: &str) -> Vec<(String, String)> {
    let dir = cfg.game_root().join("versions");
    // 先放继承原版的版本，再补自包含版本：
    // 官方安装器刚生成的版本总能优先被选为安装目标
    let mut inherited = Vec::new();
    let mut standalone = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return inherited;
    };
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().to_string();
        let json = entry.path().join(format!("{id}.json"));
        let Ok(bytes) = std::fs::read(&json) else {
            continue;
        };
        let Ok(detail) = serde_json::from_slice::<VersionDetail>(&bytes) else {
            continue;
        };
        if detail.inherits_from.as_deref() == Some(game_version) {
            let loader = if id.to_ascii_lowercase().contains("liteloader") {
                "liteloader"
            } else if id.starts_with("fabric-loader") {
                "fabric"
            } else if id.starts_with("quilt-loader") {
                "quilt"
            } else if id.contains("neoforge") {
                "neoforge"
            } else if id.contains("forge") {
                "forge"
            } else {
                continue;
            };
            inherited.push((loader.to_string(), id));
            continue;
        }
        // 自包含加载器没有 inheritsFrom；Forge + LiteLoader 这类深层继承
        // 也要靠清单里的游戏版本与加载器识别
        if crate::instance::get(cfg, &id).category == "modpack" {
            continue;
        }
        let Ok((game, loader)) = instance_context(cfg, &id) else {
            continue;
        };
        if game != game_version
            || loader.is_empty()
            || loader == "vanilla"
            || !is_supported_loader(&loader)
        {
            continue;
        }
        standalone.push((loader, id));
    }
    inherited.extend(standalone);
    inherited
}

pub async fn loader_options(
    _client: &reqwest::Client,
    cfg: &Config,
    game_version: &str,
) -> Vec<LoaderOption> {
    let installed = installed_loaders(cfg, game_version);
    let loaders = [
        ("fabric", "Fabric", true),
        ("quilt", "Quilt", true),
        ("forge", "Forge", true),
        ("neoforge", "NeoForge", true),
        // Cleanroom 只支持 1.12.2，其他版本列出但禁用
        ("cleanroom", "Cleanroom", game_version == "1.12.2"),
        // LiteLoader 只维护到 1.12.2
        ("liteloader", "LiteLoader", game_version == "1.12.2"),
        ("optifine", "OptiFine", false),
    ];
    let mut result = Vec::new();
    for (loader, label, supported) in loaders {
        let found = installed.iter().find(|(name, _)| name == loader);
        let note = if (loader == "cleanroom" || loader == "liteloader")
            && game_version != "1.12.2"
        {
            "仅支持 1.12.2"
        } else if !supported {
            "暂未支持"
        } else if found.is_some() {
            "已安装"
        } else {
            "选择版本安装"
        };
        result.push(LoaderOption {
            loader: loader.to_string(),
            label: label.to_string(),
            version: None,
            installed: found.is_some(),
            installed_id: found.map(|(_, id)| id.clone()),
            supported,
            note: note.to_string(),
        });
    }
    result
}

fn copy_dir_all(source: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)?.flatten() {
        let target = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub async fn install_loader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    game_version: &str,
    loader: &str,
    requested: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let use_mirror = cfg.use_mirror();
    // Cleanroom 是自包含清单，装它不走「先装原版」这一步
    if loader == "cleanroom" {
        let version = match requested.map(str::trim).filter(|value| !value.is_empty()) {
            Some(version) => version.to_string(),
            None => crate::profile::cleanroom_versions(client)
                .await?
                .into_iter()
                .find(|entry| entry.recommended)
                .map(|entry| entry.version)
                .ok_or_else(|| anyhow!("没有可用的 Cleanroom 版本"))?,
        };
        return crate::profile::install_cleanroom(app, client, cfg, &version, progress).await;
    }
    // 旧安装可能只留下 json 而缺少客户端 jar（例如上次下载中断），
    // 必须补全，否则 Forge / NeoForge 原生补丁会直接失败
    if !vanilla_client_ready(cfg, game_version) {
        progress.set_message(format!("正在补全原版 {game_version}…"));
        install_version(app, client, cfg, game_version, progress.clone()).await?;
    }

    if loader == "liteloader" {
        return install_liteloader(
            app,
            client,
            cfg,
            game_version,
            game_version,
            requested,
            progress,
        )
        .await;
    }

    if loader == "forge" || loader == "neoforge" {
        return install_forge_like(
            app,
            client,
            cfg,
            game_version,
            loader,
            requested,
            progress,
        )
        .await;
    }

    progress.set_message(format!("正在获取 {loader} 加载器版本…"));
    let loader_version = match requested {
        Some(version) => version.to_string(),
        None => pick_loader_version(client, cfg, loader, game_version).await?,
    };
    let profile_url = loader_profile_url(loader, game_version, &loader_version)
        .ok_or_else(|| anyhow!("不支持的加载器：{loader}"))?;
    let raw = download::get_bytes(client, &profile_url, use_mirror).await?;
    let profile: VersionDetail =
        serde_json::from_slice(&raw).context("解析加载器配置失败")?;
    let loader_id = profile.id.clone();
    let version_dir = cfg.game_root().join("versions").join(&loader_id);
    tokio::fs::create_dir_all(&version_dir).await?;
    tokio::fs::write(version_dir.join(format!("{loader_id}.json")), &raw).await?;

    // 复制父版本 natives，加载器沿用原版的本地库
    if let Some(parent_id) = profile.inherits_from.clone() {
        let parent_natives = natives_dir(cfg, &parent_id);
        let target = natives_dir(cfg, &loader_id);
        if parent_natives.exists() {
            tokio::fs::create_dir_all(&target).await?;
            let source = parent_natives.clone();
            let dest = target.clone();
            tokio::task::spawn_blocking(move || copy_dir_all(&source, &dest))
                .await??;
        }
    }

    let merged = resolve_detail(cfg, &loader_id)?;
    let mut tasks: Vec<FileTask> = Vec::new();
    for lib in &merged.detail.libraries {
        if !rules_allow(lib.rules.as_ref()) || library_is_native(lib) {
            continue;
        }
        if let Some((dl, path)) = library_artifact(lib) {
            let dest = cfg.game_root().join("libraries").join(path.replace('/', "\\"));
            if !dest.exists() {
                tasks.push(FileTask {
                    alternates: Vec::new(),
                    url: dl.url,
                    dest,
                    sha1: Some(dl.sha1),
                    size: dl.size,
                    label: lib.name.clone(),
                });
            }
        }
    }

    if !tasks.is_empty() {
        progress.set_message(format!("正在下载 {loader} 依赖库…"));
        download::run_tasks(
            app,
            client,
            tasks,
            cfg.concurrency as usize,
            use_mirror,
            progress.clone(),
        )
        .await?;
    }

    progress.set_message("加载器安装完成");
    progress.active.store(false, Ordering::Relaxed);
    download::emit_now(app, &progress);

    let java_major = merged.detail.required_java();
    let jar_size = merged
        .jar_id
        .as_ref()
        .and_then(|jar_id| {
            std::fs::metadata(
                cfg.game_root()
                    .join("versions")
                    .join(jar_id)
                    .join(format!("{jar_id}.jar")),
            )
            .ok()
        })
        .map(|m| m.len())
        .unwrap_or(0);

    let (game_version, loader) = context_from(&loader_id, &merged.detail, &merged.chain);
    Ok(InstalledVersion {
        dependency: false,
        id: loader_id,
        kind: "modded".into(),
        jar_size,
        has_jar: true,
        last_modified: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        java_major,
        game_version,
        loader,
        warning: None,
    })
}

/// LiteLoader 的启动参数必须带 Tweaker；父版本可能是原版或 Forge，
/// 参数里已经有 FMLTweaker 时只追加 LiteLoader，保证 FML 在前。
fn liteloader_arguments(base: &str) -> String {
    if base.contains("com.mumfrey.liteloader.launch.LiteLoaderTweaker") {
        base.to_string()
    } else {
        format!("{base} --tweakClass com.mumfrey.liteloader.launch.LiteLoaderTweaker")
    }
}

/// 安装 LiteLoader：把 Prism 组件 patch 合成一份继承 `parent_id` 的版本清单，
/// 复用 profile 安装器；纯 LiteLoader 与 Forge + LiteLoader 都走这里。
pub async fn install_liteloader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    game_version: &str,
    parent_id: &str,
    requested: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let version = match requested.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => {
            let list = crate::profile::liteloader_versions(client, game_version).await?;
            // 官方 index 的 recommended 可能全是 false，退回列表首个
            list.iter()
                .find(|entry| entry.recommended)
                .or_else(|| list.first())
                .map(|entry| entry.version.clone())
                .ok_or_else(|| anyhow!("没有可用的 LiteLoader 版本"))?
        }
    };
    let patch = crate::profile::liteloader_patch(client, &version).await?;
    let jar_url = crate::profile::liteloader_jar_url(client, &version).await?;

    let parent = resolve_detail(cfg, parent_id)?;
    let base_args = parent.detail.minecraft_arguments.clone().unwrap_or_default();
    if base_args.trim().is_empty() {
        bail!("父版本 {parent_id} 没有可用的启动参数，无法叠加 LiteLoader");
    }
    let arguments = liteloader_arguments(&base_args);

    // Prism patch 的仓库地址是 http，且快照 jar 没有稳定文件名：
    // 统一改成 https，并把 liteloader 库换成解析后的带时间戳下载地址。
    let mut libraries = patch
        .get("libraries")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let jar_path = format!("com/mumfrey/liteloader/{version}/liteloader-{version}.jar");
    for lib in libraries.iter_mut() {
        let name = lib
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.starts_with("org.ow2.asm:") {
            lib["url"] = serde_json::Value::String("https://repo.liteloader.com/".into());
        } else if name.starts_with("com.mumfrey:liteloader:") {
            lib["downloads"] = serde_json::json!({
                "artifact": {
                    "url": jar_url,
                    "path": jar_path,
                    "sha1": "",
                    "size": 0
                }
            });
            if let Some(object) = lib.as_object_mut() {
                object.remove("url");
            }
        }
    }

    let id = if parent_id == game_version {
        format!("liteloader-{version}")
    } else {
        format!("{parent_id}-liteloader-{version}")
    };
    if is_installed(cfg, &id) {
        return list_installed(cfg)
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| anyhow!("LiteLoader 版本已存在但无法读取：{id}"));
    }

    let main_class = patch
        .get("mainClass")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("net.minecraft.launchwrapper.Launch");
    let detail: VersionDetail = serde_json::from_value(serde_json::json!({
        "id": id,
        "type": "release",
        "mainClass": main_class,
        "inheritsFrom": parent_id,
        "minecraftArguments": arguments,
        "libraries": libraries,
    }))
    .context("生成 LiteLoader 版本清单失败")?;
    let meta = DoclMeta {
        game_version: game_version.to_string(),
        loader: "liteloader".into(),
        source: Some("liteloader".into()),
    };
    let installed =
        crate::profile::install_profile(app, client, cfg, &id, &detail, &meta, progress.clone())
            .await?;

    // profile 安装只处理子清单里的 natives；LiteLoader 本身没有 natives，
    // 需要把父版本已经解压好的本地库复制过来
    let source = natives_dir(cfg, parent_id);
    if source.is_dir() {
        let target = natives_dir(cfg, &id);
        tokio::fs::create_dir_all(&target).await?;
        tokio::task::spawn_blocking(move || copy_dir_all(&source, &target)).await??;
    }
    Ok(installed)
}

/// 从标准加载器版本目录名里取回加载器版本号，用于一键重装与版本更新。
pub fn loader_version_from_id(version_id: &str, loader: &str, game_version: &str) -> Option<String> {
    // 版本号必须以数字开头，避免把 "MyForgePack" 之类整合包名当成加载器版本
    let clean = |rest: &str| {
        let rest = rest.trim_start_matches('-');
        let rest = rest
            .strip_prefix(&format!("{game_version}-"))
            .unwrap_or(rest);
        rest.starts_with(|c: char| c.is_ascii_digit())
            .then(|| rest.to_string())
    };
    match loader {
        "forge" | "neoforge" => {
            version_id.split_once("forge").and_then(|(_, rest)| clean(rest))
        }
        "fabric" | "quilt" => {
            let rest = version_id.strip_prefix(&format!("{loader}-loader-"))?;
            let rest = rest
                .strip_suffix(&format!("-{game_version}"))
                .unwrap_or(rest);
            rest.starts_with(|c: char| c.is_ascii_digit())
                .then(|| rest.to_string())
        }
        "liteloader" => {
            let rest = version_id.split_once("liteloader-").map(|(_, rest)| rest)?;
            rest.starts_with(|c: char| c.is_ascii_digit())
                .then(|| rest.to_string())
        }
        _ => None,
    }
}

/// 从版本清单的库坐标取真实加载器版本。
/// 更新加载器时目录名会保留旧版本号，只有清单里的库坐标是准的。
pub fn loader_version_from_detail(
    detail: &VersionDetail,
    loader: &str,
    game_version: &str,
) -> Option<String> {
    let prefixes: &[&str] = match loader {
        "forge" => &["net.minecraftforge:fmlloader:", "net.minecraftforge:forge:"],
        // 1.20.1 的 NeoForge 走 net.neoforged:forge
        "neoforge" => &[
            "net.neoforged:neoforge:",
            "net.neoforged:forge:",
            "net.neoforged:fmlloader:",
        ],
        "fabric" => &["net.fabricmc:fabric-loader:"],
        "quilt" => &["org.quiltmc:quilt-loader:"],
        _ => return None,
    };
    let raw = detail.libraries.iter().find_map(|lib| {
        let lower = lib.name.to_ascii_lowercase();
        if prefixes.iter().any(|prefix| lower.starts_with(prefix)) {
            lib.name.rsplit(':').next()
        } else {
            None
        }
    })?;
    let raw = raw.strip_prefix(&format!("{game_version}-")).unwrap_or(raw);
    // 旧版 Forge 的坐标形如 1.7.10-10.13.4.1614-1.7.10，末尾还会再带一次游戏版本
    let raw = raw.strip_suffix(&format!("-{game_version}")).unwrap_or(raw);
    (!raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .then(|| raw.to_string())
}

/// 一键自愈的「重装加载器」：删掉损坏的版本目录，按原加载器和版本重新安装。
pub async fn reinstall_loader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let (game_version, loader) = instance_context(cfg, version_id)
        .with_context(|| format!("无法识别实例 {version_id} 的游戏版本与加载器"))?;
    if !matches!(loader.as_str(), "forge" | "neoforge" | "fabric" | "quilt") {
        bail!("{loader} 版本不需要重装加载器");
    }
    // 整合包清单由打包方生成，重装会破坏包内版本约束
    if crate::instance::get(cfg, version_id).category == "modpack" {
        bail!("整合包实例不支持单独重装加载器，请重新导入整合包");
    }
    // 标准子清单和自包含加载器清单（PCL 等）都能重装
    let own = read_installed_detail(cfg, version_id).context("读取实例清单失败")?;
    let Some(loader_version) =
        updatable_loader_version(&own, &loader, &game_version, version_id)
    else {
        bail!("这个实例不是标准加载器目录（可能是整合包），请重新导入整合包");
    };

    // 只清加载器产物，保留实例的 mods/存档；否则 check_existing_loader 会复用残留清单
    clear_loader_version(cfg, version_id);

    // 更新过加载器的实例目录名还是旧版本号，重装会落到新目录，需要再接管回来
    let before = version_ids(cfg);
    progress.set_message(format!("正在重装 {loader} {loader_version}…"));
    let installed = install_loader(
        app,
        client,
        cfg,
        &game_version,
        &loader,
        Some(&loader_version),
        progress,
    )
    .await?;
    if installed.id == version_id {
        return Ok(installed);
    }
    adopt_loader_profile(cfg, &installed.id, version_id)?;
    if !before.contains(&installed.id) {
        remove_pristine_loader_dir(cfg, &installed.id);
    }
    finish_loader_install(cfg, &game_version, version_id)
}

/// 升级实例的加载器版本：先按新版本安装，再把新清单接管到原实例目录。
/// 实例 id 不变，mods / 存档 / 配置都留在原目录里，不会被搬动。
pub async fn update_loader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    requested: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let (game_version, loader) = instance_context(cfg, version_id)
        .with_context(|| format!("无法识别实例 {version_id} 的游戏版本与加载器"))?;
    if !matches!(loader.as_str(), "forge" | "neoforge" | "fabric" | "quilt") {
        bail!("{loader} 版本不支持更新加载器");
    }
    // 整合包的清单是打包方生成的，换加载器会破坏包内版本约束
    if crate::instance::get(cfg, version_id).category == "modpack" {
        bail!("整合包实例不支持单独更新加载器，请导入新版整合包");
    }
    // 标准子清单与自包含加载器清单（PCL 等把 Forge 清单合并进版本 json）都能原地更新；
    // 自包含但没有加载器库的普通版本仍然拒绝，避免覆盖别人的清单
    let own = read_installed_detail(cfg, version_id).context("读取实例清单失败")?;
    let Some(current) = updatable_loader_version(&own, &loader, &game_version, version_id) else {
        bail!("这个版本不是标准加载器目录（可能是整合包或自包含版本），请重新导入整合包");
    };

    let target = match requested.map(str::trim).filter(|value| !value.is_empty()) {
        Some(version) => version.to_string(),
        None => {
            let list = loader_versions(client, cfg, &game_version, &loader).await?;
            list.iter()
                .find(|item| item.recommended)
                .or_else(|| list.first())
                .map(|item| item.version.clone())
                .ok_or_else(|| anyhow!("没有找到适配 {game_version} 的 {loader} 版本"))?
        }
    };
    if target == current {
        return finish_loader_install(cfg, &game_version, version_id);
    }

    // 记下安装前的版本目录，用来判断新装的目录能否安全清理
    let before = version_ids(cfg);
    // 更新前先备份旧清单 / 补丁 jar / natives；失败时还原，只保留最近 1 份
    let backup = backup_loader_files(cfg, version_id)?;
    progress.set_message(format!("正在安装 {loader} {target}…"));
    let outcome: Result<InstalledVersion> = async {
        let installed = install_loader(
            app,
            client,
            cfg,
            &game_version,
            &loader,
            Some(&target),
            progress.clone(),
        )
        .await?;
        if installed.id == version_id {
            // 目标版本号与原目录同名，安装器已在原目录里原地重装，无需接管
            return Ok(installed);
        }

        // 新清单接管到原实例：改写 id 后落盘，补丁 jar 一起替换
        adopt_loader_profile(cfg, &installed.id, version_id)?;
        resolve_detail(cfg, version_id).context("更新后的加载器清单无法解析")?;
        // 只清理本次新建、且只有加载器产物的目录；已有实例目录一律保留
        if !before.contains(&installed.id) {
            remove_pristine_loader_dir(cfg, &installed.id);
        }
        finish_loader_install(cfg, &game_version, version_id)
    }
    .await;

    match outcome {
        Ok(version) => Ok(version),
        Err(error) => {
            // 安装器可能在返回错误前已经写出清单/目录；按安装前快照做差集清理，
            // 不能只依赖成功返回的 id，否则半成品目录会留在版本列表里。
            let leftovers: Vec<String> = version_ids(cfg)
                .difference(&before)
                .cloned()
                .collect();
            for id in leftovers {
                remove_pristine_loader_dir(cfg, &id);
            }
            match restore_loader_files(cfg, version_id, &backup) {
                Ok(()) => Err(error.context("更新失败，已还原更新前的加载器文件")),
                Err(restore_error) => Err(error.context(format!(
                    "更新失败，且自动还原失败：{restore_error}。备份目录：{}",
                    backup.display()
                ))),
            }
        }
    }
}

/// 把实例内容复制到新实例；不碰 versions / libraries / assets 等启动文件。
fn copy_instance_content(source: &Path, dest: &Path) -> Result<()> {
    for name in [
        "mods",
        "mods-disabled",
        "config",
        "saves",
        "resourcepacks",
        "shaderpacks",
        "datapacks",
        "schematics",
    ] {
        let from = source.join(name);
        if from.is_dir() {
            copy_dir_all(&from, &dest.join(name))?;
        }
    }
    for name in ["options.txt", "servers.dat"] {
        let from = source.join(name);
        if from.is_file() {
            std::fs::create_dir_all(dest)?;
            std::fs::copy(&from, dest.join(name))?;
        }
    }
    Ok(())
}

fn discard_new_instance(cfg: &Config, version_id: &str) {
    let _ = crate::instance::remove(cfg, version_id);
    let _ = std::fs::remove_dir_all(cfg.game_root().join("versions").join(version_id));
}

fn sanitize_upgrade_id(value: &str) -> String {
    let mut cleaned = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            cleaned.push(ch);
        } else {
            cleaned.push('-');
        }
    }
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "instance".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 升级后的实例用「旧 id + 目标版本」作为新 id，避免覆盖已有实例
fn unique_upgrade_id(cfg: &Config, version_id: &str, target: &str) -> String {
    let base = format!("{}-{}", sanitize_upgrade_id(version_id), target);
    let existing = version_ids(cfg);
    let mut id = base.clone();
    let mut index = 2;
    while existing.contains(&id) {
        id = format!("{base}-{index}");
        index += 1;
    }
    id
}

/// 只复制启动所需的清单 / jar / natives，不复制 mods、存档等内容。
fn clone_version_launch_files(
    cfg: &Config,
    source_id: &str,
    new_id: &str,
    game_version: &str,
    loader: &str,
) -> Result<()> {
    let source_dir = cfg.game_root().join("versions").join(source_id);
    let target_dir = cfg.game_root().join("versions").join(new_id);
    let source_json = source_dir.join(format!("{source_id}.json"));
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&source_json).context("读取目标版本清单失败")?)
            .context("解析目标版本清单失败")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("目标版本清单格式不正确"))?;
    object.insert(
        "id".into(),
        serde_json::Value::String(new_id.to_string()),
    );
    let source = object
        .get("_docl")
        .and_then(|meta| meta.get("source"))
        .and_then(|value| value.as_str())
        .map(str::to_string);
    object.insert(
        "_docl".into(),
        serde_json::json!({
            "game_version": game_version,
            "loader": if loader.is_empty() { "vanilla" } else { loader },
            "source": source,
        }),
    );
    object.insert(
        "clientVersion".into(),
        serde_json::Value::String(game_version.to_string()),
    );
    if object.get("jar").and_then(|value| value.as_str()) == Some(source_id) {
        object.insert(
            "jar".into(),
            serde_json::Value::String(new_id.to_string()),
        );
    }

    std::fs::create_dir_all(&target_dir)?;
    crate::config::write_atomic(
        &target_dir.join(format!("{new_id}.json")),
        &serde_json::to_vec_pretty(&value)?,
    )?;
    let source_jar = source_dir.join(format!("{source_id}.jar"));
    if source_jar.exists() {
        std::fs::copy(&source_jar, target_dir.join(format!("{new_id}.jar")))?;
    }
    let natives = source_dir.join("natives");
    if natives.exists() {
        copy_dir_all(&natives, &target_dir.join("natives"))?;
    }
    // 新清单可能包含父版本的原生库，补一次解压，避免启动缺少 dll/so
    let detail: crate::models::VersionDetail =
        serde_json::from_value(value).context("新实例清单无法解析")?;
    ensure_natives(cfg, new_id, &detail)?;
    Ok(())
}

/// 目标原版已存在时，加载器安装会把它当父版本合并删除。
/// 先把它移到临时目录，安装结束后再恢复，避免误删用户已有实例。
struct TargetVanillaGuard {
    target_dir: PathBuf,
    temp_dir: PathBuf,
}

impl TargetVanillaGuard {
    fn move_aside(cfg: &Config, target: &str) -> Result<Self> {
        let target_dir = cfg.game_root().join("versions").join(target);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let temp_dir = cfg
            .game_root()
            .join("versions")
            .join(format!(".docl-target-{target}-{stamp}"));
        std::fs::rename(&target_dir, &temp_dir).context("暂存目标原版失败")?;
        Ok(Self { target_dir, temp_dir })
    }

    fn restore(&mut self) -> Result<()> {
        if !self.temp_dir.exists() {
            return Ok(());
        }
        if self.target_dir.exists() {
            std::fs::remove_dir_all(&self.target_dir)?;
        }
        std::fs::rename(&self.temp_dir, &self.target_dir).context("恢复目标原版失败")?;
        Ok(())
    }
}

impl Drop for TargetVanillaGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// 升级实例的 Minecraft 版本：按目标版本新建一个独立实例，
/// 再把 mods / 存档 / 配置等内容复制过去；旧实例保留，失败只清理新实例。
pub async fn update_game_version(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    target_game_version: &str,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let target = target_game_version.trim();
    if target.is_empty() {
        bail!("请选择目标 Minecraft 版本");
    }
    let info = crate::instance::info(cfg, version_id)?;
    if info.category == "modpack" {
        bail!("整合包实例请用新版整合包更新，不支持单独切换游戏版本");
    }
    if target == info.game_version {
        bail!("目标版本与当前版本相同");
    }
    let loader = info.loader.trim();
    if !matches!(
        loader,
        "" | "vanilla" | "forge" | "neoforge" | "fabric" | "quilt"
    ) {
        bail!("{loader} 暂不支持原地升级游戏版本，请新建实例");
    }

    // 目标版本必须在官方清单里，避免把实例指向一个不存在的版本
    let manifest = fetch_manifest(client, cfg.use_mirror()).await?;
    if !manifest.versions.iter().any(|entry| entry.id == target) {
        bail!("Minecraft {target} 不存在");
    }

    let before = version_ids(cfg);
    let target_was_present = before.contains(target);
    let vanilla_loader = loader == "vanilla" || loader.is_empty();

    // 目标目录存在时先确认它确实是原版：
    // - 完整原版：复用（原版升级）或暂存后恢复（加载器升级）
    // - 残缺原版：补装/修复，但不能用旧残缺目录覆盖新装结果
    // - 加载器 / 整合包 / 自定义版本：拒绝，避免把用户的同名版本当成原版覆盖
    let target_is_vanilla = target_was_present
        && instance_context(cfg, target)
            .map(|(game, target_loader)| game == target && target_loader == "vanilla")
            .unwrap_or(false);
    if target_was_present && !target_is_vanilla {
        bail!("目标版本目录 {target} 已存在且不是原版，请换一个目标版本或先重命名该目录");
    }
    let target_ready = target_is_vanilla && vanilla_client_ready(cfg, target);

    // 目标原版已存在时先挪走，避免 install_loader 把它当父版本合并删除
    let mut guard = if target_ready && !vanilla_loader {
        Some(TargetVanillaGuard::move_aside(cfg, target)?)
    } else {
        None
    };

    progress.set_message(format!("正在准备 Minecraft {target}…"));
    let install_result: Result<Option<InstalledVersion>> = if vanilla_loader {
        if target_ready {
            Ok(None)
        } else {
            install_version(app, client, cfg, target, progress.clone())
                .await
                .map(Some)
        }
    } else {
        install_loader(app, client, cfg, target, loader, None, progress.clone())
            .await
            .map(Some)
    };

    let installed = match install_result {
        Ok(value) => value,
        Err(error) => {
            if let Some(guard) = guard.as_mut() {
                return Err(match guard.restore() {
                    Ok(()) => error,
                    Err(restore) => error.context(format!("安装失败，且恢复目标原版失败：{restore}")),
                });
            }
            return Err(error);
        }
    };
    if let Some(guard) = guard.as_mut() {
        guard.restore().context("恢复目标原版失败")?;
    }
    let source_id = installed
        .as_ref()
        .map(|item| item.id.clone())
        .unwrap_or_else(|| target.to_string());

    // 新实例使用唯一 id，目标版本已存在也不用覆盖
    let new_id = unique_upgrade_id(cfg, version_id, target);
    if let Err(error) = clone_version_launch_files(cfg, &source_id, &new_id, target, loader) {
        let _ = std::fs::remove_dir_all(cfg.game_root().join("versions").join(&new_id));
        return Err(error.context("创建新实例失败"));
    }

    let old = crate::instance::get(cfg, version_id);
    let base = old
        .display_name
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| version_id.to_string());
    let category = if old.category.trim().is_empty() {
        if vanilla_loader {
            "vanilla".to_string()
        } else {
            "modded".to_string()
        }
    } else {
        old.category.clone()
    };
    let meta = crate::instance::InstanceMeta {
        display_name: Some(format!("{base} · {target}")),
        description: format!("由 {version_id} 升级到 Minecraft {target}；原实例保留"),
        icon: if old.icon.trim().is_empty() {
            "grass".to_string()
        } else {
            old.icon.clone()
        },
        category,
        favorite: false,
        isolated: Some(true),
        memory_mb: old.memory_mb,
        memory_mode: old.memory_mode,
        java_path: old.java_path,
        java_args: old.java_args,
        extra_classpath: old.extra_classpath,
        game_args: old.game_args,
        pre_launch: old.pre_launch,
        disable_launch_wrapper: old.disable_launch_wrapper,
        disable_lwjgl_unsafe: old.disable_lwjgl_unsafe,
        prefer_gpu: old.prefer_gpu,
        window_width: old.window_width,
        window_height: old.window_height,
        fullscreen: old.fullscreen,
        owned_deps: Some(Vec::new()),
    };
    if let Err(error) = crate::instance::save(cfg, &new_id, &meta) {
        discard_new_instance(cfg, &new_id);
        return Err(error.context("写入新实例信息失败"));
    }

    let source = crate::instance::game_dir(cfg, version_id);
    let dest = crate::instance::game_dir(cfg, &new_id);
    if source != dest {
        progress.set_message("正在迁移 mods / 存档 / 配置…");
        let source_for_copy = source.clone();
        let dest_for_copy = dest.clone();
        let copied = tokio::task::spawn_blocking(move || {
            copy_instance_content(&source_for_copy, &dest_for_copy)
        })
        .await
        .unwrap_or_else(|error| Err(anyhow!("迁移内容失败：{error}")));
        if let Err(error) = copied {
            discard_new_instance(cfg, &new_id);
            return Err(error.context("升级失败，已清理新建的实例"));
        }
    }

    // 本次为升级临时安装的源版本，复制完启动文件后清理；已有版本一律保留
    if let Some(item) = installed.as_ref() {
        if !before.contains(&item.id) && !is_referenced(cfg, &item.id, &[new_id.clone()]) {
            remove_pristine_loader_dir(cfg, &item.id);
        }
    }
    // 目标原版是本次新装、且没有被任何版本（包括刚创建的 new_id）继承时才清理。
    // 这里不能把 new_id 排除在引用检查外：new_id 的清单可能仍保留 inheritsFrom=target。
    let target_needed = resolve_detail(cfg, &new_id)
        .map(|merged| merged.chain.iter().any(|part| part == target))
        // 读不到新清单时保守保留目标，避免把新实例的父版本删掉
        .unwrap_or(true);
    if !target_was_present && !target_needed && !is_referenced(cfg, target, &[]) {
        let _ = std::fs::remove_dir_all(cfg.game_root().join("versions").join(target));
    }

    list_installed(cfg)
        .into_iter()
        .find(|item| item.id == new_id)
        .ok_or_else(|| anyhow!("升级完成，但读取新实例信息失败"))
}

/// 移除加载器：把实例清单 / 补丁 jar / natives 换回原版，
/// mods、存档与配置保留；原版目录是新装时在成功后清理。
pub async fn remove_loader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    progress: Arc<ProgressState>,
) -> Result<InstalledVersion> {
    let info = crate::instance::info(cfg, version_id)?;
    if info.category == "modpack" {
        bail!("整合包实例不能移除加载器，请重新导入原版整合包");
    }
    let loader = info.loader.trim();
    if !matches!(loader, "forge" | "neoforge" | "fabric" | "quilt") {
        bail!("{loader} 暂不支持移除加载器");
    }
    let game_version = info.game_version.clone();
    let before = version_ids(cfg);
    let vanilla_was_present = before.contains(&game_version);
    let backup = backup_loader_files(cfg, version_id)?;

    progress.set_message(format!("正在准备原版 {game_version}…"));
    let outcome: Result<()> = async {
        if !vanilla_client_ready(cfg, &game_version) {
            install_version(app, client, cfg, &game_version, progress.clone()).await?;
        }
        // 源目录必须是真正的原版，避免把另一个加载器清单套过来
        let (source_game, source_loader) = instance_context(cfg, &game_version)?;
        if source_game != game_version || source_loader != "vanilla" {
            bail!("{game_version} 不是可用的原版版本");
        }
        let source_dir = cfg.game_root().join("versions").join(&game_version);
        let target_dir = cfg.game_root().join("versions").join(version_id);
        let mut value: serde_json::Value = serde_json::from_slice(
            &std::fs::read(source_dir.join(format!("{game_version}.json")))
                .context("读取原版清单失败")?,
        )
        .context("解析原版清单失败")?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| anyhow!("原版清单格式不正确"))?;
        object.insert("id".into(), serde_json::Value::String(version_id.to_string()));
        object.insert(
            "clientVersion".into(),
            serde_json::Value::String(game_version.clone()),
        );
        object.remove("inheritsFrom");
        let source = object
            .get("_docl")
            .and_then(|meta| meta.get("source"))
            .and_then(|value| value.as_str())
            .map(str::to_string);
        object.insert(
            "_docl".into(),
            serde_json::json!({
                "game_version": game_version,
                "loader": "vanilla",
                "source": source,
            }),
        );

        // 先换 jar 与 natives，再写清单；失败时旧清单仍能启动
        std::fs::create_dir_all(&target_dir)?;
        std::fs::copy(
            source_dir.join(format!("{game_version}.jar")),
            target_dir.join(format!("{version_id}.jar")),
        )
        .context("复制原版客户端失败")?;
        let natives = source_dir.join("natives");
        let target_natives = target_dir.join("natives");
        if target_natives.exists() {
            std::fs::remove_dir_all(&target_natives)?;
        }
        if natives.exists() {
            copy_dir_all(&natives, &target_natives)?;
        }
        crate::config::write_atomic(
            &target_dir.join(format!("{version_id}.json")),
            &serde_json::to_vec_pretty(&value)?,
        )?;

        let detail: crate::models::VersionDetail =
            serde_json::from_value(value.clone()).context("原版清单无法解析")?;
        ensure_natives(cfg, version_id, &detail)?;

        let mut meta = crate::instance::get(cfg, version_id);
        meta.category = "vanilla".into();
        meta.owned_deps = Some(Vec::new());
        crate::instance::save(cfg, version_id, &meta)?;
        Ok(())
    }
    .await;

    match outcome {
        Ok(()) => {
            if !vanilla_was_present && !is_referenced(cfg, &game_version, &[version_id.to_string()]) {
                let _ = std::fs::remove_dir_all(cfg.game_root().join("versions").join(&game_version));
            }
            list_installed(cfg)
                .into_iter()
                .find(|item| item.id == version_id)
                .ok_or_else(|| anyhow!("转换完成，但读取实例信息失败"))
        }
        Err(error) => {
            let restore = restore_loader_files(cfg, version_id, &backup);
            // 只有还原成功、且没有任何版本还继承这次新装的原版时，才能清理它；
            // 还原后的加载器清单通常仍 inheritsFrom=game_version，删掉会让原实例直接断链
            if restore.is_ok()
                && !vanilla_was_present
                && !is_referenced(cfg, &game_version, &[])
            {
                let _ = std::fs::remove_dir_all(
                    cfg.game_root().join("versions").join(&game_version),
                );
            }
            match restore {
                Ok(()) => Err(error.context("移除加载器失败，已还原原实例")),
                Err(restore_error) => Err(error.context(format!(
                    "移除加载器失败，且自动还原失败：{restore_error}。备份目录：{}",
                    backup.display()
                ))),
            }
        }
    }
}

/// 现有的版本目录 id 集合；导入前用它记录哪些父版本原本就存在。
pub fn version_ids(cfg: &Config) -> HashSet<String> {
    let dir = cfg.game_root().join("versions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

/// 把新装加载器的清单接管到原实例 id：改写 `id` 字段后写入原目录，
/// 并同步替换补丁版客户端 jar（1.17+ 的 jar 与加载器版本绑定）。
fn adopt_loader_profile(cfg: &Config, from_id: &str, to_id: &str) -> Result<()> {
    let versions = cfg.game_root().join("versions");
    let from_dir = versions.join(from_id);
    let to_dir = versions.join(to_id);
    let bytes = std::fs::read(from_dir.join(format!("{from_id}.json")))
        .with_context(|| format!("读取新加载器清单失败：{from_id}"))?;
    let mut value: serde_json::Value =
        serde_json::from_slice(&bytes).context("解析新加载器清单失败")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("新加载器清单格式不正确"))?;
    object.insert("id".into(), serde_json::Value::String(to_id.to_string()));

    // 先处理版本 jar：正在运行的游戏会锁住它，失败时原清单还没动，实例仍可启动
    let from_jar = from_dir.join(format!("{from_id}.jar"));
    let to_jar = to_dir.join(format!("{to_id}.jar"));
    if from_jar.exists() {
        std::fs::copy(&from_jar, &to_jar).context("复制加载器补丁客户端失败")?;
    } else if let Some(inherits) = value.get("inheritsFrom").and_then(|item| item.as_str()) {
        // Forge / NeoForge 1.17+ 的新清单不再带补丁版版本 jar；
        // 实例目录若残留旧的补丁 jar，要换回原版客户端 jar
        let vanilla_jar = versions.join(inherits).join(format!("{inherits}.jar"));
        let expected_sha1 = read_installed_detail(cfg, inherits)
            .ok()
            .and_then(|detail| detail.downloads)
            .and_then(|downloads| downloads.client)
            .map(|client| client.sha1)
            .unwrap_or_default();
        let needs_copy = !to_jar.exists()
            || expected_sha1.is_empty()
            || !sha1_file_matches(&to_jar, &expected_sha1);
        if needs_copy && vanilla_jar.exists() {
            std::fs::copy(&vanilla_jar, &to_jar).context("复制原版客户端 jar 失败")?;
        } else if !vanilla_jar.exists() && to_jar.exists() && !expected_sha1.is_empty() {
            // 原版 jar 暂时缺失时也不能继续留旧补丁 jar，启动器会在启动时补回原版
            let _ = std::fs::remove_file(&to_jar);
        }
    } else if to_jar.exists() {
        // 旧加载器的补丁 jar 不能留，否则启动会加载到旧客户端类
        let _ = std::fs::remove_file(&to_jar);
    }

    std::fs::create_dir_all(&to_dir)?;
    std::fs::write(
        to_dir.join(format!("{to_id}.json")),
        serde_json::to_vec(&value)?,
    )?;
    Ok(())
}

/// 更新加载器前的备份目录：只保留最近 1 份
fn loader_backup_root(version_id: &str) -> PathBuf {
    crate::config::data_dir()
        .join("backups")
        .join("instance")
        .join(version_id)
}

fn copy_loader_backup(version_dir: &Path, version_id: &str, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let json = version_dir.join(format!("{version_id}.json"));
    if json.exists() {
        std::fs::copy(&json, dest.join(format!("{version_id}.json")))?;
    }
    let jar = version_dir.join(format!("{version_id}.jar"));
    if jar.exists() {
        std::fs::copy(&jar, dest.join(format!("{version_id}.jar")))?;
    }
    let natives = version_dir.join("natives");
    if natives.exists() {
        copy_dir_all(&natives, &dest.join("natives"))?;
    }
    Ok(())
}

fn restore_loader_backup_files(version_dir: &Path, version_id: &str, backup: &Path) -> Result<()> {
    let json = version_dir.join(format!("{version_id}.json"));
    let jar = version_dir.join(format!("{version_id}.jar"));
    let backed_json = backup.join(format!("{version_id}.json"));
    let backed_jar = backup.join(format!("{version_id}.jar"));
    if backed_json.exists() {
        std::fs::create_dir_all(version_dir)?;
        std::fs::copy(&backed_json, &json)?;
    }
    if backed_jar.exists() {
        std::fs::copy(&backed_jar, &jar)?;
    } else {
        let _ = std::fs::remove_file(&jar);
    }
    let natives = version_dir.join("natives");
    if natives.exists() {
        std::fs::remove_dir_all(&natives)?;
    }
    let backed_natives = backup.join("natives");
    if backed_natives.exists() {
        copy_dir_all(&backed_natives, &natives)?;
    }
    Ok(())
}

/// 更新前备份版本清单、补丁 jar 与 natives；旧备份直接覆盖，只留 1 份。
fn backup_loader_files(cfg: &Config, version_id: &str) -> Result<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let root = loader_backup_root(version_id);
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    let dir = root.join(stamp.to_string());
    copy_loader_backup(
        &cfg.game_root().join("versions").join(version_id),
        version_id,
        &dir,
    )?;
    Ok(dir)
}

fn restore_loader_files(cfg: &Config, version_id: &str, backup: &Path) -> Result<()> {
    restore_loader_backup_files(
        &cfg.game_root().join("versions").join(version_id),
        version_id,
        backup,
    )
}

/// 目录里只有清单 / 补丁 jar / natives 时才算「纯加载器产物」，可以删；
/// 出现 mods、存档等任何用户内容就保持原样。
fn remove_pristine_loader_dir(cfg: &Config, version_id: &str) {
    let dir = cfg.game_root().join("versions").join(version_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let manifest = format!("{version_id}.json");
    let jar = format!("{version_id}.jar");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name != manifest && name != jar && name != "natives" {
            return;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
mod loader_guard_tests {
    use super::{classpath_contains_class, system_class_loader_from_args};
    use std::io::Write;

    #[test]
    fn reads_system_class_loader_argument() {
        let args = vec![
            "-Xmx4G".to_string(),
            "-Djava.system.class.loader=com.example.Boot".to_string(),
        ];
        assert_eq!(
            system_class_loader_from_args(args).as_deref(),
            Some("com.example.Boot")
        );
        assert!(system_class_loader_from_args(Vec::<String>::new()).is_none());
        assert!(system_class_loader_from_args(vec![
            "-Djava.system.class.loader=  ".to_string()
        ])
        .is_none());
    }

    #[test]
    fn finds_class_inside_classpath_jar() {
        let dir = std::env::temp_dir().join(format!("docl-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("probe.jar");
        {
            let file = std::fs::File::create(&jar).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    "com/example/Boot.class",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"class").unwrap();
            writer.finish().unwrap();
        }
        assert!(classpath_contains_class(
            &[jar.clone()],
            "com.example.Boot"
        ));
        assert!(!classpath_contains_class(&[jar], "com.example.Missing"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
