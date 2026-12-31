use crate::config::Config;
use crate::download::{self, FileTask, ProgressState};
use crate::instance;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::AppHandle;
use zip::ZipArchive;

const BASE: &str = "https://api.modrinth.com/v2";

/// 依次尝试官方 / MCIM 镜像的 Modrinth 接口。
/// 前置解析只发一两次请求，接口偶发超时或 429 会让整个前置被误判成「不存在」。
async fn mr_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<T> {
    let mut last_error: Option<anyhow::Error> = None;
    for base in crate::sources::modrinth_api_bases() {
        let candidate = match url.strip_prefix(BASE) {
            Some(rest) => format!("{base}{rest}"),
            None => url.to_string(),
        };
        match download::get_json::<T>(client, &candidate, false).await {
            Ok(value) => return Ok(value),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("Modrinth 接口不可用")))
}
/// 一次最多自动补几个前置，避免模组写错依赖时无限拉取
const MAX_AUTO_DEPS: usize = 8;

/// 由加载器或 Java 提供的内置依赖，不需要也不应该下载。
const RUNTIME_IDS: &[&str] = &[
    "minecraft",
    "java",
    "forge",
    "neoforge",
    "fabricloader",
    "fabric-loader",
    "quilt_loader",
    "quilt-loader",
    "fabric",
    "quilt",
    "optifine",
    "minecraftforge",
];

/// 模组 ID 和 Modrinth 项目 slug 不一致时的手工对照，其余直接按 ID 查。
fn project_slug(id: &str) -> &str {
    match id {
        "cloth-config2" | "cloth_config" => "cloth-config",
        "architectury" => "architectury-api",
        "geckolib3" | "geckolib3q" | "geckolib4" => "geckolib",
        "kotlinforforge" => "kotlin-for-forge",
        "ftblibrary" | "ftb-library-forge" => "ftb-library",
        "citadel" => "citadel",
        _ => id,
    }
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct DependencyReport {
    /// 自动补装成功的前置（展示名）
    pub installed: Vec<String>,
    /// 找到了但下载失败的
    pub failed: Vec<String>,
    /// 在 Modrinth 找不到对应项目、需要手动安装的
    pub unresolved: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ModImportOutcome {
    pub imported: u32,
    pub dependencies: DependencyReport,
}

#[derive(Debug, Clone)]
struct Requirement {
    id: String,
    mandatory: bool,
    /// 依赖声明的版本约束；多个约束用 ` || ` 连接
    range: Option<String>,
}

fn zip_text<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<String> {
    let mut file = archive.by_name(name).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// fabric.mod.json 里的版本约束可以是字符串，也可以是字符串数组（数组表示多选一）。
fn json_range(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::to_string)
                .collect();
            (!parts.is_empty()).then(|| parts.join(" || "))
        }
        _ => None,
    }
}

fn push_requirement(
    list: &mut Vec<Requirement>,
    id: &str,
    mandatory: bool,
    range: Option<String>,
) {
    let id = id.trim().to_lowercase();
    if id.is_empty() || !mandatory {
        return;
    }
    if RUNTIME_IDS.contains(&id.as_str()) {
        return;
    }
    // fabric-api 拆出来的模块（fabric-api-base 等）由 fabric-api 本体提供，只补本体
    if id.starts_with("fabric-") && id != "fabric-api" {
        return;
    }
    if list.iter().any(|item| item.id == id) {
        return;
    }
    list.push(Requirement {
        id,
        mandatory,
        range: range.filter(|value| !value.trim().is_empty()),
    });
}

fn parse_fabric(text: &str, list: &mut Vec<Requirement>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let Some(depends) = value.get("depends").and_then(|item| item.as_object()) else {
        return;
    };
    for (id, range) in depends {
        push_requirement(list, id, true, json_range(range));
    }
}

fn parse_quilt(text: &str, list: &mut Vec<Requirement>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    let Some(depends) = value
        .get("quilt_loader")
        .and_then(|loader| loader.get("depends"))
        .and_then(|item| item.as_array())
    else {
        return;
    };
    for item in depends {
        if let Some(id) = item.as_str() {
            push_requirement(list, id, true, None);
        } else if let Some(object) = item.as_object() {
            let id = object.get("id").and_then(|value| value.as_str());
            let optional = object
                .get("optional")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if let Some(id) = id {
                push_requirement(list, id, !optional, object.get("versions").and_then(json_range));
            }
        }
    }
}

/// 去掉 TOML 行内注释，保留引号内的 `#`。
pub(crate) fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(current) = quote {
            if byte == b'\\' && current == b'"' {
                escaped = true;
            } else if byte == current {
                quote = None;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if byte == b'#' {
            return &line[..index];
        }
    }
    line
}

/// 解析 `key = "value"` / `key = 'value'` / `key = value`，自动去掉行内注释与引号。
fn toml_field(line: &str, key: &str) -> Option<String> {
    let cleaned = strip_toml_comment(line).trim();
    let rest = cleaned.strip_prefix(key)?;
    if !rest.starts_with(|ch: char| ch.is_whitespace() || ch == '=') {
        return None;
    }
    let rest = rest.trim_start();
    let value = rest.strip_prefix('=')?.trim();
    if value.is_empty() {
        return None;
    }
    let mut chars = value.chars();
    let first = chars.next()?;
    if first == '"' || first == '\'' {
        let quote = first;
        let mut out = String::new();
        let mut escaped = false;
        for ch in chars {
            if escaped {
                out.push(ch);
                escaped = false;
                continue;
            }
            if quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                return Some(out);
            }
            out.push(ch);
        }
        Some(out)
    } else {
        Some(
            value
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string(),
        )
    }
}

