//! Prism / MultiMC 实例导入。
//!
//! MMC 实例由 `mmc-pack.json` 的组件列表叠加 `patches/<uid>.json` 组成。
//! 导入时**不合并 patch**：Forge / NeoForge / Fabric / Quilt 只从组件读版本号，
//! 交给 DOCL 自己的安装器；Cleanroom 的 patch 只有包内自带时才走官方 installer。
//! 缺失的 patch 只用来识别加载器（组件 uid 已够用时不再联网）。

use crate::config::Config;
use crate::download::ProgressState;
use crate::install;
use crate::instance::{self, InstanceMeta};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::AppHandle;

/// `mmc-pack.json` / patch 这类小清单的大小上限
const META_LIMIT: u64 = 8 * 1024 * 1024;

/// Prism 的组件元数据；只在包内缺 patch 且 uid 认不出加载器时用来补一次识别
const PRISM_META: &str = "https://meta.prismlauncher.org/v1";

#[derive(Debug, Clone, Serialize)]
pub struct MmcComponentView {
    /// `mmc-pack.json` 里的 uid
    pub uid: String,
    pub version: String,
    /// 识别出的加载器名：vanilla / forge / neoforge / fabric / quilt / cleanroom / liteloader / 其他
    pub loader: String,
    /// 这份 patch 的来源：`bundle` 包内自带 / `missing` 需要联网获取
    pub source: String,
    /// 能不能由 DOCL 安装
    pub supported: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MmcPreview {
    pub name: String,
    pub game_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    pub components: Vec<MmcComponentView>,
    /// `.minecraft` 下的文件数（不含 libraries/ 与 versions/）
    pub file_count: u32,
    pub warnings: Vec<String>,
    pub suggested_id: String,
    /// `instance.cfg` 里的内存分配（MB）
    pub memory_mb: Option<u32>,
    pub java_path: Option<String>,
    /// 实例自带 Java 且参数可用时，`instance.cfg` 里的自定义 JVM 参数
    pub java_args: Option<String>,
    pub icon_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MmcImportOutcome {
    pub instance_id: String,
    pub display_name: String,
    pub installed_files: u32,
    pub warnings: Vec<String>,
}

/* ---------- 读取来源：压缩包或已解压目录 ---------- */

enum Source {
    Zip {
        path: PathBuf,
        prefix: String,
        names: Vec<String>,
    },
    Dir {
        root: PathBuf,
        names: Vec<String>,
    },
}

impl Source {
    fn open(raw: &str) -> Result<Self> {
        let path = PathBuf::from(raw.trim());
        if path.is_dir() {
            // 允许拖入「外层文件夹里只放了一个实例」的目录；多个实例时不猜，交给用户
            let root = instance_root(&path)
                .context("没有找到 mmc-pack.json，不像是 Prism / MultiMC 实例")?;
            let names = list_dir_files(&root)?;
            return Ok(Self::Dir { root, names });
        }
        let mut archive = crate::ziputil::open(&path)?;
        let mut names = Vec::new();
        for index in 0..archive.len() {
            if let Ok(entry) = archive.by_index(index) {
                if !entry.is_dir() {
                    names.push(entry.name().replace('\\', "/"));
                }
            }
        }
        let pack = names
            .iter()
            .find(|name| *name == "mmc-pack.json" || name.ends_with("/mmc-pack.json"))
            .context("没有找到 mmc-pack.json，不像是 Prism / MultiMC 实例")?;
        let prefix = pack[..pack.len() - "mmc-pack.json".len()].to_string();
        Ok(Self::Zip {
            path,
            prefix,
            names,
        })
    }

    fn prefix(&self) -> &str {
        match self {
            Self::Zip { prefix, .. } => prefix,
            Self::Dir { .. } => "",
        }
    }

    fn names(&self) -> &[String] {
        match self {
            Self::Zip { names, .. } => names,
            Self::Dir { names, .. } => names,
        }
    }

    /// 相对实例根的路径；压缩包条目统一去掉外层前缀
    fn relative<'a>(&self, name: &'a str) -> &'a str {
        name.strip_prefix(self.prefix()).unwrap_or(name)
    }

