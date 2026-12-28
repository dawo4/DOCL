//! 接管本机其他启动器（CurseForge App / Prism / MultiMC）的实例目录。
//!
//! 只读取来源目录里的清单与配置文件，预览阶段不写任何文件；用户勾选确认后
//! 只向 DOCL 自己的配置登记游戏目录与实例元数据，不复制、不修改来源目录。

use crate::config::Config;
use crate::launcher_layout::{
    detect_with_root, root_has_content, version_ids, VersionIsolation,
};
use crate::instance;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct LauncherInstancePreview {
    /// 稳定标识：实例目录的完整路径
    pub id: String,
    /// curseforge / prism
    pub source: String,
    pub name: String,
    pub instance_dir: String,
    /// DOCL 登记到 game_dirs 的游戏根目录
    pub game_dir: String,
    pub game_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    /// 游戏目录里可直接被 DOCL 识别的版本
    pub versions: Vec<String>,
    pub isolation: Vec<VersionIsolation>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LauncherImportPreview {
    pub source: String,
    pub root: String,
    pub instances: Vec<LauncherInstancePreview>,
    pub findings: Vec<String>,
}

/// 待写入的实例元数据：等配置保存成功后再落盘，避免配置失败留下孤儿元数据。
#[derive(Debug, Clone)]
pub struct PendingMeta {
    pub instance_name: String,
    pub game_dir: String,
    pub version_id: String,
    pub meta: instance::InstanceMeta,
}

/// 接管结果：实际处理的实例与跳过的实例，供前端准确提示。
#[derive(Debug, Clone, Serialize)]
pub struct LauncherImportOutcome {
    pub preview: LauncherImportPreview,
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
    #[serde(skip)]
    pub pending_meta: Vec<PendingMeta>,
}

/// 在配置保存成功后写入待落盘的实例元数据，返回（实例名，错误提示）列表。
pub fn commit_meta(cfg: &Config, pending: &[PendingMeta]) -> Vec<(String, String)> {
    let mut failures = Vec::new();
    for item in pending {
        let mut dir_cfg = cfg.clone();
        dir_cfg.game_dir = item.game_dir.clone();
        if let Err(error) = instance::save(&dir_cfg, &item.version_id, &item.meta) {
            failures.push((
                item.instance_name.clone(),
                format!(
                    "无法为 {} 写入实例元数据：{error}",
                    item.version_id
                ),
            ));
        }
    }
    failures
}

fn normalize_kind(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "curseforge" | "cf" => Ok("curseforge"),
        "prism" | "multimc" | "mmc" => Ok("prism"),
        other => bail!("不支持的启动器类型：{other}"),
    }
}

/// 词法规范化：目标不存在（canonicalize 失败）时也能消掉 `.` / `..`
fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(component),
            },
            other => parts.push(other),
        }
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part.as_os_str());
    }
    out
}

fn canonical_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path));
    #[cfg(windows)]
    {
        if let Some(text) = resolved.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let cleaned = rest
                    .strip_prefix("UNC\\")
                    .map(|tail| format!(r"\\{tail}"))
                    .unwrap_or_else(|| rest.to_string());
                return PathBuf::from(cleaned);
            }
        }
    }
    resolved
}

fn normalize_root(raw: &str) -> Result<PathBuf> {
    let path = PathBuf::from(raw.trim().trim_matches('"'));
    if !path.exists() {
        bail!("路径不存在：{}", path.display());
    }
    let base = if path.is_file() {
        path.parent().map(Path::to_path_buf).context("无法定位启动器目录")?
    } else {
        path
    };
    Ok(canonical_path(&base))
}