/// mods.toml / neoforge.mods.toml 的前置写在 [[dependencies.<modid>]] 段里。
/// NeoForge 1.21+ 用 `type = "required" / "optional"`，旧 Forge 用 `mandatory = true/false`。
fn parse_forge(text: &str, list: &mut Vec<Requirement>) {
    let mut in_section = false;
    let mut current: Option<(String, Option<bool>, Option<bool>, Option<String>)> = None;

    fn flush(
        current: &mut Option<(String, Option<bool>, Option<bool>, Option<String>)>,
        list: &mut Vec<Requirement>,
    ) {
        if let Some((id, mandatory, type_required, range)) = current.take() {
            let required = type_required.or(mandatory).unwrap_or(true);
            push_requirement(list, &id, required, range);
        }
    }

    for line in text.lines() {
        let trimmed = strip_toml_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("[[") {
            flush(&mut current, list);
            let section = trimmed.replace(' ', "").to_lowercase();
            in_section = section.starts_with("[[dependencies.") && section.ends_with("]]");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(id) = toml_field(trimmed, "modId") {
            // 新的一段开始，先把上一段收尾
            flush(&mut current, list);
            current = Some((id, None, None, None));
            continue;
        }
        if let Some((_, mandatory, type_required, range)) = current.as_mut() {
            if let Some(value) = toml_field(trimmed, "mandatory") {
                *mandatory = Some(value.eq_ignore_ascii_case("true"));
            }
            if let Some(value) = toml_field(trimmed, "type") {
                *type_required = Some(value.eq_ignore_ascii_case("required"));
            }
            if range.is_none() {
                if let Some(value) = toml_field(trimmed, "versionRange") {
                    // Forge 的单个版本号只是「推荐版本」，不构成限制；只保留真正的区间写法
                    let constrained = value
                        .chars()
                        .any(|ch| matches!(ch, '[' | '(' | '>' | '<' | '=' | '~' | '^'));
                    if constrained || value.trim() == "*" {
                        *range = Some(value);
                    }
                }
            }
        }
    }
    flush(&mut current, list);
}

/// 按实例加载器只读对应格式的元数据。
/// Forge 整合包里常混有多加载器 jar，它们也带 fabric.mod.json，
/// 读它会把 fabric-api 这类在 Forge 下无关的前置算成缺失。
fn read_requirements_from_zip<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    loader: &str,
) -> Vec<Requirement> {
    let mut list = Vec::new();
    match loader {
        "fabric" => {
            if let Some(text) = zip_text(archive, "fabric.mod.json") {
                parse_fabric(&text, &mut list);
            }
        }
        "quilt" => {
            if let Some(text) = zip_text(archive, "quilt.mod.json") {
                parse_quilt(&text, &mut list);
            }
            // Quilt 也兼容 fabric 模组
            if list.is_empty() {
                if let Some(text) = zip_text(archive, "fabric.mod.json") {
                    parse_fabric(&text, &mut list);
                }
            }
        }
        _ => {
            for name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
                if let Some(text) = zip_text(archive, name) {
                    parse_forge(&text, &mut list);
                }
            }
        }
    }
    list
}

fn read_requirements(path: &Path, loader: &str) -> Vec<Requirement> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return Vec::new();
    };
    read_requirements_from_zip(&mut archive, loader)
}

/// jar 里声明的 Mod 元数据：id、显示名与版本。
/// 显示名用来区分「同一个 id 的不同分支 / 替换版」，例如 Mekalus 与 Oculus。
#[derive(Debug, Clone)]
pub(crate) struct JarMeta {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
}

fn parse_forge_mod_metas(text: &str) -> Vec<JarMeta> {
    let mut result = Vec::new();
    let mut in_mods = false;
    let mut current: Option<JarMeta> = None;

    fn flush(current: &mut Option<JarMeta>, result: &mut Vec<JarMeta>) {
        if let Some(meta) = current.take() {
            if !meta.id.is_empty() {
                result.push(meta);
            }
        }
    }

    for line in text.lines() {
        let trimmed = strip_toml_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("[[") {
            flush(&mut current, &mut result);
            in_mods = trimmed.replace(' ', "").eq_ignore_ascii_case("[[mods]]");
            if in_mods {
                current = Some(JarMeta {
                    id: String::new(),
                    name: None,
                    version: None,
                });
            }
            continue;
        }
        if !in_mods {
            continue;
        }
        if let Some(meta) = current.as_mut() {
            // `${file.jarVersion}` 这类是 Forge 的占位符，不是真实元数据，直接跳过
            let meta_field = |key: &str| {
                toml_field(trimmed, key)
                    .filter(|value| !value.trim().starts_with("${"))
            };
            if meta.id.is_empty() {
                if let Some(id) = meta_field("modId") {
                    meta.id = id.to_lowercase();
                }
            }
            if meta.name.is_none() {
                meta.name = meta_field("displayName");
            }
            if meta.version.is_none() {
                meta.version = meta_field("version");
            }
        }
    }
    flush(&mut current, &mut result);
    result
}

pub(crate) fn parse_forge_mod_meta(text: &str) -> Option<JarMeta> {
    parse_forge_mod_metas(text).into_iter().next()
}

fn push_unique_meta(list: &mut Vec<JarMeta>, meta: JarMeta) {
    if !list.iter().any(|item| item.id == meta.id) {
        list.push(meta);
    }
}

