use crate::config::{self, Config};
use crate::download::{self, FileTask, ProgressState};
use crate::models::*;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::AppHandle;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
use winreg::RegKey;

const RUNTIME_ALL_URL: &str =
    "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

const ADOPTIUM_RELEASES_URL: &str = "https://api.adoptium.net/v3/info/available_releases";
const ZULU_PACKAGES_URL: &str = "https://api.azul.com/metadata/v1/zulu/packages/?os=windows&arch=x64&java_package_type=jdk&archive_type=zip&release_status=ga&availability_types=CA&latest=true&page_size=1000";
const CORRETTO_CATALOG_URL: &str =
    "https://corretto.github.io/corretto-downloads/latest_links/indexmap_with_checksum.json";
const ORACLE_VERSIONS_URL: &str = "https://java.oraclecloud.com/javaVersions";

#[derive(Serialize, Clone, Debug)]
pub struct JavaInfo {
    pub path: String,
    pub version: String,
    pub major: u32,
    pub source: String,
    /// JDK 或 JRE；JDK 自带 javac，Forge 安装器兼容性更好
    pub kind: String,
    /// 发行版：Eclipse Temurin、Azul Zulu、Amazon Corretto 等
    pub vendor: String,
}

fn hidden_command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub fn inspect_java(path: &Path, source: &str) -> Option<JavaInfo> {
    if !path.exists() {
        return None;
    }
    let output = hidden_command(path).arg("-version").output().ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let version = text
        .split('"')
        .nth(1)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".into());
    let major = if version.starts_with("1.") {
        version
            .split('.')
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(8)
    } else {
        version
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    };
    if major == 0 {
        return None;
    }
    Some(JavaInfo {
        path: path.to_string_lossy().to_string(),
        version,
        major,
        source: source.to_string(),
        kind: detect_kind(path).to_string(),
        vendor: detect_vendor(&text),
    })
}

/// 有些 OpenJDK 发行版不会在 `java -version` 里写厂商，只能靠特征串识别；
/// 识别不出来时退回 OpenJDK / 未知，不影响启动。
fn detect_vendor(text: &str) -> String {
    let lower = text.to_lowercase();
    const KNOWN: [(&str, &str); 11] = [
        ("temurin", "Eclipse Temurin"),
        ("adoptopenjdk", "AdoptOpenJDK"),
        ("zulu", "Azul Zulu"),
        ("corretto", "Amazon Corretto"),
        ("microsoft", "Microsoft OpenJDK"),
        ("liberica", "BellSoft Liberica"),
        ("graalvm", "GraalVM"),
        ("semeru", "IBM Semeru"),
        ("sapmachine", "SAP SapMachine"),
        ("dragonwell", "Alibaba Dragonwell"),
        ("java(tm) se runtime", "Oracle JDK"),
    ];
    for (needle, name) in KNOWN {
        if lower.contains(needle) {
            return name.to_string();
        }
    }
    if lower.contains("openjdk") {
        "OpenJDK".into()
    } else {
        "未知".into()
    }
}

/// JDK 自带 javac；只有运行时的是 JRE。
fn detect_kind(exe: &Path) -> &'static str {
    match exe.parent() {
        Some(bin) if bin.join("javac.exe").exists() => "JDK",
        _ => "JRE",
    }
}

/// 用户可能选到 java.exe、javaw.exe、bin 目录或 JDK/JRE 根目录，这里统一成 java.exe。
pub fn resolve_java_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_dir() {
        for candidate in [path.join("bin").join("java.exe"), path.join("java.exe")] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
        return None;
    }
    if !path.exists() {
        return None;
    }
    // 选到 javaw.exe 时换成同目录的 java.exe，后者才能输出 -version
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("javaw.exe"))
        .unwrap_or(false)
    {
        let sibling = path.with_file_name("java.exe");
        if sibling.exists() {
            return Some(sibling);
        }
    }
    Some(path)
}

/// 手动添加的 Java：校验能启动并读出版本，失败时给出可操作的提示。
pub fn inspect_manual(raw: &str) -> Result<JavaInfo> {
    let path = resolve_java_path(raw).ok_or_else(|| {
        anyhow!("找不到 Java：{raw}\n请选择 JDK/JRE 的安装目录，或其中的 bin\\java.exe")
    })?;
    inspect_java(&path, "手动指定")
        .ok_or_else(|| anyhow!("无法运行 {}，它可能不是有效的 Java 运行时", path.display()))
}

fn find_java_in_dir(dir: &Path, source: &str, out: &mut Vec<JavaInfo>) {
    let direct = dir.join("bin").join("java.exe");
    if let Some(info) = inspect_java(&direct, source) {
        out.push(info);
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let candidate = entry.path().join("bin").join("java.exe");
        if let Some(info) = inspect_java(&candidate, source) {
            out.push(info);
        }
    }
}

