use crate::config::{self, Config};
use crate::install;
use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

fn meta_path() -> PathBuf {
    config::data_dir().join("instances.json")
}

/// 串行化实例改名 / 复制：避免并发操作通过同一个存在性检查，回滚时互相删除半成品。
static INSTANCE_MUTATE_LOCK: Mutex<()> = Mutex::new(());

/// 每个版本独立的元数据与启动覆盖项，按版本 ID 存储。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InstanceMeta {
    pub display_name: Option<String>,
    pub description: String,
    pub icon: String,
    pub category: String,
    pub favorite: bool,
    /// 该版本是否使用独立目录；整合包实例会强制开启
    pub isolated: Option<bool>,
    pub memory_mb: Option<u32>,
    pub memory_mode: Option<String>,
    pub java_path: Option<String>,
    pub java_args: Option<String>,
    /// 额外 classpath 前置项（jar 或目录）。GTNH / lwjgl3ify 实例用它把
    /// RfbSystemClassLoader 所在 jar 固定到 -cp 最前面；设置页不展示，保存时保留。
    pub extra_classpath: Option<Vec<String>>,
    pub game_args: Option<String>,
    pub pre_launch: Option<String>,
    pub disable_launch_wrapper: Option<bool>,
    pub disable_lwjgl_unsafe: Option<bool>,
    pub prefer_gpu: Option<bool>,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub fullscreen: Option<bool>,
    /// 导入整合包 / Prism 实例时由启动器新建的父版本；删除实例时只清理这些。
    /// None 表示旧数据，不自动清理父版本，避免误删用户自己装的版本。
    pub owned_deps: Option<Vec<String>>,
}

fn load_map() -> HashMap<String, InstanceMeta> {
    std::fs::read(meta_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_map(map: &HashMap<String, InstanceMeta>) -> Result<()> {
    // 用原子写入，避免写到一半崩溃留下半截 instances.json 导致全部实例设置丢失
    config::write_atomic(&meta_path(), &serde_json::to_vec_pretty(map)?)?;
    Ok(())
}

fn meta_key(cfg: &Config, version_id: &str) -> String {
    format!(
        "{}::{}",
        cfg.game_dir
            .trim_end_matches(['\\', '/'])
            .to_lowercase(),
        version_id
    )
}

pub fn get(cfg: &Config, version_id: &str) -> InstanceMeta {
    let map = load_map();
    map.get(&meta_key(cfg, version_id))
        .cloned()
        // 兼容旧版只按版本 ID 存储的数据
        .or_else(|| map.get(version_id).cloned())
        .unwrap_or_default()
}

pub fn save(cfg: &Config, version_id: &str, meta: &InstanceMeta) -> Result<()> {
    let mut map = load_map();
    map.insert(meta_key(cfg, version_id), meta.clone());
    save_map(&map)
}

/// 设置页只回传可编辑字段，保存时保留导入时记录的依赖和隔离状态。
pub(crate) fn preserve_managed(incoming: &mut InstanceMeta, existing: &InstanceMeta) {
    if incoming.owned_deps.is_none() {
        incoming.owned_deps = existing.owned_deps.clone();
    }
    if incoming.extra_classpath.is_none() {
        incoming.extra_classpath = existing.extra_classpath.clone();
    }
    if incoming.isolated.is_none() {
        incoming.isolated = existing.isolated;
    }
}

/// 校验实例 ID（同时也是版本目录名）。
/// 允许中文与常见标点，但拒绝路径分隔符、Windows 非法字符、控制字符与保留设备名。
pub fn validate_instance_id(raw: &str) -> Result<String> {
    let value = raw.trim().trim_end_matches(['.', ' ']);
    if value.is_empty() {
        bail!("实例 ID 不能为空");
    }
    if value == "." || value == ".." {
        bail!("实例 ID 不能是 . 或 ..");
    }
    if value.chars().count() > 64 {
        bail!("实例 ID 不能超过 64 个字符");
    }
    if value.chars().any(|ch| {
        ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        bail!("实例 ID 不能包含 \\ / : * ? \" < > | 或控制字符");
    }
    if value.ends_with('.') || value.ends_with(' ') {
        bail!("实例 ID 不能以点或空格结尾");
    }
    let base = value
        .split('.')
        .next()
        .unwrap_or(value)
        .trim()
        .to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base[3..].chars().all(|ch| ch.is_ascii_digit()));
    if reserved {
        bail!("实例 ID 不能使用 Windows 保留名称：{value}");
    }
    Ok(value.to_string())
}

/// 校验已有实例 ID：必须是单一安全路径段，防止通过旧 ID 做目录穿越。
pub(crate) fn validate_existing_id(raw: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains(['/', '\\'])
        || value.chars().any(|ch| ch.is_control() || ch == ':' || ch == '*')
        || Path::new(value).components().count() != 1
    {
        bail!("无效的实例 ID：{raw}");
    }
    Ok(value.to_string())
}

/// 重写版本清单里的 id / jar 字段，让目录改名后的清单仍指向自己。
fn rewrite_version_json(bytes: &[u8], old_id: &str, new_id: &str) -> Result<Vec<u8>> {
    let mut value: serde_json::Value =
        serde_json::from_slice(bytes).context("解析版本清单失败")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("版本清单格式不正确"))?;
    object.insert("id".into(), serde_json::Value::String(new_id.to_string()));
    if object.get("jar").and_then(serde_json::Value::as_str) == Some(old_id) {
        object.insert("jar".into(), serde_json::Value::String(new_id.to_string()));
    }
    Ok(serde_json::to_vec_pretty(&value)?)
}

/// 找出仍继承目标版本的实例，用于改名前的引用保护。
fn referencing_versions(cfg: &Config, target: &str) -> Vec<String> {
    let mut out: Vec<String> = install::version_ids(cfg)
        .into_iter()
        .filter(|id| id != target)
        .filter(|id| {
            install::resolve_detail(cfg, id)
                .map(|merged| merged.chain.iter().any(|part| part == target))
                .unwrap_or(false)
        })
        .collect();
    out.sort();
    out
}

/// 复制目录时按顶层名字过滤（用于复制实例时跳过日志、崩溃报告等）。
fn copy_dir_filtered(
    src: &Path,
    dest: &Path,
    skip_top: &[&str],
    include_saves: bool,
) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if skip_top.iter().any(|item| lower == *item)
            || (!include_saves && lower == "saves")
        {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if kind.is_dir() {
            copy_dir_filtered(&path, &target, &[], true)?;
        } else if kind.is_file() {
            std::fs::copy(&path, &target)
                .with_context(|| format!("复制文件失败：{}", path.display()))?;
        }
    }
    Ok(())
}

fn icon_files_for(version_id: &str) -> Vec<(PathBuf, String)> {
    let stem = icon_stem(version_id);
    let Ok(entries) = std::fs::read_dir(icon_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let file_stem = path.file_stem()?.to_string_lossy().to_string();
            if file_stem != stem {
                return None;
            }
            let ext = path
                .extension()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_default();
            Some((path, ext))
        })
        .collect()
}

/// 在内存元数据表里迁移实例 key，并同步其它实例 owned_deps 中的旧引用。
fn rename_meta_map(
    map: &mut HashMap<String, InstanceMeta>,
    cfg: &Config,
    old_id: &str,
    new_id: &str,
) {
    let old_key = meta_key(cfg, old_id);
    let new_key = meta_key(cfg, new_id);
    if let Some(mut meta) = map.remove(&old_key).or_else(|| map.remove(old_id)) {
        if let Some(owned) = meta.owned_deps.as_mut() {
            owned.retain(|id| id != old_id && id != new_id);
        }
        map.insert(new_key, meta);
    }
    let old_dir = cfg.game_root().join("versions").join(old_id);
    let new_dir = cfg.game_root().join("versions").join(new_id);
    let old_text = old_dir.to_string_lossy().to_string();
    let new_text = new_dir.to_string_lossy().to_string();
    for meta in map.values_mut() {
        if let Some(owned) = meta.owned_deps.as_mut() {
            for id in owned.iter_mut() {
                if id == old_id {
                    *id = new_id.to_string();
                }
            }
        }
        // 额外 classpath 可能指向旧实例目录，跟着改到新目录
        if let Some(entries) = meta.extra_classpath.as_mut() {
            for entry in entries.iter_mut() {
                if let Some(rest) = entry.strip_prefix(&old_text) {
                    if rest.is_empty()
                        || rest.starts_with('\\')
                        || rest.starts_with('/')
                    {
                        *entry = format!("{new_text}{rest}");
                    }
                }
            }
        }
    }
}

/// 重命名后迁移按旧 ID 存在启动器数据目录里的本地数据（尽力而为，不阻断改名）。
fn migrate_instance_local_data(
    cfg: &Config,
    old_id: &str,
    new_id: &str,
    old_mods_dir: &Path,
    new_mods_dir: &Path,
) {
    let old_backup = config_backup_root(cfg, old_id);
    let new_backup = config_backup_root(cfg, new_id);
    if old_backup.is_dir() && old_backup != new_backup && !new_backup.exists() {
        if let Some(parent) = new_backup.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::rename(&old_backup, &new_backup);
    }
    crate::repair::rename_backups(cfg, old_id, new_id);
    crate::crash::rename_mod_snapshot(old_id, new_id, old_mods_dir, new_mods_dir);
    crate::stats::rename_version(old_id, new_id);
}

/// 找出与给定 ID 在服务端目录或图标文件名上有损映射冲突的其它实例。
fn storage_conflict(cfg: &Config, version_id: &str, ignore: Option<&str>) -> Option<String> {
    let server = crate::server::safe_id(version_id);
    let icon = icon_stem(version_id);
    let mut others: Vec<String> = install::version_ids(cfg).into_iter().collect();
    others.sort();
    others.into_iter().find(|other| {
        Some(other.as_str()) != ignore
            && other != version_id
            && (crate::server::safe_id(other) == server || icon_stem(other) == icon)
    })
}

fn shares_icon_stem(cfg: &Config, version_id: &str) -> bool {
    let icon = icon_stem(version_id);
    install::version_ids(cfg)
        .into_iter()
        .any(|other| other != version_id && icon_stem(&other) == icon)
}

fn shares_server_dir(cfg: &Config, version_id: &str) -> bool {
    let server = crate::server::safe_id(version_id);
    install::version_ids(cfg)
        .into_iter()
        .any(|other| other != version_id && crate::server::safe_id(&other) == server)
}

