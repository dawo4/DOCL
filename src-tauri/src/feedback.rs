//! 反馈上下文与 Markdown 生成。
//!
//! 只收集定位问题需要的环境与版本信息，不读取账号、令牌与玩家名；
//! 路径中的用户目录统一替换为 `%USERPROFILE%`，Java 路径只保留末尾结构。

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::config::Config;

#[derive(Debug, Clone, Serialize)]
pub struct FeedbackContext {
    pub launcher_version: String,
    /// 例如 "Windows 11 23H2 (build 22631)"
    pub os: String,
    pub arch: String,
    pub portable: bool,
    /// 已脱敏的游戏目录
    pub game_dir: String,
    /// 最多 5 个已安装版本
    pub versions: Vec<FeedbackVersion>,
    /// Java 大版本 + 脱敏后的路径 + 来源
    pub java: Vec<FeedbackJava>,
    pub total_memory_mb: u64,
    /// 传了 version_id 时附带最近一次崩溃分析摘要
    pub crash: Option<FeedbackCrash>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeedbackVersion {
    pub id: String,
    pub display_name: String,
    pub game_version: String,
    pub loader: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeedbackJava {
    pub major: u32,
    /// 只保留 `…\bin\java.exe` 这种末尾结构
    pub path: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeedbackCrash {
    pub headline: String,
    pub source_kind: String,
    pub game_version: String,
    pub loader: String,
    pub java_major: u32,
    pub mod_count: u32,
    /// 命中的规则标题，最多 5 条
    pub matches: Vec<String>,
}

/// 收集当前环境与（可选的）崩溃摘要；读取失败的部分直接留空，不阻断反馈。
pub fn collect(cfg: &Config, version_id: Option<&str>) -> FeedbackContext {
    let versions = crate::install::list_installed(cfg)
        .into_iter()
        .take(5)
        .map(|item| {
            let meta = crate::instance::get(cfg, &item.id);
            FeedbackVersion {
                display_name: meta
                    .display_name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| item.id.clone()),
                id: item.id,
                game_version: item.game_version,
                loader: item.loader,
            }
        })
        .collect();

    let java = crate::java::detect(cfg)
        .into_iter()
        .take(5)
        .map(|item| FeedbackJava {
            major: item.major,
            path: shorten_path(&mask_path(&item.path)),
            source: item.source,
        })
        .collect();

    let crash = version_id
        .and_then(|id| crate::crash::analyze(cfg, id, None).ok())
        .map(|report| FeedbackCrash {
            headline: report.headline,
            source_kind: report.source_kind,
            game_version: report.context.game_version,
            loader: report.context.loader,
            java_major: report.context.java_major,
            mod_count: report.context.mod_count,
            matches: report
                .matches
                .iter()
                .take(5)
                .map(|item| item.title.clone())
                .collect(),
        });

    FeedbackContext {
        launcher_version: env!("CARGO_PKG_VERSION").to_string(),
        os: os_label(),
        arch: std::env::consts::ARCH.to_string(),
        portable: crate::config::is_portable(),
        game_dir: mask_path(&cfg.game_root().display().to_string()),
        versions,
        java,
        total_memory_mb: crate::system::memory_info().total_mb,
        crash,
    }
}

/// 生成可直接粘贴到 Issue / Discussions 的 Markdown。
pub fn build_markdown(ctx: &FeedbackContext, kind: &str, log_url: Option<&str>) -> String {
    let kind_label = match kind {
        "bug-crash" => "崩溃 / 启动失败",
        "bug-download" => "下载失败",
        "bug-other" => "问题反馈",
        "feature" => "功能建议",
        "optimization" => "优化建议",
        "question" => "提问求助",
        "discussion" => "使用讨论",
        _ => "反馈",
    };

    let mut out = String::new();
    out.push_str(&format!("> 反馈类型：{kind_label}\n\n"));

    out.push_str("### 环境信息\n\n");
    out.push_str(&format!(
        "- 启动器：DOCL {}（{}）\n",
        ctx.launcher_version,
        if ctx.portable { "便携版" } else { "安装版" }
    ));
    out.push_str(&format!("- 系统：{}（{}）\n", ctx.os, ctx.arch));
    out.push_str(&format!("- 游戏目录：{}\n", ctx.game_dir));
    out.push_str(&format!("- 物理内存：{} MB\n", ctx.total_memory_mb));
    if !ctx.java.is_empty() {
        out.push_str("- Java：\n");
        for item in &ctx.java {
            out.push_str(&format!(
                "  - Java {}（{}，{}）\n",
                item.major, item.path, item.source
            ));
        }
    }

    if !ctx.versions.is_empty() {
        out.push_str("\n### 已安装版本\n\n");
        for item in &ctx.versions {
            out.push_str(&format!(
                "- {} · {} · {}\n",
                item.display_name,
                if item.game_version.is_empty() {
                    item.id.as_str()
                } else {
                    item.game_version.as_str()
                },
                if item.loader.is_empty() {
                    "vanilla"
                } else {
                    item.loader.as_str()
                }
            ));
        }
    }

    if let Some(crash) = &ctx.crash {
        out.push_str("\n### 崩溃摘要\n\n");
        out.push_str(&format!("- 结论：{}\n", crash.headline));
        out.push_str(&format!(
            "- 环境：{} · {} · Java {}\n",
            crash.game_version, crash.loader, crash.java_major
        ));
        out.push_str(&format!("- 已安装 Mod：{} 个\n", crash.mod_count));
        if !crash.source_kind.is_empty() {
            out.push_str(&format!("- 分析来源：{}\n", crash.source_kind));
        }
        if !crash.matches.is_empty() {
            out.push_str("- 命中规则：\n");
            for title in &crash.matches {
                out.push_str(&format!("  - {title}\n"));
            }
        }
    }

    out.push_str("\n### 日志\n\n");
    match log_url.map(str::trim) {
        Some(url) if !url.is_empty() => out.push_str(&format!("{url}\n")),
        _ => out.push_str("（未提供日志链接；可在崩溃分析页点「分享日志」生成）\n"),
    }

    out.push_str("\n### 问题描述\n\n");
    out.push_str("（请补充：做了什么、期望结果、实际结果；可附截图）\n");
    out.push_str("\n> 以上信息由 DOCL 自动整理，已隐藏用户目录；请不要粘贴账号令牌或密码。\n");
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticExport {
    pub path: String,
    pub entries: Vec<String>,
    pub log_bytes: usize,
}

fn is_hex_byte(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

fn is_uuid_at(bytes: &[u8]) -> bool {
    if bytes.len() < 36 {
        return false;
    }
    for (index, byte) in bytes[..36].iter().enumerate() {
        let hyphen = matches!(index, 8 | 13 | 18 | 23);
        if hyphen {
            if *byte != b'-' {
                return false;
            }
        } else if !is_hex_byte(*byte) {
            return false;
        }
    }
    true
}

fn is_plain_uuid_at(bytes: &[u8]) -> bool {
    bytes.len() >= 32 && bytes[..32].iter().all(|byte| is_hex_byte(*byte))
}

fn mask_uuids(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let bounded_before = index == 0 || !is_hex_byte(bytes[index - 1]);
        if bounded_before {
            let hyphen_after = index + 36 >= bytes.len() || !is_hex_byte(bytes[index + 36]);
            if hyphen_after && is_uuid_at(&bytes[index..]) {
                out.push_str("[UUID]");
                index += 36;
                continue;
            }
            let plain_after = index + 32 >= bytes.len() || !is_hex_byte(bytes[index + 32]);
            if plain_after && is_plain_uuid_at(&bytes[index..]) {
                out.push_str("[UUID]");
                index += 32;
                continue;
            }
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// 在任意文本中按目录边界替换用户目录（忽略大小写，兼容正反斜杠）。
fn mask_home_in_text(text: &str, home: &str) -> String {
    let home = home.trim_end_matches(['\\', '/']);
    if home.is_empty() {
        return text.to_string();
    }
    let lower_home = home.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower_rest = rest.to_ascii_lowercase();
        let Some(pos) = lower_rest.find(&lower_home) else {
            out.push_str(rest);
            break;
        };
        let after = pos + home.len();
        let boundary = after >= rest.len()
            || rest[after..].starts_with([
                '\\', '/', ' ', '"', '\'', ':', '\t', '\r', '\n', ')', ']', '}', ',', ';', '<',
                '>', '|',
            ]);
        out.push_str(&rest[..pos]);
        if boundary {
            out.push_str("%USERPROFILE%");
            rest = &rest[after..];
        } else {
            out.push_str(&rest[pos..after]);
            rest = &rest[after..];
        }
    }
    out
}

/// 日志脱敏：替换用户目录、隐藏凭据 / 邀请码行、遮蔽 UUID。
pub(crate) fn mask_log_text(text: &str) -> String {
    let mut masked = text.to_string();
    for home in home_dirs() {
        for variant in [
            home.clone(),
            home.replace('\\', "/"),
            home.replace('/', "\\"),
            // JSON / 转义日志里的路径是双反斜杠形式
            home.replace('\\', "\\\\"),
        ] {
            masked = mask_home_in_text(&masked, &variant);
        }
    }
    let (redacted, _) = crate::crash::redact(&masked);
    let mut lines = Vec::new();
    for line in redacted.lines() {
        let lower = line.to_lowercase();
        if lower.contains("invite")
            || line.contains("邀请码")
            || lower.contains("session token")
            || lower.contains("sessionid")
            || lower.contains("session_id")
            || lower.contains("--session")
        {
            lines.push("[已隐藏：包含邀请码或令牌的日志行]".to_string());
        } else {
            lines.push(mask_uuids(line));
        }
    }
    lines.join("\n")
}

fn read_latest_log_tail(game_dir: &Path, max_bytes: u64) -> Option<(String, usize)> {
    let path = game_dir.join("logs").join("latest.log");
    let mut file = std::fs::File::open(&path).ok()?;
    let size = file.metadata().ok()?.len();
    let start = size.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    let masked = mask_log_text(&text);
    Some((masked, bytes.len()))
}

/// 生成诊断包 zip：环境信息、实例摘要、最近崩溃摘要与脱敏后的最新日志尾部。
pub fn export_diagnostic(
    cfg: &Config,
    version_id: Option<&str>,
    target: &str,
    include_log: bool,
) -> Result<DiagnosticExport> {
    let target = target.trim();
    if target.is_empty() {
        bail!("请选择诊断包保存位置");
    }
    // 校验实例 ID，避免把任意路径拼进 game_dir 读取目录外的日志
    let version_id = match version_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(crate::instance::validate_existing_id(id)?),
        None => None,
    };
    let version_id = version_id.as_deref();
    let target_path = Path::new(target);
    // 目标是已有目录时直接拒绝：后续替换逻辑会把目录改名成 .old
    if target_path.is_dir() {
        bail!("保存位置不能是目录，请指定一个文件名");
    }
    if let Some(parent) = target_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).context("创建诊断包目录失败")?;
        }
    }
    let context = collect(cfg, version_id);
    let environment = build_markdown(&context, "bug-other", None);
    let mut instances = String::from("### 当前实例列表\n\n");
    for item in crate::install::list_installed(cfg) {
        let meta = crate::instance::get(cfg, &item.id);
        let name = meta
            .display_name
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| item.id.clone());
        instances.push_str(&format!(
            "- {}（{}） · {} · {} · {}\n",
            name,
            item.id,
            if item.game_version.is_empty() {
                item.id.as_str()
            } else {
                item.game_version.as_str()
            },
            if item.loader.is_empty() {
                "vanilla"
            } else {
                item.loader.as_str()
            },
            meta.category
        ));
    }
    let mut crash_summary = None;
    if let Some(crash) = &context.crash {
        let mut text = String::from("### 最近一次崩溃摘要\n\n");
        text.push_str(&format!("- 结论：{}\n", crash.headline));
        text.push_str(&format!(
            "- 环境：{} · {} · Java {}\n",
            crash.game_version, crash.loader, crash.java_major
        ));
        text.push_str(&format!("- 已安装 Mod：{} 个\n", crash.mod_count));
        if !crash.source_kind.is_empty() {
            text.push_str(&format!("- 分析来源：{}\n", crash.source_kind));
        }
        for title in &crash.matches {
            text.push_str(&format!("- 命中规则：{title}\n"));
        }
        crash_summary = Some(text);
    }
    let log = if include_log {
        let game_dir = version_id
            .map(|id| crate::instance::game_dir(cfg, id))
            .unwrap_or_else(|| cfg.game_root());
        read_latest_log_tail(&game_dir, 200 * 1024)
    } else {
        None
    };
    let log_bytes = log.as_ref().map(|(_, size)| *size).unwrap_or(0);
    let file_name = target_path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "diagnostic.zip".into());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    // 临时文件带进程号与时间戳，避免并发导出时互相覆盖
    let tmp = target_path.with_file_name(format!("{file_name}.{}.{unique}.part", std::process::id()));
    let old_path = target_path.with_file_name(format!("{file_name}.{}.{unique}.old", std::process::id()));
    let mut entries = vec!["environment.md".to_string(), "instances.md".to_string()];
    let result = (|| -> Result<()> {
        let file = std::fs::File::create(&tmp).context("创建诊断包失败")?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        let mut add = |name: &str, body: &str| -> Result<()> {
            writer
                .start_file(name, options)
                .with_context(|| format!("写入诊断包条目失败：{name}"))?;
            writer
                .write_all(body.as_bytes())
                .with_context(|| format!("写入诊断包内容失败：{name}"))?;
            Ok(())
        };
        add("environment.md", &environment)?;
        add("instances.md", &instances)?;
        if let Some(crash) = &crash_summary {
            add("crash-summary.md", crash)?;
            entries.push("crash-summary.md".into());
        }
        if let Some((log_text, _)) = &log {
            let body = format!(
                "（最新日志尾部，最多 200 KB，已脱敏；不包含完整用户目录、令牌与邀请码）\n\n{log_text}"
            );
            add("latest-log.txt", &body)?;
            entries.push("latest-log.txt".into());
        }
        writer.finish().context("完成诊断包失败")?;
        // 原子替换：先把旧诊断包挪开，替换失败时恢复，避免丢失旧文件
        let moved_old = if target_path.exists() {
            std::fs::rename(target_path, &old_path).context("替换旧诊断包失败")?;
            true
        } else {
            false
        };
        if let Err(error) = std::fs::rename(&tmp, target_path) {
            if moved_old {
                let _ = std::fs::rename(&old_path, target_path);
            }
            return Err(error).context("保存诊断包失败");
        }
        if moved_old {
            let _ = std::fs::remove_file(&old_path);
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(DiagnosticExport {
        path: target_path.to_string_lossy().to_string(),
        entries,
        log_bytes,
    })
}

/// 替换用户目录，隐私优先。
pub fn mask_path(path: &str) -> String {
    let mut out = path.replace('/', "\\");
    for home in home_dirs() {
        out = mask_home(&out, &home);
    }
    out
}

/// 按路径段替换用户目录：忽略大小写，且必须落在目录边界。
/// 直接做子串替换会把 `C:\Users\a` 误当成 `C:\Users\abc` 的前缀。
fn mask_home(path: &str, home: &str) -> String {
    let home = home.replace('/', "\\");
    let home = home.trim_end_matches('\\');
    if home.is_empty() {
        return path.to_string();
    }
    // get 而不是直接切片：路径可能包含中文用户名，避免切在字符中间
    let Some(prefix) = path.get(..home.len()) else {
        return path.to_string();
    };
    if !prefix.eq_ignore_ascii_case(home) {
        return path.to_string();
    }
    let rest = &path[home.len()..];
    // 必须正好结束或紧跟分隔符，否则是另一个更长的用户名
    if !rest.is_empty() && !rest.starts_with('\\') {
        return path.to_string();
    }
    format!("%USERPROFILE%{rest}")
}

fn home_dirs() -> Vec<String> {
    let mut list = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let profile = profile.trim_end_matches(['\\', '/']).to_string();
        if !profile.trim().is_empty() {
            list.push(profile);
        }
    }
    if let Some(home) = dirs::home_dir() {
        let home = home
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        if !home.is_empty() && !list.contains(&home) {
            list.push(home);
        }
    }
    list
}

/// Java 等路径只保留末尾两段，避免暴露安装位置与用户名。
fn shorten_path(path: &str) -> String {
    let normalized = path.replace('/', "\\");
    let parts: Vec<&str> = normalized
        .split('\\')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() <= 2 {
        return normalized;
    }
    format!("…\\{}\\{}", parts[parts.len() - 2], parts[parts.len() - 1])
}

#[cfg(windows)]
fn os_label() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;

    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let Ok(key) = key else {
        return std::env::consts::OS.to_string();
    };
    let product = key
        .get_value::<String, _>("ProductName")
        .unwrap_or_default();
    let build = key
        .get_value::<String, _>("CurrentBuildNumber")
        .unwrap_or_default();
    let display = key
        .get_value::<String, _>("DisplayVersion")
        .unwrap_or_default();
    // Win11 的 ProductName 仍写作 Windows 10，需要按 build 号修正
    let build_no = build.parse::<u32>().unwrap_or(0);
    let name = if build_no >= 22000 {
        product.replace("Windows 10", "Windows 11")
    } else {
        product
    };
    let name = if name.trim().is_empty() {
        std::env::consts::OS.to_string()
    } else {
        name
    };
    let mut label = name;
    if !display.trim().is_empty() {
        label.push(' ');
        label.push_str(display.trim());
    }
    if !build.trim().is_empty() {
        label.push_str(&format!(" (build {build})"));
    }
    label
}