fn registry_java_roots() -> Vec<(PathBuf, String)> {
    let mut roots = Vec::new();
    let subkeys = [
        "SOFTWARE\\JavaSoft\\Java Runtime Environment",
        "SOFTWARE\\JavaSoft\\Java Development Kit",
        "SOFTWARE\\Eclipse Adoptium\\JDK",
        "SOFTWARE\\Microsoft\\JDK",
        "SOFTWARE\\Azul Systems\\Zulu",
        "SOFTWARE\\BellSoft\\LibericaJDK",
    ];
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for sub in subkeys {
            if let Ok(key) = hklm.open_subkey_with_flags(sub, KEY_READ | view) {
                for name in key.enum_keys().flatten() {
                    if let Ok(child) = key.open_subkey_with_flags(&name, KEY_READ | view) {
                        if let Ok(home) = child.get_value::<String, _>("JavaHome") {
                            roots.push((PathBuf::from(home), format!("注册表 {name}")));
                        }
                    }
                }
            }
        }
    }
    roots
}

fn common_java_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let base = PathBuf::from(pf);
        dirs.push(base.join("Java"));
        dirs.push(base.join("Eclipse Adoptium"));
        dirs.push(base.join("Microsoft"));
        dirs.push(base.join("Zulu"));
        dirs.push(base.join("BellSoft"));
        dirs.push(base.join("Amazon Corretto"));
    }
    if let Ok(pfx86) = std::env::var("ProgramFiles(x86)") {
        let base = PathBuf::from(pfx86);
        dirs.push(base.join("Java"));
        dirs.push(base.join("Eclipse Adoptium"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Programs").join("Eclipse Adoptium"));
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        dirs.push(PathBuf::from(home).join(".jdks"));
    }
    dirs
}

fn where_java() -> Vec<PathBuf> {
    let output = hidden_command(Path::new("cmd"))
        .arg("/C")
        .arg("where java")
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| PathBuf::from(line.trim()))
        .filter(|p| p.exists())
        .collect()
}

