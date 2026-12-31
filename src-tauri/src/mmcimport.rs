//! Prism / MultiMC 实例导入。
//!
//! MMC 实例由 `mmc-pack.json` 的组件列表叠加 `patches/<uid>.json` 组成。
//! Forge / NeoForge / Fabric / Quilt 只从组件读版本号，交给 DOCL 自己的安装器；
//! 安装完成后把包内补丁合并进实例清单（libraries / mainClass / tweakers / jvmArgs），
//! 让 GTNH 这类依赖 lwjgl3ify 的实例也能直接启动。
//! Cleanroom 的 patch 只有包内自带时才走官方 installer。

use crate::config::Config;
use crate::download::ProgressState;
use crate::install;
use crate::instance::{self, InstanceMeta};
use crate::models::{ArgValue, DoclMeta, JavaVersion, Library};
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

/* ---------- Prism 补丁合成 ---------- */

/// 包内 `patches/*.json` 叠加后的结果。
/// 按 `order` 升序应用：后出现的 mainClass 覆盖前面的，库与参数累加。
#[derive(Default)]
struct PatchPlan {
    main_class: Option<String>,
    libraries: Vec<Value>,
    jvm_args: Vec<String>,
    tweakers: Vec<String>,
    /// 补丁里的基础启动参数（1.7.10 的 minecraftArguments）。
    /// Prism 的语义是后出现的非空值整体覆盖，这里保持同样顺序。
    base_arguments: Option<String>,
    asset_index: Option<Value>,
    /// 补丁声明的兼容 Java 大版本，取最小值作为启动要求
    java_major: Option<u32>,
    /// 包内是否用 LWJGL3 替换了 LWJGL2
    has_lwjgl3: bool,
    /// org.lwjgl 组件会替换原版 LWJGL2
    replaces_lwjgl2: bool,
    /// 按补丁顺序执行的库增删操作，避免「先全删再全加」破坏 order
    library_ops: Vec<LibraryOp>,
    /// `+minecraftArguments` 覆盖基础启动参数（非标准，Prism 会判为不支持）
    game_arguments: Option<String>,
    /// 非 net.minecraft 补丁提供的 minecraftArguments；
    /// 现代版本用它覆盖 arguments.game，而不是被忽略
    arguments_override: Option<String>,
    /// `+gameArgs` 追加的游戏参数（非标准扩展，按 + 前缀惯例合并）
    extra_game_args: Vec<String>,
    /// 补丁里出现、当前没有处理逻辑的 +/- 字段，导入时提示
    unsupported: Vec<String>,
    /// `MMC-hint: local` 的库：jar 在实例根目录的 libraries/ 下
    local_libraries: Vec<String>,
    traits: Vec<String>,
}

#[derive(Clone)]
enum LibraryOp {
    Add(Value),
    Remove(String),
    RemoveContains(String),
}

impl PatchPlan {
    fn is_empty(&self) -> bool {
        self.libraries.is_empty()
            && self.main_class.is_none()
            && self.jvm_args.is_empty()
            && self.tweakers.is_empty()
            && self.game_arguments.is_none()
            && self.extra_game_args.is_empty()
            && self.library_ops.is_empty()
    }
}