/// 重命名实例：迁移版本目录、清单 / jar 文件名、图标、服务端目录与元数据。
/// 任一步失败按逆序回滚，避免留下半改名状态。
pub fn rename_instance(cfg: &Config, old_id: &str, new_id_raw: &str) -> Result<InstanceInfo> {
    let _mutate_guard = INSTANCE_MUTATE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let old_id = validate_existing_id(old_id)?;
    let new_id = validate_instance_id(new_id_raw)?;
    if new_id == old_id {
        bail!("新实例 ID 不能与原实例相同");
    }
    // 新 ID 不能与其它实例在服务端目录 / 图标文件名上发生有损映射冲突
    if let Some(other) = storage_conflict(cfg, &new_id, Some(&old_id)) {
        bail!("新实例 ID 与「{other}」的服务端目录或图标文件名冲突，请换一个 ID");
    }
    let old_dir = install::resolve_version_dir(cfg, &old_id);
    let old_json = old_dir.join(format!("{old_id}.json"));
    if !old_json.is_file() {
        bail!("实例不存在：{old_id}");
    }
    let new_dir = install::resolve_version_dir(cfg, &new_id);
    if new_dir.exists() || install::is_installed(cfg, &new_id) {
        bail!("目标实例 ID 已存在：{new_id}");
    }
    let referrers = referencing_versions(cfg, &old_id);
    if !referrers.is_empty() {
        bail!(
            "以下版本仍继承该实例，无法重命名：{}",
            referrers.join("、")
        );
    }
    let old_json_bytes = std::fs::read(&old_json)
        .with_context(|| format!("读取版本清单失败：{}", old_json.display()))?;
    let new_json_bytes = rewrite_version_json(&old_json_bytes, &old_id, &new_id)?;

    // 图标重命名计划：先检查目标冲突，再统一执行，失败时按记录回滚。
    // 旧图标文件名若与其它实例共用（ID 有损映射冲突），改为复制，避免把别人的图标搬走。
    let old_icon_files = icon_files_for(&old_id);
    let new_icon_stem = icon_stem(&new_id);
    let old_icon_stem = icon_stem(&old_id);
    let icon_shared = shares_icon_stem(cfg, &old_id);
    let mut icon_plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    if old_icon_stem != new_icon_stem {
        for (path, ext) in &old_icon_files {
            let suffix = if ext.is_empty() {
                new_icon_stem.clone()
            } else {
                format!("{new_icon_stem}.{ext}")
            };
            let target = icon_dir().join(suffix);
            if target.exists() {
                bail!("目标实例的图标文件已存在：{}", target.display());
            }
            icon_plan.push((path.clone(), target));
        }
    }

    // 服务端目录改名计划：与其它实例共用同一映射目录时不搬走，避免影响对方的服务端数据
    let old_server = crate::server::instance_server_dir(cfg, &old_id);
    let new_server = crate::server::instance_server_dir(cfg, &new_id);
    let rename_server =
        old_server.is_dir() && old_server != new_server && !shares_server_dir(cfg, &old_id);
    if rename_server && new_server.exists() {
        bail!("目标实例的服务端目录已存在：{}", new_server.display());
    }

    let old_map = load_map();
    let mut new_map = old_map.clone();
    // 必须在 save_map 之前算出旧实例的 mods 目录：meta 迁移后 game_dir(old_id)
    // 会退回全局隔离设置，与实例显式 isolated 不一致时快照会迁错位置
    let old_isolated = get(cfg, &old_id).isolated.unwrap_or(cfg.version_isolation);
    let old_mods_dir = if old_isolated {
        old_dir.join("mods")
    } else {
        cfg.game_root().join("mods")
    };
    let new_mods_dir = if old_isolated {
        new_dir.join("mods")
    } else {
        cfg.game_root().join("mods")
    };
    rename_meta_map(&mut new_map, cfg, &old_id, &new_id);

    let has_jar = old_dir.join(format!("{old_id}.jar")).is_file();
    let mut dir_moved = false;
    let mut json_renamed = false;
    let mut json_written = false;
    let mut jar_renamed = false;
    let mut icons_renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut icons_copied: Vec<PathBuf> = Vec::new();
    let mut server_renamed = false;
    let mut map_saved = false;

    let outcome = (|| -> Result<()> {
        std::fs::rename(&old_dir, &new_dir)
            .with_context(|| format!("移动实例目录失败：{}", old_dir.display()))?;
        dir_moved = true;

        let new_json_path = new_dir.join(format!("{new_id}.json"));
        std::fs::rename(new_dir.join(format!("{old_id}.json")), &new_json_path)
            .context("重命名版本清单失败")?;
        json_renamed = true;
        crate::config::write_atomic(&new_json_path, &new_json_bytes)
            .context("写入版本清单失败")?;
        json_written = true;

        if has_jar {
            std::fs::rename(
                new_dir.join(format!("{old_id}.jar")),
                new_dir.join(format!("{new_id}.jar")),
            )
            .context("重命名版本 jar 失败")?;
            jar_renamed = true;
        }
        for (from, to) in &icon_plan {
            if icon_shared {
                std::fs::copy(from, to).context("复制实例图标失败")?;
                icons_copied.push(to.clone());
            } else {
                std::fs::rename(from, to).context("重命名实例图标失败")?;
                icons_renamed.push((from.clone(), to.clone()));
            }
        }
        if rename_server {
            std::fs::rename(&old_server, &new_server).context("重命名服务端目录失败")?;
            server_renamed = true;
        }
        save_map(&new_map).context("写入实例元数据失败")?;
        map_saved = true;
        Ok(())
    })();

    if let Err(error) = outcome {
        if map_saved {
            let _ = save_map(&old_map);
        }
        if server_renamed {
            let _ = std::fs::rename(&new_server, &old_server);
        }
        for (from, to) in icons_renamed.iter().rev() {
            let _ = std::fs::rename(to, from);
        }
        for path in icons_copied.iter().rev() {
            let _ = std::fs::remove_file(path);
        }
        if jar_renamed {
            let _ = std::fs::rename(
                new_dir.join(format!("{new_id}.jar")),
                new_dir.join(format!("{old_id}.jar")),
            );
        }
        if json_renamed {
            let new_json_path = new_dir.join(format!("{new_id}.json"));
            let old_json_path = new_dir.join(format!("{old_id}.json"));
            // 先把新清单改回旧文件名保留文件本体，再把原始字节写回；
            // 即使写回失败，旧文件名下也仍有一份清单，不会直接丢文件
            if new_json_path.exists() {
                let _ = std::fs::rename(&new_json_path, &old_json_path);
            }
            let _ = crate::config::write_atomic(&old_json_path, &old_json_bytes);
        }
        if dir_moved {
            let _ = std::fs::rename(&new_dir, &old_dir);
        }
        return Err(error.context("重命名实例失败，已尝试回滚"));
    }

    migrate_instance_local_data(cfg, &old_id, &new_id, &old_mods_dir, &new_mods_dir);
    // 图标字段保持原样；info() 会按新 ID 重新查找图标文件
    info(cfg, &new_id)
}

/// 复制实例到新 ID：默认复制 mods / config 等内容，排除日志、崩溃报告、调试与 natives；
/// 存档是否复制由 `include_saves` 决定。复制结果强制独立目录，避免与原实例互相影响。
pub fn clone_instance(
    cfg: &Config,
    old_id: &str,
    new_id_raw: &str,
    include_saves: bool,
) -> Result<InstanceInfo> {
    let _mutate_guard = INSTANCE_MUTATE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let old_id = validate_existing_id(old_id)?;
    let new_id = validate_instance_id(new_id_raw)?;
    if new_id == old_id {
        bail!("新实例 ID 不能与原实例相同");
    }
    // 与改名一致：新 ID 不能在服务端目录 / 图标文件名上与已有实例有损映射冲突
    if let Some(other) = storage_conflict(cfg, &new_id, None) {
        bail!("新实例 ID 与「{other}」的服务端目录或图标文件名冲突，请换一个 ID");
    }
    let old_dir = install::resolve_version_dir(cfg, &old_id);
    let old_json = old_dir.join(format!("{old_id}.json"));
    if !old_json.is_file() {
        bail!("实例不存在：{old_id}");
    }
    let new_dir = install::resolve_version_dir(cfg, &new_id);
    if new_dir.exists() || install::is_installed(cfg, &new_id) {
        bail!("目标实例 ID 已存在：{new_id}");
    }
    let previous_meta = {
        let map = load_map();
        (
            map.get(&meta_key(cfg, &new_id)).cloned(),
            map.get(&new_id).cloned(),
        )
    };
    let old_meta = get(cfg, &old_id);
    let isolated = old_meta.isolated.unwrap_or(cfg.version_isolation);
    let old_json_bytes = std::fs::read(&old_json)
        .with_context(|| format!("读取版本清单失败：{}", old_json.display()))?;
    let new_json_bytes = rewrite_version_json(&old_json_bytes, &old_id, &new_id)?;

    let mut copied_icons: Vec<PathBuf> = Vec::new();
    let outcome = (|| -> Result<()> {
        std::fs::create_dir_all(&new_dir)?;
        if isolated {
            copy_dir_filtered(
                &old_dir,
                &new_dir,
                &["logs", "crash-reports", "debug", "natives"],
                include_saves,
            )?;
            let copied_json = new_dir.join(format!("{old_id}.json"));
            if copied_json.exists() {
                std::fs::remove_file(&copied_json)?;
            }
            crate::config::write_atomic(&new_dir.join(format!("{new_id}.json")), &new_json_bytes)?;
            let copied_jar = new_dir.join(format!("{old_id}.jar"));
            if copied_jar.is_file() {
                std::fs::rename(copied_jar, new_dir.join(format!("{new_id}.jar")))?;
            }
        } else {
            // 非隔离实例的内容在游戏根目录：复制共享内容到新实例目录，并标记为独立
            crate::config::write_atomic(&new_dir.join(format!("{new_id}.json")), &new_json_bytes)?;
            let old_jar = old_dir.join(format!("{old_id}.jar"));
            if old_jar.is_file() {
                std::fs::copy(&old_jar, new_dir.join(format!("{new_id}.jar")))?;
            }
            let root = cfg.game_root();
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let lower = name.to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "versions"
                            | "libraries"
                            | "assets"
                            | "logs"
                            | "crash-reports"
                            | "debug"
                            | "natives"
                            | "docl-servers"
                            | ".docl-pack.json"
                    ) || (!include_saves && lower == "saves")
                    {
                        continue;
                    }
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    if kind.is_symlink() {
                        continue;
                    }
                    let target = new_dir.join(entry.file_name());
                    if kind.is_dir() {
                        copy_dir_filtered(&entry.path(), &target, &[], true)?;
                    } else if kind.is_file() {
                        std::fs::copy(entry.path(), target)?;
                    }
                }
            }
        }

        // 复制自定义图标；目标图标文件已被占用时放弃，避免覆盖其它实例的图标
        let old_stem = icon_stem(&old_id);
        let new_stem = icon_stem(&new_id);
        if old_stem != new_stem {
            let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
            for (path, ext) in icon_files_for(&old_id) {
                let suffix = if ext.is_empty() {
                    new_stem.clone()
                } else {
                    format!("{new_stem}.{ext}")
                };
                let dest = icon_dir().join(suffix);
                if dest.exists() {
                    bail!("目标实例图标已存在：{}", dest.display());
                }
                plan.push((path, dest));
            }
            for (from, to) in plan {
                std::fs::create_dir_all(icon_dir())?;
                std::fs::copy(&from, &to)?;
                copied_icons.push(to);
            }
        }

        let mut meta = old_meta.clone();
        let base_name = old_meta
            .display_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| old_id.to_string());
        meta.display_name = Some(format!("{base_name} 副本"));
        meta.isolated = Some(true);
        // 副本是独立实例，不应再继承原实例“拥有”的父版本，否则删除副本可能误删父版本
        meta.owned_deps = None;
        let old_dir_text = old_dir.to_string_lossy().to_string();
        let new_dir_text = new_dir.to_string_lossy().to_string();
        if let Some(entries) = meta.extra_classpath.as_mut() {
            for entry in entries.iter_mut() {
                if let Some(rest) = entry.strip_prefix(&old_dir_text) {
                    if rest.is_empty()
                        || rest.starts_with('\\')
                        || rest.starts_with('/')
                    {
                        *entry = format!("{new_dir_text}{rest}");
                    }
                }
            }
        }
        save(cfg, &new_id, &meta)?;
        Ok(())
    })();

    if let Err(error) = outcome {
        let _ = std::fs::remove_dir_all(&new_dir);
        // 只回滚本次写入的元数据：目标 ID 若原本就有元数据（例如残留记录），恢复原值而不是删掉
        let mut map = load_map();
        match previous_meta.0 {
            Some(previous) => {
                map.insert(meta_key(cfg, &new_id), previous);
            }
            None => {
                map.remove(&meta_key(cfg, &new_id));
            }
        }
        match previous_meta.1 {
            Some(previous) => {
                map.insert(new_id.clone(), previous);
            }
            None => {
                map.remove(&new_id);
            }
        }
        let _ = save_map(&map);
        // 只清理本次复制出来的图标，不能按 new_id 整组删除，否则会误删原实例或其它实例共享的图标
        for path in copied_icons {
            let _ = std::fs::remove_file(path);
        }
        return Err(error.context("复制实例失败，已清理半成品"));
    }
    info(cfg, &new_id)
}