pub fn detect(cfg: &Config) -> Vec<JavaInfo> {
    let mut found: Vec<JavaInfo> = Vec::new();
    let mut push = |info: JavaInfo| {
        let normalized = info.path.to_lowercase();
        if !found.iter().any(|j| j.path.to_lowercase() == normalized) {
            found.push(info);
        }
    };

    // 手动添加过的自定义安装：可能不在常见目录，靠这份列表才能一直看到；
    // 放在最前面，保证它们标注为「手动添加」而不是「手动指定」
    for path in &cfg.extra_java_paths {
        if let Some(info) = inspect_java(Path::new(path), "手动添加") {
            push(info);
        }
    }
    if let Ok(home) = std::env::var("JAVA_HOME") {
        if let Some(info) = inspect_java(&Path::new(&home).join("bin").join("java.exe"), "JAVA_HOME") {
            push(info);
        }
    }

    // 内置 runtime 与用户自定义目录都扫，改了安装位置也不会漏掉此前装好的运行时
    let mut runtime_roots = vec![config::runtime_dir()];
    let custom_root = cfg.java_runtime_root();
    if custom_root != runtime_roots[0] {
        runtime_roots.push(custom_root);
    }
    for runtime_root in runtime_roots {
        if let Ok(entries) = std::fs::read_dir(&runtime_root) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("bin").join("java.exe");
                if let Some(info) = inspect_java(&candidate, "启动器运行时") {
                    push(info);
                }
            }
        }
    }

    for (root, source) in registry_java_roots() {
        if let Some(info) = inspect_java(&root.join("bin").join("java.exe"), &source) {
            push(info);
        }
    }

    for dir in common_java_dirs() {
        let mut temp = Vec::new();
        find_java_in_dir(&dir, "常见安装目录", &mut temp);
        for info in temp {
            push(info);
        }
    }

    for path in where_java() {
        if let Some(info) = inspect_java(&path, "PATH") {
            push(info);
        }
    }

    // 旧配置里只记了 java_path、没有进手动列表的路径，兜底显示出来
    if let Some(path) = &cfg.java_path {
        if let Some(info) = inspect_java(Path::new(path), "手动指定") {
            push(info);
        }
    }

    found.sort_by(|a, b| b.major.cmp(&a.major));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{RuntimeEntry, RuntimeManifestRef, RuntimeVersion};

    fn java(major: u32) -> JavaInfo {
        JavaInfo {
            path: format!("java{major}"),
            version: format!("{major}.0.0"),
            major,
            source: "test".into(),
            kind: "JDK".into(),
            vendor: "Eclipse Temurin".into(),
        }
    }

    fn runtime_entry(version: &str) -> RuntimeEntry {
        RuntimeEntry {
            manifest: RuntimeManifestRef {
                url: format!("https://example.com/{version}.json"),
            },
            version: RuntimeVersion {
                name: version.to_string(),
            },
        }
    }

    #[test]
    fn vendor_from_release_text() {
        let temurin = "openjdk version \"17.0.8\"\nOpenJDK Runtime Environment Temurin-17.0.8+7 (build 17.0.8+7)";
        assert_eq!(detect_vendor(temurin), "Eclipse Temurin");
        let zulu = "openjdk version \"21.0.2\"\nOpenJDK Runtime Environment Zulu21.32+17-CA (build 21.0.2+13)";
        assert_eq!(detect_vendor(zulu), "Azul Zulu");
        let oracle = "java version \"1.8.0_202\"\nJava(TM) SE Runtime Environment (build 1.8.0_202-b08)";
        assert_eq!(detect_vendor(oracle), "Oracle JDK");
        let plain = "openjdk version \"17.0.8\"\nOpenJDK Runtime Environment (build 17.0.8+7)";
        assert_eq!(detect_vendor(plain), "OpenJDK");
    }

    #[test]
    fn vendor_fallbacks_cover_all_released_feature_versions() {
        assert_eq!(vendor_majors("oracle"), (17..=27).collect::<Vec<_>>());
        assert!(vendor_majors("temurin").contains(&16));
        assert!(vendor_majors("temurin").contains(&27));
        assert!(vendor_majors("corretto").contains(&15));
        assert!(vendor_majors("corretto").contains(&27));
        assert!(vendor_majors("zulu").contains(&9));
        assert!(vendor_majors("zulu").contains(&27));
    }

    /// 各发行版目录接口返回的版本都要能解析成完整的大版本列表，
    /// 而不是只保留 LTS 或旧版写死的几个版本。
    #[test]
    fn vendor_catalog_parsers_collect_all_majors() {
        let adoptium = AdoptiumReleases {
            available_releases: vec![25, 8, 17, 21, 16, 27, 17],
        };
        assert_eq!(adoptium_majors(&adoptium), vec![8, 16, 17, 21, 25, 27]);

        let zulu = vec![
            ZuluPackage {
                name: "zulu16.32.15-ca-fx-jdk16.0.2-win_x64.zip".into(),
                download_url: "https://example.com/16.zip".into(),
                java_version: vec![16, 0, 2],
            },
            ZuluPackage {
                name: "zulu27.30.201-ca-jdk27.0.1.1-win_x64.zip".into(),
                download_url: "https://example.com/27.zip".into(),
                java_version: vec![27, 0, 1, 1],
            },
        ];
        assert_eq!(zulu_majors(&zulu), vec![16, 27]);

        let oracle = OracleVersions {
            items: vec![
                OracleVersion {
                    jdk_version: "27".into(),
                },
                OracleVersion {
                    jdk_version: "18".into(),
                },
                OracleVersion {
                    jdk_version: "invalid".into(),
                },
            ],
        };
        assert_eq!(oracle_majors(&oracle), vec![17, 18, 27]);

        let mut jdks = HashMap::new();
        for major in ["8", "15", "27"] {
            jdks.insert(
                major.to_string(),
                CorrettoJdk {
                    zip: Some(CorrettoZip {
                        resource: format!("/r/{major}.zip"),
                        checksum_sha256: "x".into(),
                    }),
                },
            );
        }
        // 没有 Windows zip 的条目不能出现在可下载版本里
        jdks.insert("99".into(), CorrettoJdk { zip: None });
        let catalog = CorrettoCatalog {
            windows: Some(CorrettoPlatform {
                x64: Some(CorrettoArch { jdk: Some(jdks) }),
            }),
        };
        assert_eq!(corretto_majors(&catalog), vec![8, 15, 27]);
        assert_eq!(
            corretto_jdks(&catalog)
                .get(&27)
                .map(|zip| zip.resource.as_str()),
            Some("/r/27.zip")
        );
    }


    #[test]
    fn exact_major_wins_over_newer_runtime() {
        // 安装器优先精确大版本：有 Java 17 时不能拿 21 去跑 1.18 的处理器
        let list = vec![java(21), java(17), java(8)];
        assert_eq!(pick_for_major(&list, 17).map(|info| info.major), Some(17));
        assert_eq!(pick_for_major(&list, 8).map(|info| info.major), Some(8));
        // 没有精确版本时向上兼容，但 Java 8 时代不允许高版本顶替
        assert_eq!(pick_for_major(&list, 16).map(|info| info.major), Some(17));
        assert!(pick_for_major(&[java(21)], 8).is_none());
    }

    /// 选组件必须可复现：HashMap 迭代顺序不定，「先到先得」会让同一次安装
    /// 随机装到不同组件。规则是稳定组件（不含 snapshot）优先、组内按名字典序，
    /// 且 minecraft-java-exe 这类启动器外壳要排除。
    #[test]
    fn picks_stable_runtime_component_deterministically() {
        let mut windows: std::collections::HashMap<String, Vec<RuntimeEntry>> =
            std::collections::HashMap::new();
        windows.insert("java-runtime-snapshot".into(), vec![runtime_entry("21.0.3")]);
        windows.insert("minecraft-java-exe".into(), vec![runtime_entry("21.0.9")]);
        windows.insert("java-runtime-epsilon".into(), vec![runtime_entry("21.0.9")]);
        let picked = pick_runtime_component(&windows, 21).expect("应当找到匹配组件");
        assert_eq!(picked.0, "java-runtime-epsilon");

        // 两个稳定组件都匹配时取字典序第一个
        let mut two: std::collections::HashMap<String, Vec<RuntimeEntry>> =
            std::collections::HashMap::new();
        two.insert("java-runtime-epsilon".into(), vec![runtime_entry("21.0.9")]);
        two.insert("java-runtime-alpha".into(), vec![runtime_entry("21.0.1")]);
        assert_eq!(
            pick_runtime_component(&two, 21).expect("应当找到匹配组件").0,
            "java-runtime-alpha"
        );

        // 没有匹配的大版本返回 None，交由调用方报错
        assert!(pick_runtime_component(&windows, 17).is_none());
    }
}

