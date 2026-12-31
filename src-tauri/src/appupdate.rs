use crate::config;
use crate::download::{self, FileTask, ProgressState};
use crate::http;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::AppHandle;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// 小于这个体积的更新包一律视为下载不完整
const MIN_UPDATE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub url: String,
    /// 便携版压缩包地址，留空表示只发安装包
    pub portable_url: String,
    /// 安装包 SHA256，留空表示清单未提供（跳过校验）
    pub sha256: String,
    /// 便携包 SHA256，留空表示清单未提供（跳过校验）
    pub portable_sha256: String,
    pub notes: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    url: String,
    #[serde(default)]
    portable_url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    portable_sha256: String,
    #[serde(default)]
    notes: String,
}

fn version_numbers(raw: &str) -> Vec<u64> {
    raw.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse::<u64>().ok())
        .collect()
}

/// 逐段比较版本号，1.10.0 大于 1.9.2。
fn is_newer(latest: &str, current: &str) -> bool {
    let newer = version_numbers(latest);
    let older = version_numbers(current);
    for index in 0..newer.len().max(older.len()) {
        let left = *newer.get(index).unwrap_or(&0);
        let right = *older.get(index).unwrap_or(&0);
        if left != right {
            return left > right;
        }
    }
    false
}

fn validate_url(url: &str) -> Result<&str> {
    let url = url.trim();
    if url.is_empty() {
        bail!("还没有配置更新清单地址");
    }
    let parsed = reqwest::Url::parse(url).context("更新清单地址格式不正确")?;
    match parsed.scheme() {
        "https" => Ok(url),
        // 仅放行本机调试地址，其余 http 一律拒绝，避免更新源被降级成明文
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            if matches!(host, "localhost" | "127.0.0.1" | "::1") {
                Ok(url)
            } else {
                bail!("更新清单地址必须使用 https（本机调试地址除外）")
            }
        }
        _ => bail!("更新清单地址必须以 https:// 开头"),
    }
}

/// 更新包候选地址：官方优先，直连失败再依次试加速镜像（download_stream 会逐个尝试并续传）
fn download_candidates(url: &str) -> Vec<String> {
    let mut list = vec![url.to_string()];
    if url.starts_with("https://github.com/")
        || url.starts_with("https://objects.githubusercontent.com/")
    {
        for proxy in crate::mirror::GITHUB_PROXIES {
            list.push(format!("{proxy}{url}"));
        }
    }
    list
}