/// 读取 jar 自身元数据（包含 Jar-in-Jar 里的 Mod）。
/// 同一个 jar 可能打包多个 Mod（如 Create 内置 flywheel / ponder），
/// 它们都能满足其它 Mod 的前置声明，所以需要全部收集。
fn jar_metas_from_zip<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    scan_nested: bool,
) -> Vec<JarMeta> {
    let mut metas = Vec::new();
    if let Some(text) = zip_text(archive, "fabric.mod.json") {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(id) = value.get("id").and_then(|item| item.as_str()) {
                metas.push(JarMeta {
                    id: id.to_lowercase(),
                    name: value
                        .get("name")
                        .and_then(|item| item.as_str())
                        .map(str::to_string),
                    version: value
                        .get("version")
                        .and_then(|item| item.as_str())
                        .map(str::to_string),
                });
            }
        }
    }
    if let Some(text) = zip_text(archive, "quilt.mod.json") {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(loader) = value.get("quilt_loader") {
                if let Some(id) = loader.get("id").and_then(|item| item.as_str()) {
                    push_unique_meta(
                        &mut metas,
                        JarMeta {
                            id: id.to_lowercase(),
                            name: loader
                                .get("metadata")
                                .and_then(|item| item.get("name"))
                                .and_then(|item| item.as_str())
                                .or_else(|| {
                                    value
                                        .get("metadata")
                                        .and_then(|item| item.get("name"))
                                        .and_then(|item| item.as_str())
                                })
                                .or_else(|| value.get("name").and_then(|item| item.as_str()))
                                .map(str::to_string),
                            version: loader
                                .get("version")
                                .and_then(|item| item.as_str())
                                .map(str::to_string)
                                .or_else(|| {
                                    value
                                        .get("version")
                                        .and_then(|item| item.as_str())
                                        .map(str::to_string)
                                }),
                        },
                    );
                }
            }
        }
    }
    for name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(text) = zip_text(archive, name) {
            for meta in parse_forge_mod_metas(&text) {
                push_unique_meta(&mut metas, meta);
            }
        }
    }
    if !scan_nested {
        return metas;
    }
    let nested: Vec<String> = archive
        .file_names()
        .filter(|name| {
            (name.starts_with("META-INF/jarjar/") || name.starts_with("META-INF/jars/"))
                && name.ends_with(".jar")
        })
        .map(str::to_string)
        .collect();
    for name in nested.into_iter().take(64) {
        let Ok(mut entry) = archive.by_name(&name) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() || bytes.len() > 64 * 1024 * 1024 {
            continue;
        }
        let Ok(mut inner) = ZipArchive::new(Cursor::new(bytes)) else {
            continue;
        };
        for meta in jar_metas_from_zip(&mut inner, false) {
            push_unique_meta(&mut metas, meta);
        }
    }
    metas
}

pub(crate) fn jar_meta(path: &Path) -> Option<JarMeta> {
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    // 普通 Mod 顶层就有元数据，不必解压 Jar-in-Jar；只有包装 jar 才继续往嵌套里找
    if let Some(meta) = jar_metas_from_zip(&mut archive, false).into_iter().next() {
        return Some(meta);
    }
    jar_metas_from_zip(&mut archive, true).into_iter().next()
}

/// 读取 jar 自身的 mod id，用来判断前置是否已经装过。
fn jar_mod_id(path: &Path) -> Option<String> {
    jar_meta(path).map(|meta| meta.id)
}

/// 已安装模组提供的 ID 集合（包含 Jar-in-Jar 里的 Mod）。
pub fn installed_ids(mods_dir: &Path) -> HashSet<String> {
    installed_meta_deep(mods_dir)
        .into_iter()
        .map(|item| item.id)
        .collect()
}

/// 已安装模组的元数据，供依赖检查比对版本。
#[derive(Debug, Clone, Serialize)]
pub struct InstalledModInfo {
    pub id: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub file: String,
}

fn installed_meta_inner(mods_dir: &Path, deep: bool) -> Vec<InstalledModInfo> {
    let mut list = Vec::new();
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return list;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().to_string();
        if !file.to_lowercase().ends_with(".jar") {
            continue;
        }
        let Ok(file_handle) = File::open(&path) else {
            continue;
        };
        let Ok(mut archive) = ZipArchive::new(file_handle) else {
            continue;
        };
        for meta in jar_metas_from_zip(&mut archive, deep) {
            list.push(InstalledModInfo {
                id: meta.id,
                name: meta.name,
                version: meta.version,
                file: file.clone(),
            });
        }
    }
    list.sort_by(|a, b| a.id.cmp(&b.id).then(a.file.cmp(&b.file)));
    list
}

/// 只看 jar 顶层元数据（供投影 Mod 检测等轻量场景使用）。
pub fn installed_meta(mods_dir: &Path) -> Vec<InstalledModInfo> {
    installed_meta_inner(mods_dir, false)
}

/// 包含 Jar-in-Jar 内置 Mod 的完整元数据（供依赖检查 / 冲突检查使用）。
pub fn installed_meta_deep(mods_dir: &Path) -> Vec<InstalledModInfo> {
    installed_meta_inner(mods_dir, true)
}

/// jar 声明的必需前置（含版本约束），供依赖检查使用。
#[derive(Debug, Clone)]
pub struct DeclaredDependency {
    pub id: String,
    pub range: Option<String>,
    pub required_by: String,
}

pub fn declared_dependencies(mods_dir: &Path, loader: &str) -> Vec<DeclaredDependency> {
    let mut list = Vec::new();
    let ignored = load_dependency_overrides(mods_dir, loader);
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return list;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().to_string();
        if !file.to_lowercase().ends_with(".jar") {
            continue;
        }
        let Ok(file_handle) = File::open(&path) else {
            continue;
        };
        let Ok(mut archive) = ZipArchive::new(file_handle) else {
            continue;
        };
        let mod_ids: Vec<String> = jar_metas_from_zip(&mut archive, false)
            .into_iter()
            .map(|meta| meta.id)
            .collect();
        for requirement in read_requirements_from_zip(&mut archive, loader) {
            if requirement_ignored(&ignored, &mod_ids, &requirement.id) {
                continue;
            }
            list.push(DeclaredDependency {
                id: requirement.id,
                range: requirement.range,
                required_by: file.clone(),
            });
        }
    }
    list
}