#[cfg(not(windows))]
fn os_label() -> String {
    std::env::consts::OS.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FeedbackContext {
        FeedbackContext {
            launcher_version: "1.7.8".into(),
            os: "Windows 11 23H2 (build 22631)".into(),
            arch: "x86_64".into(),
            portable: false,
            game_dir: "%USERPROFILE%\\.minecraft".into(),
            versions: vec![FeedbackVersion {
                id: "1.21.1".into(),
                display_name: "主世界".into(),
                game_version: "1.21.1".into(),
                loader: "forge".into(),
            }],
            java: vec![FeedbackJava {
                major: 21,
                path: "…\\bin\\java.exe".into(),
                source: "自动检测".into(),
            }],
            total_memory_mb: 32768,
            crash: None,
        }
    }

    /// Markdown 含版本、系统、游戏与日志信息
    #[test]
    fn markdown_contains_environment_and_game() {
        let text = build_markdown(&sample(), "bug-other", Some("https://mclo.gs/abc"));
        assert!(text.contains("DOCL 1.7.8"));
        assert!(text.contains("Windows 11 23H2"));
        assert!(text.contains("主世界"));
        assert!(text.contains("forge"));
        assert!(text.contains("https://mclo.gs/abc"));
        // 没有崩溃数据时不输出崩溃小节
        assert!(!text.contains("### 崩溃摘要"));
    }

    #[test]
    fn diagnostic_log_masks_home_uuid_and_invite_lines() {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\tester".into());
        let text = format!(
            "loading from {home}\\minecraft\nplayer 123e4567-e89b-12d3-a456-426614174000 joined\ninvite code: ABCD-1234\n--accessToken secret\nnormal line"
        );
        let masked = mask_log_text(&text);
        assert!(!masked.contains(&home));
        assert!(masked.contains("%USERPROFILE%"));
        assert!(masked.contains("[UUID]"));
        assert!(masked.contains("[已隐藏：包含邀请码或令牌的日志行]"));
        assert!(!masked.contains("123e4567-e89b-12d3-a456-426614174000"));
        assert!(!masked.contains("ABCD-1234"));
        assert!(masked.contains("normal line"));
    }

    /// 用户目录被替换，令牌不会被带进反馈
    #[test]
    fn markdown_masks_home_and_never_contains_tokens() {
        let text = build_markdown(&sample(), "bug-crash", None);
        assert!(!text.to_lowercase().contains("accesstoken"));
        assert!(!text.to_lowercase().contains("refreshtoken"));
        if let Ok(home) = std::env::var("USERPROFILE") {
            let home = home.trim_end_matches(['\\', '/']);
            if !home.is_empty() {
                let masked = mask_path(&format!(r"{home}\.minecraft\versions"));
                assert!(masked.starts_with("%USERPROFILE%"), "{masked}");
            }
        }
    }

    /// 没有日志链接时给出可操作提示，并按类型输出首行
    #[test]
    fn markdown_handles_missing_log_and_kind() {
        let text = build_markdown(&sample(), "feature", None);
        assert!(text.contains("功能建议"));
        assert!(text.contains("未提供日志链接"));
        assert!(!text.contains("https://mclo.gs/"));
    }

    /// 用户目录按路径段匹配：大小写不敏感，且不误伤同前缀的更长用户名
    #[test]
    fn masks_home_on_path_segment_boundary() {
        assert_eq!(
            mask_home(r"C:\Users\abc\.minecraft", r"C:\Users\a"),
            r"C:\Users\abc\.minecraft"
        );
        assert_eq!(
            mask_home(r"c:\users\abc\.minecraft", r"C:\Users\ABC"),
            r"%USERPROFILE%\.minecraft"
        );
        assert_eq!(mask_home(r"C:\Users\A", r"C:\Users\a\"), "%USERPROFILE%");
    }

    /// 日志脱敏按目录边界替换用户目录，并遮蔽无连字符 UUID 与会话令牌行
    #[test]
    fn mask_log_respects_home_boundary_and_plain_uuid() {
        let home = r"C:\Users\Ann";
        assert_eq!(
            mask_home_in_text(r"path C:\Users\Anna\mc", home),
            r"path C:\Users\Anna\mc"
        );
        assert_eq!(
            mask_home_in_text(r"path C:\Users\Ann\mc", home),
            r"path %USERPROFILE%\mc"
        );
        // 路径被括号 / 逗号等非路径字符包围时同样要替换
        assert_eq!(
            mask_home_in_text(r"(C:\Users\Ann)", home),
            r"(%USERPROFILE%)"
        );
        assert_eq!(
            mask_home_in_text(r"copy C:\Users\Ann, done", home),
            r"copy %USERPROFILE%, done"
        );
        let masked = mask_log_text(
            "id 123e4567e89b12d3a456426614174000 joined\n--session=abcdef\nnormal line",
        );
        assert!(masked.contains("[UUID]"));
        assert!(!masked.contains("123e4567e89b12d3a456426614174000"));
        assert!(!masked.contains("abcdef"));
        assert!(masked.contains("包含邀请码或令牌"));
        assert!(masked.contains("normal line"));
    }

    /// JSON 转义后的路径是双反斜杠，也要把用户目录替换掉
    #[test]
    fn mask_log_handles_json_escaped_home() {
        let Some(home) = home_dirs().into_iter().next() else {
            return;
        };
        let escaped = home.replace('\\', "\\\\");
        let text = format!(r#"{{"gameDir":"{escaped}\\minecraft","java":"ok"}}"#);
        let masked = mask_log_text(&text);
        assert!(!masked.contains(&escaped), "{masked}");
        assert!(masked.contains("%USERPROFILE%"), "{masked}");
        assert!(masked.contains("\"java\":\"ok\""), "{masked}");
    }

    /// 诊断包保存位置指向已有目录时必须拒绝，不能把目录改名成 .old
    #[test]
    fn diagnostic_export_rejects_directory_target() {
        let dir = std::env::temp_dir().join(format!(
            "docl-diag-dir-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config::default();
        let err = export_diagnostic(&cfg, None, &dir.to_string_lossy(), false).unwrap_err();
        assert!(err.to_string().contains("不能是目录"), "{err}");
        assert!(dir.is_dir(), "目标目录不能被改名或删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 深路径只保留末尾两段；浅路径原样返回
    #[test]
    fn shortens_java_paths() {
        assert_eq!(
            shorten_path(r"C:\Program Files\Java\jdk-21\bin\java.exe"),
            r"…\bin\java.exe"
        );
        assert_eq!(shorten_path("java.exe"), "java.exe");
        assert_eq!(mask_path("C:/Users/x/.minecraft"), r"C:\Users\x\.minecraft");
    }
}