pub fn remove(cfg: &Config, version_id: &str) -> Result<()> {
    remove_meta_only(cfg, version_id)?;
    // 图标文件名按有损映射的 ID 存放：还有其它实例共用同一文件名时不能删，否则会误删别人的图标
    let icon = icon_stem(version_id);
    let shared = install::version_ids(cfg)
        .into_iter()
        .any(|other| other != version_id && icon_stem(&other) == icon);
    if !shared {
        remove_icon_images(version_id);
    }
    let _ = std::fs::remove_dir_all(config_backup_root(cfg, version_id));
    Ok(())
}

/// 只移除元数据条目，不动图标与备份；复制失败回滚时用，避免误删共享图标。
fn remove_meta_only(cfg: &Config, version_id: &str) -> Result<()> {
    let mut map = load_map();
    let mut changed = map.remove(&meta_key(cfg, version_id)).is_some();
    changed |= map.remove(version_id).is_some();
    if changed {
        save_map(&map)?;
    }
    Ok(())
}

/* ---------- 自定义图标 ---------- */

fn icon_dir() -> PathBuf {
    config::data_dir().join("instance_icons")
}

fn icon_stem(version_id: &str) -> String {
    version_id
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(64)
        .collect()
}

/// 删除实例时要一起清理的父版本：只认显式记录，旧数据不做继承链推断。
/// 加载器版本现在会合并成自包含清单，本身没有父版本依赖。
pub fn owned_dependencies(version_id: &str, meta: &InstanceMeta) -> Vec<String> {
    meta.owned_deps
        .as_ref()
        .map(|owned| {
            owned
                .iter()
                .filter(|id| id.as_str() != version_id)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 用户主动安装某个原版时，把它从其他实例的合并依赖里摘出来：
/// 重新装原版意味着想要一个独立版本，不能再被隐藏或跟着加载器一起删。
pub fn release_owned(cfg: &Config, version_id: &str) -> Result<()> {
    let prefix = format!(
        "{}::",
        cfg.game_dir
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    );
    let mut map = load_map();
    let mut changed = false;
    for (key, meta) in map.iter_mut() {
        if !key.starts_with(&prefix) {
            continue;
        }
        let Some(owned) = meta.owned_deps.as_mut() else {
            continue;
        };
        let before = owned.len();
        owned.retain(|id| id != version_id);
        changed |= owned.len() != before;
    }
    if changed {
        save_map(&map)?;
    }
    Ok(())
}

fn remove_icon_images(version_id: &str) {
    let stem = icon_stem(version_id);
    let Ok(entries) = std::fs::read_dir(icon_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_stem()
            .map(|value| value.to_string_lossy() == stem)
            .unwrap_or(false)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 只改图标字段，避免前端为了换图标重传整份设置
pub fn set_icon(cfg: &Config, version_id: &str, icon: &str) -> Result<()> {
    let mut meta = get(cfg, version_id);
    meta.icon = icon.to_string();
    save(cfg, version_id, &meta)
}

const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;

/// 按文件头识别图片格式，不信任扩展名：整合包里常见的 icon.png
/// 可能是别的格式，甚至是坏的占位文件。
fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.starts_with(b"BM") {
        return Some("bmp");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// 直接写入图标字节并标记为自定义图标；内容不是图片时拒绝。
pub fn set_icon_bytes(cfg: &Config, version_id: &str, bytes: &[u8]) -> Result<String> {
    if bytes.len() > MAX_ICON_BYTES {
        bail!("图标文件过大（超过 2MB）");
    }
    let ext = image_extension(bytes).ok_or_else(|| anyhow!("图标不是有效的图片文件"))?;
    std::fs::create_dir_all(icon_dir())?;
    remove_icon_images(version_id);
    let dest = icon_dir().join(format!("{}.{ext}", icon_stem(version_id)));
    crate::config::write_atomic(&dest, bytes)?;
    set_icon(cfg, version_id, "custom")?;
    Ok("custom".into())
}

/// 把用户选的图片复制进数据目录并标记为自定义图标
pub fn set_icon_image(cfg: &Config, version_id: &str, source: &str) -> Result<String> {
    let src = Path::new(source);
    let meta = std::fs::metadata(src)
        .with_context(|| format!("读取图标失败：{}", src.display()))?;
    if !meta.is_file() {
        bail!("图标不是文件：{}", src.display());
    }
    if meta.len() > MAX_ICON_BYTES as u64 {
        bail!("图标文件过大（超过 2MB）");
    }
    let bytes = std::fs::read(src)
        .with_context(|| format!("读取图标失败：{}", src.display()))?;
    set_icon_bytes(cfg, version_id, &bytes)
}

/// PCL 实例的 `PCL/Setup.ini` 会记录自定义图标路径（如 `Logo:PCL\Logo.png`）。
/// 只接受实例目录内的相对路径，防止通过 `..` 或绝对路径读取目录外文件。
fn pcl_custom_logo(dir: &Path) -> Option<PathBuf> {
    let setup = dir.join("PCL").join("Setup.ini");
    let text = std::fs::read_to_string(&setup).ok()?;
    let mut custom = false;
    let mut logo: Option<String> = None;
    for line in text.lines() {
        let Some((key, value)) = line
            .split_once(':')
            .or_else(|| line.split_once('='))
        else {
            continue;
        };
        let key = key.trim().trim_start_matches('\u{feff}');
        let value = value.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("LogoCustom") {
            custom = value.eq_ignore_ascii_case("true") || value == "1";
        } else if key.eq_ignore_ascii_case("Logo") {
            logo = Some(value.to_string());
        }
    }
    if !custom {
        return None;
    }
    let raw = logo?;
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains(':')
    {
        return None;
    }
    let mut path = dir.to_path_buf();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        // Windows 会忽略路径组件末尾的空格与点（".. " 等价于 ".."），
        // 必须先剥掉再判断，避免绕过实例目录限制读到外部文件
        let trimmed = part.trim_end_matches([' ', '.']);
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            return None;
        }
        path.push(part);
    }
    path.is_file().then_some(path)
}

/// 从实例目录里找整合包 / Prism / PCL 自带的图标并设为自定义图标。
/// 优先 PCL 明确配置的自定义图标（`PCL/Setup.ini` 的 `LogoCustom` + `Logo`），
/// 其次是常规整合包图标文件名，避免把 mods 里的随机图片当成实例图标。
pub fn apply_local_icon(cfg: &Config, version_id: &str, dir: &Path) -> bool {
    const NAMES: [&str; 7] = [
        "icon.png",
        "icon.jpg",
        "icon.jpeg",
        "pack.png",
        "logo.png",
        "modpack.png",
        "instance-icon.png",
    ];
    if let Some(path) = pcl_custom_logo(dir) {
        if set_icon_image(cfg, version_id, &path.to_string_lossy()).is_ok() {
            return true;
        }
    }
    for name in NAMES {
        let path = dir.join(name);
        if path.is_file()
            && set_icon_image(cfg, version_id, &path.to_string_lossy()).is_ok()
        {
            return true;
        }
    }
    // 没有 Setup.ini 时也兼容 PCL 默认的 PCL/Logo.png
    let pcl_logo = dir.join("PCL").join("Logo.png");
    if pcl_logo.is_file()
        && set_icon_image(cfg, version_id, &pcl_logo.to_string_lossy()).is_ok()
    {
        return true;
    }
    false
}

/// 返回自定义图标的 data URL，前端直接放进 img
pub fn icon_image(cfg: &Config, version_id: &str) -> Option<String> {
    if get(cfg, version_id).icon != "custom" {
        return None;
    }
    let stem = icon_stem(version_id);
    let entries = std::fs::read_dir(icon_dir()).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_stem()
            .map(|value| value.to_string_lossy() == stem)
            .unwrap_or(false)
        {
            let bytes = std::fs::read(&path).ok()?;
            let mime = match path
                .extension()
                .map(|value| value.to_string_lossy().to_lowercase())
                .as_deref()
            {
                Some("png") => "image/png",
                Some("webp") => "image/webp",
                Some("gif") => "image/gif",
                Some("bmp") => "image/bmp",
                _ => "image/jpeg",
            };
            return Some(format!(
                "data:{mime};base64,{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes)
            ));
        }
    }
    None
}

/// 只返回当前游戏目录下的版本元数据，前端按版本 ID 取用。
pub fn all(cfg: &Config) -> HashMap<String, InstanceMeta> {
    let prefix = format!(
        "{}::",
        cfg.game_dir
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    );
    let mut result = HashMap::new();
    for (key, meta) in load_map() {
        if let Some(version_id) = key.strip_prefix(&prefix) {
            result.insert(version_id.to_string(), meta);
        } else if !key.contains("::") {
            // 旧格式数据直接按 ID 兼容
            result.insert(key, meta);
        }
    }
    result
}

/// 把版本级覆盖项叠到全局配置上，供启动时使用。
pub fn apply(cfg: &Config, version_id: &str) -> Config {
    let mut meta = get(cfg, version_id);
    // 旧版 Prism 导入把重复的 --add-opens 标志去重掉了，这里在叠配置前补回；
    // 否则后面的 -cp 会被当成游戏参数，RfbSystemClassLoader 加载失败。
    // 只在内存里修：apply() 会被「只读」的启动自检和崩溃分析调用，
    // 而且 split_args 会折叠空白 / 吞掉未配对的引号，写回等于静默改用户设置。
    if let Some(args) = meta.java_args.as_deref() {
        let normalized = crate::launch::normalized_java_args(args);
        if normalized != args {
            meta.java_args = Some(normalized);
        }
    }
    let mut merged = cfg.clone();
    if let Some(memory) = meta.memory_mb {
        merged.memory_mb = memory.max(512);
        merged.memory_auto = false;
    }
    if let Some(mode) = meta.memory_mode.filter(|mode| !mode.trim().is_empty()) {
        merged.memory_mode = mode;
    }
    if let Some(path) = meta.java_path.filter(|path| !path.trim().is_empty()) {
        merged.java_path = Some(path);
    }
    if let Some(args) = meta.java_args {
        merged.java_args = args;
    }
    if let Some(extra) = meta.extra_classpath {
        for path in extra {
            if !merged.extra_classpath.contains(&path) {
                merged.extra_classpath.push(path);
            }
        }
    }
    if let Some(args) = meta.game_args {
        merged.game_args = args;
    }
    if let Some(command) = meta.pre_launch {
        merged.pre_launch = command;
    }
    if let Some(value) = meta.disable_launch_wrapper {
        merged.disable_launch_wrapper = value;
    }
    if let Some(value) = meta.disable_lwjgl_unsafe {
        merged.disable_lwjgl_unsafe = value;
    }
    if let Some(value) = meta.prefer_gpu {
        merged.prefer_gpu = value;
    }
    if let Some(width) = meta.window_width.filter(|value| *value >= 320) {
        merged.window_width = width;
    }
    if let Some(height) = meta.window_height.filter(|value| *value >= 240) {
        merged.window_height = height;
    }
    if let Some(fullscreen) = meta.fullscreen {
        merged.fullscreen = fullscreen;
    }
    merged
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceFile {
    pub name: String,
    pub display_name: String,
    pub size: u64,
    pub modified: u64,
    pub enabled: bool,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct InstanceCounts {
    pub mods: u32,
    pub resourcepacks: u32,
    pub shaderpacks: u32,
    pub saves: u32,
    pub screenshots: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstancePaths {
    pub version: String,
    pub mods: String,
    pub resourcepacks: String,
    pub shaderpacks: String,
    pub saves: String,
    pub screenshots: String,
    pub datapacks: String,
    pub schematics: String,
    pub game_dir: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorldSummary {
    /// 存档文件夹名，前端拼成 datapacks:<folder> 作为内容分类
    pub folder: String,
    pub name: String,
    pub modified: u64,
    pub datapacks: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorldSeed {
    pub folder: String,
    pub name: String,
    /// 世界种子，读不到时为 None
    pub seed: Option<String>,
    /// level.dat 里记录的世界版本，例如 1.21.1
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceInfo {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub icon: String,
    pub category: String,
    pub favorite: bool,
    pub isolated: Option<bool>,
    pub game_version: String,
    pub loader: String,
    /// 加载器版本号，非标准加载器目录时为空
    pub loader_version: String,
    pub kind: String,
    pub java_major: u32,
    pub path: String,
    pub installed_at: u64,
    pub memory_mb: Option<u32>,
    pub memory_mode: Option<String>,
    pub java_path: Option<String>,
    pub java_args: Option<String>,
    pub game_args: Option<String>,
    pub pre_launch: Option<String>,
    pub disable_launch_wrapper: Option<bool>,
    pub disable_lwjgl_unsafe: Option<bool>,
    pub prefer_gpu: Option<bool>,
    pub window_width: Option<u32>,
    pub window_height: Option<u32>,
    pub fullscreen: Option<bool>,
    pub counts: InstanceCounts,
}

/// 前端与下载源对同一分类的叫法并不统一（例如 Modrinth 用 shaders，目录叫 shaderpacks），
/// 这里统一收口，避免「未知的内容分类」把安装流程中断。
fn content_subdir(kind: &str) -> Result<&'static str> {
    match kind {
        "mods" | "mod" => Ok("mods"),
        "resourcepacks" | "resourcepack" | "texturepacks" => Ok("resourcepacks"),
        "shaderpacks" | "shaders" | "shader" => Ok("shaderpacks"),
        "saves" | "worlds" | "world" => Ok("saves"),
        "screenshots" | "screenshot" => Ok("screenshots"),
        "schematics" | "projection" | "litematica" => Ok("schematics"),
        _ => bail!("未知的内容分类：{kind}"),
    }
}

pub fn content_dir(cfg: &Config, version_id: &str, kind: &str) -> Result<PathBuf> {
    // 数据包属于单个存档世界：datapacks:<folder>，不带后缀时取最近游玩的世界
    if kind == "datapacks" {
        return datapack_dir(cfg, version_id, None);
    }
    if let Some(world) = kind.strip_prefix("datapacks:") {
        return datapack_dir(cfg, version_id, Some(world));
    }
    let dir = game_dir(cfg, version_id).join(content_subdir(kind)?);
    // 实例目录是懒创建的：首次安装这类内容时目录还不存在
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 实例实际使用的游戏目录，整合包可以通过元数据强制独立。
pub fn game_dir(cfg: &Config, version_id: &str) -> PathBuf {
    let isolated = get(cfg, version_id)
        .isolated
        .unwrap_or(cfg.version_isolation);
    if isolated {
        cfg.game_root().join("versions").join(version_id)
    } else {
        cfg.game_root()
    }
}

fn latest_world_dir(cfg: &Config, version_id: &str) -> Result<PathBuf> {
    worlds(cfg, version_id)
        .into_iter()
        .next()
        .map(|world| game_dir(cfg, version_id).join("saves").join(world.folder))
        .ok_or_else(|| anyhow::anyhow!("还没有存档，请先在游戏里创建一个世界"))
}

fn datapack_dir(cfg: &Config, version_id: &str, world: Option<&str>) -> Result<PathBuf> {
    let world_dir = match world.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => {
            let name = safe_name(name)?;
            let dir = game_dir(cfg, version_id).join("saves").join(name);
            if !dir.is_dir() {
                bail!("存档不存在：{name}");
            }
            dir
        }
        None => latest_world_dir(cfg, version_id)?,
    };
    let target = world_dir.join("datapacks");
    std::fs::create_dir_all(&target)?;
    Ok(target)
}

/// 实例下的全部存档世界，按最近游玩时间倒序。
pub fn worlds(cfg: &Config, version_id: &str) -> Vec<WorldSummary> {
    let saves = game_dir(cfg, version_id).join("saves");
    let Ok(entries) = std::fs::read_dir(&saves) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().to_string();
        if folder.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let mut name = folder.clone();
        if let Ok(text) = std::fs::read_to_string(path.join("levelname.txt")) {
            let trimmed = text.trim();
            if !trimmed.is_empty() && trimmed.chars().count() <= 64 {
                name = trimmed.to_string();
            }
        }
        list.push(WorldSummary {
            folder,
            name,
            modified: modified_secs(&path.join("level.dat")).max(modified_secs(&path)),
            datapacks: path.join("datapacks").to_string_lossy().to_string(),
        });
    }
    list.sort_by(|a, b| b.modified.cmp(&a.modified));
    list
}

/// 读取单个存档的种子与世界版本，用于种子地图预览。
pub fn world_seed(cfg: &Config, version_id: &str, folder: &str) -> Result<WorldSeed> {
    let name = safe_name(folder)?;
    let dir = game_dir(cfg, version_id).join("saves").join(name);
    if !dir.is_dir() {
        bail!("存档不存在：{name}");
    }
    let mut display = name.to_string();
    if let Ok(text) = std::fs::read_to_string(dir.join("levelname.txt")) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed.chars().count() <= 64 {
            display = trimmed.to_string();
        }
    }
    let raw = std::fs::read(dir.join("level.dat")).context("读取 level.dat 失败")?;
    let data = if raw.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(raw.as_slice());
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .context("解压 level.dat 失败")?;
        out
    } else {
        raw
    };
    let (seed, version) = parse_level_dat(&data).unwrap_or((None, None));
    Ok(WorldSeed {
        folder: name.to_string(),
        name: display,
        seed: seed.map(|value| value.to_string()),
        version,
    })
}

struct LevelInfo {
    seed: Option<i64>,
    version: Option<String>,
}

/// 只解析 level.dat 根复合标签里的 Data.Seed / Data.Version.Name。
fn parse_level_dat(data: &[u8]) -> Option<(Option<i64>, Option<String>)> {
    let mut pos = 0usize;
    if *data.get(pos)? != 10 {
        return None;
    }
    pos += 1;
    read_nbt_string(data, &mut pos)?;
    let mut info = LevelInfo {
        seed: None,
        version: None,
    };
    scan_compound(data, &mut pos, &mut info, "root")?;
    Some((info.seed, info.version))
}

fn scan_compound(data: &[u8], pos: &mut usize, info: &mut LevelInfo, scope: &str) -> Option<()> {
    loop {
        let tag = *data.get(*pos)?;
        *pos += 1;
        if tag == 0 {
            return Some(());
        }
        let name = read_nbt_string(data, pos)?;
        match tag {
            10 if scope == "root" && name == "Data" => scan_compound(data, pos, info, "data")?,
            10 if scope == "data" && name == "Version" => scan_compound(data, pos, info, "version")?,
            10 if scope == "data" && name == "WorldGenSettings" => {
                scan_compound(data, pos, info, "worldgen")?
            }
            4 if scope == "data" && (name == "Seed" || name == "RandomSeed") => {
                let value = read_i64(data, pos)?;
                if info.seed.is_none() || name == "Seed" {
                    info.seed = Some(value);
                }
            }
            4 if scope == "worldgen" && name == "seed" => {
                info.seed = Some(read_i64(data, pos)?);
            }
            8 if scope == "version" && name == "Name" => {
                info.version = Some(read_nbt_string(data, pos)?);
            }
            _ => skip_nbt_payload(data, pos, tag)?,
        }
    }
}

fn read_nbt_string(data: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_u16(data, pos)? as usize;
    let slice = data.get(*pos..*pos + len)?;
    *pos += len;
    Some(String::from_utf8_lossy(slice).to_string())
}

fn read_u16(data: &[u8], pos: &mut usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(*pos..*pos + 2)?.try_into().ok()?;
    *pos += 2;
    Some(u16::from_be_bytes(bytes))
}

fn read_i32(data: &[u8], pos: &mut usize) -> Option<i32> {
    let bytes: [u8; 4] = data.get(*pos..*pos + 4)?.try_into().ok()?;
    *pos += 4;
    Some(i32::from_be_bytes(bytes))
}

fn read_i64(data: &[u8], pos: &mut usize) -> Option<i64> {
    let bytes: [u8; 8] = data.get(*pos..*pos + 8)?.try_into().ok()?;
    *pos += 8;
    Some(i64::from_be_bytes(bytes))
}

fn skip_nbt_payload(data: &[u8], pos: &mut usize, tag: u8) -> Option<()> {
    match tag {
        1 => *pos += 1,
        2 => *pos += 2,
        3 => *pos += 4,
        4 => *pos += 8,
        5 => *pos += 4,
        6 => *pos += 8,
        7 => {
            let len = read_i32(data, pos)?.max(0) as usize;
            *pos += len;
        }
        8 => {
            read_nbt_string(data, pos)?;
        }
        9 => {
            let element = *data.get(*pos)?;
            *pos += 1;
            let len = read_i32(data, pos)?.max(0);
            for _ in 0..len {
                skip_nbt_payload(data, pos, element)?;
            }
        }
        10 => loop {
            let inner = *data.get(*pos)?;
            *pos += 1;
            if inner == 0 {
                break;
            }
            read_nbt_string(data, pos)?;
            skip_nbt_payload(data, pos, inner)?;
        },
        11 => {
            let len = read_i32(data, pos)?.max(0) as usize;
            *pos += len * 4;
        }
        12 => {
            let len = read_i32(data, pos)?.max(0) as usize;
            *pos += len * 8;
        }
        _ => return None,
    }
    data.get(*pos..*pos).map(|_| ())
}

pub fn paths(cfg: &Config, version_id: &str) -> InstancePaths {
    let root = game_dir(cfg, version_id);
    for name in [
        "mods",
        "resourcepacks",
        "shaderpacks",
        "saves",
        "screenshots",
        "schematics",
    ] {
        let _ = std::fs::create_dir_all(root.join(name));
    }
    InstancePaths {
        version: install::resolve_version_dir(cfg, version_id)
            .to_string_lossy()
            .to_string(),
        mods: root.join("mods").to_string_lossy().to_string(),
        resourcepacks: root.join("resourcepacks").to_string_lossy().to_string(),
        shaderpacks: root.join("shaderpacks").to_string_lossy().to_string(),
        saves: root.join("saves").to_string_lossy().to_string(),
        screenshots: root.join("screenshots").to_string_lossy().to_string(),
        datapacks: latest_world_dir(cfg, version_id)
            .map(|world| world.join("datapacks").to_string_lossy().to_string())
            .unwrap_or_default(),
        schematics: root.join("schematics").to_string_lossy().to_string(),
        game_dir: root.to_string_lossy().to_string(),
    }
}

fn modified_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let child = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => dir_size(&child),
                _ => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
            }
        })
        .sum()
}

fn expand_rgba(src: &[u8], channels: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() / channels * 4);
    for chunk in src.chunks_exact(channels) {
        match channels {
            1 => out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], 255]),
            2 => out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]),
            3 => out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]),
            _ => out.extend_from_slice(&chunk[..4]),
        }
    }
    out
}