pub fn pick_for_major(list: &[JavaInfo], required: u32) -> Option<JavaInfo> {
    if let Some(exact) = list.iter().find(|j| j.major == required) {
        return Some(exact.clone());
    }
    // Java 8 时代的版本（1.12 及更早）不能拿高版本 JDK 顶替，
    // Forge 安装器和游戏都会直接崩，宁可报缺失也不误选
    if required <= 8 {
        return None;
    }
    let mut newer: Vec<&JavaInfo> = list.iter().filter(|j| j.major > required).collect();
    newer.sort_by_key(|j| j.major);
    newer.first().map(|info| (*info).clone())
}

fn parse_major(version: &str) -> u32 {
    // Mojang 运行时的版本号有三种写法：21.0.7 / 1.8.0_51 / 8u51-cacert462b08
    let trimmed = version.trim();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    let first = digits.parse::<u32>().unwrap_or(0);
    if first == 1 {
        // 旧式 1.8.0_xxx，主版本在第二段
        return trimmed
            .split('.')
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
    }
    first
}

/// 列出 Mojang 官方运行时目录里可下载的大版本，供下载下拉使用。
pub async fn available_runtime_majors(cfg: &Config) -> Result<Vec<u32>> {
    let client = crate::http::client();
    let all: RuntimeAll = download::get_json(&client, RUNTIME_ALL_URL, cfg.use_mirror()).await?;
    let windows = all
        .windows_x64
        .ok_or_else(|| anyhow!("官方未提供 Windows x64 Java 运行时"))?;
    let mut majors = Vec::new();
    for (component, entries) in &windows {
        // minecraft-java-exe 是启动器外壳，不是可直接运行游戏的 JRE
        if !(component.starts_with("jre-") || component.starts_with("java-runtime")) {
            continue;
        }
        if component.contains("snapshot") {
            continue;
        }
        for entry in entries {
            let major = parse_major(&entry.version.name);
            if major > 0 && !majors.contains(&major) {
                majors.push(major);
            }
        }
    }
    majors.sort_unstable();
    Ok(majors)
}

