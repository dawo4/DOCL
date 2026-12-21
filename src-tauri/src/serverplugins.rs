use crate::config::Config;
use crate::modrinth;
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

/// 服务端 plugins 目录里的一个插件。
#[derive(Debug, Clone, Serialize)]
pub struct ServerPlugin {
    pub file: String,
    pub name: String,
    pub version: String,
    pub size: u64,
    pub enabled: bool,
    pub modified: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginUpdate {
    pub file: String,
    pub current: String,
    pub latest: String,
    pub download_url: String,
    pub file_name: String,
    pub sha1: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginUpdateResult {
    /// 更新后的插件文件名（可能因版本变化而改名）
    pub file: String,
    /// 旧插件备份位置；没有备份时为 None
    pub backup: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginUpdateReport {
    pub checked: u32,
    pub updates: Vec<PluginUpdate>,
    /// Modrinth 没有收录、无法判断更新的文件
    pub unmatched: Vec<String>,
    /// 超出单次检查上限、本轮未检查的数量
    pub truncated: u32,
}

fn plugins_dir(cfg: &Config, version_id: &str) -> PathBuf {
    crate::server::resolved_server_dir(cfg, version_id).join("plugins")
}

fn enabled_name(name: &str) -> bool {
    !name.to_ascii_lowercase().ends_with(".disabled")
}

/* ---------- 按插件的并发互斥 ---------- */

fn updating_plugins() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn plugin_key(dir: &Path, file: &str) -> String {
    dir.join(file)
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

fn is_plugin_updating(dir: &Path, file: &str) -> bool {
    updating_plugins()
        .lock()
        .map(|set| set.contains(&plugin_key(dir, file)))
        .unwrap_or(false)
}

/// 更新期间的占位守卫：离开作用域自动释放所有占用的键。
struct PluginUpdateGuard(Vec<String>);

impl Drop for PluginUpdateGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = updating_plugins().lock() {
            for key in &self.0 {
                set.remove(key);
            }
        }
    }
}

fn acquire_plugin_update(dir: &Path, keys: &[&str]) -> Result<PluginUpdateGuard> {
    let keys: Vec<String> = keys
        .iter()
        .map(|file| plugin_key(dir, file))
        .collect();
    let mut set = updating_plugins()
        .lock()
        .map_err(|_| anyhow!("插件更新状态不可用"))?;
    if keys.iter().any(|key| set.contains(key)) {
        bail!("该插件正在更新中，请稍候");
    }
    for key in &keys {
        set.insert(key.clone());
    }
    Ok(PluginUpdateGuard(keys))
}

/// 去掉 `.disabled` 与 `.jar`，作为没有元数据时的显示名。
fn fallback_name(file: &str) -> String {
    let name = file
        .strip_suffix(".disabled")
        .or_else(|| file.strip_suffix(".DISABLED"))
        .unwrap_or(file);
    name.strip_suffix(".jar")
        .or_else(|| name.strip_suffix(".JAR"))
        .unwrap_or(name)
        .to_string()
}

fn yaml_value(text: &str, key: &str) -> String {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(value) = rest.strip_prefix(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        if !value.is_empty() {
            return value.to_string();
        }
    }
    String::new()
}

fn toml_value(text: &str, key: &str) -> String {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(value) = rest.strip_prefix('=') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        if !value.is_empty() {
            return value.to_string();
        }
    }
    String::new()
}

/// 元数据文件不该很大：读上限 64KB，避免异常 jar 把整份文件读进内存。
const MAX_META_BYTES: u64 = 64 * 1024;

fn read_meta_text(mut entry: impl std::io::Read) -> Option<String> {
    let mut text = String::new();
    entry
        .by_ref()
        .take(MAX_META_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// 从 Bukkit / Fabric / Forge 的元数据里读插件名与版本。
fn read_meta(path: &Path) -> (String, String) {
    let Ok(file) = std::fs::File::open(path) else {
        return (String::new(), String::new());
    };
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return (String::new(), String::new());
    };
    if let Ok(entry) = zip.by_name("fabric.mod.json") {
        if let Some(text) = read_meta_text(entry) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                let name = json
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                let version = json
                    .get("version")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    return (name, version);
                }
            }
        }
    }
    if let Ok(entry) = zip.by_name("plugin.yml") {
        if let Some(text) = read_meta_text(entry) {
            let name = yaml_value(&text, "name");
            if !name.is_empty() {
                return (name, yaml_value(&text, "version"));
            }
        }
    }
    if let Ok(entry) = zip.by_name("META-INF/mods.toml") {
        if let Some(text) = read_meta_text(entry) {
            let name = toml_value(&text, "displayName");
            if !name.is_empty() {
                return (name, toml_value(&text, "version"));
            }
        }
    }
    (String::new(), String::new())
}

