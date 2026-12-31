//! BBSMC（bbsmc.net）资源接口客户端。
//!
//! BBSMC 公开 API 兼容 Modrinth v2（`https://api.bbsmc.net/v2/`），
//! 搜索 / 详情 / 版本字段与 Modrinth 基本一致；区别在于整合包很多版本只提供网盘链接
//! （`disk_only: true`，`files[].url` 为夸克等网盘地址），这类版本不能直接下载，
//! 需要前端显示「打开网盘」并整页跳转。

use crate::curseforge::{CfFileView, CfProject, CfSearchResult};
use crate::download;
use crate::projectdetail::{
    DetailVersion, GalleryImage, ProjectAuthor, ProjectDetail, ProjectLink,
};
use anyhow::{bail, Result};
use serde::Deserialize;

const BASE: &str = "https://api.bbsmc.net/v2";

async fn get_api<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
) -> Result<T> {
    let url = format!("{BASE}{path}");
    download::get_json::<T>(client, &url, false).await
}

fn project_type(kind: &str) -> Result<&'static str> {
    match kind {
        "mods" => Ok("mod"),
        "resourcepacks" => Ok("resourcepack"),
        "shaders" => Ok("shader"),
        "modpacks" => Ok("modpack"),
        // BBSMC 没有独立的数据包类型（搜索 datapack 会错误返回 mod），不提供该来源
        "datapacks" => bail!("BBSMC 暂不支持数据包"),
        "worlds" => Ok("map"),
        "languages" => Ok("language"),
        _ => bail!("该分类暂不支持 BBSMC：{kind}"),
    }
}

/// 站内页面路径：`https://bbsmc.net/<type>/<slug>`。
fn site_type(project_type: &str) -> &'static str {
    match project_type {
        "modpack" => "modpack",
        "mod" => "mod",
        "shader" => "shader",
        "resourcepack" => "resourcepack",
        "datapack" => "datapack",
        "map" => "map",
        "language" => "language",
        _ => "mod",
    }
}

fn loader_tag(loader: &str) -> Option<&'static str> {
    match loader {
        "fabric" => Some("fabric"),
        "quilt" => Some("quilt"),
        "forge" => Some("forge"),
        "neoforge" => Some("neoforge"),
        _ => None,
    }
}

/// facets 只接受字母数字、点、下划线与连字符。
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
        .collect()
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcSearchResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    hits: Vec<BbsmcHit>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    total_hits: u64,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcHit {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    slug: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    title: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    categories: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    downloads: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    author: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    icon_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_modified: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_type: String,
}