/// 在官方运行时清单里为某个大版本挑选组件，返回（组件名，manifest 地址）。
///
/// 清单是 `HashMap<String, Vec<RuntimeEntry>>`，迭代顺序每次进程都不同；
/// 「先到先得」会让同一次安装随机选到不同组件。这里固定规则：
/// 只考虑 `jre-*` / `java-runtime-*`（`minecraft-java-exe` 是启动器外壳，不能跑游戏），
/// 稳定组件（不含 snapshot）优先，同组内按组件名字典序，保证结果可复现。
pub(crate) fn pick_runtime_component(
    windows: &HashMap<String, Vec<RuntimeEntry>>,
    major: u32,
) -> Option<(&String, &String)> {
    let mut candidates: Vec<(&String, &String)> = Vec::new();
    for (component, entries) in windows {
        if !(component.starts_with("jre-") || component.starts_with("java-runtime")) {
            continue;
        }
        for entry in entries {
            if parse_major(&entry.version.name) == major {
                candidates.push((component, &entry.manifest.url));
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        let a_snapshot = a.0.contains("snapshot");
        let b_snapshot = b.0.contains("snapshot");
        a_snapshot.cmp(&b_snapshot).then_with(|| a.0.cmp(b.0))
    });
    candidates.into_iter().next()
}

/// 第三方发行版目录接口不可用时的兜底列表。正常情况下列表由
/// `available_vendor_majors` 从各发行版官方目录实时读取。
pub fn vendor_majors(source: &str) -> Vec<u32> {
    match source {
        "temurin" => vec![8, 11, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27],
        "zulu" => (8..=27).collect(),
        "corretto" => vec![8, 11, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27],
        "oracle" => (17..=27).collect(),
        _ => Vec::new(),
    }
}

#[derive(Deserialize, Default)]
struct AdoptiumReleases {
    #[serde(default)]
    available_releases: Vec<u32>,
}

fn adoptium_majors(releases: &AdoptiumReleases) -> Vec<u32> {
    let mut majors: Vec<u32> = releases
        .available_releases
        .iter()
        .copied()
        .filter(|major| *major >= 8)
        .collect();
    majors.sort_unstable();
    majors.dedup();
    majors
}

#[derive(Deserialize, Default)]
struct CorrettoCatalog {
    #[serde(default)]
    windows: Option<CorrettoPlatform>,
}

#[derive(Deserialize, Default)]
struct CorrettoPlatform {
    #[serde(default)]
    x64: Option<CorrettoArch>,
}

#[derive(Deserialize, Default)]
struct CorrettoArch {
    #[serde(default)]
    jdk: Option<HashMap<String, CorrettoJdk>>,
}

#[derive(Deserialize, Default)]
struct CorrettoJdk {
    #[serde(default)]
    zip: Option<CorrettoZip>,
}

#[derive(Deserialize, Default, Clone)]
struct CorrettoZip {
    #[serde(default)]
    resource: String,
    #[serde(default)]
    checksum_sha256: String,
}

fn corretto_jdks(catalog: &CorrettoCatalog) -> HashMap<u32, CorrettoZip> {
    let mut out = HashMap::new();
    let Some(platform) = catalog.windows.as_ref() else {
        return out;
    };
    let Some(arch) = platform.x64.as_ref() else {
        return out;
    };
    let Some(jdks) = arch.jdk.as_ref() else {
        return out;
    };
    for (key, entry) in jdks {
        let Ok(major) = key.parse::<u32>() else {
            continue;
        };
        if let Some(zip) = entry.zip.as_ref().filter(|zip| !zip.resource.is_empty()) {
            out.insert(major, zip.clone());
        }
    }
    out
}

fn corretto_majors(catalog: &CorrettoCatalog) -> Vec<u32> {
    let mut majors: Vec<u32> = corretto_jdks(catalog).into_keys().collect();
    majors.sort_unstable();
    majors
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OracleVersion {
    #[serde(default)]
    jdk_version: String,
}

#[derive(Deserialize, Default)]
struct OracleVersions {
    #[serde(default)]
    items: Vec<OracleVersion>,
}

fn oracle_majors(response: &OracleVersions) -> Vec<u32> {
    let mut majors: Vec<u32> = response
        .items
        .iter()
        .filter_map(|item| item.jdk_version.parse::<u32>().ok())
        // 官方 Java 下载直链只覆盖 17 及以上；8/11 需要 OTN 账号，不能直接下载
        .filter(|major| *major >= 17)
        .collect();
    // Oracle 的版本清单接口目前不列 17，但 17 的归档直链仍然可用
    majors.push(17);
    majors.sort_unstable();
    majors.dedup();
    majors
}

async fn fetch_temurin_majors(cfg: &Config) -> Result<Vec<u32>> {
    let client = crate::http::client();
    let releases: AdoptiumReleases =
        download::get_json(&client, ADOPTIUM_RELEASES_URL, cfg.use_mirror()).await?;
    Ok(adoptium_majors(&releases))
}

async fn fetch_zulu_packages(cfg: &Config) -> Result<Vec<ZuluPackage>> {
    let client = crate::http::client();
    // 与其它元数据请求走同一条路径（候选列表 + 重试 + 45s 总超时）：
    // 原来是裸发一次、30s 就放弃，Azul 偶发 5xx 时整个版本列表直接变空
    let bytes = download::get_bytes(&client, ZULU_PACKAGES_URL, cfg.use_mirror())
        .await
        .context("查询 Azul Zulu 版本列表失败")?;
    serde_json::from_slice(&bytes).context("解析 Azul Zulu 返回失败")
}

fn zulu_majors(packages: &[ZuluPackage]) -> Vec<u32> {
    let mut majors: Vec<u32> = packages
        .iter()
        .filter_map(|package| package.java_version.first().copied())
        .filter(|major| *major >= 8)
        .collect();
    majors.sort_unstable();
    majors.dedup();
    majors
}

async fn fetch_zulu_majors(cfg: &Config) -> Result<Vec<u32>> {
    Ok(zulu_majors(&fetch_zulu_packages(cfg).await?))
}

async fn fetch_corretto_catalog(cfg: &Config) -> Result<CorrettoCatalog> {
    let client = crate::http::client();
    download::get_json(&client, CORRETTO_CATALOG_URL, cfg.use_mirror()).await
}

async fn fetch_corretto_majors(cfg: &Config) -> Result<Vec<u32>> {
    Ok(corretto_majors(&fetch_corretto_catalog(cfg).await?))
}

async fn fetch_oracle_majors(cfg: &Config) -> Result<Vec<u32>> {
    let client = crate::http::client();
    let versions: OracleVersions =
        download::get_json(&client, ORACLE_VERSIONS_URL, cfg.use_mirror()).await?;
    Ok(oracle_majors(&versions))
}

/// 发行版大版本列表的进程内缓存：设置页来回切换下载源时不该每次都发网络请求，
/// Zulu 一次要拉上千条包信息，弱网下会明显卡住。
fn vendor_majors_cache() -> &'static Mutex<HashMap<String, Vec<u32>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<u32>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 从发行版官方目录读取所有可下载的大版本；目录接口失败时退回内置兜底列表。
pub async fn available_vendor_majors(cfg: &Config, source: &str) -> Vec<u32> {
    if let Ok(cache) = vendor_majors_cache().lock() {
        if let Some(hit) = cache.get(source) {
            return hit.clone();
        }
    }
    let fetched = match source {
        "temurin" => fetch_temurin_majors(cfg).await.ok(),
        "zulu" => fetch_zulu_majors(cfg).await.ok(),
        "corretto" => fetch_corretto_majors(cfg).await.ok(),
        "oracle" => fetch_oracle_majors(cfg).await.ok(),
        _ => None,
    };
    match fetched {
        Some(majors) if !majors.is_empty() => {
            // 只缓存成功结果：接口失败时下次还要能重试
            if let Ok(mut cache) = vendor_majors_cache().lock() {
                cache.insert(source.to_string(), majors.clone());
            }
            majors
        }
        _ => vendor_majors(source),
    }
}

pub async fn install_runtime(
    app: &AppHandle,
    cfg: &Config,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    let client = crate::http::client();
    progress.set_message(format!("正在查询 Java {major} 运行时…"));
    let all: RuntimeAll = download::get_json(&client, RUNTIME_ALL_URL, cfg.use_mirror()).await?;
    let windows = all
        .windows_x64
        .ok_or_else(|| anyhow!("官方未提供 Windows x64 Java 运行时"))?;

    let Some((component, manifest_url)) = pick_runtime_component(&windows, major) else {
        bail!("未找到适配 Java {major} 的官方运行时");
    };
    let component = component.clone();
    let manifest_url = manifest_url.clone();

    progress.set_message(format!("正在下载 Java {major} 运行时…"));
    let manifest: RuntimeManifest =
        download::get_json(&client, &manifest_url, cfg.use_mirror()).await?;
    let install_dir = cfg.java_runtime_root().join(&component);
    tokio::fs::create_dir_all(&install_dir).await?;

    let mut tasks: Vec<FileTask> = Vec::new();
    for (path, file) in &manifest.files {
        match file.kind.as_str() {
            "directory" => {
                let _ = tokio::fs::create_dir_all(install_dir.join(path.replace('/', "\\"))).await;
            }
            "file" => {
                if let Some(downloads) = &file.downloads {
                    tasks.push(FileTask {
                        alternates: Vec::new(),
                        url: downloads.raw.url.clone(),
                        dest: install_dir.join(path.replace('/', "\\")),
                        sha1: Some(downloads.raw.sha1.clone()),
                        size: downloads.raw.size,
                        label: path.clone(),
                    });
                }
            }
            _ => {}
        }
    }

    download::run_tasks(
        app,
        &client,
        tasks,
        cfg.concurrency as usize,
        cfg.use_mirror(),
        progress.clone(),
    )
    .await?;

    let java_path = install_dir.join("bin").join("java.exe");
    progress.set_message("Java 运行时安装完成");
    progress.active.store(false, std::sync::atomic::Ordering::Relaxed);
    download::emit_now(app, &progress);

    inspect_java(&java_path, "启动器运行时")
        .ok_or_else(|| anyhow!("运行时安装完成，但未能启动 java.exe"))
}

#[derive(Deserialize)]
struct TemurinAsset {
    binary: TemurinBinary,
}

#[derive(Deserialize)]
struct TemurinBinary {
    package: TemurinPackage,
}

#[derive(Deserialize)]
struct TemurinPackage {
    link: String,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Deserialize, Default)]
struct ZuluPackage {
    #[serde(default)]
    download_url: String,
    #[serde(default)]
    name: String,
    /// 例如 [21, 0, 2]；第一个元素即大版本
    #[serde(default)]
    java_version: Vec<u32>,
}

struct RuntimeZip {
    url: String,
    size: u64,
    sha256: Option<String>,
    label: String,
    dir_name: String,
}

/// 按发行版安装：Mojang 走清单下载，Temurin / Zulu / Corretto 走各自官方 zip。
pub async fn install_runtime_vendor(
    app: &AppHandle,
    cfg: &Config,
    source: &str,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    match source {
        "temurin" => install_temurin(app, cfg, major, progress).await,
        "zulu" => install_zulu(app, cfg, major, progress).await,
        "corretto" => install_corretto(app, cfg, major, progress).await,
        "oracle" => install_oracle(app, cfg, major, progress).await,
        _ => install_runtime(app, cfg, major, progress).await,
    }
}

async fn install_temurin(
    app: &AppHandle,
    cfg: &Config,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    let client = crate::http::client();
    progress.set_message(format!("正在查询 Eclipse Temurin Java {major}…"));
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?architecture=x64&image_type=jdk&os=windows&vendor=eclipse"
    );
    let assets: Vec<TemurinAsset> = download::get_json(&client, &url, cfg.use_mirror()).await?;
    let asset = assets
        .first()
        .ok_or_else(|| anyhow!("Eclipse Temurin 没有 Java {major} 的 Windows x64 JDK"))?;
    install_zip_runtime(
        app,
        cfg,
        progress,
        RuntimeZip {
            url: asset.binary.package.link.clone(),
            size: asset.binary.package.size.unwrap_or(0),
            sha256: asset.binary.package.checksum.clone().filter(|v| !v.is_empty()),
            label: format!("Temurin Java {major}"),
            dir_name: format!("temurin-jdk-{major}"),
        },
    )
    .await
}

