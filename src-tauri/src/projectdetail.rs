//! 模组 / 整合包详情页的统一数据模型、磁盘缓存与来源分发。
//!
//! 各来源的原始接口差异较大（Modrinth Markdown、CurseForge HTML、FTB Markdown），
//! 这里统一成前端可直接渲染的 `ProjectDetail`，并做 6 小时缓存；请求失败时回退旧缓存。

use crate::config;
use anyhow::{anyhow, bail, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_TTL_SECS: u64 = 6 * 3600;

/// 把显式 `null` 反序列化为类型默认值，配合 `#[serde(default)]` 同时兼容
/// 字段缺失和字段为 `null` 两种情况（Modrinth / CurseForge 接口实测会返回 null）。
pub(crate) fn null_to_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectAuthor {
    pub name: String,
    pub role: String,
    pub avatar_url: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GalleryImage {
    pub url: String,
    pub thumbnail: String,
    pub title: String,
    pub description: String,
    pub featured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DetailVersion {
    pub id: String,
    pub name: String,
    pub version_number: String,
    pub date: String,
    /// 1 = 正式版，2 = 测试版，3 = Alpha
    pub release_type: i32,
    pub downloads: Option<u64>,
    pub game_versions: Vec<String>,
    pub loaders: Vec<String>,
    pub changelog: String,
    /// "markdown" | "html" | "text"
    pub changelog_format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectDetail {
    pub source: String,
    pub id: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    /// "markdown" | "html" | "text"
    pub body_format: String,
    pub icon_url: String,
    pub website_url: String,
    pub published: String,
    pub updated: String,
    pub downloads: u64,
    pub followers: u64,
    pub license: String,
    pub license_url: String,
    pub loaders: Vec<String>,
    pub game_versions: Vec<String>,
    pub categories: Vec<String>,
    pub authors: Vec<ProjectAuthor>,
    pub links: Vec<ProjectLink>,
    pub gallery: Vec<GalleryImage>,
    pub versions: Vec<DetailVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectBody {
    pub body: String,
    pub format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEnvelope<T> {
    cached_at: u64,
    data: T,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// 缓存文件名只允许字母、数字、`-`、`_`，拒绝路径穿越。
pub fn sanitize_id(raw: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty() {
        bail!("资源 ID 不能为空");
    }
    if value.len() > 100 {
        bail!("资源 ID 过长");
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        bail!("资源 ID 包含非法字符");
    }
    Ok(value.to_string())
}

fn cache_dir() -> PathBuf {
    config::data_dir().join("cache").join("details")
}

fn cache_file_name(source: &str, id: &str) -> String {
    format!("{source}-{id}.json")
}

fn detail_cache_path(source: &str, id: &str) -> PathBuf {
    cache_dir().join(cache_file_name(source, id))
}

fn description_cache_path(id: &str) -> PathBuf {
    cache_dir().join(format!("cfdesc-{id}.json"))
}

fn read_cached<T: DeserializeOwned>(path: &Path) -> Option<CacheEnvelope<T>> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_cached<T: Serialize>(path: &Path, data: &T) {
    #[derive(Serialize)]
    struct Ref<'a, T: Serialize> {
        cached_at: u64,
        data: &'a T,
    }
    let envelope = Ref {
        cached_at: now_unix(),
        data,
    };
    if let Ok(bytes) = serde_json::to_vec(&envelope) {
        let _ = config::write_atomic(path, &bytes);
    }
}

fn is_fresh<T>(envelope: &CacheEnvelope<T>) -> bool {
    now_unix().saturating_sub(envelope.cached_at) < CACHE_TTL_SECS
}

/// 获取统一的项目详情。命中未过期缓存时直接返回；请求失败时回退旧缓存。
pub async fn detail(client: &reqwest::Client, source: &str, id: &str) -> Result<ProjectDetail> {
    let source = source.trim().to_ascii_lowercase();
    let id = sanitize_id(id)?;
    let path = detail_cache_path(&source, &id);
    if let Some(cached) = read_cached::<ProjectDetail>(&path) {
        if is_fresh(&cached) {
            return Ok(cached.data);
        }
    }
    let fetched = match source.as_str() {
        "modrinth" => crate::modrinth::project_detail(client, &id).await,
        "curseforge" => {
            let mod_id: i64 = id
                .parse()
                .map_err(|_| anyhow!("无效的 CurseForge 项目 ID"))?;
            crate::curseforge::project_detail(client, mod_id).await
        }
        "ftb" => crate::ftb::project_detail(client, &id).await,
        "bbsmc" => crate::bbsmc::project_detail(client, &id).await,
        "xyebbs" => crate::xyebbs::project_detail(client, &id).await,
        other => bail!("暂不支持的资源来源：{other}"),
    };
    match fetched {
        Ok(detail) => {
            write_cached(&path, &detail);
            Ok(detail)
        }
        Err(error) => {
            if let Some(cached) = read_cached::<ProjectDetail>(&path) {
                Ok(cached.data)
            } else {
                Err(error)
            }
        }
    }
}

/// 获取单独补充的简介正文（目前只对 CurseForge 生效，走公开的 cfwidget 接口）。
pub async fn description(
    client: &reqwest::Client,
    source: &str,
    id: &str,
) -> Result<ProjectBody> {
    let source = source.trim().to_ascii_lowercase();
    let id = sanitize_id(id)?;
    if source != "curseforge" {
        return Ok(ProjectBody {
            body: String::new(),
            format: "text".into(),
        });
    }
    let path = description_cache_path(&id);
    if let Some(cached) = read_cached::<ProjectBody>(&path) {
        if is_fresh(&cached) {
            return Ok(cached.data);
        }
    }
    let mod_id: i64 = id
        .parse()
        .map_err(|_| anyhow!("无效的 CurseForge 项目 ID"))?;
    match crate::curseforge::fetch_description(client, mod_id).await {
        Ok(body) => {
            write_cached(&path, &body);
            Ok(body)
        }
        Err(error) => {
            if let Some(cached) = read_cached::<ProjectBody>(&path) {
                Ok(cached.data)
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_cache_ids() {
        assert_eq!(sanitize_id("  AANobbMI  ").unwrap(), "AANobbMI");
        assert_eq!(sanitize_id("126").unwrap(), "126");
        assert_eq!(sanitize_id("my-pack_1").unwrap(), "my-pack_1");
        assert!(sanitize_id("").is_err());
        assert!(sanitize_id("../config").is_err());
        assert!(sanitize_id("a/b").is_err());
        assert!(sanitize_id("a\\b").is_err());
        assert!(sanitize_id("a.b").is_err());
        assert!(sanitize_id(&"a".repeat(101)).is_err());
    }

    #[test]
    fn builds_safe_cache_file_names() {
        assert_eq!(cache_file_name("modrinth", "AANobbMI"), "modrinth-AANobbMI.json");
        assert_eq!(cache_file_name("curseforge", "238222"), "curseforge-238222.json");
        assert_eq!(cache_file_name("ftb", "126"), "ftb-126.json");
    }

    #[test]
    fn writes_and_reads_detail_cache() {
        let dir = std::env::temp_dir().join(format!(
            "docl-detail-cache-{}",
            uuid::Uuid::new_v4()
        ));
        let path = dir.join("modrinth-ABC.json");
        let detail = ProjectDetail {
            source: "modrinth".into(),
            id: "ABC".into(),
            title: "Demo".into(),
            body: "# Demo".into(),
            body_format: "markdown".into(),
            ..Default::default()
        };
        write_cached(&path, &detail);
        let cached = read_cached::<ProjectDetail>(&path).expect("缓存应可读取");
        assert_eq!(cached.data.title, "Demo");
        assert_eq!(cached.data.body_format, "markdown");
        assert!(now_unix().saturating_sub(cached.cached_at) < 5);
        assert!(is_fresh(&cached));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 手动验收用：真实请求三个来源的详情接口（默认忽略，不参与常规测试）
    #[test]
    #[ignore]
    fn live_fetches_details_from_all_sources() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let client = crate::http::client();
        let modrinth = runtime
            .block_on(crate::modrinth::project_detail(&client, "AANobbMI"))
            .unwrap();
        assert!(!modrinth.body.trim().is_empty());
        assert!(!modrinth.versions.is_empty());
        assert!(!modrinth.gallery.is_empty());
        assert!(!modrinth.authors.is_empty());
        let ftb = runtime
            .block_on(crate::ftb::project_detail(&client, "126"))
            .unwrap();
        assert!(!ftb.body.trim().is_empty());
        assert!(!ftb.versions.is_empty());
        assert!(ftb.versions.iter().any(|item| !item.changelog.trim().is_empty()));
        let curseforge = runtime
            .block_on(crate::curseforge::project_detail(&client, 238222))
            .unwrap();
        assert!(!curseforge.gallery.is_empty());
        assert!(!curseforge.versions.is_empty());
        assert!(!curseforge.links.is_empty());
        let body = runtime
            .block_on(crate::curseforge::fetch_description(&client, 238222))
            .unwrap();
        assert!(!body.body.trim().is_empty());
    }
}