pub fn list(cfg: &Config, version_id: &str) -> Result<Vec<ServerPlugin>> {
    let dir = plugins_dir(cfg, version_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut plugins = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().to_string();
        let lower = file.to_ascii_lowercase();
        if !lower.ends_with(".jar") && !lower.ends_with(".jar.disabled") {
            continue;
        }
        let meta = entry.metadata().ok();
        let (meta_name, version) = read_meta(&path);
        plugins.push(ServerPlugin {
            name: if meta_name.is_empty() {
                fallback_name(&file)
            } else {
                meta_name
            },
            version,
            size: meta.as_ref().map(|item| item.len()).unwrap_or(0),
            enabled: enabled_name(&file),
            modified: meta
                .and_then(|item| item.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_secs())
                .unwrap_or(0),
            file,
        });
    }
    plugins.sort_by_key(|item| item.name.to_lowercase());
    Ok(plugins)
}

fn safe_file(dir: &Path, file: &str) -> Result<PathBuf> {
    let name = file.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        bail!("非法的插件文件名");
    }
    let path = dir.join(name);
    if !path.is_file() {
        bail!("插件不存在：{name}");
    }
    Ok(path)
}

/// 启用 / 禁用：`.jar` 与 `.jar.disabled` 互转，服务端下次启动生效。
pub fn set_enabled(cfg: &Config, version_id: &str, file: &str, enabled: bool) -> Result<()> {
    let dir = plugins_dir(cfg, version_id);
    if is_plugin_updating(&dir, file) {
        bail!("插件正在更新中，请稍候");
    }
    let source = safe_file(&dir, file)?;
    if enabled {
        let lower = file.to_ascii_lowercase();
        if !lower.ends_with(".jar.disabled") {
            bail!("该插件已经是启用状态");
        }
        let base = &file[..file.len() - ".disabled".len()];
        let target = dir.join(base);
        if target.exists() {
            bail!("已有同名插件：{base}");
        }
        std::fs::rename(&source, &target)
            .with_context(|| format!("启用插件失败：{file}"))?;
    } else {
        if !file.to_ascii_lowercase().ends_with(".jar") {
            bail!("只有 .jar 插件可以禁用");
        }
        let target = dir.join(format!("{file}.disabled"));
        if target.exists() {
            bail!("已有同名禁用文件：{file}.disabled");
        }
        std::fs::rename(&source, &target)
            .with_context(|| format!("禁用插件失败：{file}"))?;
    }
    Ok(())
}

pub fn remove(cfg: &Config, version_id: &str, file: &str) -> Result<()> {
    let dir = plugins_dir(cfg, version_id);
    if is_plugin_updating(&dir, file) {
        bail!("插件正在更新中，请稍候");
    }
    let path = safe_file(&dir, file)?;
    std::fs::remove_file(&path).with_context(|| format!("删除插件失败：{file}"))?;
    Ok(())
}

/// 导入本地插件；同名文件已存在时整批放弃，避免只成功一半。
pub fn import(cfg: &Config, version_id: &str, paths: &[String]) -> Result<u32> {
    let dir = plugins_dir(cfg, version_id);
    let mut plans: Vec<(PathBuf, PathBuf)> = Vec::new();
    for raw in paths {
        let source = PathBuf::from(raw.trim());
        if !source.is_file() {
            bail!("找不到插件文件：{raw}");
        }
        let Some(name) = source.file_name().map(|value| value.to_string_lossy().to_string())
        else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".jar") {
            bail!("只支持 .jar 插件：{name}");
        }
        let target = dir.join(&name);
        if target.exists() || plans.iter().any(|(_, item)| item == &target) {
            bail!("插件已存在：{name}");
        }
        plans.push((source, target));
    }
    if plans.is_empty() {
        return Ok(0);
    }
    std::fs::create_dir_all(&dir)?;
    for (source, target) in &plans {
        std::fs::copy(source, target)
            .with_context(|| format!("复制插件失败：{}", source.display()))?;
    }
    Ok(plans.len() as u32)
}