async fn install_zulu(
    app: &AppHandle,
    cfg: &Config,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    let client = crate::http::client();
    progress.set_message(format!("正在查询 Azul Zulu Java {major}…"));
    let packages = fetch_zulu_packages(cfg).await?;
    let package = packages
        .iter()
        .filter(|item| {
            !item.download_url.is_empty() && item.java_version.first() == Some(&major)
        })
        // 同一个大版本会同时返回普通 JDK、带 JavaFX 和 CRaC 的构建，优先普通 JDK
        .min_by_key(|item| {
            let name = item.name.to_ascii_lowercase();
            u8::from(name.contains("-fx-") || name.contains("-crac-"))
        })
        .ok_or_else(|| anyhow!("Azul Zulu 没有 Java {major} 的 Windows x64 JDK"))?;
    let size = remote_size(&client, &package.download_url).await;
    install_zip_runtime(
        app,
        cfg,
        progress,
        RuntimeZip {
            url: package.download_url.clone(),
            size,
            sha256: None,
            label: format!("Zulu Java {major}"),
            dir_name: format!("zulu-jdk-{major}"),
        },
    )
    .await
}

async fn install_corretto(
    app: &AppHandle,
    cfg: &Config,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    let client = crate::http::client();
    progress.set_message(format!("正在查询 Amazon Corretto Java {major}…"));
    let catalog = fetch_corretto_catalog(cfg).await.ok();
    let entry = catalog.as_ref().and_then(|catalog| corretto_jdks(catalog).get(&major).cloned());
    let (url, sha256) = if let Some(entry) = entry {
        (
            format!("https://corretto.aws{}", entry.resource),
            (!entry.checksum_sha256.is_empty()).then_some(entry.checksum_sha256),
        )
    } else {
        if !vendor_majors("corretto").contains(&major) {
            bail!("Amazon Corretto 没有 Java {major} 的 Windows x64 JDK");
        }
        (
            format!("https://corretto.aws/downloads/latest/amazon-corretto-{major}-x64-windows-jdk.zip"),
            None,
        )
    };
    let size = remote_size(&client, &url).await;
    install_zip_runtime(
        app,
        cfg,
        progress,
        RuntimeZip {
            url,
            size,
            sha256,
            label: format!("Corretto Java {major}"),
            dir_name: format!("corretto-jdk-{major}"),
        },
    )
    .await
}

