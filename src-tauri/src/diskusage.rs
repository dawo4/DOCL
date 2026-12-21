use crate::config::{self, Config};
use crate::install;
use crate::instance;
use serde::Serialize;
use std::path::Path;

/// 单个统计分类：key 用于前端识别，path 只在该目录确实存在时返回，供「打开目录」。
#[derive(Debug, Clone, Serialize)]
pub struct UsageBucket {
    pub key: String,
    pub label: String,
    pub bytes: u64,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceUsage {
    pub id: String,
    pub display_name: String,
    pub path: String,
    pub bytes: u64,
    pub buckets: Vec<UsageBucket>,
    /// 仅作为父版本存在，不在版本页默认展示
    pub dependency: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskUsage {
    pub game_dir: String,
    pub game_bytes: u64,
    pub instances: Vec<InstanceUsage>,
    pub shared: Vec<UsageBucket>,
    pub data_dir: String,
    pub data_bytes: u64,
    pub data_buckets: Vec<UsageBucket>,
    pub total: u64,
}

/// 实例（隔离目录）里按内容类型拆分的子目录。
const INSTANCE_KINDS: &[(&str, &str)] = &[
    ("mods", "Mod"),
    ("resourcepacks", "资源包"),
    ("shaderpacks", "光影"),
    ("saves", "存档"),
    ("schematics", "投影"),
    ("screenshots", "截图"),
    ("config", "配置"),
    ("logs", "日志"),
];

/// 服务端数据目录与根目录共享目录。
const SHARED_KINDS: &[(&str, &str)] = &[
    ("libraries", "依赖库"),
    ("assets", "游戏资源"),
    ("runtime", "运行时"),
    ("docl-servers", "本地服务端"),
];

/// 未开启版本隔离时，内容直接放在游戏根目录。
const ROOT_CONTENT_KINDS: &[(&str, &str)] = &[
    ("mods", "根目录 Mod"),
    ("resourcepacks", "根目录资源包"),
    ("shaderpacks", "根目录光影"),
    ("saves", "根目录存档"),
    ("schematics", "根目录投影"),
    ("screenshots", "根目录截图"),
    ("config", "根目录配置"),
];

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
                Ok(kind) if kind.is_file() => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
                // 符号链接 / 其它类型不跟随，避免把外部目录或环算进来
                _ => 0,
            }
        })
        .sum()
}

fn path_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        dir_size(path)
    } else if meta.is_file() {
        meta.len()
    } else {
        0
    }
}

fn bucket(key: &str, label: &str, bytes: u64, path: &Path) -> UsageBucket {
    UsageBucket {
        key: key.to_string(),
        label: label.to_string(),
        bytes,
        path: path.exists().then(|| path.to_string_lossy().to_string()),
    }
}

/// 比较目录是否指向同一位置；优先用规范路径，避免 `..`、短路径或大小写差异漏判。
fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    };
    normalize(a) == normalize(b)
}

/// 统计一个版本目录：内容分类按子目录名归并，其余（jar / json / natives 等）归到「版本文件」。
fn scan_instance_dir(dir: &Path, isolated: bool) -> (u64, Vec<UsageBucket>) {
    let mut buckets: Vec<UsageBucket> = Vec::new();
    let mut other: u64 = 0;
    let mut other_has_entries = false;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, buckets);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if name.starts_with('.') {
            other += path_size(&path);
            continue;
        }
        let known = INSTANCE_KINDS.iter().find(|(key, _)| *key == name);
        match known {
            Some((key, label)) => {
                let bytes = path_size(&path);
                if bytes > 0 || path.is_dir() {
                    buckets.push(bucket(key, label, bytes, &path));
                }
            }
            None => {
                other_has_entries = true;
                other += path_size(&path);
            }
        }
    }
    if other > 0 || other_has_entries {
        let label = if isolated { "版本文件与其它" } else { "版本文件" };
        buckets.push(bucket("version", label, other, dir));
    }
    buckets.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    let total = buckets.iter().map(|item| item.bytes).sum();
    (total, buckets)
}

fn known_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for (key, _) in INSTANCE_KINDS {
        names.push(key);
    }
    for (key, _) in SHARED_KINDS {
        names.push(key);
    }
    for (key, _) in ROOT_CONTENT_KINDS {
        names.push(key);
    }
    names
}