    fn read(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Zip { path, prefix, .. } => {
                let Ok(mut archive) = crate::ziputil::open(path) else {
                    return Ok(None);
                };
                let Ok(entry) = archive.by_name(&format!("{prefix}{rel}")) else {
                    return Ok(None);
                };
                if entry.size() > META_LIMIT {
                    return Ok(None);
                }
                let mut bytes = Vec::with_capacity(entry.size() as usize);
                entry.take(META_LIMIT + 1).read_to_end(&mut bytes)?;
                Ok(Some(bytes))
            }
            Self::Dir { root, .. } => {
                let Some(relative) = safe_relative(rel) else {
                    return Ok(None);
                };
                let target = root.join(relative);
                if !target.is_file() {
                    return Ok(None);
                }
                if std::fs::metadata(&target)?.len() > META_LIMIT {
                    return Ok(None);
                }
                Ok(Some(std::fs::read(target)?))
            }
        }
    }

    /// `.minecraft` 下实际会被拷贝的文件数：与拷贝阶段共用 `excluded`，
    /// 否则日志、截图这类不搬的文件会让预览数字偏大
    fn minecraft_file_count(&self) -> u32 {
        self.names()
            .iter()
            .filter(|name| {
                let relative = self.relative(name);
                let lower = relative.to_ascii_lowercase();
                let Some(rest) = relative.get(".minecraft/".len()..) else {
                    return false;
                };
                lower.starts_with(".minecraft/") && !excluded(rest)
            })
            .count() as u32
    }
}

/// 目录形态的实例根：优先自身；否则若恰好有一个直接子目录是实例，就用它。
/// 多个子实例时返回 None，避免猜错要导入哪一个。
pub fn instance_root(path: &Path) -> Option<PathBuf> {
    if path.join("mmc-pack.json").is_file() {
        return Some(path.to_path_buf());
    }
    let mut found: Option<PathBuf> = None;
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let child = entry.path();
        if !child.join("mmc-pack.json").is_file() {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(child);
    }
    found
}

fn list_dir_files(root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(root) {
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(out)
}

/* ---------- 预览 ---------- */

pub fn inspect(raw: &str) -> Result<MmcPreview> {
    let source = Source::open(raw)?;
    let pack_bytes = source
        .read("mmc-pack.json")?
        .context("读取 mmc-pack.json 失败")?;
    let pack: Value =
        serde_json::from_slice(&pack_bytes).context("mmc-pack.json 格式不正确")?;
    let components_json = pack
        .get("components")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut game_version = String::new();
    let mut components = Vec::new();
    for component in &components_json {
        let uid = component
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let version = component
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if uid == "net.minecraft" {
            game_version = version;
            continue;
        }
        if uid == "org.lwjgl" || uid == "org.lwjgl3" {
            continue;
        }
        if uid.is_empty() {
            continue;
        }
        let patch = if is_safe_uid(&uid) {
            source
                .read(&format!("patches/{uid}.json"))?
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        } else {
            None
        };
        let loader = match patch.as_ref() {
            Some(patch) => {
                let found = loader_from_patch(patch);
                if found != "vanilla" && found != "unknown" {
                    found
                } else {
                    loader_from_uid(&uid)
                }
            }
            None => loader_from_uid(&uid),
        };
        let source_kind = if patch.is_some() { "bundle" } else { "missing" };
        let supported = component_supported(&loader, source_kind);
        components.push(MmcComponentView {
            uid,
            version,
            loader,
            source: source_kind.into(),
            supported,
        });
    }
    if game_version.is_empty() {
        bail!("实例清单缺少 Minecraft 版本");
    }

    let (loader, loader_version) = primary_loader(&components);
    let mut warnings = Vec::new();
    let missing = components.iter().filter(|item| item.source == "missing").count();
    if missing > 0 {
        warnings.push(format!(
            "有 {missing} 个组件未随包提供补丁，将按组件声明的版本安装"
        ));
    }
    let unsupported: Vec<String> = components
        .iter()
        .filter(|item| !item.supported)
        .map(|item| install::loader_display_name(&item.loader))
        .collect();
    if !unsupported.is_empty() {
        warnings.push(format!(
            "该实例使用了 {}，启动器暂不支持，将只导入文件",
            dedup(unsupported).join("、")
        ));
    }

    let cfg_text = source
        .read("instance.cfg")?
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        .unwrap_or_default();
    let cfg = parse_instance_cfg(&cfg_text);
    let name = cfg
        .get("name")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback_name(raw));
    let memory_mb = cfg_value(&cfg, "MaxMemAlloc")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value > 0);
    let java_path = cfg_value(&cfg, "JavaPath")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .map(|path| path.to_string_lossy().to_string());
    let java_args = imported_java_args(&cfg, java_path.as_deref());
    let icon_key = cfg_value(&cfg, "iconKey");

    Ok(MmcPreview {
        suggested_id: slugify(&name),
        name,
        game_version,
        loader,
        loader_version,
        components,
        file_count: source.minecraft_file_count(),
        warnings,
        memory_mb,
        java_path,
        java_args,
        icon_key,
    })
}