/// Fabric Loader 的依赖覆盖文件（config/fabric_loader_dependencies.json）：
/// 整合包常用它把缺少的前置标记为 IGNORED（例如没随包分发的 CurseForge 模组），
/// 启动器检查也要照做，否则会把 Fabric 已经放行的依赖误报成缺失。
fn load_dependency_overrides(mods_dir: &Path, loader: &str) -> HashMap<String, HashSet<String>> {
    let mut ignored: HashMap<String, HashSet<String>> = HashMap::new();
    if !loader.eq_ignore_ascii_case("fabric") && !loader.eq_ignore_ascii_case("quilt") {
        return ignored;
    }
    let Some(root) = mods_dir.parent() else {
        return ignored;
    };
    let Ok(bytes) = std::fs::read(root.join("config").join("fabric_loader_dependencies.json"))
    else {
        return ignored;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return ignored;
    };
    let Some(overrides) = value.get("overrides").and_then(|item| item.as_object()) else {
        return ignored;
    };
    for (mod_id, rules) in overrides {
        let Some(depends) = rules.get("-depends").and_then(|item| item.as_object()) else {
            continue;
        };
        for (dep_id, action) in depends {
            let is_ignored = action
                .as_str()
                .map(|value| value.eq_ignore_ascii_case("IGNORED"))
                .unwrap_or(false);
            if is_ignored {
                ignored
                    .entry(mod_id.to_lowercase())
                    .or_default()
                    .insert(dep_id.to_lowercase());
            }
        }
    }
    ignored
}

/// 一个 jar 里所有声明该前置的 Mod 都在覆盖文件里忽略了它，才算整体忽略
fn requirement_ignored(
    ignored: &HashMap<String, HashSet<String>>,
    mod_ids: &[String],
    dep_id: &str,
) -> bool {
    !mod_ids.is_empty()
        && mod_ids
            .iter()
            .all(|id| ignored.get(id).is_some_and(|set| set.contains(dep_id)))
}

/// 同一个 mod id 装了多份的详情。
pub struct DuplicateMod {
    pub id: String,
    pub files: Vec<PathBuf>,
    /// 各 jar 声明的显示名（去重、非空）。
    /// 出现多个通常意味着同 ID 的不同分支 / 替换版，不能盲目只留一份。
    pub names: Vec<String>,
}

/// 同一个 mod id 装了多份 jar（作者换文件名、手动复制都会出现）。
pub fn duplicate_mods(mods_dir: &Path) -> Vec<DuplicateMod> {
    let mut map: std::collections::HashMap<String, Vec<(PathBuf, Option<String>)>> =
        std::collections::HashMap::new();
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.ends_with(".jar") {
            continue;
        }
        if let Some(meta) = jar_meta(&path) {
            map.entry(meta.id).or_default().push((path, meta.name));
        }
    }
    let mut list: Vec<DuplicateMod> = map
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|(id, mut files)| {
            files.sort_by(|a, b| a.0.cmp(&b.0));
            let mut names: Vec<String> = Vec::new();
            for (_, name) in &files {
                if let Some(name) = name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
                    if !names.iter().any(|item| item == name) {
                        names.push(name.to_string());
                    }
                }
            }
            DuplicateMod {
                id,
                files: files.into_iter().map(|(path, _)| path).collect(),
                names,
            }
        })
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

/// 已装 jar 声明为必需、但实例里找不到的前置 mod id（去重、排除加载器内置）。
/// 顶层元数据缺前置时才扫描 Jar-in-Jar 内置 Mod，正常整合包不增加额外解压开销。
pub fn missing_requirements(mods_dir: &Path, loader: &str) -> Vec<String> {
    let mut present: HashSet<String> = HashSet::new();
    let mut requirements: Vec<String> = Vec::new();
    let mut nested_candidates: Vec<PathBuf> = Vec::new();
    let ignored = load_dependency_overrides(mods_dir, loader);
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !name.ends_with(".jar") {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let Ok(mut archive) = ZipArchive::new(file) else {
            continue;
        };
        let metas = jar_metas_from_zip(&mut archive, false);
        let mod_ids: Vec<String> = metas.iter().map(|meta| meta.id.clone()).collect();
        for meta in metas {
            present.insert(meta.id);
        }
        let has_nested = archive.file_names().any(|name| {
            (name.starts_with("META-INF/jarjar/") || name.starts_with("META-INF/jars/"))
                && name.ends_with(".jar")
        });
        if has_nested {
            nested_candidates.push(path);
        }
        for requirement in read_requirements_from_zip(&mut archive, loader)
            .into_iter()
            .filter(|item| item.mandatory)
        {
            if requirement_ignored(&ignored, &mod_ids, &requirement.id) {
                continue;
            }
            if !requirements.contains(&requirement.id) {
                requirements.push(requirement.id);
            }
        }
    }
    let mut missing: Vec<String> = requirements
        .into_iter()
        .filter(|id| !present.contains(id))
        .collect();
    if missing.is_empty() {
        return missing;
    }
    for path in nested_candidates {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let Ok(mut archive) = ZipArchive::new(file) else {
            continue;
        };
        for meta in jar_metas_from_zip(&mut archive, true) {
            present.insert(meta.id);
        }
    }
    missing.retain(|id| !present.contains(id));
    missing
}