/// Oracle JDK：官方归档直链。21 固定用 21.0.2，与 PCL 上能跑
/// CustomSkinLoader 的版本一致；Oracle 的 latest 21 路径目前不可用。
async fn install_oracle(
    app: &AppHandle,
    cfg: &Config,
    major: u32,
    progress: Arc<ProgressState>,
) -> Result<JavaInfo> {
    let (version, url): (String, String) = match major {
        17 => (
            "17.0.12".into(),
            "https://download.oracle.com/java/17/archive/jdk-17.0.12_windows-x64_bin.zip".into(),
        ),
        21 => (
            "21.0.2".into(),
            "https://download.oracle.com/java/21/archive/jdk-21.0.2_windows-x64_bin.zip".into(),
        ),
        25 => (
            "25".into(),
            "https://download.oracle.com/java/25/latest/jdk-25_windows-x64_bin.zip".into(),
        ),
        other => (
            other.to_string(),
            format!(
                "https://download.oracle.com/java/{other}/archive/jdk-{other}_windows-x64_bin.zip"
            ),
        ),
    };
    let client = crate::http::client();
    progress.set_message(format!("正在查询 Oracle JDK {version}…"));
    let size = remote_size(&client, &url).await;
    install_zip_runtime(
        app,
        cfg,
        progress,
        RuntimeZip {
            url,
            size,
            sha256: None,
            label: format!("Oracle JDK {version}"),
            dir_name: format!("oracle-jdk-{major}"),
        },
    )
    .await
}