/// 把 PNG 等比缩到最长边 max 以内，编码后转成 data URL；失败时返回 None。
fn png_thumb_data_url(path: &Path, max: u32) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    png_thumb_bytes(&bytes, max)
}

fn png_thumb_bytes(bytes: &[u8], max: u32) -> Option<String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    // 16 位图标不剥成 8 位的话，下面按每像素 4 字节展开会整张错位
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    // 先限制尺寸再分配解码缓冲，避免超大图标直接吃光内存
    let (raw_width, raw_height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if raw_width == 0
        || raw_height == 0
        || raw_width > 8192
        || raw_height > 8192
        || (raw_width as u64) * (raw_height as u64) > 16_777_216
    {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (width, height) = (info.width, info.height);
    if width == 0 || height == 0 {
        return None;
    }
    let used = info.buffer_size();
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..used].to_vec(),
        png::ColorType::Rgb => expand_rgba(&buf[..used], 3),
        png::ColorType::Grayscale => expand_rgba(&buf[..used], 1),
        png::ColorType::GrayscaleAlpha => expand_rgba(&buf[..used], 2),
        png::ColorType::Indexed => return None,
    };

    let (tw, th) = if width <= max && height <= max {
        (width, height)
    } else {
        let scale = max as f64 / width.max(height) as f64;
        (
            ((width as f64 * scale).round() as u32).max(1),
            ((height as f64 * scale).round() as u32).max(1),
        )
    };

    let pixels = if tw == width && th == height {
        rgba
    } else {
        let mut out = vec![0u8; (tw * th * 4) as usize];
        for y in 0..th {
            let sy0 = (y as u64 * height as u64 / th as u64) as u32;
            let sy1 = (((y + 1) as u64 * height as u64 / th as u64) as u32).max(sy0 + 1).min(height);
            for x in 0..tw {
                let sx0 = (x as u64 * width as u64 / tw as u64) as u32;
                let sx1 = (((x + 1) as u64 * width as u64 / tw as u64) as u32).max(sx0 + 1).min(width);
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let i = ((sy * width + sx) * 4) as usize;
                        for c in 0..4 {
                            sum[c] += rgba[i + c] as u32;
                        }
                        count += 1;
                    }
                }
                let o = ((y * tw + x) * 4) as usize;
                let count = count.max(1);
                for c in 0..4 {
                    out[o + c] = (sum[c] / count) as u8;
                }
            }
        }
        out
    };

    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, tw, th);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&pixels).ok()?;
    }
    Some(crate::skins::to_data_url(&encoded, "image/png"))
}