fn file_sha1(path: &Path) -> Option<String> {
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

/// 服务端加载器 → Modrinth 插件版本可接受的加载器标签。
/// 查不到对应关系时返回空列表：宁可不提示更新，也不跨加载器替换插件。
fn plugin_loader_tags(loader: &str) -> Vec<&'static str> {
    match loader.trim().to_ascii_lowercase().as_str() {
        "paper" => vec!["paper", "spigot", "bukkit"],
        "purpur" => vec!["purpur", "paper", "spigot", "bukkit"],
        "folia" => vec!["folia"],
        "spigot" => vec!["spigot", "bukkit"],
        "fabric" => vec!["fabric", "quilt"],
        "quilt" => vec!["quilt", "fabric"],
        "forge" => vec!["forge"],
        "neoforge" => vec!["neoforge"],
        _ => Vec::new(),
    }
}

/// 通过 Modrinth 文件哈希反查项目与版本，再取项目最新版本对比。
/// 单次最多检查 30 个，避免插件很多时把界面卡在网络上。
pub async fn check_updates(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
) -> Result<PluginUpdateReport> {
    const LIMIT: usize = 30;
    let dir = plugins_dir(cfg, version_id);
    let (game_version, server_loader) = match crate::server::server_context(cfg, version_id) {
        Ok((game, loader, _)) => (Some(game), loader),
        Err(_) => (None, String::new()),
    };
    let plugins: Vec<ServerPlugin> = list(cfg, version_id)?
        .into_iter()
        .filter(|item| item.enabled)
        .collect();
    let checked = plugins.len().min(LIMIT) as u32;
    let truncated = plugins.len().saturating_sub(LIMIT) as u32;

    // 读 jar 算 SHA-1 是同步 I/O：先在阻塞线程里一次算完，再并发查网络，
    // 否则插件一多就会占住 Tokio worker 好几秒
    let scan_dir = dir.clone();
    let planned: Vec<(ServerPlugin, Option<String>)> = tokio::task::spawn_blocking(move || {
        plugins
            .into_iter()
            .take(LIMIT)
            .map(|plugin| {
                let hash = file_sha1(&scan_dir.join(&plugin.file));
                (plugin, hash)
            })
            .collect()
    })
    .await
    .unwrap_or_default();

    let mut results: Vec<Result<Option<PluginUpdate>, String>> =
        futures::stream::iter(planned.into_iter().map(|(plugin, hash)| {
            let client = client.clone();
            let game_version = game_version.clone();
            let server_loader = server_loader.clone();
            async move {
                let Some(hash) = hash else {
                    return Err(plugin.file);
                };
                let Some(current) = modrinth::hash_match(&client, &hash).await else {
                    return Err(plugin.file);
                };
                let loader_tags = plugin_loader_tags(&server_loader);
                let Some(latest) = modrinth::latest_release(
                    &client,
                    &current.project_id,
                    game_version.as_deref(),
                    &loader_tags,
                )
                .await
                else {
                    return Ok(None);
                };
                if latest.version_id == current.version_id
                    || latest.date_published <= current.date_published
                    || latest.download_url.trim().is_empty()
                {
                    return Ok(None);
                }
                Ok(Some(PluginUpdate {
                    file: plugin.file,
                    current: if current.version_number.is_empty() {
                        current.version_id
                    } else {
                        current.version_number
                    },
                    latest: if latest.version_number.is_empty() {
                        latest.version_id
                    } else {
                        latest.version_number
                    },
                    download_url: latest.download_url,
                    file_name: latest.file_name,
                    sha1: latest.sha1,
                }))
            }
        }))
        .buffer_unordered(4)
        .collect()
        .await;

    let mut updates = Vec::new();
    let mut unmatched = Vec::new();
    for item in results.drain(..) {
        match item {
            Ok(Some(update)) => updates.push(update),
            Ok(None) => {}
            Err(file) => unmatched.push(file),
        }
    }
    updates.sort_by_key(|item| item.file.to_lowercase());
    unmatched.sort();
    Ok(PluginUpdateReport {
        checked,
        updates,
        unmatched,
        truncated,
    })
}

/// Windows 保留设备名（不带扩展名时也不能用）
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn check_update_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
    {
        bail!("非法的插件文件名");
    }
    if name.chars().any(|ch| ch.is_control()) {
        bail!("插件文件名包含控制字符");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        bail!("插件文件名不能以点或空格结尾");
    }
    if is_reserved_device_name(name) {
        bail!("插件文件名使用了系统保留名称：{name}");
    }
    if !name.to_ascii_lowercase().ends_with(".jar") {
        bail!("插件更新只支持 .jar 文件：{name}");
    }
    Ok(())
}