async fn remote_size(client: &reqwest::Client, url: &str) -> u64 {
    client
        .head(url)
        .send()
        .await
        .ok()
        .and_then(|response| response.content_length())
        .unwrap_or(0)
}

async fn install_zip_runtime(
    app: &AppHandle,
    cfg: &Config,
    progress: Arc<ProgressState>,
    zip: RuntimeZip,
) -> Result<JavaInfo> {
    let client = crate::http::client();
    let root = cfg.java_runtime_root();
    tokio::fs::create_dir_all(&root).await?;
    let zip_path = root.join(format!(".{}.zip", zip.dir_name));
    let _ = tokio::fs::remove_file(&zip_path).await;

    progress.set_message(format!("正在下载 {}…", zip.label));
    let task = FileTask {
        alternates: Vec::new(),
        url: zip.url,
        dest: zip_path.clone(),
        sha1: None,
        size: zip.size,
        label: zip.label.clone(),
    };
    download::run_tasks(
        app,
        &client,
        vec![task],
        cfg.concurrency as usize,
        cfg.use_mirror(),
        progress.clone(),
    )
    .await?;

    if let Some(expected) = zip.sha256 {
        let path = zip_path.clone();
        tokio::task::spawn_blocking(move || verify_sha256(&path, &expected))
            .await
            .map_err(|e| anyhow!("校验 Java 压缩包失败：{e}"))??;
    }

    progress.set_message(format!("正在解压 {}…", zip.label));
    let dest = root.join(&zip.dir_name);
    let archive = zip_path.clone();
    let target = dest.clone();
    tokio::task::spawn_blocking(move || extract_runtime_zip(&archive, &target))
        .await
        .map_err(|e| anyhow!("解压 Java 运行时失败：{e}"))??;
    let _ = tokio::fs::remove_file(&zip_path).await;

    let java_path = dest.join("bin").join("java.exe");
    let info = inspect_java(&java_path, "启动器运行时")
        .ok_or_else(|| anyhow!("安装完成，但无法运行 {}", java_path.display()))?;
    progress.set_message("Java 运行时安装完成");
    Ok(info)
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected) {
        return Ok(());
    }
    let _ = std::fs::remove_file(path);
    bail!("Java 压缩包校验失败（SHA256 不匹配）")
}

fn extract_runtime_zip(zip_path: &Path, dest: &Path) -> Result<()> {
    let temp = dest.with_extension("extract");
    if temp.exists() {
        std::fs::remove_dir_all(&temp)?;
    }
    std::fs::create_dir_all(&temp)?;
    extract_zip_all(zip_path, &temp)?;

    let runtime_root = find_runtime_root(&temp)
        .ok_or_else(|| anyhow!("Java 压缩包里没有 bin\\java.exe"))?;
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    std::fs::rename(&runtime_root, dest)
        .with_context(|| format!("无法把 Java 运行时移动到 {}", dest.display()))?;
    let _ = std::fs::remove_dir_all(&temp);
    Ok(())
}

fn extract_zip_all(zip_path: &Path, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(zip_path)
        .with_context(|| format!("无法打开 Java 压缩包：{}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Java 压缩包损坏或格式不支持")?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&target)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

/// 压缩包一般带一层版本目录（jdk-21.0.13+9 等），找到真正包含 bin 的那一层。
fn find_runtime_root(dir: &Path) -> Option<PathBuf> {
    if dir.join("bin").join("java.exe").exists() {
        return Some(dir.to_path_buf());
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|entry| entry.path().join("bin").join("java.exe").exists())
        .map(|entry| entry.path())
}