pub fn list_files(cfg: &Config, version_id: &str, kind: &str) -> Result<Vec<InstanceFile>> {
    let dir = content_dir(cfg, version_id, kind)?;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if kind == "saves" && !is_dir {
            continue;
        }
        let enabled = !name.ends_with(".disabled");
        let mut display_name = name.trim_end_matches(".disabled").to_string();
        let mut size = if is_dir {
            0
        } else {
            std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0)
        };
        match kind {
            "saves" => {
                // 世界文件夹的 levelname.txt 才是玩家看到的存档名
                if let Ok(text) = std::fs::read_to_string(path.join("levelname.txt")) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() && trimmed.chars().count() <= 64 {
                        display_name = trimmed.to_string();
                    }
                }
                size = dir_size(&path);
            }
            _ => {}
        }
        files.push(InstanceFile {
            name,
            display_name,
            size,
            modified: modified_secs(&path),
            enabled,
            is_dir,
        });
    }
    files.sort_by(|a, b| b.enabled.cmp(&a.enabled).then(a.display_name.cmp(&b.display_name)));
    Ok(files)
}

/// 可编辑的文本后缀：贴图、声音等二进制文件不列出来，避免 config 树被资源文件淹没
const CONFIG_TEXT_EXT: &[&str] = &[
    "toml", "json", "json5", "cfg", "conf", "config", "properties", "txt", "yml", "yaml",
    "ini", "mcmeta", "snbt", "lang", "hjson", "xml", "csv", "tsv", "md",
];
/// 单个配置文件最多 2 MB，再大基本是数据文件，塞进编辑器只会卡死界面
const CONFIG_MAX_BYTES: u64 = 2 * 1024 * 1024;
const CONFIG_MAX_ENTRIES: usize = 3000;
const CONFIG_MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct ConfigEntry {
    /// 相对 config 目录的路径，统一用 `/`
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigText {
    pub content: String,
    /// "utf-8" 或 "gbk"：写回时按原编码保存
    pub encoding: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigBackup {
    pub name: String,
    pub size: u64,
    pub created: u64,
}

/// 每个配置文件最多保留 10 份历史版本
const CONFIG_BACKUP_LIMIT: usize = 10;

fn config_root(cfg: &Config, version_id: &str) -> Result<PathBuf> {
    let dir = game_dir(cfg, version_id).join("config");
    if !dir.is_dir() {
        bail!("这个实例还没有 config 目录，先启动一次游戏再来");
    }
    Ok(dir)
}

fn is_config_text(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| CONFIG_TEXT_EXT.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// 列出 config 目录下的文本文件（含子目录），限制深度与条数防止超大整合包卡死。
pub fn config_tree(cfg: &Config, version_id: &str) -> Result<Vec<ConfigEntry>> {
    fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<ConfigEntry>) {
        if depth > CONFIG_MAX_DEPTH || out.len() >= CONFIG_MAX_ENTRIES {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut items: Vec<_> = entries.flatten().collect();
        // 目录在前、文件在后，同级按名字排序
        items.sort_by_key(|entry| {
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            (!is_dir, entry.file_name())
        });
        for entry in items {
            if out.len() >= CONFIG_MAX_ENTRIES {
                return;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // 不跟随符号链接，避免把 config 之外的目录带进来
            if kind.is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_dir() {
                out.push(ConfigEntry {
                    path: rel.clone(),
                    name,
                    is_dir: true,
                    size: 0,
                });
                walk(&entry.path(), &rel, depth + 1, out);
            } else if kind.is_file() && is_config_text(&name) {
                let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                out.push(ConfigEntry {
                    path: rel,
                    name,
                    is_dir: false,
                    size,
                });
            }
        }
    }

    let root = config_root(cfg, version_id)?;
    let mut out = Vec::new();
    walk(&root, "", 0, &mut out);
    Ok(out)
}

/// 把前端传来的相对路径解析成 config 目录内的真实文件，拒绝越界与目录。
fn config_file(cfg: &Config, version_id: &str, rel: &str) -> Result<PathBuf> {
    let root = config_root(cfg, version_id)?;
    let rel_path = Path::new(rel);
    if rel.trim().is_empty() || rel_path.is_absolute() {
        bail!("无效的文件路径");
    }
    if rel_path
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        bail!("无效的文件路径");
    }
    let root = std::fs::canonicalize(&root).context("config 目录不可访问")?;
    let path = std::fs::canonicalize(root.join(rel_path)).context("文件不存在")?;
    if !path.starts_with(&root) {
        bail!("文件不在 config 目录内");
    }
    if !path.is_file() {
        bail!("不是可编辑的文件");
    }
    Ok(path)
}

/// 老配置常用系统 ANSI 代码页（简体中文下即 GBK）保存，UTF-8 解不开时用它兜底。
#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    unsafe {
        let len = MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            len,
        );
        if written <= 0 {
            return None;
        }
        String::from_utf16(&buf[..written as usize]).ok()
    }
}

#[cfg(not(windows))]
fn decode_ansi(_bytes: &[u8]) -> Option<String> {
    None
}

#[cfg(windows)]
fn encode_ansi(text: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, CP_ACP};
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let len = WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let written = WideCharToMultiByte(
            CP_ACP,
            0,
            wide.as_ptr(),
            wide.len() as i32,
            buf.as_mut_ptr(),
            len,
            std::ptr::null(),
            std::ptr::null_mut(),
        );
        if written <= 0 {
            return None;
        }
        buf.truncate(written as usize);
        Some(buf)
    }
}

#[cfg(not(windows))]
fn encode_ansi(_text: &str) -> Option<Vec<u8>> {
    None
}

pub fn read_config_text(cfg: &Config, version_id: &str, rel: &str) -> Result<ConfigText> {
    let path = config_file(cfg, version_id, rel)?;
    let meta = std::fs::metadata(&path)?;
    if meta.len() > CONFIG_MAX_BYTES {
        bail!(
            "文件有 {:.1} MB，超过 2 MB 的配置不在启动器内编辑，请用外部编辑器打开",
            meta.len() as f64 / 1024.0 / 1024.0
        );
    }
    let mut bytes = std::fs::read(&path)?;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    let size = bytes.len() as u64;
    let (content, encoding) = match String::from_utf8(bytes.clone()) {
        Ok(text) => (text, "utf-8"),
        Err(_) => match decode_ansi(&bytes) {
            Some(text) => (text, "gbk"),
            None => bail!("这个文件不是可识别的文本编码，请用外部编辑器打开"),
        },
    };
    Ok(ConfigText {
        content,
        encoding: encoding.to_string(),
        size,
    })
}

/// 校验相对 config 目录的路径并返回规范化的相对 PathBuf，拒绝绝对路径与 `..`。
fn config_rel_path(_cfg: &Config, _version_id: &str, rel: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    if rel.trim().is_empty() || rel_path.is_absolute() {
        bail!("无效的文件路径");
    }
    let mut out = PathBuf::new();
    for part in rel_path.components() {
        match part {
            std::path::Component::Normal(value) => out.push(value),
            _ => bail!("无效的文件路径"),
        }
    }
    if out.as_os_str().is_empty() {
        bail!("无效的文件路径");
    }
    Ok(out)
}

/// 备份目录键：实例 ID + 游戏目录短哈希 + ID 哈希，避免多游戏目录下同名版本
/// 以及 `a.b` / `a_b` 这类被 icon_stem 归一化成同一前缀的实例串扰。
fn config_backup_root(cfg: &Config, version_id: &str) -> PathBuf {
    let dir_text = cfg.game_root().to_string_lossy().to_ascii_lowercase();
    let hash = format!("{:x}", Sha1::digest(dir_text.as_bytes()));
    let id_hash = format!("{:x}", Sha1::digest(version_id.as_bytes()));
    config::data_dir()
        .join("backups")
        .join("config")
        .join(format!(
            "{}-{}-{}",
            icon_stem(version_id),
            &hash[..8],
            &id_hash[..8]
        ))
}

fn config_backup_dir(cfg: &Config, version_id: &str, rel_path: &Path) -> PathBuf {
    config_backup_root(cfg, version_id).join(rel_path)
}

fn config_backup_sort_key(name: &str) -> (u128, u32) {
    let stem = name.strip_suffix(".bak").unwrap_or(name);
    match stem.split_once('-') {
        Some((stamp, counter)) => (
            stamp.parse::<u128>().unwrap_or(0),
            counter.parse::<u32>().unwrap_or(0),
        ),
        None => (stem.parse::<u128>().unwrap_or(0), 0),
    }
}

fn cleanup_empty_dirs(start: &Path, stop: &Path) {
    let mut current = Some(start);
    while let Some(dir) = current {
        if dir == stop || !dir.starts_with(stop) {
            break;
        }
        if std::fs::remove_dir(dir).is_ok() {
            current = dir.parent();
        } else {
            break;
        }
    }
}

fn prune_config_backups(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().to_string();
            name.ends_with(".bak").then_some((name, path))
        })
        .collect();
    if files.len() <= CONFIG_BACKUP_LIMIT {
        return;
    }
    // 按「毫秒时间戳 + 同毫秒序号」排序，保留最新的 10 份
    files.sort_by_key(|(name, _)| config_backup_sort_key(name));
    let remove_count = files.len() - CONFIG_BACKUP_LIMIT;
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

/// 写入前把原文件字节备份到数据目录，保留原编码。
fn create_config_backup(
    cfg: &Config,
    version_id: &str,
    rel_path: &Path,
    source: &Path,
) -> Result<()> {
    let dir = config_backup_dir(cfg, version_id, rel_path);
    std::fs::create_dir_all(&dir).context("创建配置备份目录失败")?;
    let bytes = match std::fs::read(source) {
        Ok(bytes) => bytes,
        Err(error) => {
            cleanup_empty_dirs(&dir, &config_backup_root(cfg, version_id));
            return Err(error).with_context(|| format!("读取配置备份源失败：{}", source.display()));
        }
    };
    // 同一毫秒内并发保存会算出相同的 stamp，用进程内序号保证备份文件名唯一
    static BACKUP_SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or(0);
    let mut counter = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed) as usize;
    let mut name = format!("{stamp}-{counter}.bak");
    while dir.join(&name).exists() {
        counter += 1;
        name = format!("{stamp}-{counter}.bak");
    }
    if let Err(error) = config::write_atomic(&dir.join(&name), &bytes) {
        cleanup_empty_dirs(&dir, &config_backup_root(cfg, version_id));
        return Err(error).context("写入配置备份失败");
    }
    prune_config_backups(&dir);
    Ok(())
}