/// 从 CurseForge App 的 storage.json 读取用户设置的实际 minecraftRoot
/// （新版 CurseForge 默认不再是 `%USERPROFILE%\curseforge\minecraft`）。
fn curseforge_root_from_storage() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    let path = PathBuf::from(appdata)
        .join("CurseForge")
        .join("storage.json");
    let bytes = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let settings = value.get("minecraft-settings")?;
    let parsed: Value = match settings {
        Value::String(text) => serde_json::from_str(text).ok()?,
        other => other.clone(),
    };
    let root = parsed
        .get("minecraftRoot")
        .and_then(Value::as_str)?
        .trim();
    if root.is_empty() {
        return None;
    }
    let dir = PathBuf::from(root);
    dir.is_dir().then_some(dir)
}

/// 默认迁移目录：只返回本机实际存在的路径。
pub fn default_path(kind: &str) -> Option<String> {
    let kind = normalize_kind(kind).ok()?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    match kind {
        "curseforge" => {
            if let Some(root) = curseforge_root_from_storage() {
                candidates.push(root);
            }
            if let Ok(profile) = std::env::var("USERPROFILE") {
                candidates.push(
                    PathBuf::from(profile)
                        .join("curseforge")
                        .join("minecraft"),
                );
            }
        }
        "prism" => {
            if let Ok(appdata) = std::env::var("APPDATA") {
                candidates.push(PathBuf::from(&appdata).join("PrismLauncher"));
                candidates.push(PathBuf::from(&appdata).join("MultiMC"));
            }
        }
        _ => {}
    }
    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .map(|path| path.to_string_lossy().to_string())
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn normalize_loader(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("neoforge") {
        "neoforge".into()
    } else if lower.contains("cleanroom") {
        "cleanroom".into()
    } else if lower.contains("forge") {
        "forge".into()
    } else if lower.contains("quilt") {
        "quilt".into()
    } else if lower.contains("fabric") {
        "fabric".into()
    } else if lower.is_empty() || lower == "vanilla" || lower == "minecraft" {
        "vanilla".into()
    } else {
        lower
    }
}

fn build_isolation(game_dir: &Path, versions: &[String], fallback_isolated: bool) -> Vec<VersionIsolation> {
    let root_has = root_has_content(game_dir);
    versions
        .iter()
        .map(|version_id| VersionIsolation {
            version_id: version_id.clone(),
            isolated: detect_with_root(game_dir, version_id, root_has)
                .unwrap_or(fallback_isolated),
            source: "content".into(),
        })
        .collect()
}

fn find_curseforge_instances(root: &Path) -> Vec<PathBuf> {
    if root.join("minecraftinstance.json").is_file() {
        return vec![root.to_path_buf()];
    }
    let base = if root.join("Instances").is_dir() {
        root.join("Instances")
    } else {
        root.to_path_buf()
    };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&base) else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let dir = entry.path();
        if dir.join("minecraftinstance.json").is_file() {
            out.push(dir);
        }
    }
    out.sort();
    out
}