/// 从完整继承链推断实例的加载器与游戏版本。
/// 不能只看实例 id：整合包实例的名字通常不含加载器，直接猜会把 Forge 包当成原版，
/// 之后不带 loader 去 Modrinth 查前置就可能下到别的加载器的 jar。
/// 注意返回顺序是 `(loader, game_version)`，调用方都按这个顺序解构。
fn instance_env(cfg: &Config, version_id: &str) -> (String, String) {
    match crate::install::instance_context(cfg, version_id) {
        Ok((game_version, loader)) => (loader, game_version),
        Err(_) => ("vanilla".to_string(), version_id.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct MrVersion {
    #[serde(default)]
    version_number: String,
    #[serde(default)]
    files: Vec<MrFile>,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    dependencies: Vec<MrDep>,
}

#[derive(Debug, Deserialize)]
struct MrFile {
    #[serde(default)]
    url: String,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct MrDep {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    version_id: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    dependency_type: String,
}

struct Resolved {
    name: String,
    url: String,
    file_name: String,
    size: u64,
}

fn sha1_of(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = Sha1::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}

/// 从 jar 的 fabric / quilt / forge 元数据里找 Modrinth 项目链接。
fn modrinth_slug_from_jar(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut archive = ZipArchive::new(file).ok()?;
    for name in [
        "fabric.mod.json",
        "quilt.mod.json",
        "META-INF/neoforge.mods.toml",
        "META-INF/mods.toml",
    ] {
        if let Some(text) = zip_text(&mut archive, name) {
            if let Some(slug) = modrinth_slug_from_text(&text) {
                return Some(slug);
            }
        }
    }
    None
}

fn modrinth_slug_from_text(text: &str) -> Option<String> {
    const MARKER: &str = "modrinth.com/mod/";
    let mut rest = text;
    while let Some(index) = rest.find(MARKER) {
        let tail = &rest[index + MARKER.len()..];
        let slug: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !slug.is_empty() {
            return Some(slug);
        }
        rest = tail;
    }
    None
}

/// 只查明确加载器的版本列表；不带 loaders 过滤会拿到别的加载器的 jar。
fn version_query(project: &str, loader: &str, game_version: &str) -> Option<reqwest::Url> {
    let tag = match loader {
        "fabric" => "fabric",
        "quilt" => "quilt",
        "forge" => "forge",
        "neoforge" => "neoforge",
        _ => return None,
    };
    let mut url = reqwest::Url::parse(&format!("{BASE}/project/{project}/version")).ok()?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("game_versions", &format!("[\"{game_version}\"]"));
        pairs.append_pair("loaders", &format!("[\"{tag}\"]"));
    }
    Some(url)
}

fn resolved_from(version: &MrVersion) -> Option<Resolved> {
    let file = version
        .files
        .iter()
        .find(|file| file.primary)
        .or_else(|| version.files.first())?;
    if file.url.is_empty() {
        return None;
    }
    let file_name = Path::new(&file.filename)
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("{}.jar", version.project_id));
    Some(Resolved {
        name: if file.filename.is_empty() {
            file_name.clone()
        } else {
            file.filename.clone()
        },
        url: file.url.clone(),
        file_name,
        size: file.size,
    })
}

/// 在 Modrinth 上找某个 mod id 对应当前加载器 / 游戏版本的最新文件。
async fn resolve(
    client: &reqwest::Client,
    id: &str,
    loader: &str,
    game_version: &str,
) -> Option<Resolved> {
    let url = version_query(project_slug(id), loader, game_version)?;
    let mut versions: Vec<MrVersion> = mr_json(client, url.as_str()).await.ok()?;
    // Quilt 可直接加载 Fabric Mod：项目没有单独标 quilt 时回退查 fabric 版本
    if versions.is_empty() && loader == "quilt" {
        if let Some(fallback) = version_query(project_slug(id), "fabric", game_version) {
            versions = mr_json(client, fallback.as_str()).await.ok()?;
        }
    }
    let version = versions.first()?;
    let mut item = resolved_from(version)?;
    item.name = if version.version_number.is_empty() {
        id.to_string()
    } else {
        format!("{id} {}", version.version_number)
    };
    Some(item)
}

/// 按 Modrinth 项目 / 版本精确解析一个前置。
async fn resolve_dependency(
    client: &reqwest::Client,
    project: Option<&str>,
    version_id: Option<&str>,
    loader: &str,
    game_version: &str,
) -> Option<Resolved> {
    if let Some(id) = version_id.filter(|value| !value.is_empty()) {
        let url = format!("{BASE}/version/{id}");
        let version: MrVersion = mr_json(client, &url).await.ok()?;
        return resolved_from(&version);
    }
    let project = project.filter(|value| !value.is_empty())?;
    let url = version_query(project, loader, game_version)?;
    let versions: Vec<MrVersion> = mr_json(client, url.as_str()).await.ok()?;
    resolved_from(versions.first()?)
}

/// 优先用 jar 的 SHA1 精确命中 Modrinth 官方依赖；
/// 命中不了再读元数据里的项目链接，取该项目当前匹配版本的依赖列表。
async fn official_dependencies(
    client: &reqwest::Client,
    jar: &Path,
    loader: &str,
    game_version: &str,
) -> Vec<MrDep> {
    if let Some(hash) = sha1_of(jar) {
        let url = format!("{BASE}/version_file/{hash}");
        if let Ok(version) = mr_json::<MrVersion>(client, &url).await {
            // 命中就以官方列表为准：即使没有 required，也说明这版确实不需要额外前置
            return version.dependencies;
        }
    }
    let Some(slug) = modrinth_slug_from_jar(jar) else {
        return Vec::new();
    };
    let Some(url) = version_query(&slug, loader, game_version) else {
        return Vec::new();
    };
    let Ok(versions) = mr_json::<Vec<MrVersion>>(client, url.as_str()).await else {
        return Vec::new();
    };
    versions
        .first()
        .map(|version| version.dependencies.clone())
        .unwrap_or_default()
}

/// 按 Modrinth 官方依赖列表补前置。
/// 先下到临时目录读出 mod id，已经装过的直接丢掉，避免同一前置出现两份。
#[allow(clippy::too_many_arguments)]
async fn install_official(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    mods_dir: &Path,
    dependencies: Vec<MrDep>,
    loader: &str,
    game_version: &str,
    present: &mut HashSet<String>,
    progress: Arc<ProgressState>,
    report: &mut DependencyReport,
) {
    let mut seen: HashSet<String> = HashSet::new();
    let temp_dir = crate::config::data_dir().join("tmp");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let mut count = 0usize;

    for dep in dependencies {
        if count >= MAX_AUTO_DEPS || progress.is_cancelled() {
            break;
        }
        if dep.dependency_type != "required" {
            continue;
        }
        let key = dep
            .project_id
            .clone()
            .or_else(|| dep.version_id.clone())
            .unwrap_or_default();
        if key.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        // 报告的失败项尽量用文件名，project_id 是一串随机字符，用户看不懂
        let label = dep.file_name.clone().unwrap_or_else(|| key.clone());
        let Some(item) = resolve_dependency(
            client,
            dep.project_id.as_deref(),
            dep.version_id.as_deref(),
            loader,
            game_version,
        )
        .await
        else {
            report.unresolved.push(label);
            continue;
        };
        count += 1;

        if std::fs::create_dir_all(&temp_dir).is_err() {
            report.failed.push(item.name);
            continue;
        }
        let temp = temp_dir.join(format!("dep-{}-{}-{}", std::process::id(), nonce, count));
        let task = FileTask {
            alternates: Vec::new(),
            url: item.url.clone(),
            dest: temp.clone(),
            sha1: None,
            size: item.size,
            label: item.file_name.clone(),
        };
        progress.set_message(format!("补齐前置 {}…", item.name));
        download::emit_now(app, &progress);
        if download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone())
            .await
            .is_err()
        {
            let _ = std::fs::remove_file(&temp);
            report.failed.push(item.name);
            continue;
        }
        if let Some(id) = jar_mod_id(&temp) {
            if present.contains(&id) {
                let _ = std::fs::remove_file(&temp);
                continue;
            }
            present.insert(id);
        }
        let copied = std::fs::copy(&temp, mods_dir.join(&item.file_name)).is_ok();
        let _ = std::fs::remove_file(&temp);
        if copied {
            report.installed.push(item.name);
        } else {
            report.failed.push(item.name);
        }
    }
}

/// 安装完一个模组后，补齐它在元数据里声明但当前实例缺少的前置。
pub async fn install_missing(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    jar: &Path,
    progress: Arc<ProgressState>,
) -> DependencyReport {
    let mut report = DependencyReport::default();
    let Ok(mods_dir) = instance::content_dir(cfg, instance_id, "mods") else {
        return report;
    };
    let mut present = installed_ids(&mods_dir);
    if let Some(id) = jar_mod_id(jar) {
        present.insert(id);
    }

    let (loader, game_version) = instance_env(cfg, instance_id);
    // 原版实例没有加载器，前置装了也不会被加载
    if loader == "vanilla" {
        return report;
    }

    // 元数据里声明的前置都齐了就不用再联网：批量导入整合包时能省掉大量请求
    let requirements = read_requirements(jar, &loader);
    if requirements.is_empty()
        || !requirements
            .iter()
            .any(|item| item.mandatory && !present.contains(&item.id))
    {
        return report;
    }

    // 有缺的才查 Modrinth 官方依赖：jar 的 SHA1 精确命中版本，或者读元数据里的项目链接。
    // 拿不到官方列表时再退回解析 jar 元数据 + mod id 对照表。
    let official = official_dependencies(client, jar, &loader, &game_version).await;
    if !official.is_empty() {
        install_official(
            app,
            client,
            cfg,
            &mods_dir,
            official,
            &loader,
            &game_version,
            &mut present,
            progress,
            &mut report,
        )
        .await;
        return report;
    }

    let mut resolved = Vec::new();
    for requirement in requirements.into_iter().filter(|item| item.mandatory) {
        if resolved.len() >= MAX_AUTO_DEPS {
            break;
        }
        if present.contains(&requirement.id) {
            continue;
        }
        let Some(item) = resolve(client, &requirement.id, &loader, &game_version).await else {
            report.unresolved.push(requirement.id);
            continue;
        };
        present.insert(requirement.id);
        resolved.push(item);
    }

    for item in resolved {
        if progress.is_cancelled() {
            break;
        }
        progress.set_message(format!("补齐前置 {}…", item.name));
        download::emit_now(app, &progress);
        let task = FileTask {
            alternates: Vec::new(),
            url: item.url,
            dest: mods_dir.join(&item.file_name),
            sha1: None,
            size: item.size,
            label: item.file_name.clone(),
        };
        match download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await {
            Ok(()) => report.installed.push(item.name),
            Err(_) => report.failed.push(item.name),
        }
    }

    report
}

/// 按 mod id 列表补齐前置（一键修复用）。
/// 先让声明了这些前置的 jar 走 Modrinth 官方依赖（SHA1 / 项目链接），
/// 剩下的再按 mod id 解析；只有明确匹配当前加载器 / 游戏版本才会下载。
pub async fn install_requirements(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    ids: &[String],
    progress: Arc<ProgressState>,
) -> DependencyReport {
    let mut report = DependencyReport::default();
    if ids.is_empty() {
        return report;
    }
    let Ok(mods_dir) = instance::content_dir(cfg, instance_id, "mods") else {
        return report;
    };
    let (loader, game_version) = instance_env(cfg, instance_id);
    if loader == "vanilla" {
        report.unresolved = ids.to_vec();
        return report;
    }

    // 找出声明了这些缺失前置的 jar，用它们的 SHA1 拿官方依赖列表。
    // 一次修复最多查 24 个 jar，避免整合包场景打出过多请求。
    let mut declaring: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&mods_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !path.is_file() || !name.ends_with(".jar") {
                continue;
            }
            if read_requirements(&path, &loader)
                .into_iter()
                .any(|item| item.mandatory && ids.contains(&item.id))
            {
                declaring.push(path);
            }
        }
    }
    let mut present = installed_ids(&mods_dir);
    for jar in declaring.iter().take(24) {
        let official = official_dependencies(client, jar, &loader, &game_version).await;
        if official.is_empty() {
            continue;
        }
        install_official(
            app,
            client,
            cfg,
            &mods_dir,
            official,
            &loader,
            &game_version,
            &mut present,
            progress.clone(),
            &mut report,
        )
        .await;
    }

    // 官方依赖补完后重新扫描，剩下的 mod id 再走原来的解析逻辑
    present = installed_ids(&mods_dir);
    let remaining: Vec<String> = ids
        .iter()
        .filter(|id| !present.contains(*id))
        .cloned()
        .collect();

    let mut resolved = Vec::new();
    for id in &remaining {
        if resolved.len() >= MAX_AUTO_DEPS {
            break;
        }
        let Some(item) = resolve(client, id, &loader, &game_version).await else {
            report.unresolved.push(id.clone());
            continue;
        };
        resolved.push(item);
    }

    for item in resolved {
        if progress.is_cancelled() {
            break;
        }
        progress.set_message(format!("补齐前置 {}…", item.name));
        download::emit_now(app, &progress);
        let task = FileTask {
            alternates: Vec::new(),
            url: item.url,
            dest: mods_dir.join(&item.file_name),
            sha1: None,
            size: item.size,
            label: item.file_name.clone(),
        };
        match download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await {
            Ok(()) => report.installed.push(item.name),
            Err(_) => report.failed.push(item.name),
        }
    }

    report
}

