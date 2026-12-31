use crate::config::Config;
use crate::moddeps::{DeclaredDependency, InstalledModInfo};
use anyhow::Result;
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::HashMap;

/// 单个缺失前置。
#[derive(Debug, Serialize)]
pub struct MissingDependency {
    pub id: String,
    /// jar 里声明的版本约束；没有声明时为空
    pub range: Option<String>,
    /// 声明这个前置的文件名
    pub required_by: Vec<String>,
}

/// 已安装但版本不满足前置声明的约束。
#[derive(Debug, Serialize)]
pub struct VersionMismatch {
    pub id: String,
    pub installed_version: String,
    pub installed_file: String,
    pub range: String,
    pub required_by: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DuplicateFile {
    pub file: String,
    /// 文件修改时间（Unix 秒），用于默认保留较新的一份
    pub modified: u64,
    /// jar 声明的显示名；没有时为空
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct DuplicateGroup {
    pub id: String,
    pub files: Vec<String>,
    pub names: Vec<String>,
    pub details: Vec<DuplicateFile>,
}

#[derive(Debug, Serialize)]
pub struct ConflictChoice {
    /// 按钮文案，例如「禁用 OptiFine」
    pub label: String,
    pub file: String,
}

#[derive(Debug, Serialize)]
pub struct UnparsedDependency {
    pub id: String,
    pub range: String,
    pub required_by: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ModConflict {
    /// loader / duplicate / known-pair
    pub kind: String,
    pub title: String,
    pub files: Vec<String>,
    pub hint: String,
    /// 可直接点击禁用的候选文件
    pub choices: Vec<ConflictChoice>,
}

#[derive(Debug, Serialize)]
pub struct ModCheckReport {
    pub scanned: u32,
    pub missing: Vec<MissingDependency>,
    pub mismatched: Vec<VersionMismatch>,
    pub duplicates: Vec<DuplicateGroup>,
    pub conflicts: Vec<ModConflict>,
    /// 约束写法暂时无法判断的依赖，只展示不误报
    pub unparsed: Vec<UnparsedDependency>,
    pub notes: Vec<String>,
}

fn core_parts(version: &str) -> Option<Vec<u64>> {
    let core = version.trim().split(['-', '+']).next().unwrap_or("");
    if core.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for segment in core.split('.') {
        if segment.is_empty() || !segment.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        parts.push(segment.parse::<u64>().ok()?);
    }
    Some(parts)
}

/// 数字段逐位比较；后缀按预发布处理：1.0.0-beta < 1.0.0。
fn compare_versions(left: &str, right: &str) -> Option<Ordering> {
    let a = core_parts(left)?;
    let b = core_parts(right)?;
    let len = a.len().max(b.len());
    for index in 0..len {
        let x = a.get(index).copied().unwrap_or(0);
        let y = b.get(index).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return Some(other),
        }
    }
    let pre_a = left.trim().split_once('-').map(|(_, rest)| rest).unwrap_or("");
    let pre_b = right.trim().split_once('-').map(|(_, rest)| rest).unwrap_or("");
    Some(match (pre_a.is_empty(), pre_b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => pre_a.cmp(pre_b),
    })
}

fn compare_parts(version: &str, upper: &[u64]) -> Option<Ordering> {
    let lower = core_parts(version)?;
    let len = lower.len().max(upper.len());
    for index in 0..len {
        let x = lower.get(index).copied().unwrap_or(0);
        let y = upper.get(index).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return Some(other),
        }
    }
    Some(Ordering::Equal)
}

fn tilde_upper(parts: &[u64]) -> Vec<u64> {
    let mut out = parts.to_vec();
    if out.len() == 1 {
        out[0] += 1;
    } else {
        out[1] += 1;
        for value in out.iter_mut().skip(2) {
            *value = 0;
        }
    }
    out
}

fn caret_upper(parts: &[u64]) -> Vec<u64> {
    let mut out = parts.to_vec();
    if out.first().copied().unwrap_or(0) > 0 {
        out[0] += 1;
        for value in out.iter_mut().skip(1) {
            *value = 0;
        }
    } else if out.get(1).copied().unwrap_or(0) > 0 {
        out[1] += 1;
        for value in out.iter_mut().skip(2) {
            *value = 0;
        }
    } else if out.len() > 2 {
        out[2] += 1;
        for value in out.iter_mut().skip(3) {
            *value = 0;
        }
    } else {
        out[0] += 1;
    }
    out
}

fn maven_satisfies(version: &str, range: &str) -> Option<bool> {
    let range = range.trim();
    let first = range.chars().next()?;
    let last = range.chars().last()?;
    if !matches!(first, '[' | '(') || !matches!(last, ']' | ')') {
        return None;
    }
    let inner = &range[1..range.len() - 1];
    if !inner.contains(',') {
        // [1.0] 表示精确版本
        return if first == '[' && last == ']' {
            Some(compare_versions(version, inner.trim())? == Ordering::Equal)
        } else {
            None
        };
    }
    let (min, max) = inner.split_once(',')?;
    let min = min.trim();
    let max = max.trim();
    if !min.is_empty() {
        let ordering = compare_versions(version, min)?;
        let ok = if first == '[' {
            ordering != Ordering::Less
        } else {
            ordering == Ordering::Greater
        };
        if !ok {
            return Some(false);
        }
    }
    if !max.is_empty() {
        let ordering = compare_versions(version, max)?;
        let ok = if last == ']' {
            ordering != Ordering::Greater
        } else {
            ordering == Ordering::Less
        };
        if !ok {
            return Some(false);
        }
    }
    Some(true)
}

fn split_operator(token: &str) -> (&str, &str) {
    for operator in [">=", "<=", ">", "<", "=", "~", "^"] {
        if let Some(rest) = token.strip_prefix(operator) {
            return (operator, rest.trim());
        }
    }
    ("=", token.trim())
}

fn predicate_satisfies(version: &str, expression: &str) -> Option<bool> {
    let expression = expression.trim();
    if expression.is_empty() || expression == "*" {
        return Some(true);
    }
    for token in expression.split_whitespace() {
        let (operator, value) = split_operator(token);
        if value.is_empty() || value == "*" {
            continue;
        }
        let ordering = compare_versions(version, value)?;
        let ok = match operator {
            ">=" => ordering != Ordering::Less,
            ">" => ordering == Ordering::Greater,
            "<=" => ordering != Ordering::Greater,
            "<" => ordering == Ordering::Less,
            "=" => ordering == Ordering::Equal,
            "~" => {
                let parts = core_parts(value)?;
                let lower = ordering != Ordering::Less;
                lower && compare_parts(version, &tilde_upper(&parts))? == Ordering::Less
            }
            "^" => {
                let parts = core_parts(value)?;
                let lower = ordering != Ordering::Less;
                lower && compare_parts(version, &caret_upper(&parts))? == Ordering::Less
            }
            _ => return None,
        };
        if !ok {
            return Some(false);
        }
    }
    Some(true)
}

fn simple_wildcard(range: &str) -> bool {
    // 按段判断：`1.0.0-next` 这种带字母的普通版本号里也有 `x`，不能整串 contains
    !range.contains(['|', '>', '<', '=', '~', '^', '[', '(', ' '])
        && range
            .split('.')
            .any(|part| matches!(part, "x" | "X" | "*"))
}

/// `1.20.x` / `1.x` 这类前缀写法：通配符之前的数字段必须完全一致。
fn wildcard_satisfies(version: &str, pattern: &str) -> Option<bool> {
    let version_core = version.trim().split(['-', '+']).next().unwrap_or("");
    // 版本号本身要能解析：Forge 的 `${file.jarVersion}` 占位符、`1.0.0-next`
    // 这类值没法按前缀比较，返回 None 让调用方归到「约束无法判断」，不要报成版本不符
    if version_core.is_empty()
        || !version_core
            .split('.')
            .all(|part| part.parse::<u64>().is_ok())
    {
        return None;
    }
    let parts: Vec<&str> = pattern.split('.').collect();
    let values: Vec<&str> = version_core.split('.').collect();
    let mut matched = false;
    for (index, part) in parts.iter().enumerate() {
        if matches!(*part, "x" | "X" | "*") {
            matched = true;
            break;
        }
        let Some(value) = values.get(index) else {
            return Some(false);
        };
        if !value.eq_ignore_ascii_case(part) {
            return Some(false);
        }
        matched = true;
    }
    matched.then_some(true)
}

/// 版本是否满足约束；`None` 表示约束写法无法解析，调用方应跳过而不是误报。
fn satisfies(version: &str, range: &str) -> Option<bool> {
    let range = range.trim();
    if range.is_empty() || range == "*" {
        return Some(true);
    }
    if simple_wildcard(range) {
        return wildcard_satisfies(version, range);
    }
    if range.starts_with('[') || range.starts_with('(') {
        return maven_satisfies(version, range);
    }
    let mut parsed = false;
    for alternative in range.split("||") {
        parsed = true;
        if predicate_satisfies(version, alternative)? {
            return Some(true);
        }
    }
    parsed.then_some(false)
}

struct MissingAccumulator {
    id: String,
    range: Option<String>,
    required_by: Vec<String>,
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|item| item == value) {
        list.push(value.to_string());
    }
}