fn parse_curseforge_instance(dir: &Path) -> Result<LauncherInstancePreview> {
    let dir = canonical_path(dir);
    let dir = dir.as_path();
    let manifest = dir.join("minecraftinstance.json");
    let bytes = std::fs::read(&manifest)
        .with_context(|| format!("读取失败：{}", manifest.display()))?;
    let value: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} 格式不正确", manifest.display()))?;
    let fallback_name = dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "CurseForge 实例".into());
    let name = {
        let value = text_of(&value, "name");
        if value.is_empty() {
            fallback_name
        } else {
            value
        }
    };
    let game_version = {
        let version = text_of(&value, "gameVersion");
        if version.is_empty() {
            text_of(&value, "minecraftVersion")
        } else {
            version
        }
    };
    let loader_raw = match value.get("baseModLoader") {
        Some(Value::Object(obj)) => {
            let name = text_of(&Value::Object(obj.clone()), "name");
            if name.is_empty() {
                text_of(&Value::Object(obj.clone()), "type")
            } else {
                name
            }
        }
        Some(Value::String(text)) => text.trim().to_string(),
        _ => text_of(&value, "modLoader"),
    };
    let loader_version = value
        .get("baseModLoader")
        .and_then(|loader| {
            for key in ["version", "versionName", "forgeVersion"] {
                let version = text_of(loader, key);
                if !version.is_empty() {
                    return Some(version);
                }
            }
            None
        })
        .or_else(|| {
            let version = text_of(&value, "modLoaderVersion");
            (!version.is_empty()).then_some(version)
        });
    let loader = normalize_loader(&loader_raw);
    let game_dir = dir.to_path_buf();
    let versions = version_ids(&game_dir);
    // CurseForge 实例内容通常在根目录，无法判断隔离时不要误标为独立目录
    let isolation = build_isolation(&game_dir, &versions, false);
    let mut notes = Vec::new();
    if versions.is_empty() {
        notes.push(
            "该实例目录里没有 versions 清单（新版 CurseForge 把版本文件放在 Install 目录），登记后不会直接出现在版本列表；可在 DOCL 里用导入功能复制并安装该实例".into(),
        );
    }
    Ok(LauncherInstancePreview {
        id: dir.to_string_lossy().to_string(),
        source: "curseforge".into(),
        name,
        instance_dir: dir.to_string_lossy().to_string(),
        game_dir: game_dir.to_string_lossy().to_string(),
        game_version,
        loader,
        loader_version,
        versions,
        isolation,
        notes,
    })
}

fn push_prism_instance_dirs(base: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let dir = entry.path();
        if dir.join("mmc-pack.json").is_file() {
            out.push(dir);
        } else if entry.file_name().to_string_lossy() == ".tmp" {
            // Prism 新建 / 导入中的实例暂存在 .tmp/<id>
            let Ok(children) = std::fs::read_dir(&dir) else {
                continue;
            };
            for child in children.flatten() {
                let Ok(child_kind) = child.file_type() else {
                    continue;
                };
                if child_kind.is_dir() && child.path().join("mmc-pack.json").is_file() {
                    out.push(child.path());
                }
            }
        }
    }
}