/// 下载临时文件守卫：无论成功失败离开作用域都会尝试删除临时文件。
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 把下载好的临时文件替换到目标位置：先备份旧插件；
/// 同名替换或目标名被占用时都先用 rename 暂存，新文件落位失败就恢复原状。
#[allow(clippy::too_many_arguments)]
fn commit_replacement(
    dir: &Path,
    backup_dir: &Path,
    old: &Path,
    target: &Path,
    tmp: &Path,
    file: &str,
    target_name: &str,
    stamp: u64,
) -> Result<PathBuf> {
    std::fs::create_dir_all(backup_dir)?;
    let backup = backup_dir.join(format!("{file}.{stamp}.bak"));
    std::fs::copy(old, &backup).with_context(|| format!("备份旧插件失败：{file}"))?;

    let staged_old = dir.join(format!(".{}.old", uuid::Uuid::new_v4()));
    let staged_conflict = dir.join(format!(".{}.old", uuid::Uuid::new_v4()));
    let mut moved_old = false;
    let mut moved_conflict = false;
    if old == target {
        std::fs::rename(old, &staged_old).with_context(|| format!("暂存旧插件失败：{file}"))?;
        moved_old = true;
    } else if target.exists() {
        // 新文件名已被另一个文件占用：先备份再把占用文件暂时挪开，失败时可原样放回
        let conflict_backup = backup_dir.join(format!("{target_name}.{stamp}.bak"));
        std::fs::copy(target, &conflict_backup)?;
        std::fs::rename(target, &staged_conflict)
            .with_context(|| format!("暂存同名插件失败：{target_name}"))?;
        moved_conflict = true;
    }
    if let Err(err) = std::fs::rename(tmp, target) {
        if moved_old {
            let _ = std::fs::rename(&staged_old, old);
        }
        if moved_conflict {
            let _ = std::fs::rename(&staged_conflict, target);
        }
        return Err(err).with_context(|| format!("写入新插件失败：{target_name}"));
    }
    if moved_old {
        let _ = std::fs::remove_file(&staged_old);
    } else {
        let _ = std::fs::remove_file(old);
    }
    if moved_conflict {
        let _ = std::fs::remove_file(&staged_conflict);
    }
    Ok(backup)
}