fn evaluate(
    installed: &[InstalledModInfo],
    dependencies: &[DeclaredDependency],
) -> (
    Vec<MissingDependency>,
    Vec<VersionMismatch>,
    Vec<UnparsedDependency>,
) {
    // 同一 id 多份时用第一份比对版本；重复安装本身会单独报告
    let mut by_id: HashMap<&str, &InstalledModInfo> = HashMap::new();
    for item in installed {
        by_id.entry(item.id.as_str()).or_insert(item);
    }

    let mut missing: Vec<MissingAccumulator> = Vec::new();
    let mut mismatched: Vec<VersionMismatch> = Vec::new();
    let mut unparsed: Vec<UnparsedDependency> = Vec::new();

    for dependency in dependencies {
        let Some(found) = by_id.get(dependency.id.as_str()) else {
            if let Some(existing) = missing.iter_mut().find(|item| item.id == dependency.id) {
                push_unique(&mut existing.required_by, &dependency.required_by);
            } else {
                missing.push(MissingAccumulator {
                    id: dependency.id.clone(),
                    range: dependency.range.clone(),
                    required_by: vec![dependency.required_by.clone()],
                });
            }
            continue;
        };
        let (Some(range), Some(version)) = (dependency.range.as_deref(), found.version.as_deref())
        else {
            continue;
        };
        match satisfies(version, range) {
            Some(false) => {}
            Some(true) => continue,
            None => {
                if let Some(existing) = unparsed
                    .iter_mut()
                    .find(|item| item.id == dependency.id && item.range == range)
                {
                    push_unique(&mut existing.required_by, &dependency.required_by);
                } else {
                    unparsed.push(UnparsedDependency {
                        id: dependency.id.clone(),
                        range: range.to_string(),
                        required_by: vec![dependency.required_by.clone()],
                    });
                }
                continue;
            }
        }
        if let Some(existing) = mismatched.iter_mut().find(|item| {
            item.id == dependency.id
                && item.installed_version == version
                && item.range == range
        }) {
            push_unique(&mut existing.required_by, &dependency.required_by);
        } else {
            mismatched.push(VersionMismatch {
                id: dependency.id.clone(),
                installed_version: version.to_string(),
                installed_file: found.file.clone(),
                range: range.to_string(),
                required_by: vec![dependency.required_by.clone()],
            });
        }
    }

    let mut missing: Vec<MissingDependency> = missing
        .into_iter()
        .map(|item| MissingDependency {
            id: item.id,
            range: item.range,
            required_by: item.required_by,
        })
        .collect();
    missing.sort_by(|a, b| a.id.cmp(&b.id));
    mismatched.sort_by(|a, b| a.id.cmp(&b.id));
    unparsed.sort_by(|a, b| a.id.cmp(&b.id));
    (missing, mismatched, unparsed)
}