/// `real_type` 来自 `/v2/projects?ids=...` 的详情类型。
/// BBSMC 的搜索索引会把部分整合包标成 `mod`（例如「青冥三千界」），
/// 展示与过滤必须以项目详情的真实类型为准。
fn hit_to_project(hit: BbsmcHit, real_type: &str) -> CfProject {
    let page_type = if !real_type.trim().is_empty() {
        real_type.trim().to_string()
    } else if !hit.project_type.trim().is_empty() {
        hit.project_type.clone()
    } else {
        "mod".to_string()
    };
    let slug = hit.slug.clone();
    let website_url = format!("https://bbsmc.net/{}/{}", site_type(&page_type), slug);
    CfProject {
        source: "bbsmc".into(),
        id: hit.project_id,
        name: hit.title,
        slug,
        website_url,
        summary: hit.description,
        download_count: hit.downloads,
        class_id: 0,
        logo_url: hit.icon_url.unwrap_or_default(),
        author: hit.author,
        updated: hit.date_modified,
        categories: hit
            .categories
            .into_iter()
            .filter(|name| loader_tag(name).is_none())
            .collect(),
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcTag {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    header: String,
}

/// 拉取某资源类型下的分类标签，供类型筛选下拉使用。
/// 优先取 header 为「分类」的标签（Mod / 整合包 / 光影 / 资源包），
/// 地图没有「分类」分组时退回该类型的全部标签。
pub async fn categories(client: &reqwest::Client, kind: &str) -> Result<Vec<String>> {
    let tags: Vec<BbsmcTag> = get_api(client, "/tag/category").await?;
    let target = project_type(kind)?;
    let matching: Vec<&BbsmcTag> = tags
        .iter()
        .filter(|tag| tag.project_type == target)
        .collect();
    let primary: Vec<String> = matching
        .iter()
        .filter(|tag| tag.header == "分类" || tag.header.eq_ignore_ascii_case("categories"))
        .map(|tag| tag.name.clone())
        .collect();
    let mut names: Vec<String> = if primary.is_empty() {
        matching.iter().map(|tag| tag.name.clone()).collect()
    } else {
        primary
    };
    names.retain(|name| !name.trim().is_empty());
    names.sort();
    names.dedup();
    names.truncate(80);
    Ok(names)
}

pub async fn search(
    client: &reqwest::Client,
    kind: &str,
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    category: Option<&str>,
    index: u32,
    page_size: u32,
    sort_field: u32,
) -> Result<CfSearchResult> {
    let mut facets: Vec<String> = vec![format!(
        "[\"project_type:{}\"]",
        project_type(kind)?
    )];
    if let Some(version) = game_version.filter(|v| !v.is_empty()) {
        facets.push(format!("[\"versions:{}\"]", clean(version)));
    }
    if let Some(loader) = loader.and_then(loader_tag) {
        facets.push(format!("[\"categories:{loader}\"]"));
    }
    if let Some(category) = category.filter(|c| !c.is_empty()) {
        // BBSMC 分类标签本身是中文（冒险 / 魔法等），facets 允许非 ASCII 文本
        facets.push(format!("[\"categories:{}\"]", category.replace('"', "")));
    }

    let mut url = reqwest::Url::parse(&format!("{BASE}/search"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("query", query.trim())
            .append_pair("limit", &page_size.to_string())
            .append_pair("offset", &index.to_string())
            .append_pair(
                "index",
                if sort_field == 3 { "updated" } else { "downloads" },
            )
            .append_pair("facets", &format!("[{}]", facets.join(",")));
    }
    let path = url
        .as_str()
        .strip_prefix(BASE)
        .unwrap_or("/")
        .to_string();
    let response: BbsmcSearchResponse = get_api(client, &path).await?;
    let fallback = project_type(kind)?;
    // 搜索索引的 project_type 不可靠：整合包可能被标成 mod（反之亦然）。
    // 批量拉一次项目详情拿真实类型，再按当前分类过滤并生成正确的站内链接。
    let ids: Vec<String> = response
        .hits
        .iter()
        .map(|hit| hit.project_id.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();
    let real_types = real_project_types(client, &ids).await;
    let items = response
        .hits
        .into_iter()
        .filter_map(|hit| {
            let real_type = real_types
                .get(&hit.project_id)
                .map(String::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| hit.project_type.trim().to_string());
            if real_type != fallback {
                return None;
            }
            Some(hit_to_project(hit, &real_type))
        })
        .collect();
    Ok(CfSearchResult {
        items,
        total: response.total_hits,
    })
}

/// 批量读取项目的真实类型（`/v2/projects?ids=[...]`，每批 10 个）。
/// 查询失败时返回空表，调用方会退回搜索索引里的类型。
async fn real_project_types(
    client: &reqwest::Client,
    ids: &[String],
) -> std::collections::HashMap<String, String> {
    let mut types = std::collections::HashMap::new();
    for chunk in ids.chunks(10) {
        let Ok(encoded) = serde_json::to_string(chunk) else {
            continue;
        };
        let Ok(mut url) = reqwest::Url::parse(&format!("{BASE}/projects")) else {
            continue;
        };
        url.query_pairs_mut().append_pair("ids", &encoded);
        let path = url
            .as_str()
            .strip_prefix(BASE)
            .unwrap_or("/")
            .to_string();
        let Ok(projects) = get_api::<Vec<BbsmcProject>>(client, &path).await else {
            continue;
        };
        for project in projects {
            let project_type = project.project_type.trim();
            if !project.id.trim().is_empty() && !project_type.is_empty() {
                types.insert(project.id, project_type.to_string());
            }
        }
    }
    types
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcHashes {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    sha1: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcFile {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    filename: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    size: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    primary: bool,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    hashes: BbsmcHashes,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcDiskUrl {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    platform: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    display: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcDependency {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    dependency_type: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcVersion {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    version_number: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    version_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_published: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    downloads: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    changelog: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    game_versions: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    loaders: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    dependencies: Vec<BbsmcDependency>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    files: Vec<BbsmcFile>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    disk_urls: Vec<BbsmcDiskUrl>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    disk_only: bool,
}

/// 根据链接域名识别外部平台；不是已知平台时返回 None。
fn known_platform(url: &str) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    if lower.contains("pan.quark.cn") {
        Some("quark")
    } else if lower.contains("pan.baidu.com") || lower.contains("yun.baidu.com") {
        Some("baidu")
    } else if lower.contains("123pan.com")
        || lower.contains("123684.com")
        || lower.contains("123865.com")
    {
        Some("pan123")
    } else if lower.contains("lanzou") {
        Some("lanzou")
    } else if lower.contains("pan.xunlei.com") {
        Some("xunlei")
    } else if lower.contains("cloud.189.cn") {
        Some("tianyi")
    } else if lower.contains("curseforge.com") || lower.contains("forgecdn.net") {
        Some("curseforge")
    } else if lower.contains("modrinth.com") {
        Some("modrinth")
    } else if lower.contains("github.com") || lower.contains("githubusercontent.com") {
        Some("github")
    } else {
        None
    }
}

fn platform_from_hint(hint: &str) -> Option<String> {
    let value = hint.trim().to_ascii_lowercase();
    if value.is_empty() {
        return None;
    }
    let mapped = match value.as_str() {
        "quark" => "quark",
        "baidu" | "baidu_pan" | "baidupan" => "baidu",
        "pan123" | "123pan" => "pan123",
        "lanzou" | "lan_zou" | "lanzouyun" => "lanzou",
        "xunlei" | "xun_lei" => "xunlei",
        "tianyi" => "tianyi",
        "curseforge" | "cf" => "curseforge",
        "modrinth" | "mr" => "modrinth",
        "github" => "github",
        "direct" => "direct",
        other => other,
    };
    Some(mapped.to_string())
}

/// 统一外部平台标识：优先按 URL 域名识别，其次用接口给的 platform 提示。
fn normalize_platform(hint: &str, url: &str, external: bool) -> Option<String> {
    if let Some(platform) = known_platform(url) {
        return Some(platform.to_string());
    }
    if let Some(platform) = platform_from_hint(hint) {
        return Some(platform);
    }
    if external && url.starts_with("http") {
        return Some("other".to_string());
    }
    None
}

fn platform_label(platform: Option<&str>) -> &'static str {
    match platform.unwrap_or("").to_ascii_lowercase().as_str() {
        "quark" => "夸克网盘",
        "baidu" => "百度网盘",
        "pan123" => "123 云盘",
        "lanzou" => "蓝奏云",
        "xunlei" => "迅雷网盘",
        "tianyi" => "天翼云盘",
        "curseforge" => "CurseForge",
        "modrinth" => "Modrinth",
        "github" => "GitHub",
        "direct" => "直接下载",
        _ => "外部链接",
    }
}

fn version_view(version: BbsmcVersion) -> Option<CfFileView> {
    let file = version
        .files
        .iter()
        .find(|file| file.primary && !file.url.trim().is_empty())
        .or_else(|| version.files.iter().find(|file| !file.url.trim().is_empty()));
    let disk = version
        .disk_urls
        .iter()
        .find(|item| !item.url.trim().is_empty());
    let direct_url = file
        .map(|item| item.url.trim().to_string())
        .filter(|value| !value.is_empty());
    let from_disk = direct_url.is_none();
    let url = direct_url
        .or_else(|| disk.map(|item| item.url.trim().to_string()))?;
    // 只有真正采用网盘链接时才参考网盘的平台提示；版本同时带直链与网盘备份时，
    // 不能因为备份的提示或直链域名（GitHub / CurseForge）把直链误判成网盘外链
    let hint = if from_disk {
        disk.map(|item| item.platform.as_str()).unwrap_or("")
    } else {
        ""
    };
    let platform = normalize_platform(hint, &url, version.disk_only || from_disk);
    let netdisk = matches!(
        platform.as_deref(),
        Some("quark" | "baidu" | "pan123" | "lanzou" | "xunlei" | "tianyi")
    );
    let disk_only = version.disk_only || from_disk || netdisk;
    let name = if version.name.trim().is_empty() {
        version.version_number.clone()
    } else {
        version.name.clone()
    };
    let file_name = file
        .map(|item| item.filename.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if disk_only {
                format!("{name}（{}）", platform_label(platform.as_deref()))
            } else {
                name.clone()
            }
        });
    Some(CfFileView {
        id: version.id,
        name,
        file_name,
        file_date: version.date_published,
        size: file.map(|item| item.size).unwrap_or(0),
        download_url: Some(url.clone()),
        game_versions: version.game_versions,
        loaders: version.loaders,
        release_type: match version.version_type.as_str() {
            "release" => 1,
            "beta" => 2,
            "alpha" => 3,
            _ => 1,
        },
        is_server_pack: false,
        server_pack_file_id: None,
        dependencies: version
            .dependencies
            .into_iter()
            .filter(|dep| dep.dependency_type == "required")
            .filter_map(|dep| dep.project_id)
            .collect(),
        disk_only,
        disk_platform: platform,
        disk_url: disk_only.then_some(url),
        disk_display: disk.map(|item| item.display.clone()),
        needs_link: false,
        links: Vec::new(),
    })
}

pub async fn files(
    client: &reqwest::Client,
    project_id: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Result<Vec<CfFileView>> {
    let mut url = reqwest::Url::parse(&format!("{BASE}/project/{project_id}/version"))?;
    {
        let mut pairs = url.query_pairs_mut();
        if let Some(version) = game_version.filter(|v| !v.is_empty()) {
            pairs.append_pair("game_versions", &format!("[\"{}\"]", clean(version)));
        }
        if let Some(loader) = loader.and_then(loader_tag) {
            pairs.append_pair("loaders", &format!("[\"{loader}\"]"));
        }
    }
    let path = url
        .as_str()
        .strip_prefix(BASE)
        .unwrap_or("/")
        .to_string();
    let versions: Vec<BbsmcVersion> = get_api(client, &path).await?;
    let mut files: Vec<CfFileView> = versions.into_iter().filter_map(version_view).collect();
    files.sort_by(|a, b| b.file_date.cmp(&a.file_date));
    files.truncate(25);
    Ok(files)
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcLicense {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcGalleryItem {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    raw_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    featured: bool,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    title: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcProject {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    title: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    slug: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    body: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    published: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    updated: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    downloads: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    followers: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_modified: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    categories: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    loaders: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    game_versions: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    icon_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    issues_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    source_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    wiki_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    discord_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    gallery: Vec<BbsmcGalleryItem>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    license: Option<BbsmcLicense>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    team: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcTeamUser {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    username: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BbsmcTeamMember {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    role: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    user: BbsmcTeamUser,
}

fn usable_link(url: Option<&str>) -> Option<String> {
    let value = url?.trim();
    if value.starts_with("https://") || value.starts_with("http://") {
        Some(value.to_string())
    } else {
        None
    }
}

fn version_release_type(kind: &str) -> i32 {
    match kind {
        "release" => 1,
        "beta" => 2,
        "alpha" => 3,
        _ => 1,
    }
}

fn detail_from_raw(
    project: BbsmcProject,
    versions: Vec<BbsmcVersion>,
    members: Vec<BbsmcTeamMember>,
) -> ProjectDetail {
    let page_type = if project.project_type.is_empty() {
        "mod".to_string()
    } else {
        project.project_type.clone()
    };
    let website = format!("https://bbsmc.net/{}/{}", site_type(&page_type), project.slug);
    let mut links = Vec::new();
    for (label, url) in [
        ("源码仓库", project.source_url.as_deref()),
        ("问题反馈", project.issues_url.as_deref()),
        ("Wiki", project.wiki_url.as_deref()),
        ("Discord", project.discord_url.as_deref()),
    ] {
        if let Some(url) = usable_link(url) {
            links.push(ProjectLink {
                label: label.to_string(),
                url,
            });
        }
    }
    let authors = members
        .into_iter()
        .filter(|member| !member.user.username.trim().is_empty())
        .map(|member| {
            let name = member.user.username.trim().to_string();
            ProjectAuthor {
                url: format!("https://bbsmc.net/user/{name}"),
                name,
                role: member.role.trim().to_string(),
                avatar_url: member.user.avatar_url.unwrap_or_default(),
            }
        })
        .collect();
    let gallery = project
        .gallery
        .into_iter()
        .filter_map(|item| {
            let url = if item.raw_url.trim().is_empty() {
                item.url.trim().to_string()
            } else {
                item.raw_url.trim().to_string()
            };
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return None;
            }
            let thumbnail = if item.url.trim().is_empty() {
                url.clone()
            } else {
                item.url.trim().to_string()
            };
            Some(GalleryImage {
                url,
                thumbnail,
                title: item.title,
                description: item.description,
                featured: item.featured,
            })
        })
        .collect();
    let detail_versions = versions
        .into_iter()
        .map(|version| DetailVersion {
            id: version.id,
            name: if version.name.trim().is_empty() {
                version.version_number.clone()
            } else {
                version.name
            },
            version_number: version.version_number,
            date: version.date_published,
            release_type: version_release_type(&version.version_type),
            downloads: (version.downloads > 0).then_some(version.downloads),
            game_versions: version.game_versions,
            loaders: version.loaders,
            changelog_format: if version.changelog.trim().is_empty() {
                "text".into()
            } else {
                "markdown".into()
            },
            changelog: version.changelog,
        })
        .collect();
    let license = project.license.unwrap_or_default();
    let license_name = if license.name.trim().is_empty() {
        license.id.trim().to_string()
    } else {
        license.name.trim().to_string()
    };
    ProjectDetail {
        source: "bbsmc".into(),
        id: project.id,
        title: project.title,
        summary: project.description,
        body_format: "markdown".into(),
        body: project.body,
        icon_url: project.icon_url.unwrap_or_default(),
        website_url: website,
        published: project.published,
        updated: if project.updated.trim().is_empty() {
            project.date_modified
        } else {
            project.updated
        },
        downloads: project.downloads,
        followers: project.followers,
        license: license_name,
        license_url: license.url,
        loaders: project.loaders,
        game_versions: project.game_versions,
        categories: project
            .categories
            .into_iter()
            .filter(|name| loader_tag(name).is_none())
            .collect(),
        authors,
        links,
        gallery,
        versions: detail_versions,
    }
}

/// 获取 BBSMC 项目详情：正文 Markdown、图库、作者与最近 30 个版本。
pub async fn project_detail(client: &reqwest::Client, project_id: &str) -> Result<ProjectDetail> {
    let id = project_id.trim();
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        bail!("无效的 BBSMC 项目 ID");
    }
    let project: BbsmcProject = get_api(client, &format!("/project/{id}")).await?;
    let versions_path = format!("/project/{id}/version?limit=30");
    let members_path = if project.team.trim().is_empty() {
        String::new()
    } else {
        format!("/team/{}/members", project.team.trim())
    };
    let (versions, members) = tokio::join!(
        async {
            get_api::<Vec<BbsmcVersion>>(client, &versions_path)
                .await
                .unwrap_or_default()
        },
        async {
            if members_path.is_empty() {
                Vec::new()
            } else {
                get_api::<Vec<BbsmcTeamMember>>(client, &members_path)
                    .await
                    .unwrap_or_default()
            }
        }
    );
    Ok(detail_from_raw(project, versions, members))
}

/// 按项目 ID 批量取前置项目信息。
pub async fn projects(client: &reqwest::Client, ids: &[String]) -> Result<Vec<CfProject>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<&String> = ids.iter().take(10).collect();
    let encoded = serde_json::to_string(&list)?;
    let mut url = reqwest::Url::parse(&format!("{BASE}/projects"))?;
    url.query_pairs_mut().append_pair("ids", &encoded);
    let path = url
        .as_str()
        .strip_prefix(BASE)
        .unwrap_or("/")
        .to_string();
    let projects: Vec<BbsmcProject> = get_api(client, &path).await?;
    Ok(projects
        .into_iter()
        .map(|project| {
            let page_type = if project.project_type.is_empty() {
                "mod".to_string()
            } else {
                project.project_type.clone()
            };
            let slug = project.slug.clone();
            let website_url = format!("https://bbsmc.net/{}/{}", site_type(&page_type), slug);
            CfProject {
                source: "bbsmc".into(),
                id: project.id,
                name: project.title,
                slug,
                website_url,
                summary: project.description,
                download_count: project.downloads,
                class_id: 0,
                logo_url: project.icon_url.unwrap_or_default(),
                author: String::new(),
                updated: if project.updated.trim().is_empty() {
                    project.date_modified
                } else {
                    project.updated
                },
                categories: project
                    .categories
                    .into_iter()
                    .filter(|name| loader_tag(name).is_none())
                    .collect(),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{hit_to_project, version_view, BbsmcDiskUrl, BbsmcFile, BbsmcHit, BbsmcVersion};

    #[test]
    fn maps_search_hit_to_bbsmc_project() {
        let project = hit_to_project(
            BbsmcHit {
                project_id: "IwY0MZn5".into(),
                slug: "wss".into(),
                title: "奇妙商店物语".into(),
                description: "模拟经营".into(),
                categories: vec!["neoforge".into(), "任务".into()],
                downloads: 61_690,
                author: "merlin204".into(),
                icon_url: Some("https://cdn.bbsmc.net/icon.png".into()),
                date_modified: "2026-12-27T21:27:51Z".into(),
                project_type: "modpack".into(),
            },
            "modpack",
        );
        assert_eq!(project.source, "bbsmc");
        assert_eq!(project.website_url, "https://bbsmc.net/modpack/wss");
        assert_eq!(project.categories, vec!["任务"]);
        assert_eq!(project.download_count, 61_690);
    }

    #[test]
    fn real_project_type_overrides_misclassified_search_hit() {
        let project = hit_to_project(
            BbsmcHit {
                project_id: "NlK33ZGi".into(),
                slug: "azure-realms".into(),
                title: "青冥三千界·Azure Realms".into(),
                project_type: "mod".into(),
                ..Default::default()
            },
            "modpack",
        );
        assert_eq!(project.website_url, "https://bbsmc.net/modpack/azure-realms");
        assert_eq!(project.source, "bbsmc");
    }

    #[test]
    fn distinguishes_direct_and_netdisk_versions() {
        let direct = version_view(BbsmcVersion {
            id: "v1".into(),
            name: "2.0.0".into(),
            version_number: "2.0.0".into(),
            version_type: "release".into(),
            date_published: "2026-12-01".into(),
            files: vec![BbsmcFile {
                url: "https://cdn.bbsmc.net/bbsmc/data/x/versions/y/pack.zip".into(),
                filename: "pack.zip".into(),
                size: 1024,
                primary: true,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        assert!(!direct.disk_only);
        assert!(direct.disk_url.is_none());
        assert_eq!(direct.file_name, "pack.zip");

        let disk = version_view(BbsmcVersion {
            id: "v2".into(),
            name: "2.0.2".into(),
            version_number: "2.0.2".into(),
            version_type: "release".into(),
            date_published: "2026-12-27".into(),
            disk_only: true,
            files: vec![BbsmcFile {
                url: "https://pan.quark.cn/s/abc".into(),
                ..Default::default()
            }],
            disk_urls: vec![BbsmcDiskUrl {
                platform: "quark".into(),
                url: "https://pan.quark.cn/s/abc".into(),
                display: "qrcode".into(),
            }],
            ..Default::default()
        })
        .unwrap();
        assert!(disk.disk_only);
        assert_eq!(disk.disk_platform.as_deref(), Some("quark"));
        assert_eq!(disk.disk_url.as_deref(), Some("https://pan.quark.cn/s/abc"));
        assert!(disk.file_name.contains("网盘"));

        // 外部链接是 CurseForge / GitHub 时要按真实平台显示，不能一律写成网盘
        let curseforge = version_view(BbsmcVersion {
            id: "v3".into(),
            name: "1.0.0".into(),
            version_number: "1.0.0".into(),
            version_type: "release".into(),
            date_published: "2026-12-01".into(),
            disk_only: true,
            files: vec![BbsmcFile {
                url: "https://www.curseforge.com/minecraft/shaders/example".into(),
                ..Default::default()
            }],
            disk_urls: vec![BbsmcDiskUrl {
                platform: "curseforge".into(),
                url: "https://www.curseforge.com/minecraft/shaders/example".into(),
                display: "qrcode".into(),
            }],
            ..Default::default()
        })
        .unwrap();
        assert!(curseforge.disk_only);
        assert_eq!(curseforge.disk_platform.as_deref(), Some("curseforge"));
        assert!(curseforge.file_name.contains("CurseForge"));
        assert_eq!(curseforge.disk_display.as_deref(), Some("qrcode"));

        // 同时带直链与网盘备份时，仍按直链直接下载，不能被备份的平台提示判成网盘
        let mixed = version_view(BbsmcVersion {
            id: "v4".into(),
            name: "1.1.0".into(),
            version_number: "1.1.0".into(),
            version_type: "release".into(),
            date_published: "2026-12-02".into(),
            files: vec![BbsmcFile {
                url: "https://cdn.bbsmc.net/bbsmc/data/x/versions/y/pack.zip".into(),
                filename: "pack.zip".into(),
                size: 2048,
                primary: true,
                ..Default::default()
            }],
            disk_urls: vec![BbsmcDiskUrl {
                platform: "quark".into(),
                url: "https://pan.quark.cn/s/backup".into(),
                display: "qrcode".into(),
            }],
            ..Default::default()
        })
        .unwrap();
        assert!(!mixed.disk_only);
        assert!(mixed.disk_url.is_none());
        assert_eq!(mixed.file_name, "pack.zip");
    }
}