/// 第一个已知加载器组件；没有加载器时算原版
fn primary_loader(components: &[MmcComponentView]) -> (String, Option<String>) {
    for component in components {
        if matches!(
            component.loader.as_str(),
            "forge" | "neoforge" | "fabric" | "quilt" | "cleanroom" | "liteloader"
        ) {
            return (component.loader.clone(), Some(component.version.clone()));
        }
    }
    ("vanilla".into(), None)
}

fn component_supported(loader: &str, source: &str) -> bool {
    match loader {
        "" | "vanilla" => true,
        "forge" | "neoforge" | "fabric" | "quilt" => true,
        "cleanroom" => source == "bundle",
        "liteloader" => true,
        _ => false,
    }
}

/// 从 patch 的主类与库坐标识别加载器
fn loader_from_patch(json: &Value) -> String {
    let main_class = json
        .get("mainClass")
        .or_else(|| json.get("+mainClass"))
        .and_then(Value::as_str);
    let libraries: Vec<String> = ["libraries", "+libraries"]
        .iter()
        .filter_map(|key| json.get(*key).and_then(Value::as_array))
        .flatten()
        .filter_map(|lib| lib.get("name").and_then(Value::as_str))
        .map(|name| name.to_ascii_lowercase())
        .collect();
    install::loader_of_profile(main_class, |prefix| {
        libraries.iter().any(|name| name.starts_with(prefix))
    })
}

/// 没有 patch 时按组件 uid 粗略映射；只用于预览与安装规划
fn loader_from_uid(uid: &str) -> String {
    match uid {
        "net.minecraftforge" => "forge".into(),
        "net.neoforged" => "neoforge".into(),
        "net.fabricmc.fabric-loader" => "fabric".into(),
        "org.quiltmc.quilt-loader" => "quilt".into(),
        "com.mumfrey.liteloader" => "liteloader".into(),
        other => {
            let head = other.rsplit('.').next().unwrap_or(other);
            let name: String = head
                .to_ascii_lowercase()
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect();
            if name.is_empty() {
                "unknown".into()
            } else {
                name
            }
        }
    }
}

/// patch 文件名来自 uid：只允许字母数字与 `.-_`，避免路径穿越
fn is_safe_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_'))
}

/// `instance.cfg` 是 INI：按 `=` 切、去空白，跳过分节与注释
pub fn parse_instance_cfg(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('[')
            || line.starts_with('#')
            || line.starts_with(';')
        {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    map
}

/// 键名大小写不敏感（不同导出工具写法不一致）
fn cfg_value(cfg: &HashMap<String, String>, key: &str) -> Option<String> {
    cfg.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.clone())
        .filter(|value| !value.trim().is_empty())
}

fn cfg_bool(cfg: &HashMap<String, String>, key: &str) -> bool {
    cfg_value(cfg, key)
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Prism 的自定义 JVM 参数：只有实例自带、且本机确实存在的 Java 才导入，
/// 避免换机后参数与自动选择的 Java 版本不匹配；同时去掉内存、natives、
/// 类路径参数，这些由启动器按自己的设置生成，重复会出现两个 -Xmx。
fn imported_java_args(cfg: &HashMap<String, String>, java_path: Option<&str>) -> Option<String> {
    if java_path.is_none() || !cfg_bool(cfg, "OverrideJavaArgs") {
        return None;
    }
    let raw = cfg_value(cfg, "JvmArgs")?;
    // Prism 可能把换行写成字面量 \n
    let text = raw.replace("\\n", " ").replace('\n', " ");
    if text.contains('{') || text.contains('$') {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    let mut skip_next = false;
    for token in text.split_whitespace() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("-xmx")
            || lower.starts_with("-xms")
            || lower.starts_with("-xmn")
            || lower.starts_with("-djava.library.path")
        {
            continue;
        }
        if lower == "-cp" || lower == "-classpath" || lower == "-jar" {
            skip_next = true;
            continue;
        }
        out.push(token.to_string());
    }
    (!out.is_empty()).then(|| out.join(" "))
}

fn fallback_name(raw: &str) -> String {
    let path = Path::new(raw.trim());
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|value| value.to_string_lossy().to_string())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Prism 实例".into())
}