fn jar_files(mods_dir: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.to_ascii_lowercase().ends_with(".jar"))
        .collect();
    files.sort();
    files
}

fn files_matching(installed: &[InstalledModInfo], files: &[String], keyword: &str) -> Vec<String> {
    let mut matched: Vec<String> = installed
        .iter()
        .filter(|item| {
            item.id.to_ascii_lowercase().contains(keyword)
                || item.file.to_ascii_lowercase().contains(keyword)
        })
        .map(|item| item.file.clone())
        .collect();
    for file in files {
        if file.to_ascii_lowercase().contains(keyword) && !matched.contains(file) {
            matched.push(file.clone());
        }
    }
    matched
}

fn conflict_label(installed: &[InstalledModInfo], file: &str) -> String {
    installed
        .iter()
        .find(|item| item.file.eq_ignore_ascii_case(file))
        .and_then(|item| item.name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::path::Path::new(file)
                .file_stem()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| file.to_string())
        })
}

fn known_conflicts(installed: &[InstalledModInfo], files: &[String]) -> Vec<ModConflict> {
    let mut conflicts = Vec::new();
    let optifine = files_matching(installed, files, "optifine");
    if optifine.is_empty() {
        return conflicts;
    }
    for (keyword, title, hint) in [
        (
            "sodium",
            "OptiFine 与 Sodium 冲突",
            "两者都改渲染管线，通常无法同时使用；保留 Sodium 时请移除 OptiFine。",
        ),
        (
            "embeddium",
            "OptiFine 与 Embeddium 冲突",
            "Embeddium 是 Sodium 的 Forge 分支，和 OptiFine 同时安装会导致渲染崩溃。",
        ),
        (
            "iris",
            "OptiFine 与 Iris 冲突",
            "Iris 依赖 Sodium 的渲染管线，与 OptiFine 同时安装通常无法启动。",
        ),
        (
            "shadersmod",
            "OptiFine 与 ShadersMod 冲突",
            "旧版光影核心与 OptiFine 功能重叠，只能保留一个。",
        ),
    ] {
        let others = files_matching(installed, files, keyword);
        if others.is_empty() {
            continue;
        }
        let mut files = optifine.clone();
        files.extend(others.iter().cloned());
        let mut choices = Vec::new();
        for file in optifine.iter().chain(others.iter()) {
            choices.push(ConflictChoice {
                label: format!("禁用 {}", conflict_label(installed, file)),
                file: file.clone(),
            });
        }
        conflicts.push(ModConflict {
            kind: "known-pair".into(),
            title: title.into(),
            files,
            hint: hint.into(),
            choices,
        });
    }
    conflicts
}