fn find_prism_instances(root: &Path) -> Vec<PathBuf> {
    if root.join("mmc-pack.json").is_file() {
        return vec![root.to_path_buf()];
    }
    let mut bases: Vec<PathBuf> = Vec::new();
    if root.join("instances").is_dir() {
        bases.push(root.join("instances"));
    } else if root
        .file_name()
        .map(|name| name.to_string_lossy().eq_ignore_ascii_case("instances"))
        .unwrap_or(false)
    {
        bases.push(root.to_path_buf());
    } else {
        // 便携版解压后外层可能多一层 MultiMC / PrismLauncher 目录
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    continue;
                }
                let dir = entry.path();
                if dir.join("instances").is_dir() {
                    bases.push(dir.join("instances"));
                }
            }
        }
        if bases.is_empty() {
            bases.push(root.to_path_buf());
        }
    }
    let mut out = Vec::new();
    for base in bases {
        push_prism_instance_dirs(&base, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

fn cfg_value<'a>(cfg: &'a std::collections::HashMap<String, String>, key: &str) -> Option<&'a str> {
    cfg.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

fn prism_game_dir(instance_dir: &Path, cfg: &std::collections::HashMap<String, String>) -> PathBuf {
    if let Some(raw) = cfg_value(cfg, "OverrideGameDir") {
        let path = PathBuf::from(raw);
        let candidate = if path.is_absolute() {
            path
        } else {
            instance_dir.join(path)
        };
        return canonical_path(&candidate);
    }
    let dot = instance_dir.join(".minecraft");
    let mc = instance_dir.join("minecraft");
    if dot.is_dir() {
        dot
    } else if mc.is_dir() {
        mc
    } else {
        dot
    }
}

fn parse_prism_instance(dir: &Path) -> Result<LauncherInstancePreview> {
    let dir = canonical_path(dir);
    let dir = dir.as_path();
    let preview = crate::mmcimport::inspect(&dir.to_string_lossy())
        .with_context(|| format!("解析 Prism 实例失败：{}", dir.display()))?;
    let cfg_text = std::fs::read_to_string(dir.join("instance.cfg")).unwrap_or_default();
    let cfg = crate::mmcimport::parse_instance_cfg(&cfg_text);
    let game_dir = prism_game_dir(dir, &cfg);
    let versions = version_ids(&game_dir);
    let isolation = build_isolation(&game_dir, &versions, false);
    let mut notes = preview.warnings.clone();
    if dir
        .components()
        .any(|part| part.as_os_str().to_string_lossy().eq_ignore_ascii_case(".tmp"))
    {
        notes.push(
            "该实例位于 Prism 的 .tmp 临时目录，可能尚未创建完成；Prism 改名或清理该目录后接管会失效".into(),
        );
    }
    if !game_dir.is_dir() {
        notes.push(format!("游戏目录不存在：{}", game_dir.display()));
    } else if versions.is_empty() {
        notes.push(
            "该实例的游戏目录里没有 versions 清单，登记后不会直接出现在版本列表；可在 DOCL 里用导入功能复制并安装该实例".into(),
        );
    }
    Ok(LauncherInstancePreview {
        id: dir.to_string_lossy().to_string(),
        source: "prism".into(),
        name: preview.name,
        instance_dir: dir.to_string_lossy().to_string(),
        game_dir: game_dir.to_string_lossy().to_string(),
        game_version: preview.game_version,
        loader: preview.loader,
        loader_version: preview.loader_version,
        versions,
        isolation,
        notes,
    })
}

/// 只读扫描目标目录，返回可接管的实例列表与说明。
pub fn inspect(kind: &str, raw_root: &str) -> Result<LauncherImportPreview> {
    let kind = normalize_kind(kind)?;
    let mut root = normalize_root(raw_root)?;
    let mut dirs = match kind {
        "curseforge" => find_curseforge_instances(&root),
        "prism" => find_prism_instances(&root),
        _ => Vec::new(),
    };
    // 用户选了 CurseForge 安装目录时，按 storage.json 里的 minecraftRoot 再找一次
    if kind == "curseforge" && dirs.is_empty() {
        if let Some(resolved) = curseforge_root_from_storage() {
            if resolved != root {
                let found = find_curseforge_instances(&resolved);
                if !found.is_empty() {
                    root = resolved;
                    dirs = found;
                }
            }
        }
    }
    if dirs.is_empty() {
        let label = if kind == "curseforge" {
            "没有找到带 minecraftinstance.json 的 CurseForge 实例（请选择 CurseForge 的 minecraft 根目录或 Instances 目录）"
        } else {
            "没有找到带 mmc-pack.json 的 Prism / MultiMC 实例（请选择启动器目录、instances 目录或实例目录）"
        };
        bail!("{label}");
    }
    let mut instances = Vec::new();
    let mut findings = Vec::new();
    findings.push(format!("扫描目录：{}", root.display()));
    for dir in dirs {
        let outcome = if kind == "curseforge" {
            parse_curseforge_instance(&dir)
        } else {
            parse_prism_instance(&dir)
        };
        match outcome {
            Ok(info) => {
                findings.push(format!(
                    "{} · {} · {} {}{}",
                    info.name,
                    info.game_version,
                    info.loader,
                    info.loader_version.as_deref().unwrap_or(""),
                    if info.versions.is_empty() {
                        " · 未发现 versions 清单".to_string()
                    } else {
                        format!(" · {} 个版本", info.versions.len())
                    }
                ));
                instances.push(info);
            }
            Err(error) => findings.push(format!("跳过 {}：{error:#}", dir.display())),
        }
    }
    if instances.is_empty() {
        bail!("没有可接管的实例：{}", findings.join("；"));
    }
    Ok(LauncherImportPreview {
        source: kind.into(),
        root: root.to_string_lossy().to_string(),
        instances,
        findings,
    })
}

/// 接管用户勾选的实例：只登记 game_dirs 与缺失的实例元数据，不改动来源目录。
pub fn apply(
    cfg: &mut Config,
    kind: &str,
    raw_root: &str,
    selected: &[String],
) -> Result<LauncherImportOutcome> {
    let mut preview = inspect(kind, raw_root)?;
    if selected.is_empty() {
        bail!("请选择要接管的实例");
    }
    let chosen: Vec<LauncherInstancePreview> = preview
        .instances
        .iter()
        .filter(|item| selected.iter().any(|id| id == &item.id))
        .cloned()
        .collect();
    if chosen.is_empty() {
        bail!("请选择要接管的实例");
    }
    let mut applied: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut pending_meta: Vec<PendingMeta> = Vec::new();
    for info in &chosen {
        // Prism / MultiMC 新建但还没启动过的实例可能只有 instance.cfg，.minecraft 尚未生成；
        // 只要实例目录本身存在就允许登记，等来源启动器创建游戏目录后再识别版本。
        let instance_exists = Path::new(&info.instance_dir).is_dir();
        if !Path::new(&info.game_dir).is_dir() && !instance_exists {
            preview
                .findings
                .push(format!("跳过 {}：游戏目录不存在", info.name));
            skipped.push(format!("{}：游戏目录不存在", info.name));
            continue;
        }
        let added = cfg.add_dir(&info.game_dir);
        let mut dir_cfg = cfg.clone();
        dir_cfg.game_dir = info.game_dir.clone();
        for entry in &info.isolation {
            let mut meta = instance::get(&dir_cfg, &entry.version_id);
            let mut changed = false;
            // 已有实例设置优先：只补缺失字段，不覆盖用户改过的隔离 / 显示名
            if meta.isolated.is_none() {
                meta.isolated = Some(entry.isolated);
                changed = true;
            }
            let display_missing = meta
                .display_name
                .as_deref()
                .map(str::trim)
                .map(str::is_empty)
                .unwrap_or(true);
            if info.versions.len() == 1 && display_missing {
                meta.display_name = Some(info.name.clone());
                changed = true;
            }
            if changed {
                // 先收集起来，等命令层把 config 保存成功后再写入，避免配置失败留下孤儿元数据
                pending_meta.push(PendingMeta {
                    instance_name: info.name.clone(),
                    game_dir: info.game_dir.clone(),
                    version_id: entry.version_id.clone(),
                    meta,
                });
            }
        }
        applied.push(info.name.clone());
        preview.findings.push(format!(
            "{}：{}{}",
            info.name,
            info.game_dir,
            if added {
                "（已登记，可在设置里切换为当前游戏目录）"
            } else {
                "（目录已存在，保留现有设置）"
            }
        ));
    }
    if applied.is_empty() {
        bail!("所选实例的游戏目录都不存在，未做任何修改");
    }
    // 只登记目录，不静默切换当前活动游戏目录
    cfg.sync_game_dirs();
    Ok(LauncherImportOutcome {
        preview,
        applied,
        skipped,
        pending_meta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("docl-launcher-import-{tag}-{stamp}"))
    }

    fn make_version(game_dir: &Path, id: &str) {
        let dir = game_dir.join("versions").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), "{}").unwrap();
    }

    #[test]
    fn scans_curseforge_instances() {
        let root = temp_dir("cf");
        let instance = root.join("Instances").join("My Pack");
        std::fs::create_dir_all(instance.join("versions").join("1.20.1-forge-47.2.0")).unwrap();
        std::fs::write(
            instance.join("minecraftinstance.json"),
            serde_json::to_vec(&json!({
                "name": "我的整合包",
                "gameVersion": "1.20.1",
                "baseModLoader": {"name": "forge", "version": "47.2.0"}
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            instance
                .join("versions")
                .join("1.20.1-forge-47.2.0")
                .join("1.20.1-forge-47.2.0.json"),
            "{}",
        )
        .unwrap();

        let preview = inspect("curseforge", &root.to_string_lossy()).unwrap();
        assert_eq!(preview.instances.len(), 1);
        let info = &preview.instances[0];
        assert_eq!(info.name, "我的整合包");
        assert_eq!(info.game_version, "1.20.1");
        assert_eq!(info.loader, "forge");
        assert_eq!(info.loader_version.as_deref(), Some("47.2.0"));
        assert_eq!(info.game_dir, instance.to_string_lossy());
        assert_eq!(info.versions, vec!["1.20.1-forge-47.2.0".to_string()]);
        // 预览阶段不能写任何文件
        assert!(!instance.join(".docl-pack.json").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_prism_instances_with_override_game_dir() {
        let root = temp_dir("prism");
        let instance = root.join("instances").join("My Prism Instance");
        let nested = instance.join(".minecraft");
        make_version(&nested, "1.20.1");
        std::fs::create_dir_all(instance.join("patches")).unwrap();
        std::fs::write(
            instance.join("mmc-pack.json"),
            serde_json::to_vec(&json!({
                "formatVersion": 1,
                "components": [
                    {"uid": "net.minecraft", "version": "1.20.1"},
                    {"uid": "net.minecraftforge", "version": "47.2.0"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            instance.join("instance.cfg"),
            "name=Prism 测试实例\nMaxMemAlloc=4096\n",
        )
        .unwrap();

        let preview = inspect("prism", &root.to_string_lossy()).unwrap();
        assert_eq!(preview.instances.len(), 1);
        let info = &preview.instances[0];
        assert_eq!(info.name, "Prism 测试实例");
        assert_eq!(info.game_version, "1.20.1");
        assert_eq!(info.loader, "forge");
        assert_eq!(info.loader_version.as_deref(), Some("47.2.0"));
        assert_eq!(info.game_dir, nested.to_string_lossy());
        assert_eq!(info.versions, vec!["1.20.1".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prism_override_game_dir_and_bad_manifest() {
        let root = temp_dir("prism-override");
        let instance = root.join("instances").join("Pack");
        let shared = root.join("shared-mc");
        make_version(&shared, "1.21.1");
        std::fs::create_dir_all(&instance).unwrap();
        std::fs::write(
            instance.join("mmc-pack.json"),
            r#"{"formatVersion":1,"components":[{"uid":"net.minecraft","version":"1.21.1"}]}"#,
        )
        .unwrap();
        std::fs::write(
            instance.join("instance.cfg"),
            "name=Override Pack\nOverrideGameDir=../../shared-mc\n",
        )
        .unwrap();
        let preview = inspect("prism", &root.to_string_lossy()).unwrap();
        let info = &preview.instances[0];
        assert_eq!(Path::new(&info.game_dir), canonical_path(&shared).as_path());
        assert_eq!(info.versions, vec!["1.21.1".to_string()]);

        // 损坏的 CurseForge 清单只跳过该实例，不导致整次扫描失败
        let cf = temp_dir("cf-bad");
        let bad = cf.join("Instances").join("Broken");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("minecraftinstance.json"), "{not json").unwrap();
        let err = inspect("curseforge", &cf.to_string_lossy()).unwrap_err();
        assert!(err.to_string().contains("没有可接管的实例"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&cf);
    }

    #[test]
    fn finds_nested_portable_and_tmp_prism_instances() {
        // 外层多一层 MultiMC 的便携解压布局
        let root = temp_dir("prism-portable");
        let nested = root.join("MultiMC").join("instances").join("1.20.1");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            nested.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#,
        )
        .unwrap();
        std::fs::write(nested.join("instance.cfg"), "name=便携实例\n").unwrap();
        let preview = inspect("prism", &root.to_string_lossy()).unwrap();
        assert_eq!(preview.instances.len(), 1);
        assert_eq!(preview.instances[0].name, "便携实例");
        let _ = std::fs::remove_dir_all(&root);

        // Prism 的 .tmp 临时实例也要能识别，并提示可能尚未创建完成
        let root = temp_dir("prism-tmp");
        let temp = root.join("instances").join(".tmp").join("abc123");
        std::fs::create_dir_all(temp.join("minecraft").join("mods")).unwrap();
        std::fs::write(
            temp.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.4.20"}]}"#,
        )
        .unwrap();
        let preview = inspect("prism", &root.to_string_lossy()).unwrap();
        assert_eq!(preview.instances.len(), 1);
        assert_eq!(preview.instances[0].loader, "forge");
        assert_eq!(preview.instances[0].loader_version.as_deref(), Some("47.4.20"));
        assert!(preview.instances[0]
            .notes
            .iter()
            .any(|note| note.contains(".tmp")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_curseforge_new_loader_fields() {
        let root = temp_dir("cf-new");
        let instance = root.join("Instances").join("New Pack");
        std::fs::create_dir_all(&instance).unwrap();
        std::fs::write(
            instance.join("minecraftinstance.json"),
            serde_json::to_vec(&json!({
                "name": "New Pack",
                "gameVersion": "1.7.10",
                "baseModLoader": {
                    "forgeVersion": "10.13.4.1614",
                    "name": "forge-10.13.4.1614",
                    "type": 1
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let preview = inspect("curseforge", &root.to_string_lossy()).unwrap();
        let info = &preview.instances[0];
        assert_eq!(info.loader, "forge");
        assert_eq!(info.loader_version.as_deref(), Some("10.13.4.1614"));
        assert!(info.notes.iter().any(|note| note.contains("Install")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_registers_prism_instance_without_switching_active_dir() {
        let root = temp_dir("prism-apply");
        let instance = root.join("instances").join("Fresh");
        std::fs::create_dir_all(&instance).unwrap();
        std::fs::write(
            instance.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#,
        )
        .unwrap();
        std::fs::write(instance.join("instance.cfg"), "name=Fresh\n").unwrap();
        let preview = inspect("prism", &root.to_string_lossy()).unwrap();
        let selected = vec![preview.instances[0].id.clone()];
        let mut cfg = Config {
            game_dir: r"D:\games\.minecraft".to_string(),
            ..Default::default()
        };
        let outcome = apply(&mut cfg, "prism", &root.to_string_lossy(), &selected).unwrap();
        assert_eq!(outcome.applied.len(), 1);
        assert!(outcome.skipped.is_empty());
        // 只登记目录，不静默切换当前活动游戏目录
        assert_eq!(cfg.game_dir, r"D:\games\.minecraft");
        assert!(cfg
            .game_dirs
            .iter()
            .any(|entry| Path::new(&entry.path) == Path::new(&preview.instances[0].game_dir)));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 路径不存在时 canonicalize 会失败，回退逻辑仍要消掉 `.` 与 `..`
    #[test]
    fn lexical_fallback_normalizes_relative_segments() {
        let raw = Path::new(r"D:\games\packs\..\shared\.\mc");
        assert_eq!(
            normalize_lexical(raw),
            Path::new(r"D:\games\shared\mc")
        );
        assert_eq!(
            normalize_lexical(Path::new("a/b/../c")),
            Path::new("a/c")
        );
        // 不能越过盘符根目录
        assert_eq!(
            normalize_lexical(Path::new(r"D:\..\..\x")),
            Path::new(r"D:\x")
        );
    }

    #[test]
    fn apply_rejects_empty_selection() {
        let root = temp_dir("empty-selection");
        let instance = root.join("Instances").join("Pack");
        std::fs::create_dir_all(instance.join("versions").join("1.20.1")).unwrap();
        std::fs::write(instance.join("minecraftinstance.json"), "{}").unwrap();
        let mut cfg = Config::default();
        let err = apply(&mut cfg, "curseforge", &root.to_string_lossy(), &[]).unwrap_err();
        assert!(err.to_string().contains("请选择"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