fn safe_config_backup_name(raw: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty()
        || value == "."
        || value == ".."
        || !value.ends_with(".bak")
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        bail!("无效的备份文件名");
    }
    Ok(value.to_string())
}

/// 列出某个配置文件的历史备份，最新的在前。
pub fn config_backups(cfg: &Config, version_id: &str, rel: &str) -> Result<Vec<ConfigBackup>> {
    let version_id = validate_existing_id(version_id)?;
    let rel_path = config_rel_path(cfg, &version_id, rel)?;
    let dir = config_backup_dir(cfg, &version_id, &rel_path);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out: Vec<(String, ConfigBackup)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().to_string();
            if !name.ends_with(".bak") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let created = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            Some((
                name.clone(),
                ConfigBackup {
                    name,
                    size: meta.len(),
                    created,
                },
            ))
        })
        .collect();
    out.sort_by_key(|(name, _)| config_backup_sort_key(name));
    out.reverse();
    Ok(out.into_iter().map(|(_, backup)| backup).collect())
}

/// 还原配置备份：还原前先把当前文件再备份一份，写回时保持备份里的原始字节 / 编码。
pub fn config_restore_backup(
    cfg: &Config,
    version_id: &str,
    rel: &str,
    backup: &str,
) -> Result<ConfigText> {
    let version_id = validate_existing_id(version_id)?;
    let rel_path = config_rel_path(cfg, &version_id, rel)?;
    let backup_name = safe_config_backup_name(backup)?;
    let backup_path = config_backup_dir(cfg, &version_id, &rel_path).join(&backup_name);
    if !backup_path.is_file() {
        bail!("备份文件不存在：{backup_name}");
    }
    let root = config_root(cfg, &version_id)?;
    let root_canon = std::fs::canonicalize(&root).context("config 目录不可访问")?;
    let target = root_canon.join(&rel_path);
    if target.exists() {
        let real = config_file(cfg, &version_id, rel)?;
        create_config_backup(cfg, &version_id, &rel_path, &real)?;
        let bytes = std::fs::read(&backup_path).context("读取配置备份失败")?;
        config::write_atomic(&real, &bytes).context("还原配置备份失败")?;
    } else {
        let parent = target.parent().ok_or_else(|| anyhow!("无效的文件路径"))?;
        if !parent.exists() {
            std::fs::create_dir_all(parent).context("创建配置目录失败")?;
        }
        let parent_canon = std::fs::canonicalize(parent).context("文件所在目录不可访问")?;
        if !parent_canon.starts_with(&root_canon) {
            bail!("文件不在 config 目录内");
        }
        let bytes = std::fs::read(&backup_path).context("读取配置备份失败")?;
        config::write_atomic(&target, &bytes).context("还原配置备份失败")?;
    }
    read_config_text(cfg, &version_id, rel)
}

/// 删除单个配置历史备份。
pub fn config_delete_backup(
    cfg: &Config,
    version_id: &str,
    rel: &str,
    backup: &str,
) -> Result<()> {
    let version_id = validate_existing_id(version_id)?;
    let rel_path = config_rel_path(cfg, &version_id, rel)?;
    let backup_name = safe_config_backup_name(backup)?;
    let dir = config_backup_dir(cfg, &version_id, &rel_path);
    let path = dir.join(&backup_name);
    if !path.is_file() {
        bail!("备份文件不存在：{backup_name}");
    }
    std::fs::remove_file(&path).with_context(|| format!("删除备份失败：{backup_name}"))?;
    cleanup_empty_dirs(&dir, &config_backup_root(cfg, &version_id));
    Ok(())
}

pub fn write_config_text(
    cfg: &Config,
    version_id: &str,
    rel: &str,
    content: &str,
    encoding: &str,
) -> Result<()> {
    if content.len() as u64 > CONFIG_MAX_BYTES {
        bail!("内容超过 2 MB，无法在启动器内保存");
    }
    let path = config_file(cfg, version_id, rel)?;
    let rel_path = config_rel_path(cfg, version_id, rel)?;
    let bytes = if encoding.eq_ignore_ascii_case("gbk") {
        let encoded = encode_ansi(content).ok_or_else(|| anyhow!("按 GBK 编码保存失败"))?;
        // 往返校验：GBK 表示不了的字符会被静默替换成 '?'，这里宁可报错也不悄悄改坏配置
        if decode_ansi(&encoded).as_deref() != Some(content) {
            bail!("内容里有 GBK 无法表示的字符（例如 emoji），请改用 UTF-8 或删除这些字符");
        }
        encoded
    } else {
        content.as_bytes().to_vec()
    };
    if path.exists() {
        create_config_backup(cfg, version_id, &rel_path, &path)?;
    }
    config::write_atomic(&path, &bytes)
        .with_context(|| format!("写入失败：{}", path.display()))?;
    Ok(())
}

fn safe_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == ".." {
        bail!("无效的文件名");
    }
    Ok(name)
}

pub fn toggle_file(cfg: &Config, version_id: &str, kind: &str, name: &str) -> Result<()> {
    if !matches!(kind, "mods" | "resourcepacks" | "shaderpacks") {
        bail!("该分类不支持启用/禁用");
    }
    let name = safe_name(name)?;
    let dir = content_dir(cfg, version_id, kind)?;
    let path = dir.join(name);
    if !path.exists() {
        bail!("文件不存在：{name}");
    }
    let target = if name.ends_with(".disabled") {
        dir.join(name.trim_end_matches(".disabled"))
    } else {
        dir.join(format!("{name}.disabled"))
    };
    if target.exists() {
        bail!("目标文件已存在");
    }
    std::fs::rename(&path, &target).context("重命名失败，游戏可能正在运行")?;
    Ok(())
}