/// 下载新版本并替换旧插件：旧插件先备份到服务端 `backups/plugins`，
/// 已禁用的插件更新后仍保持禁用；任何一步失败都不破坏原文件。
pub async fn apply_update(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
    file: &str,
    url: &str,
    file_name: &str,
    expected_sha1: Option<&str>,
) -> Result<PluginUpdateResult> {
    let dir = plugins_dir(cfg, version_id);
    let old = safe_file(&dir, file)?;
    let new_name = file_name.trim();
    check_update_name(new_name)?;
    let url = url.trim();
    if url.is_empty() {
        bail!("缺少插件下载地址");
    }
    let expected_sha1 = expected_sha1
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("缺少插件校验值（SHA1），已拒绝更新"))?;
    if let Some(snapshot) = crate::server::status() {
        if snapshot.version_id == version_id {
            bail!("服务端运行中，请先停止服务端再更新插件");
        }
    }
    // 保持原来的启用状态：已禁用的插件更新后仍是禁用
    let target_name = if enabled_name(file) {
        new_name.to_string()
    } else {
        format!("{new_name}.disabled")
    };
    let _update_guard = acquire_plugin_update(&dir, &[file, target_name.as_str()])?;
    let target = dir.join(&target_name);
    let tmp = dir.join(format!(".{}.update", uuid::Uuid::new_v4()));
    let _tmp_guard = TempFileGuard(tmp.clone());
    let mut urls = vec![crate::mirror::rewrite(url), url.to_string()];
    urls.dedup();
    let mut ignore = |_: u64, _: u64| {};
    crate::download::download_stream(client, &urls, &tmp, &mut ignore).await?;
    let mut hasher = Sha1::new();
    crate::download::hash_existing(&tmp, &mut hasher).await?;
    let actual = format!("{:x}", hasher.finalize());
    if !expected_sha1.eq_ignore_ascii_case(&actual) {
        bail!("插件校验失败（SHA1 不匹配）：{new_name}");
    }

    // 覆盖前先备份旧插件：同时保留原文件名，方便手动还原
    let backup_dir = crate::server::resolved_server_dir(cfg, version_id)
        .join("backups")
        .join("plugins");
    let stamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let backup = commit_replacement(
        &dir,
        &backup_dir,
        &old,
        &target,
        &tmp,
        file,
        &target_name,
        stamp,
    )?;
    Ok(PluginUpdateResult {
        file: target_name,
        backup: Some(backup.to_string_lossy().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        acquire_plugin_update, check_update_name, commit_replacement, fallback_name,
        plugin_loader_tags, read_meta, set_enabled,
    };
    use crate::config::Config;
    use std::io::Write;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("docl-plugin-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("docl-servers").join("1.21.1").join("plugins")).unwrap();
        root
    }

    fn write_plugin(path: &std::path::Path, yml: &str) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("plugin.yml", options).unwrap();
        zip.write_all(yml.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn parses_plugin_metadata_and_disable_suffix() {
        let root = temp_root("meta");
        let path = root
            .join("docl-servers")
            .join("1.21.1")
            .join("plugins")
            .join("EssentialsX-2.20.1.jar");
        write_plugin(&path, "name: EssentialsX\nversion: 2.20.1\nmain: com.example.Main\n");
        assert_eq!(
            read_meta(&path),
            ("EssentialsX".into(), "2.20.1".into())
        );
        assert_eq!(fallback_name("EssentialsX.jar.disabled"), "EssentialsX");
        assert_eq!(fallback_name("Paper.jar"), "Paper");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_unsafe_update_file_names() {
        assert!(check_update_name("EssentialsX-2.21.0.jar").is_ok());
        assert!(check_update_name("").is_err());
        assert!(check_update_name("../evil.jar").is_err());
        assert!(check_update_name("sub/evil.jar").is_err());
        assert!(check_update_name("C:\\evil.jar").is_err());
        assert!(check_update_name("plugin.zip").is_err());
        // Windows 非法字符、控制字符、尾随点 / 空格与保留设备名
        assert!(check_update_name("a<b>.jar").is_err());
        assert!(check_update_name("a|b.jar").is_err());
        assert!(check_update_name("a?b.jar").is_err());
        assert!(check_update_name("a*b.jar").is_err());
        assert!(check_update_name("a\"b.jar").is_err());
        assert!(check_update_name("bad\u{0007}.jar").is_err());
        assert!(check_update_name("evil.jar.").is_err());
        assert!(check_update_name("evil.jar ").is_ok());
        assert!(check_update_name("CON.jar").is_err());
        assert!(check_update_name("nul.jar").is_err());
        assert!(check_update_name("COM1.jar").is_err());
        assert!(check_update_name("LPT9.jar").is_err());
        assert!(check_update_name("console.jar").is_ok());
    }

    #[test]
    fn update_guard_is_per_plugin_and_released() {
        let root = temp_root("guard");
        let dir = root.join("docl-servers").join("1.21.1").join("plugins");
        let guard = acquire_plugin_update(&dir, &["Old.jar", "New.jar"]).unwrap();
        assert!(acquire_plugin_update(&dir, &["Old.jar"]).is_err());
        assert!(acquire_plugin_update(&dir, &["New.jar"]).is_err());
        // 其它插件互不影响
        assert!(acquire_plugin_update(&dir, &["Other.jar"]).is_ok());
        drop(guard);
        assert!(acquire_plugin_update(&dir, &["Old.jar"]).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 缺少 SHA1 必须拒绝更新，且在发起任何网络请求前失败
    #[test]
    fn update_rejects_empty_sha1() {
        let root = temp_root("sha1");
        let plugins = root.join("docl-servers").join("1.21.1").join("plugins");
        write_plugin(&plugins.join("Old.jar"), "name: Old\nversion: 1\n");
        let mut cfg = Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();
        let client = crate::http::client();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for sha1 in [None, Some("   ")] {
            let err = runtime
                .block_on(super::apply_update(
                    &client,
                    &cfg,
                    "1.21.1",
                    "Old.jar",
                    "https://example.com/x.jar",
                    "New.jar",
                    sha1,
                ))
                .unwrap_err();
            assert!(err.to_string().contains("SHA1"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn maps_server_loaders_for_plugin_updates() {
        assert_eq!(
            plugin_loader_tags("paper"),
            vec!["paper", "spigot", "bukkit"]
        );
        assert_eq!(plugin_loader_tags("spigot"), vec!["spigot", "bukkit"]);
        assert!(plugin_loader_tags("purpur").contains(&"paper"));
        assert_eq!(plugin_loader_tags("folia"), vec!["folia"]);
        assert_eq!(plugin_loader_tags("fabric"), vec!["fabric", "quilt"]);
        assert!(plugin_loader_tags("vanilla").is_empty());
        assert!(plugin_loader_tags("").is_empty());
    }

    #[test]
    fn commit_replacement_swaps_plugin_and_backs_up_old() {
        let root = temp_root("commit-ok");
        let server = root.join("docl-servers").join("1.21.1");
        let plugins = server.join("plugins");
        let backups = server.join("backups").join("plugins");
        let old = plugins.join("Old-1.jar");
        write_plugin(&old, "name: Old\nversion: 1\n");
        let target = plugins.join("New-2.jar");
        let tmp = plugins.join(".new.update");
        write_plugin(&tmp, "name: New\nversion: 2\n");

        let backup = commit_replacement(
            &plugins,
            &backups,
            &old,
            &target,
            &tmp,
            "Old-1.jar",
            "New-2.jar",
            1_700_000_000,
        )
        .unwrap();
        assert!(target.is_file());
        assert!(!old.exists());
        assert!(!tmp.exists());
        assert_eq!(read_meta(&target).0, "New");
        assert_eq!(backup, backups.join("Old-1.jar.1700000000.bak"));
        assert_eq!(read_meta(&backup).0, "Old");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_replacement_restores_conflicting_target_when_write_fails() {
        let root = temp_root("commit-conflict");
        let server = root.join("docl-servers").join("1.21.1");
        let plugins = server.join("plugins");
        let backups = server.join("backups").join("plugins");
        let old = plugins.join("Old-1.jar");
        write_plugin(&old, "name: Old\nversion: 1\n");
        let target = plugins.join("New-2.jar");
        write_plugin(&target, "name: Other\nversion: 2\n");
        // 临时文件不存在：冲突文件被挪开后，rename 落位阶段必然失败
        let missing_tmp = plugins.join(".missing.update");

        let result = commit_replacement(
            &plugins,
            &backups,
            &old,
            &target,
            &missing_tmp,
            "Old-1.jar",
            "New-2.jar",
            1_700_000_001,
        );
        assert!(result.is_err());
        assert!(old.is_file());
        assert_eq!(read_meta(&old).0, "Old");
        assert!(target.is_file());
        assert_eq!(read_meta(&target).0, "Other");
        let leftovers: Vec<String> = std::fs::read_dir(&plugins)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".old"))
            .collect();
        assert!(leftovers.is_empty(), "失败后不应残留暂存文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_replacement_restores_old_plugin_when_same_name_write_fails() {
        let root = temp_root("commit-same");
        let server = root.join("docl-servers").join("1.21.1");
        let plugins = server.join("plugins");
        let backups = server.join("backups").join("plugins");
        let old = plugins.join("Same.jar");
        write_plugin(&old, "name: Same\nversion: 1\n");
        let missing_tmp = plugins.join(".missing.update");

        let result = commit_replacement(
            &plugins,
            &backups,
            &old,
            &old,
            &missing_tmp,
            "Same.jar",
            "Same.jar",
            1_700_000_002,
        );
        assert!(result.is_err());
        assert!(old.is_file());
        assert_eq!(read_meta(&old).0, "Same");
        let leftovers: Vec<String> = std::fs::read_dir(&plugins)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".old"))
            .collect();
        assert!(leftovers.is_empty(), "失败后不应残留暂存文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn toggles_plugin_extension() {
        let root = temp_root("toggle");
        let server = root.join("docl-servers").join("1.21.1");
        let path = server.join("plugins").join("Test.jar");
        write_plugin(&path, "name: Test\nversion: 1.0\n");

        let mut cfg = Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();
        cfg.version_isolation = false;

        set_enabled(&cfg, "1.21.1", "Test.jar", false).unwrap();
        assert!(!path.exists());
        assert!(server.join("plugins").join("Test.jar.disabled").exists());

        set_enabled(&cfg, "1.21.1", "Test.jar.disabled", true).unwrap();
        assert!(path.exists());
        assert!(!server.join("plugins").join("Test.jar.disabled").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
