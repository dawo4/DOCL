use crate::config::Config;
use crate::modrinth;
use anyhow::{bail, Context, Result};
use futures::StreamExt;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::io::Read;
use std::path::{Path, PathBuf};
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

/// 通过 Modrinth 文件哈希反查项目与版本，再取项目最新版本对比。
/// 单次最多检查 30 个，避免插件很多时把界面卡在网络上。
pub async fn check_updates(
    client: &reqwest::Client,
    cfg: &Config,
    version_id: &str,
) -> Result<PluginUpdateReport> {
    const LIMIT: usize = 30;
    let dir = plugins_dir(cfg, version_id);
    let game_version = crate::server::server_context(cfg, version_id)
        .ok()
        .map(|(game, _, _)| game);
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
            async move {
                let Some(hash) = hash else {
                    return Err(plugin.file);
                };
                let Some(current) = modrinth::hash_match(&client, &hash).await else {
                    return Err(plugin.file);
                };
                let Some(latest) =
                    modrinth::latest_release(&client, &current.project_id, game_version.as_deref())
                        .await
                else {
                    return Ok(None);
                };
                if latest.version_id == current.version_id
                    || latest.date_published <= current.date_published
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

#[cfg(test)]
mod tests {
    use super::{fallback_name, read_meta, set_enabled};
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