/// 光影加载器检测结果：有没有装、装的是哪个、没装时推荐哪个
#[derive(Debug, Clone, Serialize)]
pub struct ShaderSupport {
    pub loader: String,
    pub game_version: String,
    /// 已检测到的光影加载器；空表示没有
    pub provider: Option<String>,
    /// 推荐安装的 Modrinth 项目 id
    pub recommend: Option<String>,
    pub recommend_label: Option<String>,
}

/// 只在本地扫描 mods 目录，不联网
pub fn shader_support(cfg: &Config, version_id: &str) -> ShaderSupport {
    let (loader, game_version) = instance_env(cfg, version_id);
    let mut provider: Option<&str> = None;
    if let Ok(dir) = instance::content_dir(cfg, version_id, "mods") {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.ends_with(".jar") {
                continue;
            }
            if name.contains("iris") {
                provider = Some("Iris");
                break;
            }
            if name.contains("oculus") {
                provider = Some("Oculus");
            } else if provider.is_none() && name.contains("optifine") {
                provider = Some("OptiFine");
            }
        }
    }
    let (recommend, recommend_label) = match loader.as_str() {
        "fabric" | "quilt" | "neoforge" => (Some("iris".to_string()), Some("Iris".to_string())),
        "forge" => (Some("oculus".to_string()), Some("Oculus".to_string())),
        _ => (None, None),
    };
    ShaderSupport {
        loader,
        game_version,
        provider: provider.map(str::to_string),
        recommend,
        recommend_label,
    }
}