fn read_patch_plan(source: &Source) -> PatchPlan {
    let mut patches: Vec<(i64, String, Value)> = Vec::new();
    for name in source.names() {
        let relative = source.relative(name);
        let Some(file) = relative.strip_prefix("patches/") else {
            continue;
        };
        if file.contains('/') || !file.ends_with(".json") {
            continue;
        }
        let Ok(Some(bytes)) = source.read(relative) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let order = value.get("order").and_then(Value::as_i64).unwrap_or(0);
        let stem = file.trim_end_matches(".json").to_string();
        patches.push((order, stem, value));
    }
    patches.sort_by_key(|(order, _, _)| *order);

    let mut plan = PatchPlan::default();
    for (_, stem, patch) in patches {
        // net.minecraft 组件就是原版本身，它的 minecraftArguments 与已装版本的
        // arguments 等价；现代版本不需要再拿旧式字符串覆盖一遍
        let is_base = stem == "net.minecraft"
            || patch.get("uid").and_then(Value::as_str) == Some("net.minecraft");
        // 加载器组件由 DOCL 自己安装，Prism 的补丁参数（尤其是 ForgeWrapper 的
        // --launchTarget）不能套到 DOCL 的启动链上
        let component_uid = patch
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or(stem.as_str());
        let is_loader = matches!(
            component_uid,
            "net.minecraftforge"
                | "net.neoforged"
                | "net.fabricmc.fabric-loader"
                | "org.quiltmc.quilt-loader"
                | "com.mumfrey.liteloader"
        );
        // 包内自带的 LWJGL 组件也要像从 Prism meta 补拉时一样标记替换，
        // 否则旧版 natives 会先被拷进实例，启动时不再解压新组件的 natives
        if component_uid == "org.lwjgl" || stem == "org.lwjgl" {
            plan.replaces_lwjgl2 = true;
        }
        if component_uid == "org.lwjgl3" || stem == "org.lwjgl3" {
            plan.has_lwjgl3 = true;
        }
        for key in ["mainClass", "+mainClass"] {
            if let Some(main) = patch
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                plan.main_class = Some(main.to_string());
            }
        }
        for key in ["libraries", "+libraries"] {
            let Some(list) = patch.get(key).and_then(Value::as_array) else {
                continue;
            };
            for lib in list {
                if !lib.is_object() {
                    continue;
                }
                if let Some(name) = lib.get("name").and_then(Value::as_str) {
                    let lower = name.to_ascii_lowercase();
                    if lower.starts_with("org.lwjgl:")
                        && lower
                            .split(':')
                            .nth(2)
                            .map(|version| version.starts_with('3'))
                            .unwrap_or(false)
                    {
                        plan.has_lwjgl3 = true;
                    }
                    if lib
                        .get("MMC-hint")
                        .and_then(Value::as_str)
                        .map(|hint| hint.eq_ignore_ascii_case("local"))
                        .unwrap_or(false)
                    {
                        plan.local_libraries.push(name.to_string());
                    }
                }
                plan.libraries.push(lib.clone());
                plan.library_ops.push(LibraryOp::Add(lib.clone()));
            }
        }
        if let Some(args) = patch
            .get("+minecraftArguments")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|args| !args.is_empty())
        {
            plan.game_arguments = Some(args.to_string());
            if !is_base && !is_loader {
                plan.arguments_override = Some(args.to_string());
            }
        }
        // `+gameArgs` 不是 Prism 字段，但按 `+` 前缀的惯例当作「追加游戏参数」，
        // 同时兼容字符串和数组两种写法
        if let Some(value) = patch.get("+gameArgs") {
            match value {
                Value::String(raw) => plan.extra_game_args.extend(crate::launch::split_args(raw)),
                Value::Array(list) => {
                    for arg in list {
                        if let Some(arg) = arg.as_str() {
                            plan.extra_game_args.push(arg.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(args) = patch.get("+jvmArgs").and_then(Value::as_array) {
            for arg in args {
                if let Some(arg) = arg.as_str() {
                    plan.jvm_args.push(arg.to_string());
                }
            }
        }
        if let Some(list) = patch.get("+tweakers").and_then(Value::as_array) {
            let mut incoming: Vec<String> = Vec::new();
            for tweaker in list {
                if let Some(tweaker) = tweaker.as_str() {
                    if !incoming.iter().any(|item| item == tweaker) {
                        incoming.push(tweaker.to_string());
                    }
                }
            }
            // 与 Prism 一致：再次出现的 tweaker 会被移到序列末尾
            plan.tweakers.retain(|item| !incoming.contains(item));
            plan.tweakers.extend(incoming);
        }
        if let Some(list) = patch.get("+traits").and_then(Value::as_array) {
            for trait_name in list {
                if let Some(trait_name) = trait_name.as_str() {
                    plan.traits.push(trait_name.to_string());
                }
            }
        }
        if let Some(list) = patch.get("-libraries").and_then(Value::as_array) {
            for lib in list {
                if let Some(name) = lib.get("name").and_then(Value::as_str) {
                    plan.library_ops.push(LibraryOp::Remove(name.to_string()));
                } else if let Some(part) = lib.get("nameContains").and_then(Value::as_str) {
                    plan.library_ops
                        .push(LibraryOp::RemoveContains(part.to_string()));
                }
            }
        }
        // 记录暂未处理的 ± 字段，导入时提示，而不是静默丢掉
        if let Some(object) = patch.as_object() {
            for key in object.keys() {
                if !key.starts_with('+') && !key.starts_with('-') {
                    continue;
                }
                if matches!(
                    key.as_str(),
                    "+libraries" | "-libraries" | "+mainClass" | "+jvmArgs" | "+tweakers"
                        | "+traits" | "+minecraftArguments" | "+gameArgs"
                ) {
                    continue;
                }
                if !plan.unsupported.iter().any(|item| item == key) {
                    plan.unsupported.push(key.clone());
                }
            }
        }
        // 与 Prism 一致：后出现的非空 minecraftArguments 整体覆盖前值。
        // 非原版组件的覆盖串在现代版本里也要生效，单独记一份。
        if let Some(args) = patch
            .get("minecraftArguments")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|args| !args.is_empty())
        {
            plan.base_arguments = Some(args.to_string());
            if !is_base && !is_loader {
                plan.arguments_override = Some(args.to_string());
            }
        }
        // Prism 只允许 net.minecraft 组件设置资源索引，加载器补丁不能改
        if is_base {
            if let Some(index) = patch.get("assetIndex") {
                plan.asset_index = Some(index.clone());
            }
        }
        if let Some(majors) = patch.get("compatibleJavaMajors").and_then(Value::as_array) {
            if let Some(min) = majors.iter().filter_map(Value::as_u64).min() {
                plan.java_major = Some(min as u32);
            }
        }
    }
    // 不能按 token 去重：`--add-opens`、`--add-exports` 等选项本身可以重复出现，
    // 每次都要带自己的值。之前把重复的 `--add-opens` 合并成一个后，清单变成
    // `--add-opens a=... b=...`，JVM 会把第一个值之后的参数当成主类 / 应用参数，
    // 后面的 `-cp` 不再被当作虚拟机选项，于是 RfbSystemClassLoader 找不到。
    // 同一对参数重复出现对 JVM 无害，保留原样最安全。
    plan
}

/// mmc-pack.json 里的组件 uid/version，用于补拉 Prism meta 的依赖补丁
fn pack_components(source: &Source) -> Vec<(String, String)> {
    let Ok(Some(bytes)) = source.read("mmc-pack.json") else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    value
        .get("components")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let uid = item.get("uid").and_then(Value::as_str)?.trim().to_string();
                    let version = item
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    (!uid.is_empty()).then_some((uid, version))
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn fetch_component_patch(
    client: &reqwest::Client,
    uid: &str,
    version: &str,
) -> Option<Value> {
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
    serde_json::from_str::<Value>(&text).ok()
}

/// 包内没带 org.lwjgl / org.lwjgl3 补丁时，从 Prism meta 补拉，
/// 让 1.7.10 的 LWJGL 2.9.4-nightly 这类依赖也能按 Prism 的版本启动。
async fn augment_plan_with_dependencies(
    client: &reqwest::Client,
    source: &Source,
    plan: &mut PatchPlan,
    warnings: &mut Vec<String>,
) {
    for (uid, version) in pack_components(source) {
        if uid != "org.lwjgl" && uid != "org.lwjgl3" {
            continue;
        }
        if source
            .read(&format!("patches/{uid}.json"))
            .ok()
            .flatten()
            .is_some()
        {
            continue;
        }
        let Some(patch) = fetch_component_patch(client, &uid, &version).await else {
            warnings.push(format!("{uid} {version} 的组件清单获取失败，将使用原版依赖"));
            continue;
        };
        if uid == "org.lwjgl" {
            plan.replaces_lwjgl2 = true;
        }
        if let Some(list) = patch.get("libraries").and_then(Value::as_array) {
            for lib in list {
                if lib.is_object() {
                    plan.libraries.push(lib.clone());
                    plan.library_ops.push(LibraryOp::Add(lib.clone()));
                }
            }
        }
    }
}

/// 已存在的库是不是完整可读的 jar；残缺文件必须重新下载，否则启动时才会崩。
fn jar_readable(path: &Path) -> bool {
    std::fs::File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some()
}

/// LWJGL2 的库坐标；Prism 用 org.lwjgl3 组件替换后，旧库必须从 classpath 移掉，
/// 否则同一批 org.lwjgl 类会重复。
fn is_lwjgl2(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("org.lwjgl.lwjgl:")
        || (lower.starts_with("org.lwjgl:")
            && lower
                .split(':')
                .nth(2)
                .map(|version| version.starts_with('2'))
                .unwrap_or(false))
}

/// 现代版本：把补丁的游戏参数合进 `arguments.game`。
/// `minecraftArguments` 是完整串，按 Prism 语义整体替换无规则参数；
/// `+gameArgs` 是非标准扩展，按 `+` 前缀惯例追加。
/// 原清单里的条件参数（demo / 自定义分辨率等）没有对应的旧式写法，保留。
fn merge_modern_game_args(game: &mut Vec<ArgValue>, plan: &PatchPlan) {
    if let Some(raw) = plan.arguments_override.as_ref() {
        let mut merged: Vec<ArgValue> = crate::launch::split_args(raw)
            .into_iter()
            .map(ArgValue::Plain)
            .collect();
        merged.extend(
            game.drain(..)
                .filter(|arg| matches!(arg, ArgValue::Conditional { .. })),
        );
        *game = merged;
    }
    for arg in &plan.extra_game_args {
        game.push(ArgValue::Plain(arg.clone()));
    }
    for tweaker in &plan.tweakers {
        let exists = game.windows(2).any(|pair| {
            matches!(&pair[0], ArgValue::Plain(value) if value == "--tweakClass")
                && matches!(&pair[1], ArgValue::Plain(value) if value == tweaker)
        });
        if !exists {
            game.push(ArgValue::Plain("--tweakClass".into()));
            game.push(ArgValue::Plain(tweaker.clone()));
        }
    }
}

/// 旧版版本：把补丁参数写回 `minecraftArguments` 字符串。
fn merge_legacy_game_args(base: Option<&str>, plan: &PatchPlan) -> Option<String> {
    let mut args = plan
        .game_arguments
        .clone()
        .or_else(|| plan.base_arguments.clone())
        .or_else(|| base.map(str::to_string))
        .unwrap_or_default();
    for arg in &plan.extra_game_args {
        if !args.is_empty() && !args.ends_with(' ') {
            args.push(' ');
        }
        args.push_str(arg);
    }
    for tweaker in &plan.tweakers {
        if !args.contains(tweaker.as_str()) {
            args.push_str(&format!(" --tweakClass {tweaker}"));
        }
    }
    (!args.trim().is_empty()).then_some(args)
}

/// 把 Prism 补丁合并进实例清单，写成不继承父版本的自包含版本：
/// 库、主类、启动参数、Java 要求都来自补丁，客户端 jar 从加载器链复制过来。
#[allow(clippy::too_many_arguments)]
async fn compose_instance(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    source: &Source,
    instance_id: &str,
    parent: &str,
    preview: &MmcPreview,
    plan: &PatchPlan,
    warnings: &mut Vec<String>,
    progress: Arc<ProgressState>,
) -> Result<()> {
    progress.set_message("正在应用 Prism 补丁…");
    if !plan.unsupported.is_empty() {
        warnings.push(format!(
            "以下 Prism 补丁字段暂未处理：{}",
            plan.unsupported.join("、")
        ));
    }
    let merged = install::resolve_detail(cfg, parent)?;
    let jar_id = merged
        .jar_id
        .clone()
        .unwrap_or_else(|| preview.game_version.clone());
    let (context_version, loader) =
        install::context_from(parent, &merged.detail, &merged.chain);
    // 旧版 Forge / Cleanroom 的版本 jar 本身就是补丁客户端，不能用原版 SHA1 校验或覆盖
    let expected_sha1 = if install::expects_vanilla_client_jar(&context_version, &loader) {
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
    let jar_source = install::resolve_client_jar_source(
        cfg,
        &jar_id,
        &expected_sha1,
        &preview.game_version,
    );
    let mut detail = merged.detail;
    detail.id = instance_id.to_string();
    detail.inherits_from = None;
    // 自包含清单不能保留原版下载信息，否则一键修复会覆盖复制过来的客户端；
    // 但如果没找到正确的原版 jar（旧版父实例可能只有误复制的补丁 jar），保留下载信息以便修复
    if jar_source.is_some() || expected_sha1.is_empty() {
        detail.downloads = None;
    }
    detail.docl = Some(DoclMeta {
        game_version: preview.game_version.clone(),
        loader: preview.loader.clone(),
        source: Some("prism".into()),
    });
    // 自包含清单保留原版版本号，CustomSkinLoader 等 Mod 会读 clientVersion
    detail.client_version = Some(preview.game_version.clone());

    if plan.has_lwjgl3 || plan.replaces_lwjgl2 {
        detail.libraries.retain(|lib| !is_lwjgl2(&lib.name));
    }
    for op in &plan.library_ops {
        match op {
            LibraryOp::Remove(name) => detail.libraries.retain(|lib| &lib.name != name),
            LibraryOp::RemoveContains(part) => {
                let part = part.to_ascii_lowercase();
                detail
                    .libraries
                    .retain(|lib| !lib.name.to_ascii_lowercase().contains(&part));
            }
            LibraryOp::Add(raw) => {
                let Ok(lib) = serde_json::from_value::<Library>(raw.clone()) else {
                    continue;
                };
                if let Some(index) = detail.libraries.iter().position(|item| item.name == lib.name) {
                    detail.libraries[index] = lib;
                } else {
                    detail.libraries.push(lib);
                }
            }
        }
    }
    if let Some(main) = &plan.main_class {
        detail.main_class = Some(main.clone());
    }
    if let Some(arguments) = detail.arguments.as_mut() {
        merge_modern_game_args(&mut arguments.game, plan);
    } else {
        let legacy = merge_legacy_game_args(detail.minecraft_arguments.as_deref(), plan);
        detail.minecraft_arguments = legacy;
    }
    if let Some(major) = plan.java_major {
        detail.java_version = Some(JavaVersion {
            component: "java-runtime".into(),
            major_version: major,
        });
    }
    if let Some(index) = &plan.asset_index {
        if let Ok(parsed) = serde_json::from_value(index.clone()) {
            detail.asset_index = Some(parsed);
        }
    }

    // 补丁新增的库先从镜像 / 官方源补齐，否则启动会缺 classpath
    let mut tasks = Vec::new();
    for lib in &detail.libraries {
        if !install::rules_allow(lib.rules.as_ref()) {
            continue;
        }
        // 旧版 natives（LWJGL2 / jinput）走 classifier，也要单独下载
        let artifact = if install::library_is_native(lib) {
            install::library_native_download(lib)
        } else {
            install::library_artifact(lib)
        };
        if let Some((artifact, path)) = artifact {
            let dest = cfg
                .game_root()
                .join("libraries")
                .join(path.replace('/', "\\"));
            // 上次中断/其他启动器留下的残缺 jar 也要重下，按“存在”跳过会在启动时才崩；
            // 下载队列对无长度/无 SHA1 的文件也只看是否存在，所以先移走损坏文件
            if !jar_readable(&dest) {
                let _ = std::fs::remove_file(&dest);
                tasks.push(crate::download::FileTask {
                    alternates: Vec::new(),
                    url: artifact.url,
                    dest,
                    sha1: Some(artifact.sha1),
                    size: artifact.size,
                    label: lib.name.clone(),
                });
            }
        }
    }
    if !tasks.is_empty() {
        crate::download::run_tasks(
            app,
            client,
            tasks,
            cfg.concurrency as usize,
            cfg.use_mirror(),
            progress.clone(),
        )
        .await?;
    }

    // MMC-hint: local 的库：jar 在实例根目录的 libraries/ 下，按 Maven 路径放到启动器库目录
    for name in &plan.local_libraries {
        let Some(relative) = install::maven_path(name) else {
            continue;
        };
        let Some(file) = relative.rsplit('/').next() else {
            continue;
        };
        let bytes = match source.read(&format!("libraries/{file}"))? {
            Some(bytes) => bytes,
            None => {
                // Prism 的本地库文件名偶尔与坐标不完全一致，按 artifact-version 再找一次
                let parts: Vec<&str> = name.split(':').collect();
                let artifact = parts.get(1).copied().unwrap_or_default();
                let version = parts.get(2).copied().unwrap_or_default();
                let needle = format!("{artifact}-{version}").to_ascii_lowercase();
                let alternative = source.names().iter().find_map(|entry| {
                    let relative = source.relative(entry);
                    let file_name = relative.strip_prefix("libraries/")?;
                    (file_name.ends_with(".jar")
                        && file_name.to_ascii_lowercase().contains(&needle))
                    .then(|| file_name.to_string())
                });
                let Some(alternative) = alternative else {
                    // 缺本地库时直接失败，避免写出启动必崩的清单
                    bail!("本地库 {name} 缺失（包内 libraries/ 找不到 {file}），无法启动");
                };
                match source.read(&format!("libraries/{alternative}"))? {
                    Some(bytes) => bytes,
                    None => bail!("本地库 {name} 读取失败（{alternative}）"),
                }
            }
        };
        let dest = cfg
            .game_root()
            .join("libraries")
            .join(relative.replace('/', "\\"));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, bytes)?;
    }

    // 客户端 jar 从加载器链复制过来，实例不再依赖父版本；
    // 旧版 DOCL 父实例里的补丁 jar 不能继续传播，按原版 SHA1 选正确来源
    let version_dir = install::resolve_version_dir(cfg, instance_id);
    std::fs::create_dir_all(&version_dir)?;
    let to = version_dir.join(format!("{instance_id}.jar"));
    let needs_copy = !to.exists()
        || (!expected_sha1.is_empty() && !install::sha1_file_matches(&to, &expected_sha1));
    if needs_copy {
        if let Some(from) = jar_source {
            if from != to {
                std::fs::copy(&from, &to)?;
            }
        }
    }

    crate::config::write_atomic(
        &version_dir.join(format!("{instance_id}.json")),
        &serde_json::to_vec_pretty(&detail)?,
    )?;
    Ok(())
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
    let name = cfg_value(&cfg, "name")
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
        "forge" | "neoforge" | "fabric" | "quilt" | "liteloader" => true,
        "cleanroom" => source == "bundle",
        // 包内自带、只需合并 patches/*.json 的组件（GTNH 的 lwjgl3ify forgepatches /
        // launchargs、LWJGL 与 Minecraft 本体）没有「安装」动作，但要按名字逐个列出。
        // 以前这里是 `_ => source == "bundle"`，会把 OptiFine 这类「包里有 patch、
        // 但 DOCL 没有合并逻辑」的组件一起静默掉，用户只会看到导入成功后启动失败。
        "minecraft" | "lwjgl" | "lwjgl2" | "lwjgl3" | "lwjgl3ify" | "forgepatches"
        | "launchargs" => source == "bundle",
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
                // 包内自带的补丁组件（GTNH 的 forgepatches / launchargs 等）不是加载器：
                // 它们的 patches/*.json 会在后面由 read_patch_plan 合并成启动清单，
                // 这里只是没有「安装」动作，不该提示暂不支持。
                if component_supported(other, &component.source) {
                    continue;
                }
                let label = install::loader_display_name(other);
                if component.source == "bundle" {
                    // 补丁就在包里，但启动器没有对应的合并逻辑：必须说出来，
                    // 否则用户只会看到「导入成功」然后启动失败
                    warnings.push(format!("{label} 的补丁未合并，可能无法启动"));
                } else {
                    warnings.push(format!("{label} 暂不支持，已跳过"));
                }
            }
        }
    }

    let loader_installed = parent.is_some();
    let parent = parent.unwrap_or_else(|| preview.game_version.clone());

    // 继承链差集 = 本次导入新建的父版本，删除实例时只清理这些。
    // 必须在补丁合成成自包含清单之前读取，否则链会变成单层。
    let owned_deps = install::resolve_detail(cfg, &parent)
        .map(|merged| install::owned_parents(&merged.chain, &existing, &instance_id))
        .unwrap_or_default();

    // 包内带 Prism 补丁时合并成可启动的自包含清单（GTNH 的 lwjgl3ify 等）；
    // 加载器没装好时不合成，避免只有补丁库、没有加载器的半成品
    let patch_source = Source::open(source_path)?;
    let mut plan = read_patch_plan(&patch_source);
    let loader_ready = loader_installed || preview.loader == "vanilla";
    // 包内没带 LWJGL 组件补丁时从 Prism meta 补拉；加载器没装好时不浪费网络
    if loader_ready {
        augment_plan_with_dependencies(client, &patch_source, &mut plan, &mut warnings).await;
    }
    let compose = !plan.is_empty() && loader_ready;
    if compose {
        compose_instance(
            app,
            client,
            cfg,
            &patch_source,
            &instance_id,
            &parent,
            &preview,
            &plan,
            &mut warnings,
            progress.clone(),
        )
        .await?;
    } else {
        if !plan.is_empty() {
            warnings.push("加载器未装好，Prism 补丁已跳过".into());
        }
        write_instance_json(cfg, &instance_id, &parent)?;
    }

    // 自包含实例启动早期就要加载 RfbSystemClassLoader，把包内本地库（含
    // lwjgl3ify-forgePatches.jar）记成额外 classpath 前置项，启动时固定放最前。
    let extra_classpath = if compose {
        let entries: Vec<String> = plan
            .local_libraries
            .iter()
            .filter_map(|name| install::maven_path(name))
            .map(|relative| {
                cfg.game_root()
                    .join("libraries")
                    .join(relative.replace('/', "\\"))
            })
            .filter(|path| path.is_file())
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        (!entries.is_empty()).then_some(entries)
    } else {
        None
    };

    let mut java_args = plan.jvm_args.join(" ");
    if cfg!(target_os = "macos") && plan.traits.iter().any(|item| item == "FirstThreadOnMacOS") {
        java_args = format!("-XstartOnFirstThread {java_args}");
    }
    let java_args = match (preview.java_args.clone(), java_args.trim().is_empty()) {
        (Some(base), false) => Some(format!("{base} {java_args}")),
        (Some(base), true) => Some(base),
        (None, false) => Some(java_args),
        (None, true) => None,
    };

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
            java_args,
            extra_classpath,
            owned_deps: Some(owned_deps.clone()),
            ..Default::default()
        },
    )?;

    // LWJGL3 / LWJGL2.9.4 实例不能带旧版 natives，同名 dll 会被优先加载
    if !(compose && (plan.has_lwjgl3 || plan.replaces_lwjgl2)) {
        let natives = install::natives_dir(cfg, &parent);
        // 父版本只有 ensure_natives 建的空壳目录时不要复制，留给启动时按合并后的清单解压
        if install::dir_has_files(&natives) {
            copy_dir_all(&natives, &install::natives_dir(cfg, &instance_id))?;
        }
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

    // 自包含实例已经不再依赖导入时新建的原版 / 加载器版本；把它们从 versions
    // 目录清掉（仍被其他实例引用的保留），避免版本文件夹里多出两个 1.7.10。
    if compose {
        let remaining = cleanup_owned_parents(cfg, &instance_id, &owned_deps);
        if remaining.len() != owned_deps.len() {
            let mut meta = instance::get(cfg, &instance_id);
            meta.owned_deps = Some(remaining);
            instance::save(cfg, &instance_id, &meta)?;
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

/// 清理导入时新建、并且已经没有任何版本继承的父版本。返回仍保留的依赖列表
/// （被其他实例引用、或删除失败的版本继续隐藏，避免版本页冒出来）。
fn cleanup_owned_parents(cfg: &Config, instance_id: &str, owned: &[String]) -> Vec<String> {
    let mut remaining = Vec::new();
    for dep in owned {
        if dep == instance_id {
            continue;
        }
        if install::is_referenced(cfg, dep, &[instance_id.to_string()]) {
            remaining.push(dep.clone());
            continue;
        }
        let dir = install::resolve_version_dir(cfg, dep);
        if dir.exists() && std::fs::remove_dir_all(&dir).is_err() {
            remaining.push(dep.clone());
            continue;
        }
        let _ = instance::remove(cfg, dep);
    }
    remaining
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

    /// `-libraries` 必须按补丁 order 执行，否则「先全删再全加」会改变引用顺序
    #[test]
    fn library_ops_keep_patch_order() {
        let dir = temp_dir("patch-order");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(
            dir.join("mmc-pack.json"),
            r#"{"formatVersion":1,"components":[{"uid":"net.minecraft","version":"1.7.10"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/1.json"),
            r#"{"order":1,"+libraries":[{"name":"g:a:1.0"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/2.json"),
            r#"{"order":2,"-libraries":[{"name":"g:a:1.0"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/3.json"),
            r#"{"order":3,"+libraries":[{"name":"g:a:2.0"}],"+minecraftArguments":"--username ${auth_player_name}"}"#,
        )
        .unwrap();

        let source = Source::open(dir.to_str().unwrap()).unwrap();
        let plan = read_patch_plan(&source);
        assert_eq!(plan.library_ops.len(), 3);
        match &plan.library_ops[0] {
            LibraryOp::Add(value) => assert_eq!(value["name"], "g:a:1.0"),
            _ => panic!("第一条应为添加"),
        }
        match &plan.library_ops[1] {
            LibraryOp::Remove(name) => assert_eq!(name, "g:a:1.0"),
            _ => panic!("第二条应为移除"),
        }
        match &plan.library_ops[2] {
            LibraryOp::Add(value) => assert_eq!(value["name"], "g:a:2.0"),
            _ => panic!("第三条应为再次添加"),
        }
        assert_eq!(
            plan.game_arguments.as_deref(),
            Some("--username ${auth_player_name}")
        );
        let _ = std::fs::remove_dir_all(&dir);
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

    /// GTNH 2.9.2 这类包：forgepatches 组件只提供 JVM 参数与本地库（RFB 在
    /// lwjgl3ify-<版本>-forgePatches.jar 里），launchargs 只改主类。
    /// 导入时要合并进启动清单，并让本地库进入 classpath。
    #[test]
    fn merges_gtnh_style_local_patch_library_and_main_class() {
        use std::io::Write;

        let root = temp_dir("gtnh");
        let zip_path = root.join("pack.zip");
        let options = zip::write::SimpleFileOptions::default();

        // 包内的本地库：一个只含 RFB 类的小 jar
        let mut jar_bytes = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut jar_bytes));
            writer
                .start_file(
                    "com/gtnewhorizons/retrofuturabootstrap/RfbSystemClassLoader.class",
                    options,
                )
                .unwrap();
            writer.write_all(b"class").unwrap();
            writer.finish().unwrap();
        }

        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let mut put = |name: &str, data: &[u8]| {
                zip.start_file(name, options).unwrap();
                zip.write_all(data).unwrap();
            };
            put(
                "Pack/mmc-pack.json",
                br#"{"formatVersion":1,"components":[
                    {"uid":"net.minecraft","version":"1.7.10"},
                    {"uid":"me.eigenraven.lwjgl3ify.forgepatches"},
                    {"uid":"net.minecraftforge","version":"10.13.4.1614"},
                    {"uid":"me.eigenraven.lwjgl3ify.launchargs"}
                ]}"#,
            );
            put(
                "Pack/patches/me.eigenraven.lwjgl3ify.forgepatches.json",
                br#"{"formatVersion":1,"uid":"me.eigenraven.lwjgl3ify.forgepatches",
                    "version":"3.1.0","order":3,
                    "+jvmArgs":["-Djava.system.class.loader=com.gtnewhorizons.retrofuturabootstrap.RfbSystemClassLoader"],
                    "libraries":[{"name":"com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches","MMC-hint":"local"}]}"#,
            );
            put(
                "Pack/patches/me.eigenraven.lwjgl3ify.launchargs.json",
                br#"{"formatVersion":1,"uid":"me.eigenraven.lwjgl3ify.launchargs",
                    "version":"3.1.0","order":100,
                    "mainClass":"com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread"}"#,
            );
            put("Pack/libraries/lwjgl3ify-3.1.0-forgePatches.jar", &jar_bytes);
            zip.finish().unwrap();
        }

        let source = Source::open(zip_path.to_str().unwrap()).unwrap();
        let plan = read_patch_plan(&source);
        assert_eq!(
            plan.main_class.as_deref(),
            Some("com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread")
        );
        assert!(plan
            .jvm_args
            .iter()
            .any(|arg| arg.contains("java.system.class.loader")));
        assert_eq!(
            plan.local_libraries,
            vec!["com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches"]
        );
        assert_eq!(
            source
                .read("libraries/lwjgl3ify-3.1.0-forgePatches.jar")
                .unwrap()
                .map(|data| data.len()),
            Some(jar_bytes.len())
        );

        // 合并后的库进入 classpath，且能扫到 RFB 类（启动前的防呆依赖这个结果）
        let libraries: Vec<crate::models::Library> = plan
            .libraries
            .iter()
            .filter_map(|value| serde_json::from_value(value.clone()).ok())
            .collect();
        let detail: crate::models::VersionDetail = serde_json::from_value(serde_json::json!({
            "id": "probe",
            "libraries": libraries,
        }))
        .unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();
        let paths = crate::install::library_file_paths(&cfg, &detail);
        assert!(paths
            .iter()
            .any(|path| path.to_string_lossy().contains("forgePatches")));

        // 模拟导入时把本地库落到 classpath 位置
        let dest = paths
            .iter()
            .find(|path| path.to_string_lossy().contains("forgePatches"))
            .unwrap()
            .clone();
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, &jar_bytes).unwrap();
        assert!(crate::install::classpath_contains_class(
            &paths,
            "com.gtnewhorizons.retrofuturabootstrap.RfbSystemClassLoader"
        ));
        let _ = std::fs::remove_dir_all(&root);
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
        // 包内自带的辅助补丁会合并，不再当成「不支持的加载器」告警
        assert!(component_supported("forgepatches", "bundle"));
        assert!(!component_supported("forgepatches", "missing"));
        // 包里有补丁、但启动器没有对应合并逻辑的组件不能静默：必须走告警分支
        assert!(!component_supported("optifine", "bundle"));
    }

    /// 补丁按 order 叠加：主类取最后一条，库/参数累加，Java 要求取最小值
    #[test]
    fn patch_plan_applies_in_order() {
        let root = temp_dir("patch-plan");
        std::fs::write(root.join("mmc-pack.json"), "{}").unwrap();
        let patches = root.join("patches");
        std::fs::create_dir_all(&patches).unwrap();
        std::fs::write(
            patches.join("net.minecraft.json"),
            r#"{"order":0,"mainClass":"net.minecraft.client.main.Main","minecraftArguments":"--username ${auth_player_name}","compatibleJavaMajors":[17,21],"libraries":[{"name":"com.example:base:1.0"}]}"#,
        )
        .unwrap();
        std::fs::write(
            patches.join("net.minecraftforge.json"),
            r#"{"order":5,"mainClass":"com.gtnewhorizons.retrofuturabootstrap.Main","+tweakers":["cpw.mods.fml.common.launcher.FMLTweaker"],"libraries":[{"name":"net.minecraftforge:forge:10.13.4.1614"}]}"#,
        )
        .unwrap();
        std::fs::write(
            patches.join("lwjgl3.json"),
            r#"{"order":1,"libraries":[{"name":"org.lwjgl:lwjgl:3.4.3"}]}"#,
        )
        .unwrap();
        std::fs::write(
            patches.join("launchargs.json"),
            r#"{"order":100,"mainClass":"com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread","+jvmArgs":["-Dfoo=1","--add-opens","java.base/java.lang=ALL-UNNAMED"],"libraries":[{"name":"com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches","MMC-hint":"local"}]}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(root.to_str().unwrap()).unwrap());
        assert_eq!(
            plan.main_class.as_deref(),
            Some("com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread")
        );
        assert_eq!(plan.libraries.len(), 4);
        assert!(plan.has_lwjgl3);
        assert_eq!(
            plan.local_libraries,
            vec!["com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches".to_string()]
        );
        assert_eq!(plan.jvm_args.len(), 3);
        assert_eq!(
            plan.tweakers,
            vec!["cpw.mods.fml.common.launcher.FMLTweaker".to_string()]
        );
        assert_eq!(plan.java_major, Some(17));
        assert_eq!(
            plan.base_arguments.as_deref(),
            Some("--username ${auth_player_name}")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 引入 org.lwjgl3 后必须移除旧的 LWJGL2 库，避免同名类重复
    #[test]
    fn detects_lwjgl2_libraries() {
        assert!(is_lwjgl2("org.lwjgl.lwjgl:lwjgl:2.9.1"));
        assert!(is_lwjgl2("org.lwjgl.lwjgl:lwjgl-platform:2.9.1:natives-windows"));
        assert!(is_lwjgl2("org.lwjgl:lwjgl:2.9.1"));
        assert!(!is_lwjgl2("org.lwjgl:lwjgl:3.4.3"));
        assert!(!is_lwjgl2("net.minecraftforge:forge:10.13.4.1614"));
    }

    /// 普通 minecraftArguments 与 Prism 一致：后处理的值覆盖前值；
    /// `+gameArgs` 按扩展语义拆成追加参数
    #[test]
    fn game_arguments_follow_prism_order_and_extensions() {
        let dir = temp_dir("game-args-order");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(
            dir.join("mmc-pack.json"),
            r#"{"formatVersion":1,"components":[{"uid":"net.minecraft","version":"1.7.10"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/net.minecraft.json"),
            r#"{"order":0,"minecraftArguments":"--username ${auth_player_name}"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/pack.json"),
            r#"{"order":10,"+gameArgs":"--width 1600 --height 900"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/override.json"),
            r#"{"order":20,"minecraftArguments":"--username Steve","+gameArgs":["--demo",1]}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(plan.base_arguments.as_deref(), Some("--username Steve"));
        assert_eq!(plan.arguments_override.as_deref(), Some("--username Steve"));
        assert_eq!(
            plan.extra_game_args,
            vec![
                "--width".to_string(),
                "1600".to_string(),
                "--height".to_string(),
                "900".to_string(),
                "--demo".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 加载器组件的 Prism 启动参数（ForgeWrapper 的 --launchTarget）不能覆盖现代版参数
    #[test]
    fn loader_patch_arguments_do_not_override_modern_arguments() {
        let dir = temp_dir("loader-args");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), "{}").unwrap();
        std::fs::write(
            dir.join("patches/net.minecraftforge.json"),
            r#"{"order":5,"uid":"net.minecraftforge","minecraftArguments":"--launchTarget forgeclient"}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(
            plan.base_arguments.as_deref(),
            Some("--launchTarget forgeclient")
        );
        assert!(plan.arguments_override.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 现代版本合并：整体替换无规则参数，保留条件参数，再追加 +gameArgs 与 tweakers
    #[test]
    fn merges_modern_game_arguments() {
        let plan = PatchPlan {
            arguments_override: Some("--username Steve --gameDir .".into()),
            extra_game_args: vec!["--width".into(), "1600".into()],
            tweakers: vec!["com.example.Tweaker".into()],
            ..Default::default()
        };
        let mut game = vec![ArgValue::Plain("--username Alex".into())];
        merge_modern_game_args(&mut game, &plan);
        let plain: Vec<String> = game
            .iter()
            .filter_map(|arg| match arg {
                ArgValue::Plain(value) => Some(value.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            plain,
            vec![
                "--username",
                "Steve",
                "--gameDir",
                ".",
                "--width",
                "1600",
                "--tweakClass",
                "com.example.Tweaker"
            ]
        );
    }

    /// 旧版合并：沿用覆盖后的 minecraftArguments，再追加 +gameArgs 与 tweakers
    #[test]
    fn merges_legacy_game_arguments() {
        let plan = PatchPlan {
            base_arguments: Some("--username Steve".into()),
            extra_game_args: vec!["--demo".into()],
            tweakers: vec!["com.example.Tweaker".into()],
            ..Default::default()
        };
        assert_eq!(
            merge_legacy_game_args(Some("--username Alex"), &plan).as_deref(),
            Some("--username Steve --demo --tweakClass com.example.Tweaker")
        );
    }

    /// 包内自带的 LWJGL 组件必须标记替换，否则旧 natives 会留在实例里
    #[test]
    fn bundled_lwjgl_components_mark_replacement() {
        let dir = temp_dir("lwjgl-flags");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), "{}").unwrap();
        std::fs::write(
            dir.join("patches/org.lwjgl.json"),
            r#"{"order":1,"uid":"org.lwjgl","libraries":[{"name":"org.lwjgl.lwjgl:lwjgl:2.9.4-nightly"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/org.lwjgl3.json"),
            r#"{"order":2,"uid":"org.lwjgl3","libraries":[]}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert!(plan.replaces_lwjgl2);
        assert!(plan.has_lwjgl3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 资源索引只认 net.minecraft 组件，加载器补丁不能覆盖
    #[test]
    fn asset_index_only_from_net_minecraft() {
        let dir = temp_dir("asset-index");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), "{}").unwrap();
        std::fs::write(
            dir.join("patches/net.minecraft.json"),
            r#"{"order":0,"assetIndex":{"id":"5"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/net.minecraftforge.json"),
            r#"{"order":5,"uid":"net.minecraftforge","assetIndex":{"id":"wrong"}}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(
            plan.asset_index.as_ref().and_then(|value| value.get("id")),
            Some(&Value::String("5".into()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 与 Prism 一致：补丁再次声明的 tweaker 会移动到参数末尾
    #[test]
    fn readded_tweakers_move_to_tail() {
        let dir = temp_dir("tweaker-order");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), "{}").unwrap();
        std::fs::write(
            dir.join("patches/1.json"),
            r#"{"order":1,"+tweakers":["a.Tweaker","b.Tweaker"]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/2.json"),
            r#"{"order":2,"+tweakers":["a.Tweaker"]}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(
            plan.tweakers,
            vec!["b.Tweaker".to_string(), "a.Tweaker".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--add-opens` 这类选项可以合法地重复出现；导入不能按 token 去重，
    /// 否则第一个目标之后的裸值会被 JVM 当成主类，后面的 -cp 随之失效。
    #[test]
    fn repeated_jvm_option_flags_are_preserved() {
        let dir = temp_dir("jvm-args-repeat");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(dir.join("mmc-pack.json"), "{}").unwrap();
        std::fs::write(
            dir.join("patches/forgepatches.json"),
            r#"{"order":3,"+jvmArgs":["-Djava.system.class.loader=com.gtnewhorizons.retrofuturabootstrap.RfbSystemClassLoader","--enable-native-access","ALL-UNNAMED","--add-opens","java.base/java.io=ALL-UNNAMED","--add-opens","java.base/java.lang=ALL-UNNAMED","--add-opens","java.base/java.util=ALL-UNNAMED"]}"#,
        )
        .unwrap();

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(plan.jvm_args.len(), 9);
        assert_eq!(plan.jvm_args.iter().filter(|arg| *arg == "--add-opens").count(), 3);
        let joined = plan.jvm_args.join(" ");
        let tokens = crate::launch::split_args(&joined);
        assert_eq!(tokens.iter().filter(|arg| *arg == "--add-opens").count(), 3);
        assert_eq!(tokens[3], "--add-opens");
        assert_eq!(tokens[4], "java.base/java.io=ALL-UNNAMED");
        assert_eq!(tokens[5], "--add-opens");
        assert_eq!(tokens[6], "java.base/java.lang=ALL-UNNAMED");
        assert_eq!(tokens[7], "--add-opens");
        assert_eq!(tokens[8], "java.base/java.util=ALL-UNNAMED");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GTNH 的 forgepatches / launchargs 是随包补丁，不是可安装加载器；
    /// 预览不能把它们报成不支持，本地 forgePatches 库要到补丁计划里。
    #[test]
    fn gtnh_auxiliary_components_are_bundled_patches() {
        let dir = temp_dir("gtnh-aux");
        std::fs::create_dir_all(dir.join("patches")).unwrap();
        std::fs::write(
            dir.join("mmc-pack.json"),
            r#"{"formatVersion":1,"components":[{"uid":"net.minecraft","version":"1.7.10"},{"uid":"me.eigenraven.lwjgl3ify.forgepatches"},{"uid":"net.minecraftforge","version":"10.13.4.1614"},{"uid":"me.eigenraven.lwjgl3ify.launchargs"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/me.eigenraven.lwjgl3ify.forgepatches.json"),
            r#"{"order":3,"+jvmArgs":["--add-opens","java.base/java.io=ALL-UNNAMED"],"libraries":[{"name":"com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches","MMC-hint":"local"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/me.eigenraven.lwjgl3ify.launchargs.json"),
            r#"{"order":100,"mainClass":"com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("patches/net.minecraftforge.json"),
            r#"{"order":5,"libraries":[{"name":"net.minecraftforge:forge:10.13.4.1614"}]}"#,
        )
        .unwrap();

        let preview = inspect(dir.to_str().unwrap()).unwrap();
        assert!(preview
            .components
            .iter()
            .all(|component| component.source == "bundle" && component.supported));
        assert!(preview.components.iter().any(|component| component.loader == "forgepatches"));
        assert!(preview.components.iter().any(|component| component.loader == "launchargs"));
        assert!(preview.warnings.is_empty());

        let plan = read_patch_plan(&Source::open(dir.to_str().unwrap()).unwrap());
        assert_eq!(
            plan.local_libraries,
            vec!["com.github.GTNewHorizons:lwjgl3ify:3.1.0:forgePatches".to_string()]
        );
        assert_eq!(
            plan.main_class.as_deref(),
            Some("com.gtnewhorizons.retrofuturabootstrap.MainStartOnFirstThread")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