pub fn delete_file(cfg: &Config, version_id: &str, kind: &str, name: &str) -> Result<()> {
    let name = safe_name(name)?;
    let dir = content_dir(cfg, version_id, kind)?;
    let path = dir.join(name);
    if !path.exists() {
        bail!("文件不存在：{name}");
    }
    if path.is_dir() {
        std::fs::remove_dir_all(&path)?;
    } else {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

/// 按需生成缩略图：截图返回缩放后的 data URL，存档返回世界图标。
/// 从资源包 zip 里读取根目录 `pack.png` 生成缩略图，不把整个压缩包解压出来。
fn resourcepack_zip_thumb(path: &Path, max: u32) -> Option<String> {
    const MAX_PACK_PNG: u64 = 4 * 1024 * 1024;
    let mut archive = crate::ziputil::open(path).ok()?;
    let mut entry_name = "pack.png".to_string();
    if archive.by_name("pack.png").is_err() {
        let mut found: Option<String> = None;
        for index in 0..archive.len() {
            if let Ok(item) = archive.by_index(index) {
                if item.name().eq_ignore_ascii_case("pack.png") {
                    found = Some(item.name().to_string());
                    break;
                }
            }
        }
        entry_name = found?;
    }
    let entry = archive.by_name(&entry_name).ok()?;
    if entry.size() > MAX_PACK_PNG {
        return None;
    }
    // 声明大小可能被伪造，按上限截断读取并核对实际长度
    let mut bytes = Vec::with_capacity(entry.size().min(MAX_PACK_PNG) as usize);
    entry.take(MAX_PACK_PNG + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_PACK_PNG {
        return None;
    }
    png_thumb_bytes(&bytes, max)
}

pub fn thumb(cfg: &Config, version_id: &str, kind: &str, name: &str) -> Result<Option<String>> {
    let name = safe_name(name)?;
    let dir = content_dir(cfg, version_id, kind)?;
    let path = dir.join(name);
    if !path.exists() {
        return Ok(None);
    }
    Ok(match kind {
        "screenshots" => png_thumb_data_url(&path, 480),
        "saves" => png_thumb_data_url(&path.join("icon.png"), 128)
            .or_else(|| png_thumb_data_url(&path.join("level.png"), 128)),
        "resourcepacks" => {
            if path.is_dir() {
                png_thumb_data_url(&path.join("pack.png"), 256)
            } else if path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("zip"))
                .unwrap_or(false)
            {
                resourcepack_zip_thumb(&path, 256)
            } else {
                None
            }
        }
        _ => None,
    })
}

/// 用系统默认程序打开实例内容目录里的文件（截图查看用）。
pub fn open_content(cfg: &Config, version_id: &str, kind: &str, name: &str) -> Result<()> {
    let name = safe_name(name)?;
    let dir = content_dir(cfg, version_id, kind)?;
    let path = dir.join(name);
    if !path.exists() {
        bail!("文件不存在：{name}");
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(&path)
            .spawn()
            .context("打开文件失败")?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .context("打开文件失败")?;
        Ok(())
    }
}

fn unique_target(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let extension = path.extension().map(|value| value.to_string_lossy().to_string());
    for index in 1..1000 {
        let next = match &extension {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = dir.join(next);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(name)
}

fn copy_dir_all(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir_all(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

pub fn import_paths(
    cfg: &Config,
    version_id: &str,
    kind: &str,
    paths: &[String],
) -> Result<u32> {
    let dir = content_dir(cfg, version_id, kind)?;
    std::fs::create_dir_all(&dir)?;
    let mut count = 0;
    for raw in paths {
        let src = PathBuf::from(raw);
        if !src.exists() {
            continue;
        }
        let name = src
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let target = unique_target(&dir, &name);
        if src.is_dir() {
            copy_dir_all(&src, &target)?;
        } else {
            std::fs::copy(&src, &target)?;
        }
        count += 1;
    }
    Ok(count)
}

pub fn info(cfg: &Config, version_id: &str) -> Result<InstanceInfo> {
    let meta = get(cfg, version_id);
    let (game_version, loader) = install::instance_context(cfg, version_id)?;
    let merged = install::resolve_detail(cfg, version_id)?;
    let installed = install::list_installed(cfg);
    let entry = installed
        .iter()
        .find(|item| item.id == version_id)
        .ok_or_else(|| anyhow::anyhow!("版本未安装：{version_id}"))?;

    let counts = InstanceCounts {
        mods: list_files(cfg, version_id, "mods")
            .map(|list| list.len() as u32)
            .unwrap_or(0),
        resourcepacks: list_files(cfg, version_id, "resourcepacks")
            .map(|list| list.len() as u32)
            .unwrap_or(0),
        shaderpacks: list_files(cfg, version_id, "shaderpacks")
            .map(|list| list.len() as u32)
            .unwrap_or(0),
        saves: list_files(cfg, version_id, "saves")
            .map(|list| list.len() as u32)
            .unwrap_or(0),
        screenshots: list_files(cfg, version_id, "screenshots")
            .map(|list| list.len() as u32)
            .unwrap_or(0),
    };

    Ok(InstanceInfo {
        id: version_id.to_string(),
        display_name: meta
            .display_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| version_id.to_string()),
        description: meta.description.clone(),
        icon: if meta.icon.is_empty() {
            "auto".into()
        } else {
            meta.icon.clone()
        },
        category: if meta.category.is_empty() {
            "auto".into()
        } else {
            meta.category.clone()
        },
        favorite: meta.favorite,
        isolated: meta.isolated,
        game_version: game_version.clone(),
        loader: loader.clone(),
        loader_version: install::loader_version_from_detail(&merged.detail, &loader, &game_version)
            .or_else(|| install::loader_version_from_id(version_id, &loader, &game_version))
            .unwrap_or_default(),
        kind: merged.detail.kind.clone(),
        java_major: merged.detail.required_java(),
        path: install::resolve_version_dir(cfg, version_id)
            .to_string_lossy()
            .to_string(),
        installed_at: entry.last_modified,
        memory_mb: meta.memory_mb,
        memory_mode: meta.memory_mode,
        java_path: meta.java_path,
        java_args: meta.java_args,
        game_args: meta.game_args,
        pre_launch: meta.pre_launch,
        disable_launch_wrapper: meta.disable_launch_wrapper,
        disable_lwjgl_unsafe: meta.disable_lwjgl_unsafe,
        prefer_gpu: meta.prefer_gpu,
        window_width: meta.window_width,
        window_height: meta.window_height,
        fullscreen: meta.fullscreen,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(version_id: &str) -> Config {
        let root = std::env::temp_dir().join(format!(
            "docl-config-test-{}-{version_id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("versions").join(version_id).join("config")).unwrap();
        let cfg = Config {
            game_dir: root.to_string_lossy().to_string(),
            version_isolation: true,
            ..Default::default()
        };
        cfg
    }

    #[test]
    fn config_text_roundtrip_keeps_encoding() {
        let id = "cfg-roundtrip";
        let cfg = test_config(id);
        let root = Path::new(&cfg.game_dir).join("versions").join(id);
        std::fs::write(
            root.join("config").join("jei.toml"),
            "[general]\n# 中文注释\nmode = true\n",
        )
        .unwrap();

        let tree = config_tree(&cfg, id).unwrap();
        assert!(tree
            .iter()
            .any(|entry| entry.path == "jei.toml" && !entry.is_dir));

        let file = read_config_text(&cfg, id, "jei.toml").unwrap();
        assert_eq!(file.encoding, "utf-8");
        assert!(file.content.contains("中文注释"));

        let edited = "[general]\n# 改过的注释\nmode = false\n";
        write_config_text(&cfg, id, "jei.toml", edited, "utf-8").unwrap();
        assert_eq!(read_config_text(&cfg, id, "jei.toml").unwrap().content, edited);

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
        let _ = std::fs::remove_dir_all(config_backup_root(&cfg, id));
    }

    #[cfg(windows)]
    #[test]
    fn config_text_handles_gbk_files() {
        let id = "cfg-gbk";
        let cfg = test_config(id);
        let root = Path::new(&cfg.game_dir).join("versions").join(id);
        let raw = encode_ansi("# 中文注释\n").unwrap();
        std::fs::write(root.join("config").join("legacy.cfg"), raw).unwrap();

        let file = read_config_text(&cfg, id, "legacy.cfg").unwrap();
        assert_eq!(file.encoding, "gbk");
        assert!(file.content.contains("中文注释"));

        write_config_text(&cfg, id, "legacy.cfg", "# 改过的注释\n", "gbk").unwrap();
        let again = read_config_text(&cfg, id, "legacy.cfg").unwrap();
        assert_eq!(again.encoding, "gbk");
        assert!(again.content.contains("改过的注释"));

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
        let _ = std::fs::remove_dir_all(config_backup_root(&cfg, id));
    }

    #[test]
    fn config_text_rejects_paths_outside_config() {
        let id = "cfg-escape";
        let cfg = test_config(id);
        let root = Path::new(&cfg.game_dir).join("versions").join(id);
        std::fs::write(root.join("secret.txt"), "outside").unwrap();

        assert!(read_config_text(&cfg, id, "../secret.txt").is_err());
        assert!(write_config_text(&cfg, id, "../secret.txt", "x", "utf-8").is_err());
        assert!(read_config_text(&cfg, id, "C:/Windows/win.ini").is_err());

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    /// 16 位 PNG 图标要先剥成 8 位再展开，否则缩略图会整张错位或直接生成失败
    #[test]
    fn png_thumb_handles_16bit_image() {
        use base64::Engine;

        let dir = std::env::temp_dir().join(format!("docl-thumb-16bit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icon.png");

        let mut raw = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut raw, 2, 2);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            // 2×2 纯红（16 位大端）
            let mut data = Vec::new();
            for _ in 0..4 {
                data.extend_from_slice(&[0xff, 0xff, 0x00, 0x00, 0x00, 0x00]);
            }
            writer.write_image_data(&data).unwrap();
        }
        std::fs::write(&path, raw).unwrap();

        let url = png_thumb_data_url(&path, 32).expect("缩略图生成失败");
        let payload = url.split_once(',').map(|(_, rest)| rest).unwrap_or("");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(&buffer[0..4], &[255, 0, 0, 255]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 整合包同时带根目录 icon.png 和 PCL/Logo.png 时，优先使用 PCL 配置的图标
    #[test]
    fn prefers_pcl_custom_logo_over_root_icon() {
        use base64::Engine;

        let cfg = test_config("pcl-logo");
        let dir = Path::new(&cfg.game_dir).join("versions").join("pcl-logo");
        std::fs::create_dir_all(dir.join("PCL")).unwrap();
        let root_icon = b"\x89PNG\r\n\x1a\nroot-icon";
        let pcl_icon = b"\x89PNG\r\n\x1a\npcl-logo";
        std::fs::write(dir.join("icon.png"), root_icon).unwrap();
        std::fs::write(dir.join("PCL").join("Logo.png"), pcl_icon).unwrap();
        std::fs::write(
            dir.join("PCL").join("Setup.ini"),
            "LogoCustom:True\r\nLogo:PCL\\Logo.png\r\n",
        )
        .unwrap();

        assert!(super::apply_local_icon(&cfg, "pcl-logo", &dir));
        let image = super::icon_image(&cfg, "pcl-logo").unwrap();
        let payload = image.split_once(',').map(|(_, rest)| rest).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        assert_eq!(bytes, pcl_icon);

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    /// PCL 配置里的 Logo 路径不能越出实例目录，非法路径时回退到普通 icon.png
    #[test]
    fn rejects_pcl_logo_path_outside_instance() {
        use base64::Engine;

        let cfg = test_config("pcl-logo-escape");
        let root = Path::new(&cfg.game_dir);
        let dir = root.join("versions").join("pcl-logo-escape");
        std::fs::create_dir_all(dir.join("PCL")).unwrap();
        std::fs::write(root.join("outside.png"), b"\x89PNG\r\n\x1a\noutside").unwrap();
        let root_icon = b"\x89PNG\r\n\x1a\nroot-icon";
        std::fs::write(dir.join("icon.png"), root_icon).unwrap();
        std::fs::write(
            dir.join("PCL").join("Setup.ini"),
            "LogoCustom:True\r\nLogo:..\\..\\outside.png\r\n",
        )
        .unwrap();

        assert!(super::apply_local_icon(&cfg, "pcl-logo-escape", &dir));
        let image = super::icon_image(&cfg, "pcl-logo-escape").unwrap();
        let payload = image.split_once(',').map(|(_, rest)| rest).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        assert_eq!(bytes, root_icon);

        // Windows 会把 ".. " 当成 ".."：末尾空格 / 点不能绕过限制
        std::fs::write(
            dir.join("PCL").join("Setup.ini"),
            "LogoCustom:True\r\nLogo:.. \\..\\outside.png\r\n",
        )
        .unwrap();
        assert!(super::apply_local_icon(&cfg, "pcl-logo-escape", &dir));
        let image = super::icon_image(&cfg, "pcl-logo-escape").unwrap();
        let payload = image.split_once(',').map(|(_, rest)| rest).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .unwrap();
        assert_eq!(bytes, root_icon);

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    /// 图标格式按文件头判断，整合包里叫 icon.png 但内容不是 PNG 时不能直接信扩展名
    #[test]
    fn icon_format_is_detected_from_content() {
        assert_eq!(image_extension(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(image_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(image_extension(b"GIF89a...."), Some("gif"));
        assert_eq!(image_extension(b"BM123456"), Some("bmp"));
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(b"WEBP");
        assert_eq!(image_extension(&webp), Some("webp"));
        assert_eq!(image_extension(b"not an image"), None);
    }

    /// 删除时只清理显式记录的父版本；旧数据不按继承链推断，避免误删用户原版
    #[test]
    fn owned_dependencies_only_use_explicit_records() {
        let meta = InstanceMeta {
            owned_deps: Some(vec!["1.21-forge-51.0.0".into(), "1.21".into()]),
            ..Default::default()
        };
        assert_eq!(
            owned_dependencies("我的整合包", &meta),
            vec!["1.21-forge-51.0.0".to_string(), "1.21".to_string()]
        );

        // 旧数据没有记录：不推断、不清理
        assert!(owned_dependencies("1.21-forge-51.0.0", &InstanceMeta::default()).is_empty());

        // 自己不能算自己的依赖
        let meta = InstanceMeta {
            owned_deps: Some(vec!["我的整合包".into(), "1.21".into()]),
            ..Default::default()
        };
        assert_eq!(
            owned_dependencies("我的整合包", &meta),
            vec!["1.21".to_string()]
        );
    }

    /// 设置页只提交可编辑字段，保存时不能把导入记录的依赖清空
    #[test]
    fn settings_save_keeps_owned_deps() {
        let existing = InstanceMeta {
            owned_deps: Some(vec!["1.7.10-Forge10.13.4.1614-1.7.10".into(), "1.7.10".into()]),
            isolated: Some(true),
            ..Default::default()
        };
        let mut incoming = InstanceMeta {
            display_name: Some("GTNH 2.9.2".into()),
            ..Default::default()
        };
        preserve_managed(&mut incoming, &existing);
        assert_eq!(incoming.owned_deps, existing.owned_deps);
        assert_eq!(incoming.isolated, Some(true));
    }

    #[test]
    fn resourcepack_thumb_reads_pack_png_from_dir_and_zip() {
        use std::io::Write as _;
        fn tiny_png() -> Vec<u8> {
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().unwrap();
                writer
                    .write_image_data(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255])
                    .unwrap();
            }
            bytes
        }
        let id = "rp-thumb";
        let cfg = test_config(id);
        let root = Path::new(&cfg.game_dir).join("versions").join(id);
        let packs = root.join("resourcepacks");
        std::fs::create_dir_all(packs.join("MyPack")).unwrap();
        std::fs::write(packs.join("MyPack").join("pack.png"), tiny_png()).unwrap();
        let zip_path = packs.join("ZipPack.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("pack.png", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&tiny_png()).unwrap();
            zip.finish().unwrap();
        }
        assert!(thumb(&cfg, id, "resourcepacks", "MyPack")
            .unwrap()
            .unwrap_or_default()
            .starts_with("data:image/png;base64,"));
        assert!(thumb(&cfg, id, "resourcepacks", "ZipPack.zip")
            .unwrap()
            .unwrap_or_default()
            .starts_with("data:image/png;base64,"));
        assert!(thumb(&cfg, id, "resourcepacks", "Missing").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    #[test]
    fn validates_instance_ids() {
        assert_eq!(validate_instance_id("  MyPack 1.20.1. ").unwrap(), "MyPack 1.20.1");
        assert_eq!(validate_instance_id("中文实例").unwrap(), "中文实例");
        assert!(validate_instance_id("").is_err());
        assert!(validate_instance_id(".").is_err());
        assert!(validate_instance_id("..").is_err());
        assert!(validate_instance_id("a/b").is_err());
        assert!(validate_instance_id("a:b").is_err());
        assert!(validate_instance_id("CON").is_err());
        assert!(validate_instance_id("com1").is_err());
        assert!(validate_instance_id(&"a".repeat(65)).is_err());
    }

    #[test]
    fn validates_existing_ids_against_traversal() {
        assert_eq!(validate_existing_id("1.20.1-Forge").unwrap(), "1.20.1-Forge");
        assert_eq!(validate_existing_id("中文实例").unwrap(), "中文实例");
        assert!(validate_existing_id("").is_err());
        assert!(validate_existing_id(".").is_err());
        assert!(validate_existing_id("..").is_err());
        assert!(validate_existing_id("../other").is_err());
        assert!(validate_existing_id("a/b").is_err());
        assert!(validate_existing_id("a\\b").is_err());
        assert!(validate_existing_id("a:b").is_err());
    }

    #[test]
    fn rewrites_version_json_id_and_jar() {
        let bytes = br#"{"id":"old","jar":"old","type":"release","mainClass":"a.B"}"#;
        let rewritten = rewrite_version_json(bytes, "old", "new").unwrap();
        let value: serde_json::Value = serde_json::from_slice(&rewritten).unwrap();
        assert_eq!(value["id"], "new");
        assert_eq!(value["jar"], "new");
        // jar 指向其他版本时保持不变
        let other = br#"{"id":"old","jar":"parent","type":"release"}"#;
        let value: serde_json::Value =
            serde_json::from_slice(&rewrite_version_json(other, "old", "new").unwrap()).unwrap();
        assert_eq!(value["id"], "new");
        assert_eq!(value["jar"], "parent");
    }

    #[test]
    fn copies_instance_dir_with_exclusions() {
        let root = std::env::temp_dir().join(format!("docl-clone-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        for dir in ["mods", "config", "logs", "crash-reports", "debug", "natives", "saves/w"] {
            std::fs::create_dir_all(src.join(dir)).unwrap();
        }
        std::fs::write(src.join("mods/a.jar"), b"mod").unwrap();
        std::fs::write(src.join("config/a.toml"), b"cfg").unwrap();
        std::fs::write(src.join("logs/latest.log"), b"log").unwrap();
        std::fs::write(src.join("crash-reports/crash.txt"), b"crash").unwrap();
        std::fs::write(src.join("debug/d.txt"), b"debug").unwrap();
        std::fs::write(src.join("natives/n.dll"), b"native").unwrap();
        std::fs::write(src.join("saves/w/level.dat"), b"world").unwrap();

        let dest = root.join("dest");
        copy_dir_filtered(
            &src,
            &dest,
            &["logs", "crash-reports", "debug", "natives"],
            false,
        )
        .unwrap();
        assert!(dest.join("mods/a.jar").is_file());
        assert!(dest.join("config/a.toml").is_file());
        assert!(!dest.join("logs").exists());
        assert!(!dest.join("crash-reports").exists());
        assert!(!dest.join("debug").exists());
        assert!(!dest.join("natives").exists());
        assert!(!dest.join("saves").exists());

        let with_saves = root.join("with-saves");
        copy_dir_filtered(
            &src,
            &with_saves,
            &["logs", "crash-reports", "debug", "natives"],
            true,
        )
        .unwrap();
        assert!(with_saves.join("saves/w/level.dat").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_versions_inheriting_target() {
        let root = std::env::temp_dir().join(format!("docl-ref-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = Config {
            game_dir: root.to_string_lossy().to_string(),
            version_isolation: true,
            ..Default::default()
        };
        for (id, parent) in [("parent", None), ("child", Some("parent")), ("other", None)] {
            let dir = root.join("versions").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let mut value = serde_json::json!({"id": id, "type": "release"});
            if let Some(parent) = parent {
                value["inheritsFrom"] = serde_json::Value::String(parent.to_string());
            }
            std::fs::write(
                dir.join(format!("{id}.json")),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(referencing_versions(&cfg, "parent"), vec!["child".to_string()]);
        assert!(referencing_versions(&cfg, "other").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn config_backup_roundtrip_and_restore() {
        let id = format!("cfg-backup-{}", std::process::id());
        let cfg = test_config(&id);
        let root = Path::new(&cfg.game_dir).join("versions").join(&id);
        std::fs::write(root.join("config").join("jei.toml"), "first").unwrap();
        write_config_text(&cfg, &id, "jei.toml", "second", "utf-8").unwrap();
        let backups = config_backups(&cfg, &id, "jei.toml").unwrap();
        assert_eq!(backups.len(), 1);
        let backup_path = config_backup_dir(&cfg, &id, &config_rel_path(&cfg, &id, "jei.toml").unwrap())
            .join(&backups[0].name);
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "first");

        // 还原会先把当前内容（second）也备份一份
        let restored = config_restore_backup(&cfg, &id, "jei.toml", &backups[0].name).unwrap();
        assert_eq!(restored.content, "first");
        assert_eq!(
            std::fs::read_to_string(root.join("config").join("jei.toml")).unwrap(),
            "first"
        );
        assert_eq!(config_backups(&cfg, &id, "jei.toml").unwrap().len(), 2);

        let latest = config_backups(&cfg, &id, "jei.toml").unwrap();
        config_delete_backup(&cfg, &id, "jei.toml", &latest[0].name).unwrap();
        assert_eq!(config_backups(&cfg, &id, "jei.toml").unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
        let _ = std::fs::remove_dir_all(config_backup_root(&cfg, &id));
    }

    #[test]
    fn prunes_config_backups_and_rejects_bad_names() {
        assert!(safe_config_backup_name("123.bak").is_ok());
        assert!(safe_config_backup_name("../x.bak").is_err());
        assert!(safe_config_backup_name("a/b.bak").is_err());
        assert!(safe_config_backup_name("note.txt").is_err());

        let dir = std::env::temp_dir().join(format!("docl-backup-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for index in 0..12 {
            std::fs::write(dir.join(format!("{index:013}.bak")), b"x").unwrap();
        }
        prune_config_backups(&dir);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), CONFIG_BACKUP_LIMIT);
        assert!(!names.contains(&format!("{:013}.bak", 0)));
        assert!(names.contains(&format!("{:013}.bak", 11)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_meta_migrates_keys_and_dependencies() {
        let cfg = Config {
            game_dir: r"D:\games\.minecraft".to_string(),
            ..Default::default()
        };
        let mut map = HashMap::new();
        map.insert(
            meta_key(&cfg, "old"),
            InstanceMeta {
                display_name: Some("旧实例".into()),
                owned_deps: Some(vec!["old".into(), "1.20.1".into()]),
                ..Default::default()
            },
        );
        map.insert(
            meta_key(&cfg, "other"),
            InstanceMeta {
                owned_deps: Some(vec!["old".into(), "keep".into()]),
                ..Default::default()
            },
        );
        rename_meta_map(&mut map, &cfg, "old", "new");
        assert!(!map.contains_key(&meta_key(&cfg, "old")));
        let renamed = map.get(&meta_key(&cfg, "new")).unwrap();
        assert_eq!(renamed.display_name.as_deref(), Some("旧实例"));
        assert_eq!(renamed.owned_deps, Some(vec!["1.20.1".to_string()]));
        let other = map.get(&meta_key(&cfg, "other")).unwrap();
        assert_eq!(other.owned_deps, Some(vec!["new".to_string(), "keep".to_string()]));
    }

    /// 服务端目录 / 图标文件名的有损映射冲突要能被识别，避免改名时搬走别的实例数据
    #[test]
    fn storage_conflict_detects_lossy_mapping() {
        let suffix = format!("{}-{}", std::process::id(), {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        });
        let spaced = format!("a b-{suffix}");
        let underscored = format!("a_b-{suffix}");
        let cfg = Config {
            game_dir: std::env::temp_dir()
                .join(format!("docl-storage-conflict-{suffix}"))
                .to_string_lossy()
                .to_string(),
            ..Default::default()
        };
        std::fs::create_dir_all(cfg.game_root().join("versions").join(&spaced)).unwrap();
        std::fs::create_dir_all(cfg.game_root().join("versions").join(&underscored)).unwrap();
        assert_eq!(
            storage_conflict(&cfg, &spaced, None),
            Some(underscored.clone())
        );
        // 改名为同一存储名的另一个 ID 时，忽略旧 ID 自身不算冲突
        assert_eq!(storage_conflict(&cfg, &spaced, Some(&underscored)), None);
        assert_eq!(
            storage_conflict(&cfg, &underscored, None),
            Some(spaced.clone())
        );
        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    /// 复制实例的新 ID 不能与已有实例在服务端目录 / 图标文件名上有损映射冲突
    #[test]
    fn clone_rejects_lossy_storage_conflict() {
        let suffix = format!("{}-{}", std::process::id(), {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        });
        let old_id = format!("clone-src-{suffix}");
        let new_id = format!("a b-{suffix}");
        let conflict_id = format!("a_b-{suffix}");
        let cfg = test_config(&old_id);
        let versions = Path::new(&cfg.game_dir).join("versions");
        std::fs::create_dir_all(versions.join(&conflict_id)).unwrap();
        let err = clone_instance(&cfg, &old_id, &new_id, false)
            .expect_err("与已有实例有损映射冲突时应拒绝复制");
        assert!(err.to_string().contains("冲突"), "{err}");
        assert!(!versions.join(&new_id).exists());
        let _ = std::fs::remove_dir_all(&cfg.game_dir);
    }

    /// 删除实例时，若还有其它实例共用同一有损映射的图标文件名，不能删掉图标
    #[test]
    fn remove_keeps_shared_icon_when_stem_collides() {
        let suffix = format!("{}-{}", std::process::id(), {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        });
        let spaced = format!("c d-{suffix}");
        let underscored = format!("c_d-{suffix}");
        let cfg = Config {
            game_dir: std::env::temp_dir()
                .join(format!("docl-shared-icon-{suffix}"))
                .to_string_lossy()
                .to_string(),
            ..Default::default()
        };
        let spaced_dir = cfg.game_root().join("versions").join(&spaced);
        let other_dir = cfg.game_root().join("versions").join(&underscored);
        std::fs::create_dir_all(&spaced_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::create_dir_all(icon_dir()).unwrap();
        let icon = icon_dir().join(format!("{}.png", icon_stem(&spaced)));
        assert_eq!(icon, icon_dir().join(format!("{}.png", icon_stem(&underscored))));
        std::fs::write(&icon, b"icon").unwrap();
        // 模拟删除实例目录后清理元数据与图标：另一个实例仍共用该图标文件
        let _ = std::fs::remove_dir_all(&spaced_dir);
        remove(&cfg, &spaced).unwrap();
        assert!(icon.exists(), "共用图标文件不能被误删");
        let _ = std::fs::remove_file(&icon);
        let _ = std::fs::remove_dir_all(&cfg.game_dir);
        let _ = remove_meta_only(&cfg, &spaced);
        let _ = remove_meta_only(&cfg, &underscored);
    }

    /// 复制实例遇到目标图标已存在时要报错回滚，且回滚不能删掉原有冲突图标或源图标
    #[test]
    fn clone_icon_conflict_rolls_back_without_deleting_existing_icons() {
        let suffix = format!("{}-{:x}", std::process::id(), {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        });
        let old_id = format!("docl-clone-src-{suffix}");
        let new_id = format!("docl-clone-dst-{suffix}");
        let cfg = test_config(&old_id);
        let root = Path::new(&cfg.game_dir).join("versions");
        let old_dir = root.join(&old_id);
        let version_json = serde_json::json!({"id": old_id, "type": "release"});
        std::fs::write(
            old_dir.join(format!("{old_id}.json")),
            serde_json::to_vec(&version_json).unwrap(),
        )
        .unwrap();
        std::fs::write(old_dir.join("marker.txt"), b"src").unwrap();

        // 源实例有图标；目标 ID 预置同名图标，模拟与其它实例共享图标目录时的冲突
        std::fs::create_dir_all(icon_dir()).unwrap();
        let old_icon = icon_dir().join(format!("{}.png", icon_stem(&old_id)));
        let new_icon = icon_dir().join(format!("{}.png", icon_stem(&new_id)));
        std::fs::write(&old_icon, b"old-icon").unwrap();
        std::fs::write(&new_icon, b"existing-icon").unwrap();
        let _ = std::fs::remove_dir_all(root.join(&new_id));
        let _ = remove_meta_only(&cfg, &new_id);

        let err = clone_instance(&cfg, &old_id, &new_id, false)
            .expect_err("目标图标已存在时复制应失败");
        let message = format!("{err:#}");
        assert!(message.contains("目标实例图标已存在"), "{message}");
        // 半成品目录与元数据都应回滚
        assert!(!root.join(&new_id).exists());
        assert!(get(&cfg, &new_id).display_name.is_none());
        // 关键的回归点：预置的目标图标与源图标都不能被回滚删掉
        assert_eq!(std::fs::read(&new_icon).unwrap(), b"existing-icon");
        assert_eq!(std::fs::read(&old_icon).unwrap(), b"old-icon");

        let _ = std::fs::remove_dir_all(&cfg.game_dir);
        let _ = std::fs::remove_file(&old_icon);
        let _ = std::fs::remove_file(&new_icon);
        let _ = remove_meta_only(&cfg, &new_id);
    }
}