/// 清单候选地址：GitHub raw 与 jsDelivr 互为备份，raw 再加一层加速镜像
fn manifest_candidates(url: &str) -> Vec<String> {
    let mut list = vec![url.to_string()];
    if let Some(rest) = url.strip_prefix("https://cdn.jsdelivr.net/gh/") {
        // dawo4/DOCL@main/update.json -> raw.githubusercontent.com/dawo4/DOCL/main/update.json
        list.push(format!(
            "https://raw.githubusercontent.com/{}",
            rest.replacen('@', "/", 1)
        ));
    } else if let Some(rest) = url.strip_prefix("https://raw.githubusercontent.com/") {
        // owner/repo/branch/rest -> cdn.jsdelivr.net/gh/owner/repo@branch/rest
        let parts: Vec<&str> = rest.splitn(4, '/').collect();
        if parts.len() == 4 {
            list.push(format!(
                "https://cdn.jsdelivr.net/gh/{}/{}@{}/{}",
                parts[0], parts[1], parts[2], parts[3]
            ));
        }
        for proxy in crate::mirror::GITHUB_PROXIES {
            list.push(format!("{proxy}{url}"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    list.retain(|item| seen.insert(item.clone()));
    list
}

pub async fn check(url: &str) -> Result<UpdateInfo> {
    let url = validate_url(url)?;
    let mut last_err: Option<anyhow::Error> = None;
    for target in manifest_candidates(url) {
        let fetched = http::client()
            .get(&target)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .context("请求更新清单失败")
            .and_then(|resp| {
                resp.error_for_status()
                    .context("更新清单返回了错误状态")
            });
        let resp = match fetched {
            Ok(resp) => resp,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        let manifest: Manifest = match resp.json().await {
            Ok(manifest) => manifest,
            Err(err) => {
                last_err = Some(anyhow::Error::new(err).context("更新清单格式不正确"));
                continue;
            }
        };
        if manifest.version.trim().is_empty() || manifest.url.trim().is_empty() {
            bail!("更新清单缺少 version 或 url 字段");
        }
        return Ok(UpdateInfo {
            current: CURRENT_VERSION.to_string(),
            available: is_newer(&manifest.version, CURRENT_VERSION),
            latest: manifest.version,
            url: manifest.url,
            portable_url: manifest.portable_url,
            sha256: manifest.sha256,
            portable_sha256: manifest.portable_sha256,
            notes: manifest.notes,
        });
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("请求更新清单失败")))
        .context("请求更新清单失败（官方与镜像都没连上）")
}

fn download_name(url: &str, version: &str) -> String {
    let last = url
        .rsplit(['/', '?'])
        .next()
        .map(|name| name.trim().to_string())
        .unwrap_or_default();
    if (last.ends_with(".exe") || last.ends_with(".msi") || last.ends_with(".zip"))
        && last
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return last;
    }
    let version = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("DOCL-{version}-setup.exe")
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("读取文件失败：{}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn sha256_matches(path: &Path, expected: &str) -> Result<bool> {
    Ok(sha256_file(path)?.eq_ignore_ascii_case(expected.trim()))
}

/// 清单给了 SHA256 就必须匹配；没给（旧清单 / 自建源）时跳过校验。
fn verify_optional_sha256(path: &Path, expected: Option<&str>, label: &str) -> Result<()> {
    let Some(expected) = expected.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if !sha256_matches(path, expected)? {
        bail!("{label}校验失败（SHA256 不匹配），已阻止安装");
    }
    Ok(())
}

/// 已下载的更新包是否可以直接复用：优先校验 SHA256；清单未给哈希时按体积下限判断。
fn existing_download_ok(path: &Path, expected_sha256: Option<&str>) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < MIN_UPDATE_BYTES {
        return false;
    }
    match expected_sha256.map(str::trim).filter(|value| !value.is_empty()) {
        Some(expected) => sha256_matches(path, expected).unwrap_or(false),
        None => true,
    }
}

pub async fn download(
    app: &AppHandle,
    url: &str,
    version: &str,
    sha256: Option<&str>,
    progress: Arc<ProgressState>,
) -> Result<PathBuf> {
    let url = validate_url(url)?;
    let dir = config::data_dir().join("updates");
    tokio::fs::create_dir_all(&dir).await?;
    let target = dir.join(download_name(url, version));

    // 已经下载完整就直接复用，避免 auto 模式每次启动重复下载
    if existing_download_ok(&target, sha256) {
        return Ok(target);
    }
    if target.exists() {
        let _ = tokio::fs::remove_file(&target).await;
    }

    let mut urls = download_candidates(url);
    let primary = urls.remove(0);
    let label = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "DOCL-update".to_string());
    let task = FileTask {
        url: primary,
        alternates: urls,
        dest: target.clone(),
        sha1: None,
        size: 0,
        label,
    };
    let client = http::client();
    // 走统一下载层：分段下载、GitHub 加速候选、暂停/取消与任务进度都复用现有能力
    download::run_tasks(app, &client, vec![task], 1, false, progress)
        .await
        .with_context(|| format!("更新包下载失败，可以手动下载：{url}"))?;

    // 加速镜像偶尔会把错误页当成 200 返回，太小的一律当失败，避免装到半个包
    let size = tokio::fs::metadata(&target).await.map(|m| m.len()).unwrap_or(0);
    if size < MIN_UPDATE_BYTES {
        let _ = tokio::fs::remove_file(&target).await;
        bail!("更新包不完整（只有 {size} 字节），请重试或手动下载：{url}");
    }
    if let Some(expected) = sha256.map(str::trim).filter(|value| !value.is_empty()) {
        if !sha256_matches(&target, expected)? {
            let _ = tokio::fs::remove_file(&target).await;
            bail!("更新包校验失败（SHA256 不匹配），请重试或手动下载：{url}");
        }
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsdelivr_manifest_falls_back_to_raw() {
        let list = manifest_candidates("https://cdn.jsdelivr.net/gh/dawo4/DOCL@main/update.json");
        assert_eq!(
            list[1],
            "https://raw.githubusercontent.com/dawo4/DOCL/main/update.json"
        );
    }

    #[test]
    fn raw_manifest_falls_back_to_jsdelivr_and_proxy() {
        let list = manifest_candidates("https://raw.githubusercontent.com/dawo4/DOCL/main/update.json");
        assert!(list
            .iter()
            .any(|item| item == "https://cdn.jsdelivr.net/gh/dawo4/DOCL@main/update.json"));
        assert!(list.iter().any(|item| item.starts_with("https://gh-proxy.com/")));
    }

    #[test]
    fn release_download_gets_proxy_candidates() {
        let url =
            "https://github.com/dawo4/DOCL/releases/download/v1.6.7/DOCL_1.6.7_x64-setup.exe";
        let list = download_candidates(url);
        assert_eq!(list[0], url);
        assert!(list[1].starts_with("https://gh-proxy.com/https://github.com/"));
    }

    #[test]
    fn non_github_download_stays_single() {
        let url = "https://example.com/docl-setup.exe";
        assert_eq!(download_candidates(url), vec![url.to_string()]);
    }

    #[test]
    fn rejects_plain_http_update_source() {
        assert!(validate_url("http://example.com/update.json").is_err());
        assert!(validate_url("https://example.com/update.json").is_ok());
        assert!(validate_url("http://127.0.0.1:8080/update.json").is_ok());
        assert!(validate_url("http://localhost:8080/update.json").is_ok());
        assert!(validate_url("").is_err());
    }

    #[test]
    fn parses_manifest_hashes() {
        let manifest: Manifest = serde_json::from_str(
            r#"{
              "version": "1.8.3",
              "url": "https://example.com/DOCL_1.8.3_x64-setup.exe",
              "sha256": "abc123",
              "portable_url": "https://example.com/DOCL_1.8.3_portable.zip",
              "portable_sha256": "def456",
              "notes": "notes"
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.sha256, "abc123");
        assert_eq!(manifest.portable_sha256, "def456");
    }

    #[test]
    fn installer_uses_passive_update_and_relaunch_flags() {
        let command = installer_command(Path::new("DOCL_1.8.3_x64-setup.exe"));
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(args, vec!["/P", "/UPDATE", "/R"]);
    }

    #[test]
    fn verifies_sha256_and_reuses_complete_download() {
        let dir = std::env::temp_dir().join(format!(
            "docl-update-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("update.exe");
        let body = vec![7u8; MIN_UPDATE_BYTES as usize + 1];
        std::fs::write(&path, &body).unwrap();
        let expected = sha256_file(&path).unwrap();
        assert!(existing_download_ok(&path, Some(&expected)));
        assert!(!existing_download_ok(&path, Some("0000")));
        assert!(existing_download_ok(&path, None));
        assert!(verify_optional_sha256(&path, Some(&expected), "安装包").is_ok());
        assert!(verify_optional_sha256(&path, Some("0000"), "安装包").is_err());
        assert!(verify_optional_sha256(&path, None, "安装包").is_ok());

        let small = dir.join("small.exe");
        std::fs::write(&small, b"tiny").unwrap();
        assert!(!existing_download_ok(&small, None));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 安装版更新参数：/P 被动模式只显示进度条（跳过欢迎、目录、完成等向导页），
/// /UPDATE 跳过卸载旧版本询问与 WebView2 安装并保留快捷方式，/R 安装完自动重启。
fn installer_command(path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(path);
    command.args(["/P", "/UPDATE", "/R"]);
    command
}

/// 启动安装包（被动模式 + 更新模式 + 自动重启），随后关闭启动器让安装程序接管。
pub fn install(app: &AppHandle, path: &str, sha256: Option<&str>) -> Result<()> {
    let target = PathBuf::from(path);
    if !target.is_file() {
        bail!("安装包不存在：{path}");
    }
    verify_optional_sha256(&target, sha256, "安装包")?;
    installer_command(&target)
        .spawn()
        .context("启动安装程序失败")?;
    app.exit(0);
    Ok(())
}

/// 便携版原地更新：解压更新包、替换自身、重启。
/// 运行中的 exe 允许改名不允许删除，因此先备份为 .old 再落新文件，
/// 落新失败立即回滚；.old 由新进程启动时清理。
pub fn portable_install(app: &AppHandle, zip_path: &str, sha256: Option<&str>) -> Result<()> {
    if !crate::config::is_portable() {
        bail!("仅便携版支持原地更新");
    }
    let zip = PathBuf::from(zip_path);
    if !zip.is_file() {
        bail!("更新包不存在：{zip_path}");
    }
    verify_optional_sha256(&zip, sha256, "更新包")?;
    let current = std::env::current_exe().context("无法定位当前程序")?;
    let backup = current.with_extension("exe.old");
    let zip_file =
        std::fs::File::open(&zip).with_context(|| format!("无法读取更新包：{zip_path}"))?;
    let mut archive = zip::ZipArchive::new(zip_file).context("更新包格式不正确")?;

    // 解压到临时目录，确认包内有新的 DOCL.exe 再动当前程序
    let stage_dir = crate::config::data_dir().join("updates").join("pending");
    let _ = std::fs::remove_dir_all(&stage_dir);
    std::fs::create_dir_all(&stage_dir)?;
    archive.extract(&stage_dir).context("解压更新包失败")?;
    let staged = stage_dir.join("DOCL.exe");
    if !staged.is_file() {
        let _ = std::fs::remove_dir_all(&stage_dir);
        bail!("更新包里没有找到 DOCL.exe");
    }

    std::fs::rename(&current, &backup).context("备份当前程序失败")?;
    if let Err(err) = std::fs::copy(&staged, &current) {
        let _ = std::fs::rename(&backup, &current);
        let _ = std::fs::remove_dir_all(&stage_dir);
        bail!("替换程序失败：{err}");
    }
    let _ = std::fs::remove_dir_all(&stage_dir);

    std::process::Command::new(&current)
        .spawn()
        .context("重启失败")?;
    app.exit(0);
    Ok(())
}