/// 只读检查：依赖缺失 / 版本不符 / 重复安装 / 已知冲突。
pub fn check(cfg: &Config, version_id: &str) -> Result<ModCheckReport> {
    let mods_dir = crate::instance::game_dir(cfg, version_id).join("mods");
    let (_, loader) = crate::install::instance_context(cfg, version_id)?;
    let installed = crate::moddeps::installed_meta_deep(&mods_dir);
    let files = jar_files(&mods_dir);
    let dependencies = crate::moddeps::declared_dependencies(&mods_dir, &loader);
    let (missing, mismatched, unparsed) = evaluate(&installed, &dependencies);

    let names_by_file: HashMap<String, String> = installed
        .iter()
        .filter_map(|item| {
            item.name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .map(|name| (item.file.to_ascii_lowercase(), name))
        })
        .collect();
    let duplicates: Vec<DuplicateGroup> = crate::moddeps::duplicate_mods(&mods_dir)
        .into_iter()
        .map(|item| {
            let files: Vec<String> = item
                .files
                .iter()
                .map(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default()
                })
                .collect();
            let details = item
                .files
                .iter()
                .zip(files.iter())
                .map(|(path, file)| {
                    let modified = std::fs::metadata(path)
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    let name = names_by_file
                        .get(&file.to_ascii_lowercase())
                        .cloned()
                        .unwrap_or_default();
                    DuplicateFile {
                        file: file.clone(),
                        modified,
                        name,
                    }
                })
                .collect();
            DuplicateGroup {
                id: item.id,
                files,
                names: item.names,
                details,
            }
        })
        .collect();

    let mut conflicts = known_conflicts(&installed, &files);
    if loader == "vanilla" && !files.is_empty() {
        conflicts.push(ModConflict {
            kind: "loader".into(),
            title: "当前实例是原版".into(),
            files: Vec::new(),
            hint: "原版不会加载 Mod，请先给实例安装 Forge / Fabric / NeoForge 等加载器。".into(),
            choices: Vec::new(),
        });
    }

    let mut notes = Vec::new();
    if files.is_empty() {
        notes.push("mods 目录为空，没有可检查的 Mod。".into());
    }
    if loader == "vanilla" && files.is_empty() {
        notes.push("原版实例不需要检查 Mod 依赖。".into());
    }

    Ok(ModCheckReport {
        scanned: files.len() as u32,
        missing,
        mismatched,
        duplicates,
        conflicts,
        unparsed,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(id: &str, version: &str, file: &str) -> InstalledModInfo {
        InstalledModInfo {
            id: id.into(),
            name: None,
            version: Some(version.into()),
            file: file.into(),
        }
    }

    fn dependency(id: &str, range: Option<&str>, required_by: &str) -> DeclaredDependency {
        DeclaredDependency {
            id: id.into(),
            range: range.map(str::to_string),
            required_by: required_by.into(),
        }
    }

    #[test]
    fn compares_common_version_ranges() {
        assert_eq!(satisfies("1.20.1", ">=1.20"), Some(true));
        assert_eq!(satisfies("1.19.2", ">=1.20"), Some(false));
        assert_eq!(satisfies("1.20.1", "[1.20,1.21)"), Some(true));
        assert_eq!(satisfies("1.21", "[1.20,1.21)"), Some(false));
        assert_eq!(satisfies("1.20.1", "1.20.1"), Some(true));
        assert_eq!(satisfies("1.20.2", "1.20.1"), Some(false));
        assert_eq!(satisfies("1.20.1", ">=1.20 <1.21"), Some(true));
        assert_eq!(satisfies("1.21.1", ">=1.20 <1.21"), Some(false));
        assert_eq!(satisfies("1.2.9", "~1.2.3"), Some(true));
        assert_eq!(satisfies("1.3.0", "~1.2.3"), Some(false));
        assert_eq!(satisfies("1.9.9", "^1.2.3"), Some(true));
        assert_eq!(satisfies("2.0.0", "^1.2.3"), Some(false));
        assert_eq!(satisfies("1.2.2", "^1.2.3"), Some(false));
        assert_eq!(satisfies("1.0.0", "1.0 || 2.0"), Some(true));
        assert_eq!(satisfies("1.20.1", "1.20.x"), Some(true));
        assert_eq!(satisfies("1.21", "1.20.x"), Some(false));
        assert_eq!(satisfies("1.20.1", "1.x"), Some(true));
        // Forge 的 mods.toml 常见未替换占位符：不能报成「版本不符」，要归到无法判断
        assert_eq!(satisfies("${file.jarVersion}", "1.20.x"), None);
        // 约束里的 `next` 含字母 x，但不能被当成通配符，仍按精确版本比较
        assert_eq!(satisfies("2.0.0", "1.0.0-next"), Some(false));
        assert_eq!(
            satisfies("1.20.1", "latest"),
            None,
            "无法解析的约束应跳过而不是误报"
        );
    }

    #[test]
    fn reports_missing_and_mismatch() {
        let list = vec![
            installed("cloth-config", "11.1.0", "cloth-config-11.1.0.jar"),
            installed("sodium", "0.5.8", "sodium-0.5.8.jar"),
        ];
        let deps = vec![
            dependency("cloth-config", Some(">=12.0.0"), "jei.jar"),
            dependency("fabric-api", None, "sodium.jar"),
            dependency("sodium", Some(">=0.5.0"), "iris.jar"),
        ];
        let (missing, mismatched, _) = evaluate(&list, &deps);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, "fabric-api");
        assert_eq!(mismatched.len(), 1);
        assert_eq!(mismatched[0].id, "cloth-config");
        assert_eq!(mismatched[0].installed_version, "11.1.0");
    }

    #[test]
    fn merges_duplicate_missing_requirements() {
        let deps = vec![
            dependency("fabric-api", None, "a.jar"),
            dependency("fabric-api", None, "b.jar"),
            dependency("fabric-api", None, "a.jar"),
        ];
        let (missing, _, _) = evaluate(&[], &deps);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].required_by, vec!["a.jar", "b.jar"]);
    }

    #[test]
    fn detects_known_optifine_conflicts() {
        let list = vec![
            installed("optifine", "1.20.1_HD_U_I5", "OptiFine_1.20.1_HD_U_I5.jar"),
            installed("sodium", "0.5.8", "sodium-fabric-0.5.8.jar"),
        ];
        let files: Vec<String> = list.iter().map(|item| item.file.clone()).collect();
        let conflicts = known_conflicts(&list, &files);
        assert!(conflicts.iter().any(|item| item.title.contains("Sodium")));
    }
}