fn dedup(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn slugify(value: &str) -> String {
    let mut out = String::new();
    // 版本目录只保留 ASCII：非中文区域的 Windows 上，Java 按 ACP 解码命令行，
    // 中文目录会变成 `?` 导致找不到核心；中文名保留在 display_name 里即可
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '/' || ch == '\\' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', '.']).to_string();
    if trimmed.is_empty() {
        "instance".into()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/* ---------- 导入 ---------- */

pub async fn import(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    source_path: &str,
    instance_id: Option<&str>,
    instance_name: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<MmcImportOutcome> {
    let path_owned = source_path.to_string();
    let preview = tokio::task::spawn_blocking(move || inspect(&path_owned))
        .await
        .context("读取实例信息失败")??;
    let display_name = instance_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| preview.name.clone());
    let base = instance_id
        .map(slugify)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| preview.suggested_id.clone());
    let instance_id = reserve_instance_id(cfg, &base)?;
    // 中途失败（含取消）时把本次创建的版本目录与元数据清掉
    let mut guard = InstanceGuard {
        cfg,
        id: instance_id.clone(),
        keep: false,
    };

    let mut warnings = Vec::new();
    // 导入前已存在的版本：安装加载器后按继承链差集算出哪些父版本是这次新建的，
    // 删除实例时才不会误删用户原本就有的原版 / 加载器
    let existing = install::version_ids(cfg);

    if !install::is_installed(cfg, &preview.game_version) {
        progress.set_message(format!("正在安装原版 {}…", preview.game_version));
        install::install_version(
            app,
            client,
            cfg,
            &preview.game_version,
            progress.clone(),
        )
        .await?;
    }

    // 依次安装组件；LiteLoader 与未知组件只提示不阻断
    let mut parent: Option<String> = None;
    for component in &preview.components {
        if progress.is_cancelled() {
            bail!("导入已取消");
        }
        // uid 认不出时，包内又没带 patch：去 Prism meta 补一次识别（失败就按 uid 兜底）
        let mut loader = component.loader.clone();
        if component.source == "missing" && !is_known_loader(&loader) {
            if let Some(found) =
                fetch_component_loader(client, &component.uid, &component.version).await
            {
                loader = found;
            }
        }
        let label = install::loader_display_name(&loader);
        match loader.as_str() {
            "vanilla" => continue,
            "liteloader" => {
                progress.set_message(format!("正在安装 {label} {}…", component.version));
                let requested = match component.version.trim() {
                    "" => None,
                    value => Some(value),
                };
                // 有 Forge 时叠在 Forge 上（FMLTweaker 在前），否则直接挂原版
                let base = parent.clone().unwrap_or_else(|| preview.game_version.clone());
                match install::install_liteloader(
                    app,
                    client,
                    cfg,
                    &preview.game_version,
                    &base,
                    requested,
                    progress.clone(),
                )
                .await
                {
                    Ok(installed) => parent = Some(installed.id),
                    Err(error) => {
                        if progress.is_cancelled() {
                            return Err(error);
                        }
                        let detail: String = error.to_string().chars().take(160).collect();
                        warnings.push(format!(
                            "{label} 安装失败（{detail}），已跳过，相关模组不会加载"
                        ));
                    }
                }
            }
            "forge" | "neoforge" | "fabric" | "quilt" => {
                progress.set_message(format!("正在安装 {label} {}…", component.version));
                let requested = match component.version.trim() {
                    "" => None,
                    value => Some(value),
                };
                match install::install_loader(
                    app,
                    client,
                    cfg,
                    &preview.game_version,
                    &loader,
                    requested,
                    progress.clone(),
                )
                .await
                {
                    Ok(installed) => parent = Some(installed.id),
                    Err(error) => {
                        // 加载器装不上不该让整个导入白跑：文件照常导入，只提示模组不会加载
                        if progress.is_cancelled() {
                            return Err(error);
                        }
                        let detail: String = error.to_string().chars().take(160).collect();
                        warnings.push(format!(
                            "{label} 安装失败（{detail}），已按原版导入，模组不会加载"
                        ));
                    }
                }
            }
            "cleanroom" => {
                if component.source != "bundle" {
                    warnings.push("Cleanroom 补丁没有随包提供，已跳过".into());
                    continue;
                }
                progress.set_message(format!("正在安装 {label} {}…", component.version));
                match crate::profile::install_cleanroom(
                    app,
                    client,
                    cfg,
                    &component.version,
                    progress.clone(),
                )
                .await
                {
                    Ok(installed) => parent = Some(installed.id),
                    Err(error) => {
                        if progress.is_cancelled() {
                            return Err(error);
                        }
                        let detail: String = error.to_string().chars().take(160).collect();
                        warnings.push(format!(
                            "{label} 安装失败（{detail}），已按原版导入，模组不会加载"
                        ));
                    }
                }
            }
            other => {
                warnings.push(format!(
                    "{} 暂不支持，已跳过",
                    install::loader_display_name(other)
                ));
            }
        }
    }

    let parent = parent.unwrap_or_else(|| preview.game_version.clone());
    write_instance_json(cfg, &instance_id, &parent)?;

    // 继承链差集 = 本次导入新建的父版本，删除实例时只清理这些
    let owned_deps = install::resolve_detail(cfg, &instance_id)
        .map(|merged| install::owned_parents(&merged.chain, &existing, &instance_id))
        .unwrap_or_default();

    let loader_label = install::loader_display_name(&preview.loader);
    instance::save(
        cfg,
        &instance_id,
        &InstanceMeta {
            display_name: Some(display_name.clone()),
            description: format!(
                "从 Prism / MultiMC 实例导入 · {} · {loader_label}",
                preview.game_version
            ),
            icon: imported_icon(preview.icon_key.as_deref()),
            category: "modpack".into(),
            isolated: Some(true),
            memory_mb: preview.memory_mb,
            java_path: preview.java_path.clone(),
            java_args: preview.java_args.clone(),
            owned_deps: Some(owned_deps),
            ..Default::default()
        },
    )?;

    let natives = install::natives_dir(cfg, &parent);
    if natives.is_dir() {
        copy_dir_all(&natives, &install::natives_dir(cfg, &instance_id))?;
    }

    progress.set_message("正在拷贝实例文件…");
    let target = instance::game_dir(cfg, &instance_id);
    let source_owned = source_path.to_string();
    let progress_owned = progress.clone();
    let installed_files = match tokio::task::spawn_blocking(move || {
        copy_minecraft(&source_owned, &target, &progress_owned)
    })
    .await
    {
        Ok(Ok(count)) => count,
        Ok(Err(error)) => return Err(error),
        Err(error) => {
            return Err(anyhow::Error::new(error).context("拷贝实例文件失败"));
        }
    };

    // 包内自带的图标：Prism 实例根目录的 icon.png 不在 .minecraft 里，
    // 拷贝阶段不会带过来，需要单独从源实例根目录找
    let target_dir = instance::game_dir(cfg, &instance_id);
    if !instance::apply_local_icon(cfg, &instance_id, &target_dir) {
        if let Some(root) = instance_root(Path::new(source_path)) {
            instance::apply_local_icon(cfg, &instance_id, &root);
        }
    }

    // 导入完成，保留本次创建的实例目录
    guard.keep = true;
    Ok(MmcImportOutcome {
        instance_id,
        display_name,
        installed_files,
        warnings,
    })
}

/// Prism 的 iconKey 只有与 DOCL 图标同名时才能直接用，其余退回草方块
fn imported_icon(icon_key: Option<&str>) -> String {
    const KNOWN: [&str; 7] = [
        "auto", "grass", "diamond", "gold", "redstone", "nether", "end",
    ];
    icon_key
        .filter(|key| KNOWN.contains(key))
        .unwrap_or("grass")
        .to_string()
}

fn write_instance_json(cfg: &Config, id: &str, parent: &str) -> Result<()> {
    let dir = cfg.game_root().join("versions").join(id);
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::json!({
        "id": id,
        "inheritsFrom": parent,
        "type": "release",
    });
    crate::config::write_atomic(
        &dir.join(format!("{id}.json")),
        &serde_json::to_vec_pretty(&json)?,
    )?;
    Ok(())
}

/// 原子地占住一个版本目录：并发导入同名实例时，`create_dir` 只有一个能成功，
/// 另一个自动顺延到 `-2`，不会互相覆盖 json 与文件。
fn reserve_instance_id(cfg: &Config, base: &str) -> Result<String> {
    let versions = cfg.game_root().join("versions");
    std::fs::create_dir_all(&versions)?;
    let mut candidate = base.to_string();
    let mut index = 2;
    loop {
        match std::fs::create_dir(versions.join(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                candidate = format!("{base}-{index}");
                index += 1;
                if index > 100 {
                    bail!("无法为实例分配目录名，请先清理 versions 下的残留");
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// 导入中途失败 / 取消时，把本次占用的版本目录与实例元数据一起清掉。
/// 成功时把 `keep` 置 true，避免 Drop 误删刚导入好的实例。
struct InstanceGuard<'a> {
    cfg: &'a Config,
    id: String,
    keep: bool,
}

impl Drop for InstanceGuard<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let _ = std::fs::remove_dir_all(self.cfg.game_root().join("versions").join(&self.id));
        let _ = instance::remove(self.cfg, &self.id);
    }
}

fn safe_relative(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(value) => out.push(value),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(out)
}

fn copy_dir_all(source: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)?.flatten() {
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

/// 与整合包通用导入一致：日志、截图、版本与库目录不随实例搬运
fn excluded(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.starts_with("libraries/")
        || lower.starts_with("versions/")
        || lower.starts_with("logs/")
        || lower.starts_with("crash-reports/")
        || lower.starts_with("screenshots/")
        || lower.ends_with("session.lock")
        || lower.ends_with(".part")
}

fn copy_minecraft(source_path: &str, dest: &Path, progress: &ProgressState) -> Result<u32> {
    let source = Source::open(source_path)?;
    let mut count = 0u32;
    match &source {
        Source::Zip { path, prefix, .. } => {
            let mut archive = crate::ziputil::open(path)?;
            for index in 0..archive.len() {
                if progress.is_cancelled() {
                    bail!("导入已取消");
                }
                let Ok(mut entry) = archive.by_index(index) else {
                    continue;
                };
                if entry.is_dir() {
                    continue;
                }
                let name = entry.name().replace('\\', "/");
                let Some(rel) = name
                    .strip_prefix(prefix.as_str())
                    .and_then(|value| value.strip_prefix(".minecraft/"))
                else {
                    continue;
                };
                let Some(target) = prepare_target(dest, rel)? else {
                    continue;
                };
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = std::fs::File::create(&target)?;
                std::io::copy(&mut entry, &mut out)?;
                count += 1;
            }
        }
        Source::Dir { root, .. } => {
            let mc = root.join(".minecraft");
            if mc.is_dir() {
                count = copy_tree(&mc, &mc, dest, progress)?;
            }
        }
    }
    Ok(count)
}

fn copy_tree(dir: &Path, root: &Path, dest: &Path, progress: &ProgressState) -> Result<u32> {
    let mut count = 0u32;
    for entry in std::fs::read_dir(dir)?.flatten() {
        if progress.is_cancelled() {
            bail!("导入已取消");
        }
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if path.is_dir() {
            if excluded(&format!("{relative}/")) {
                continue;
            }
            count += copy_tree(&path, root, dest, progress)?;
            continue;
        }
        let Some(target) = prepare_target(dest, &relative)? else {
            continue;
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&path, &target)?;
        count += 1;
    }
    Ok(count)
}

/// 目标路径校验：跳过排除目录、拒绝路径穿越，已存在的文件不覆盖
fn prepare_target(dest: &Path, rel: &str) -> Result<Option<PathBuf>> {
    if excluded(rel) {
        return Ok(None);
    }
    let Some(relative) = safe_relative(rel) else {
        return Ok(None);
    };
    let target = dest.join(relative);
    if target.exists() {
        return Ok(None);
    }
    Ok(Some(target))
}

/// 预览阶段已知的加载器；unknown 才需要联网补识别
fn is_known_loader(loader: &str) -> bool {
    matches!(
        loader,
        "vanilla" | "forge" | "neoforge" | "fabric" | "quilt" | "cleanroom" | "liteloader"
    )
}

/// 包内缺 patch 且 uid 认不出加载器时，去 Prism meta 补一次识别；失败就按 uid 兜底
async fn fetch_component_loader(
    client: &reqwest::Client,
    uid: &str,
    version: &str,
) -> Option<String> {
    if !is_safe_uid(uid) || version.trim().is_empty() {
        return None;
    }
    let url = format!("{PRISM_META}/{uid}/{version}.json");
    let response = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.text().await.ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let loader = loader_from_patch(&json);
    (loader != "vanilla" && loader != "unknown").then_some(loader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "docl-mmc-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_zip(label: &str, entries: &[(&str, &str)]) -> PathBuf {
        let path = temp_dir(label).join(format!("{label}.zip"));
        let file = std::fs::File::create(&path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, content) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    /// Cleanroom 官方实例：patch 的 uid 仍是 net.minecraftforge，只能靠主类识别
    #[test]
    fn detects_cleanroom_instance_bundle() {
        let zip = make_zip(
            "cleanroom",
            &[
                (
                    "Instance/mmc-pack.json",
                    r#"{"formatVersion":1,"components":[{"uid":"net.minecraft","version":"1.12.2"},{"uid":"org.lwjgl3","version":"3.4.3"},{"uid":"net.minecraftforge","version":"0.7.14-alpha"}]}"#,
                ),
                (
                    "Instance/patches/net.minecraftforge.json",
                    r#"{"name":"Cleanroom","mainClass":"top.outlands.foundation.boot.Foundation","libraries":[{"name":"com.cleanroommc:cleanroom-loader:0.7.14-alpha"}]}"#,
                ),
                ("Instance/instance.cfg", "name=Cleanroom 测试\nMaxMemAlloc=4096\n"),
                ("Instance/.minecraft/mods/a.jar", "jar"),
                ("Instance/.minecraft/config/b.toml", "cfg"),
                // 日志 / 截图不随实例搬运，也不该算进预览的文件数
                ("Instance/.minecraft/logs/latest.log", "log"),
                ("Instance/.minecraft/screenshots/a.png", "png"),
            ],
        );
        let preview = inspect(zip.to_str().unwrap()).unwrap();
        assert_eq!(preview.game_version, "1.12.2");
        assert_eq!(preview.loader, "cleanroom");
        assert_eq!(preview.loader_version.as_deref(), Some("0.7.14-alpha"));
        assert_eq!(preview.name, "Cleanroom 测试");
        assert_eq!(preview.memory_mb, Some(4096));
        assert_eq!(preview.file_count, 2);
        assert_eq!(preview.components.len(), 1);
        let component = &preview.components[0];
        assert_eq!(component.uid, "net.minecraftforge");
        assert_eq!(component.loader, "cleanroom");
        assert_eq!(component.source, "bundle");
        assert!(component.supported);
        let _ = std::fs::remove_dir_all(zip.parent().unwrap());
    }

    /// 只带 mmc-pack.json 的 Forge 实例：组件版本照用，补丁标记为缺失
    #[test]
    fn marks_missing_patches_and_warns() {
        let zip = make_zip(
            "forge",
            &[(
                "mmc-pack.json",
                r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.4.20"}]}"#,
            )],
        );
        let preview = inspect(zip.to_str().unwrap()).unwrap();
        assert_eq!(preview.loader, "forge");
        assert_eq!(preview.loader_version.as_deref(), Some("47.4.20"));
        assert_eq!(preview.components[0].source, "missing");
        assert!(preview.components[0].supported);
        assert!(preview.warnings.iter().any(|item| item.contains("未随包提供补丁")));
        assert_eq!(preview.file_count, 0);
        let _ = std::fs::remove_dir_all(zip.parent().unwrap());
    }

    #[test]
    fn parses_instance_cfg() {
        let cfg = parse_instance_cfg(
            "[General]\nname = 我的实例 \nMaxMemAlloc=8192\n# comment\nJavaPath=C:\\Java\\bin\\java.exe\n",
        );
        assert_eq!(cfg.get("name").unwrap(), "我的实例");
        assert_eq!(cfg.get("MaxMemAlloc").unwrap(), "8192");
        assert_eq!(
            cfg.get("JavaPath").unwrap(),
            "C:\\Java\\bin\\java.exe"
        );
        assert!(!cfg.contains_key("# comment"));
    }

    /// 缺少原版组件是硬错误；组件 uid 带路径分隔符时不去读 patch
    #[test]
    fn rejects_instance_without_game_version() {
        let zip = make_zip(
            "noversion",
            &[("mmc-pack.json", r#"{"components":[]}"#)],
        );
        assert!(inspect(zip.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(zip.parent().unwrap());
    }

    /// zip 里的路径穿越条目在拷贝阶段被跳过，解压目录下也不会写出文件
    #[test]
    fn skips_path_traversal_entries() {
        let zip = make_zip(
            "traversal",
            &[
                (
                    "mmc-pack.json",
                    r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#,
                ),
                (".minecraft/../../evil.json", "evil"),
            ],
        );
        let dest = temp_dir("traversal-out");
        let progress = ProgressState::new("install");
        let count = copy_minecraft(zip.to_str().unwrap(), &dest, &progress).unwrap();
        assert_eq!(count, 0);
        assert!(!dest.join("evil.json").exists());
        let _ = std::fs::remove_dir_all(zip.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// 目录形态的实例在取消后立刻停下，不再继续拷贝
    #[test]
    fn stops_directory_copy_when_cancelled() {
        let root = temp_dir("cancel-dir");
        std::fs::create_dir_all(root.join(".minecraft/mods")).unwrap();
        std::fs::write(
            root.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"}]}"#,
        )
        .unwrap();
        std::fs::write(root.join(".minecraft/mods/a.jar"), "jar").unwrap();
        let dest = temp_dir("cancel-out");
        let progress = ProgressState::new("install");
        progress
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(copy_minecraft(root.to_str().unwrap(), &dest, &progress).is_err());
        assert!(!dest.join("mods/a.jar").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// 实例目录名只留 ASCII，中文只进 display_name
    #[test]
    fn slugify_drops_non_ascii_for_directories() {
        assert_eq!(slugify("我的整合包"), "instance");
        assert_eq!(slugify("My Pack 1.20"), "My-Pack-1.20");
        assert_eq!(slugify("整合 A"), "A");
    }

    /// JVM 参数：只在自带 Java 可用时导入，并剥掉内存 / natives / 类路径参数
    #[test]
    fn imports_safe_jvm_args_only() {
        let mut cfg = HashMap::new();
        cfg.insert("OverrideJavaArgs".into(), "true".into());
        cfg.insert(
            "JvmArgs".into(),
            "-Xmx4G -Dfoo=1 -javaagent:C:\\a.jar\n-Djava.library.path=C:\\n".into(),
        );
        assert_eq!(
            imported_java_args(&cfg, Some("C:\\java.exe")).as_deref(),
            Some("-Dfoo=1 -javaagent:C:\\a.jar")
        );
        // 换机后 Java 路径不存在：参数可能与自动选择的 Java 不匹配，不导入
        assert!(imported_java_args(&cfg, None).is_none());

        cfg.insert("OverrideJavaArgs".into(), "false".into());
        assert!(imported_java_args(&cfg, Some("C:\\java.exe")).is_none());

        cfg.insert("OverrideJavaArgs".into(), "true".into());
        cfg.insert("JvmArgs".into(), "-Dfoo=${HOME}".into());
        assert!(imported_java_args(&cfg, Some("C:\\java.exe")).is_none());
    }

    /// 目录套目录时只在「唯一一个子实例」的情况下自动下钻，多个实例不乱猜
    #[test]
    fn finds_nested_instance_only_when_unique() {
        let outer = temp_dir("nested-outer");
        let inner = outer.join("MyInstance");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("mmc-pack.json"), "{}").unwrap();
        assert_eq!(instance_root(&outer).unwrap(), inner);

        let second = outer.join("Second");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("mmc-pack.json"), "{}").unwrap();
        assert!(instance_root(&outer).is_none());
        let _ = std::fs::remove_dir_all(&outer);
    }

    /// LiteLoader 现在可以自动安装，不再提示「暂不支持」
    #[test]
    fn supports_liteloader_components() {
        assert!(component_supported("liteloader", "missing"));
        assert!(component_supported("liteloader", "bundle"));
    }
}