/// 给实例装上一个推荐的光影加载器，返回装上的名字
pub async fn install_shader_loader(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    progress: Arc<ProgressState>,
) -> anyhow::Result<String> {
    let support = shader_support(cfg, instance_id);
    if let Some(provider) = support.provider.clone() {
        return Ok(provider);
    }
    let Some(project) = support.recommend.clone() else {
        anyhow::bail!("原版实例没有光影支持，建议先安装 Fabric + Iris，或改装 OptiFine");
    };
    let Some(item) = resolve(client, &project, &support.loader, &support.game_version).await
    else {
        anyhow::bail!(
            "没找到与 {} {} 匹配的光影加载器，请手动下载",
            support.loader,
            support.game_version
        );
    };
    let mods_dir = instance::content_dir(cfg, instance_id, "mods")?;
    progress.set_message(format!("正在安装 {}…", item.name));
    download::emit_now(app, &progress);
    let task = FileTask {
        alternates: Vec::new(),
        url: item.url,
        dest: mods_dir.join(&item.file_name),
        sha1: None,
        size: item.size,
        label: item.file_name.clone(),
    };
    download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await?;
    Ok(item.name)
}

/// 安装一个已知的修复类 Mod：按实例的加载器与游戏版本匹配最新构建。
pub async fn install_project(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    slug: &str,
    label: &str,
    progress: Arc<ProgressState>,
) -> anyhow::Result<String> {
    let (loader, game_version) = instance_env(cfg, instance_id);
    if loader.is_empty() {
        anyhow::bail!("实例加载器未知，无法自动安装 {label}");
    }
    let Some(item) = resolve(client, slug, &loader, &game_version).await else {
        anyhow::bail!("没找到与 {game_version} {loader} 匹配的 {label}");
    };
    let mods_dir = instance::content_dir(cfg, instance_id, "mods")?;
    let dest = mods_dir.join(&item.file_name);
    if dest.exists() {
        return Ok(item.name);
    }
    progress.set_message(format!("正在安装 {label}…"));
    download::emit_now(app, &progress);
    let task = FileTask {
        alternates: Vec::new(),
        url: item.url,
        dest,
        sha1: None,
        size: item.size,
        label: item.file_name.clone(),
    };
    download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await?;
    Ok(item.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 实例环境必须返回 (loader, game_version)：之前顺序反了，
    /// 导致 Modrinth 查询把 "fabric"/"forge" 当游戏版本，永远查不到任何版本
    #[test]
    fn instance_env_returns_loader_then_game_version() {
        let dir = std::env::temp_dir().join(format!("docl-env-{}", uuid::Uuid::new_v4()));
        let version_dir = dir.join("versions").join("test-pack");
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::write(
            version_dir.join("test-pack.json"),
            serde_json::json!({
                "id": "test-pack",
                "type": "release",
                "mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
                "_docl": { "game_version": "1.21.11", "loader": "fabric" }
            })
            .to_string(),
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.game_dir = dir.to_string_lossy().to_string();
        cfg.version_isolation = false;
        assert_eq!(
            super::instance_env(&cfg, "test-pack"),
            ("fabric".to_string(), "1.21.11".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 元数据里的 Modrinth 链接要能解析出 slug，供官方依赖查询兜底
    #[test]
    fn finds_modrinth_slug_in_metadata() {
        let fabric = r#"{"contact":{"homepage":"https://modrinth.com/mod/cloth-config","sources":"https://github.com/shedaniel/cloth-config"}}"#;
        assert_eq!(modrinth_slug_from_text(fabric).as_deref(), Some("cloth-config"));

        let forge = r#"displayURL="https://modrinth.com/mod/jei?tab=versions""#;
        assert_eq!(modrinth_slug_from_text(forge).as_deref(), Some("jei"));

        assert_eq!(modrinth_slug_from_text("https://example.com/mod/foo"), None);
        assert_eq!(modrinth_slug_from_text(""), None);
    }

    /// 整合包用 fabric_loader_dependencies.json 忽略的依赖，启动器检查不能再报缺失
    #[test]
    fn respects_fabric_dependency_overrides() {
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("docl-deps-{}", uuid::Uuid::new_v4()));
        let mods_dir = root.join("mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let jar_path = mods_dir.join("netherportalfix-fabric-1.0.0.jar");
        {
            let file = File::create(&jar_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("fabric.mod.json", options).unwrap();
            writer
                .write_all(
                    br#"{"schemaVersion":1,"id":"netherportalfix","version":"1.0.0","depends":{"balm-fabric":"*","terrablender":"*"}}"#,
                )
                .unwrap();
            writer.finish().unwrap();
        }
        assert_eq!(
            missing_requirements(&mods_dir, "fabric"),
            vec!["balm-fabric".to_string(), "terrablender".to_string()]
        );
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(
            root.join("config").join("fabric_loader_dependencies.json"),
            r#"{
              "version": 1,
              "overrides": {
                "netherportalfix": {
                  "-depends": { "balm-fabric": "IGNORED" }
                }
              }
            }"#,
        )
        .unwrap();
        assert_eq!(
            missing_requirements(&mods_dir, "fabric"),
            vec!["terrablender".to_string()]
        );
        assert_eq!(
            declared_dependencies(&mods_dir, "fabric")
                .into_iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            vec!["terrablender".to_string()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// NeoForge 1.21 的 mods.toml 常带行内注释，且用 type 区分 required / optional
    #[test]
    fn parses_neoforge_metadata_with_inline_comments_and_type() {
        let text = r#"
modLoader="javafml" #mandatory
[[mods]] #mandatory
modId="jei" #mandatory
version="19.76.1" #mandatory
displayName="Just Enough Items" #mandatory
[[dependencies.jei]]
    modId="mezz_config" #mandatory
    type="required"
    versionRange="[0.6.10,1.0.0)"
[[dependencies.jei]]
    modId="optional_mod"
    type="optional"
[[dependencies.jei]]
    modId="legacy_required"
    mandatory=true
"#;
        let meta = parse_forge_mod_meta(text).expect("应解析出 mod 元数据");
        assert_eq!(meta.id, "jei");
        assert_eq!(meta.name.as_deref(), Some("Just Enough Items"));
        assert_eq!(meta.version.as_deref(), Some("19.76.1"));

        let mut list = Vec::new();
        parse_forge(text, &mut list);
        let ids: Vec<&str> = list.iter().map(|item| item.id.as_str()).collect();
        assert!(ids.contains(&"mezz_config"));
        assert!(ids.contains(&"legacy_required"));
        assert!(!ids.contains(&"optional_mod"));
    }

    /// Forge / NeoForge 的 -all 包装 jar 顶层没有 mods.toml，要进 META-INF/jarjar 里找
    #[test]
    fn jar_meta_reads_nested_jarjar_metadata() {
        let dir = std::env::temp_dir().join(format!("docl-jarjar-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let outer = dir.join("kotlinforforge-all.jar");
        let mut nested = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut nested));
            writer
                .start_file("META-INF/neoforge.mods.toml", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(
                &mut writer,
                b"[[mods]]\nmodId=\"kotlinforforge\"\nversion=\"5.13.0\"\ndisplayName=\"Kotlin For Forge\"\n",
            )
            .unwrap();
            writer.finish().unwrap();
        }
        {
            let file = std::fs::File::create(&outer).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    "META-INF/jarjar/thedarkcolour.kffmod-5.13.0.jar",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            std::io::Write::write_all(&mut writer, &nested).unwrap();
            writer.finish().unwrap();
        }
        let meta = jar_meta(&outer).expect("应读取到 Jar-in-Jar 里的 mod 元数据");
        assert_eq!(meta.id, "kotlinforforge");
        assert_eq!(meta.version.as_deref(), Some("5.13.0"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 同一个 mod id 的两个分支（Oculus / Mekalus）要能识别出显示名不同，
    /// 供启动前检查提示，而不是当成普通重复文件盲目删除
    #[test]
    fn duplicate_mods_keep_fork_names() {
        let dir = std::env::temp_dir().join(format!("docl-dups-{}", uuid::Uuid::new_v4()));
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        for (file, display) in [
            ("oculus.jar", "Oculus"),
            ("mekalus.jar", "Mekalus (Oculus)"),
        ] {
            let path = mods.join(file);
            let file = std::fs::File::create(&path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("META-INF/mods.toml", options).unwrap();
            std::io::Write::write_all(
                &mut writer,
                format!("[[mods]]\nmodId=\"oculus\"\ndisplayName=\"{display}\"\n").as_bytes(),
            )
            .unwrap();
            writer.finish().unwrap();
        }
        let duplicates = duplicate_mods(&mods);
        assert_eq!(duplicates.len(), 1);
        assert_eq!(duplicates[0].id, "oculus");
        assert_eq!(duplicates[0].files.len(), 2);
        assert_eq!(duplicates[0].names.len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