fn collect(cfg: &Config, data_dir: &Path) -> DiskUsage {
    let root = cfg.game_root();
    let versions_dir = root.join("versions");
    let metas = instance::all(cfg);
    let installed = install::list_installed(cfg);
    let dependency_of = |id: &str| {
        installed
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.dependency)
            .unwrap_or(false)
    };

    let mut instances: Vec<InstanceUsage> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&versions_dir) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if id.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = metas.get(&id).cloned().unwrap_or_default();
            let isolated = meta.isolated.unwrap_or(cfg.version_isolation);
            let (bytes, buckets) = scan_instance_dir(&path, isolated);
            instances.push(InstanceUsage {
                display_name: meta
                    .display_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| id.clone()),
                dependency: dependency_of(&id),
                id,
                path: path.to_string_lossy().to_string(),
                bytes,
                buckets,
            });
        }
    }
    instances.sort_by(|a, b| b.bytes.cmp(&a.bytes));

    let mut shared: Vec<UsageBucket> = Vec::new();
    for (key, label) in SHARED_KINDS.iter().chain(ROOT_CONTENT_KINDS.iter()) {
        let path = root.join(key);
        let bytes = path_size(&path);
        if bytes > 0 || path.exists() {
            shared.push(bucket(key, label, bytes, &path));
        }
    }
    // 根目录日志与崩溃报告
    let mut root_logs = 0u64;
    for name in ["logs", "crash-reports", "debug"] {
        root_logs += path_size(&root.join(name));
    }
    if root_logs > 0 {
        shared.push(bucket("root_logs", "根目录日志与崩溃报告", root_logs, &root.join("logs")));
    }
    // 其余顶层条目：单独合到「其他」，避免档案、整合包等文件在面板里消失
    let mut other = 0u64;
    if let Ok(entries) = std::fs::read_dir(&root) {
        let known = known_names();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "versions" || known.contains(&name.as_str()) {
                continue;
            }
            if matches!(name.as_str(), "logs" | "crash-reports" | "debug") {
                continue;
            }
            other += path_size(&entry.path());
        }
    }
    if other > 0 {
        shared.push(bucket("game_other", "游戏目录其他文件", other, &root));
    }
    shared.sort_by(|a, b| b.bytes.cmp(&a.bytes));

    let mut data_buckets: Vec<UsageBucket> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            // 便携版 data_dir 是 <exe>/data，game_dir 是 <exe>/data/.minecraft，
            // 游戏目录已计入 game_bytes，这里跳过，避免 total 重复统计。
            if same_path(&path, &root) {
                continue;
            }
            let bytes = path_size(&path);
            if bytes == 0 && !path.is_dir() {
                continue;
            }
            let label: String = match name.as_str() {
                "cache" => "启动器缓存".into(),
                "downloads" => "下载文件".into(),
                "tmp" | "temp" => "临时文件".into(),
                "installers" => "安装缓存".into(),
                "updates" => "更新包".into(),
                "runtime" => "启动器运行时".into(),
                "instance_icons" => "实例图标".into(),
                "backups" => "备份".into(),
                "logs" => "启动器日志".into(),
                "instances.json" => "实例元数据".into(),
                "config.json" => "配置文件".into(),
                "accounts.json" => "账号数据".into(),
                other => {
                    if other.is_empty() {
                        continue;
                    }
                    other.to_string()
                }
            };
            // 前端对桶路径统一调用 openFolder，单个文件桶返回其父目录
            let open_path = if path.is_file() {
                path.parent().map(|parent| parent.to_path_buf())
            } else {
                Some(path.clone())
            };
            data_buckets.push(UsageBucket {
                key: name,
                label,
                bytes,
                path: open_path.map(|item| item.to_string_lossy().to_string()),
            });
        }
    }
    data_buckets.sort_by(|a, b| b.bytes.cmp(&a.bytes));

    let game_bytes = instances.iter().map(|item| item.bytes).sum::<u64>()
        + shared.iter().map(|item| item.bytes).sum::<u64>();
    let data_bytes = data_buckets.iter().map(|item| item.bytes).sum::<u64>();
    DiskUsage {
        game_dir: root.to_string_lossy().to_string(),
        game_bytes,
        instances,
        shared,
        data_dir: data_dir.to_string_lossy().to_string(),
        data_bytes,
        data_buckets,
        total: game_bytes.saturating_add(data_bytes),
    }
}

/// 统计当前游戏目录与启动器数据目录的磁盘占用；同步遍历目录，调用方应放到阻塞线程。
pub fn scan(cfg: &Config) -> DiskUsage {
    collect(cfg, &config::data_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("docl-disk-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(path: &Path, bytes: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn breaks_down_isolated_instance_and_shared_dirs() {
        let root = temp_root("scan");
        let cfg_root = root.join("game");
        let data = root.join("data");
        // 隔离实例：mods / saves / 版本文件
        write(&cfg_root.join("versions/pack/mods/a.jar"), 100);
        write(&cfg_root.join("versions/pack/saves/world/level.dat"), 300);
        write(&cfg_root.join("versions/pack/pack.json"), 50);
        // 共享目录
        write(&cfg_root.join("libraries/lib.jar"), 200);
        write(&cfg_root.join("assets/indexes/1.json"), 40);
        write(&data.join("cache/tmp.bin"), 70);
        write(&data.join("downloads/a.zip"), 30);

        let mut cfg = Config::default();
        cfg.game_dir = cfg_root.to_string_lossy().to_string();
        cfg.version_isolation = true;

        let usage = collect(&cfg, &data);
        let pack = usage.instances.iter().find(|item| item.id == "pack").unwrap();
        assert_eq!(pack.bytes, 450);
        assert_eq!(pack.buckets.iter().map(|b| b.bytes).sum::<u64>(), 450);
        let mods = pack.buckets.iter().find(|item| item.key == "mods").unwrap();
        assert_eq!(mods.bytes, 100);
        let version = pack.buckets.iter().find(|item| item.key == "version").unwrap();
        assert_eq!(version.bytes, 50);
        assert_eq!(usage.game_bytes, 450 + 240);
        assert_eq!(usage.data_bytes, 100);
        assert_eq!(usage.total, 450 + 240 + 100);
        assert!(usage.shared.iter().any(|item| item.key == "libraries"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 便携版 data_dir 包含 game_dir（<exe>/data/.minecraft）时不能重复统计
    #[test]
    fn skips_game_dir_nested_inside_portable_data_dir() {
        let root = temp_root("portable");
        let data = root.join("data");
        let cfg_root = data.join(".minecraft");
        write(&cfg_root.join("versions/pack/pack.json"), 60);
        write(&cfg_root.join("libraries/lib.jar"), 40);
        write(&data.join("cache/tmp.bin"), 25);
        write(&data.join("config.json"), 10);

        let mut cfg = Config::default();
        cfg.game_dir = cfg_root.to_string_lossy().to_string();
        cfg.version_isolation = true;

        let usage = collect(&cfg, &data);
        assert_eq!(usage.game_bytes, 100);
        assert_eq!(usage.data_bytes, 35);
        assert_eq!(usage.total, 135);
        assert!(!usage.data_buckets.iter().any(|b| b.key == ".minecraft"));
        // 文件桶返回父目录，供「打开目录」使用
        let config_bucket = usage.data_buckets.iter().find(|b| b.key == "config.json").unwrap();
        assert_eq!(config_bucket.path.as_deref(), Some(data.to_string_lossy().as_ref()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn counts_root_content_without_isolation() {
        let root = temp_root("root");
        let cfg_root = root.join("game");
        let data = root.join("data");
        write(&cfg_root.join("versions/vanilla/vanilla.json"), 10);
        write(&cfg_root.join("mods/root.jar"), 100);
        write(&cfg_root.join("saves/w/level.dat"), 500);
        write(&cfg_root.join("options.txt"), 25);

        let mut cfg = Config::default();
        cfg.game_dir = cfg_root.to_string_lossy().to_string();
        cfg.version_isolation = false;

        let usage = collect(&cfg, &data);
        assert_eq!(usage.instances[0].bytes, 10);
        let mods = usage.shared.iter().find(|item| item.key == "mods").unwrap();
        assert_eq!(mods.bytes, 100);
        let other = usage.shared.iter().find(|item| item.key == "game_other").unwrap();
        assert_eq!(other.bytes, 25);
        assert_eq!(usage.game_bytes, 10 + 100 + 500 + 25);
        let _ = std::fs::remove_dir_all(&root);
    }
}
