use crate::config::Config;
use crate::download::{self, FileTask, ProgressState};
use crate::projectdetail::{
    DetailVersion, GalleryImage, ProjectAuthor, ProjectBody, ProjectDetail, ProjectLink,
};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tauri::AppHandle;

const BASE: &str = "https://api.curse.tools/v1/cf";
/// 备用 API 源（MCIM 国内镜像，PCL 也用它），海外代理被墙或拒绝时兜底
const MIRROR_BASE: &str = "https://mod.mcimirror.top/curseforge/v1";

/// 依次尝试两个 API 源，返回第一个成功的结果。
/// 默认镜像优先：curse.tools 在国内经常完全连不上（实测 HTTP 000，等满超时才失败）。
async fn get_json_api<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
    _prefer_mirror: bool,
) -> Result<T> {
    get_json_api_timeout(client, path, 12).await
}

/// 单源超时可调的版本：详情页两个请求并行时用更短的超时，尽快回退镜像。
async fn get_json_api_timeout<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
    per_source_secs: u64,
) -> Result<T> {
    // 设置页「CurseForge」下拉框优先于调用方传的老式布尔值
    let bases: [&str; 2] = if crate::sources::api_mirror_first(crate::sources::Category::CurseForge)
    {
        [MIRROR_BASE, BASE]
    } else {
        [BASE, MIRROR_BASE]
    };
    let mut last_error: Option<anyhow::Error> = None;
    for base in bases {
        let url = format!("{base}{path}");
        // 单个源最多等 per_source_secs 秒，避免被墙的源拖满整轮超时
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(per_source_secs),
            download::get_json::<T>(client, &url, false),
        )
        .await;
        match outcome {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) => {
                #[cfg(debug_assertions)]
                eprintln!("[curseforge] {base} 请求 {path} 失败: {err}");
                last_error = Some(err);
            }
            Err(_) => {
                #[cfg(debug_assertions)]
                eprintln!("[curseforge] {base} 请求 {path} 超时");
                last_error = Some(anyhow!("CurseForge 接口超时"));
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(last_error.unwrap_or_else(|| anyhow!("CurseForge 接口不可用")))
}

/// 把基于 BASE 拼好的完整 URL 转成相对路径，交给多源请求。
fn relative_path(full: &str) -> String {
    full.trim_start_matches(BASE).to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfLogo {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    thumbnail_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct CfAuthor {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct CfHash {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    value: String,
    /// 1 = SHA1，2 = MD5
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    algo: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfModule {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfFile {
    id: i64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    display_name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    file_name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    file_date: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    file_length: u64,
    /// 压缩包内的顶层条目（META-INF、shaders、pack.mcmeta 等），
    /// 项目大类缺失时用它判断该放进哪个目录
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    modules: Vec<CfModule>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    hashes: Option<Vec<CfHash>>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    download_url: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    game_versions: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    release_type: i32,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    download_count: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    changelog: Option<String>,
    /// 该文件本身是服务端整合包
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    is_server_pack: bool,
    /// 对应服务端包的文件 ID（客户端包指向配套服务端）
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    server_pack_file_id: Option<i64>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    dependencies: Vec<CfDependency>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfDependency {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    mod_id: i64,
    /// 3 = 必需前置，2 = 可选，1 = 内置
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    relation_type: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfCategory {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CfLinks {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    website_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    wiki_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    issues_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    source_url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CfScreenshot {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    title: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    thumbnail_url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

/// 项目详情里的 `latestFilesIndexes`，可以推导支持的游戏版本与加载器
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CfFileIndex {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    game_version: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    mod_loader: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfMod {
    id: i64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    slug: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    summary: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    download_count: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    class_id: i64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_created: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_modified: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    game_versions: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    categories: Vec<CfCategory>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    screenshots: Vec<CfScreenshot>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    latest_files_indexes: Vec<CfFileIndex>,
    logo: Option<CfLogo>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    authors: Vec<CfAuthor>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    links: Option<CfLinks>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfPagination {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    total_count: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct CfSearchResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    data: Vec<CfMod>,
    pagination: Option<CfPagination>,
}

#[derive(Debug, Clone, Deserialize)]
struct CfFilesResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    data: Vec<CfFile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CfProject {
    pub source: String,
    pub id: String,
    pub name: String,
    pub slug: String,
    /// 官方项目网页地址，前端「转到官网」按钮直接打开
    pub website_url: String,
    pub summary: String,
    pub download_count: u64,
    pub class_id: i64,
    pub logo_url: String,
    pub author: String,
    pub updated: String,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CfSearchResult {
    pub items: Vec<CfProject>,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct CfCategoryListResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    data: Vec<CfCategoryRaw>,
}

#[derive(Debug, Clone, Deserialize)]
struct CfCategoryRaw {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: i64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
}

/// CurseForge 分类（类型筛选下拉用）。
#[derive(Debug, Clone, Serialize)]
pub struct CfCategoryView {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ExternalLink {
    /// 平台标识：DIRECT / QUARK / BAIDU_PAN / PAN123 / LAN_ZOU / XUN_LEI / GITHUB / CF / MR / OTHER
    pub platform: String,
    pub url: String,
    pub info: String,
    /// URL / URL_QR_CODE / QR_CODE
    pub display: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CfFileView {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub file_date: String,
    pub size: u64,
    pub download_url: Option<String>,
    pub game_versions: Vec<String>,
    /// 适配的加载器（Modrinth 版本自带；CurseForge 接口不提供时为空）
    pub loaders: Vec<String>,
    pub release_type: i32,
    /// 该文件本身是服务端整合包
    pub is_server_pack: bool,
    /// 对应服务端包的文件 ID，可据此一键下载服务端
    pub server_pack_file_id: Option<String>,
    /// 必需前置的项目 ID，供界面显示「N 项前置」
    pub dependencies: Vec<String>,
    /// 版本只提供网盘等外部链接（例如 BBSMC 的 disk_only 整合包）
    pub disk_only: bool,
    /// 网盘平台标识（quark / baidu / pan123 / lanzou / xunlei）
    pub disk_platform: Option<String>,
    /// 网盘跳转地址
    pub disk_url: Option<String>,
    /// 外部链接展示方式（BBSMC 的 disk_urls[].display，例如 qrcode）
    pub disk_display: Option<String>,
    /// 站内文件需要点击下载时再向后端申请临时地址（XyeBBS）
    pub needs_link: bool,
    /// 版本附带的外部下载链接（XyeBBS links）
    pub links: Vec<ExternalLink>,
}

fn loader_id(loader: &str) -> Option<&'static str> {
    match loader {
        "forge" => Some("1"),
        "fabric" => Some("4"),
        "quilt" => Some("5"),
        "neoforge" => Some("6"),
        _ => None,
    }
}

/// 按项目 slug 精确查项目；CF 搜索接口支持 `slug` 参数，比全文搜索可靠。
pub async fn project_by_slug(
    client: &reqwest::Client,
    class_id: i64,
    slug: &str,
) -> Result<Option<CfProject>> {
    let slug = slug.trim();
    if slug.is_empty() {
        return Ok(None);
    }
    let mut url = reqwest::Url::parse(&format!("{BASE}/mods/search"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("gameId", "432")
            .append_pair("classId", &class_id.to_string())
            .append_pair("slug", slug)
            .append_pair("pageSize", "10");
    }
    let response: CfSearchResponse =
        get_json_api(client, &relative_path(url.as_str()), true).await?;
    Ok(response
        .data
        .into_iter()
        .map(to_project)
        .find(|item| item.slug.eq_ignore_ascii_case(slug)))
}

pub async fn search(
    client: &reqwest::Client,
    class_id: i64,
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    category_id: Option<i64>,
    index: u32,
    page_size: u32,
    sort_field: u32,
) -> Result<CfSearchResult> {    let mut url = reqwest::Url::parse(&format!("{BASE}/mods/search"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("gameId", "432")
            .append_pair("classId", &class_id.to_string())
            .append_pair("index", &index.to_string())
            .append_pair("pageSize", &page_size.to_string())
            .append_pair("sortField", &sort_field.to_string())
            .append_pair("sortOrder", "desc");
        if !query.trim().is_empty() {
            pairs.append_pair("searchFilter", query.trim());
        }
        if let Some(version) = game_version {
            if !version.is_empty() {
                pairs.append_pair("gameVersion", version);
            }
        }
        if let Some(loader) = loader.and_then(loader_id) {
            pairs.append_pair("modLoaderType", loader);
        }
        if let Some(category_id) = category_id {
            pairs.append_pair("categoryId", &category_id.to_string());
        }
    }

    let response: CfSearchResponse =
        get_json_api(client, &relative_path(url.as_str()), true).await?;
    let items = response.data.into_iter().map(to_project).collect();
    Ok(CfSearchResult {
        items,
        total: response
            .pagination
            .map(|p| p.total_count)
            .unwrap_or(0),
    })
}

fn to_project(project: CfMod) -> CfProject {    let links = project.links.unwrap_or_default();
    // CF 模组的网页路径是 mc-mods，mods 路径会 404；其余分类由 websiteUrl 官方地址兜底
    let website_url = if links.website_url.is_empty() {
        format!("https://www.curseforge.com/minecraft/mc-mods/{}", project.slug)
    } else {
        links.website_url
    };
    CfProject {
        source: "curseforge".into(),
        id: project.id.to_string(),
        name: project.name,
        slug: project.slug,
        website_url,
        summary: project.summary,
        download_count: project.download_count,
        class_id: project.class_id,
        logo_url: project
            .logo
            .map(|logo| {
                if logo.thumbnail_url.is_empty() {
                    logo.url
                } else {
                    logo.thumbnail_url
                }
            })
            .unwrap_or_default(),
        author: project
            .authors
            .first()
            .map(|author| author.name.clone())
            .unwrap_or_default(),
        updated: project.date_modified,
        categories: project
            .categories
            .into_iter()
            .map(|category| category.name)
            .filter(|name| !name.is_empty())
            .collect(),
    }
}

/// 按项目 ID 取详情，用于下载页展示前置资源。
pub async fn projects(client: &reqwest::Client, ids: &[i64]) -> Vec<CfProject> {
    #[derive(Deserialize)]
    struct CfModResponse {
        data: CfMod,
    }
    let mut result = Vec::new();
    for id in ids.iter().take(10) {
        let path = format!("/mods/{id}");
        if let Ok(response) = get_json_api::<CfModResponse>(client, &path, true).await {
            result.push(to_project(response.data));
        }
    }
    result
}

/// POST 版多源请求：批量项目接口只支持 POST。
async fn post_json_api<T: serde::de::DeserializeOwned, B: serde::Serialize>(
    client: &reqwest::Client,
    path: &str,
    body: &B,
    _prefer_mirror: bool,
) -> Result<T> {
    let bases: [&str; 2] = if crate::sources::api_mirror_first(crate::sources::Category::CurseForge)
    {
        [MIRROR_BASE, BASE]
    } else {
        [BASE, MIRROR_BASE]
    };
    let mut last_error: Option<anyhow::Error> = None;
    for base in bases {
        let url = format!("{base}{path}");
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(12), async {
            let response = client
                .post(&url)
                .json(body)
                .send()
                .await
                .with_context(|| format!("请求 {url} 失败"))?;
            if !response.status().is_success() {
                return Err(anyhow!("HTTP {}", response.status()));
            }
            response.json::<T>().await.context("解析响应失败")
        })
        .await;
        match outcome {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) => {
                #[cfg(debug_assertions)]
                eprintln!("[curseforge] {base} POST {path} 失败: {err}");
                last_error = Some(err);
            }
            Err(_) => {
                #[cfg(debug_assertions)]
                eprintln!("[curseforge] {base} POST {path} 超时");
                last_error = Some(anyhow!("CurseForge 接口超时"));
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(last_error.unwrap_or_else(|| anyhow!("CurseForge 接口不可用")))
}

#[derive(Debug, Deserialize)]
struct CfModsResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    data: Vec<CfMod>,
}

/// 批量取项目所属大类：6=Mod、12=资源包、6552=光影、6945=数据包。
/// 导入时一次问几十个，避免对几百个文件逐个查详情。
pub async fn project_class_ids(
    client: &reqwest::Client,
    ids: &[i64],
    prefer_mirror: bool,
) -> std::collections::HashMap<i64, i64> {
    let mut out = std::collections::HashMap::new();
    for chunk in ids.chunks(50) {
        let body = serde_json::json!({ "modIds": chunk });
        if let Ok(response) =
            post_json_api::<CfModsResponse, _>(client, "/mods", &body, prefer_mirror).await
        {
            for project in response.data {
                out.insert(project.id, project.class_id);
            }
        }
    }
    out
}

/// 单个项目的大类，批量接口缺项时兜底。
pub async fn project_class_id(
    client: &reqwest::Client,
    id: i64,
    prefer_mirror: bool,
) -> Option<i64> {
    #[derive(Deserialize)]
    struct CfModResponse {
        data: CfMod,
    }
    get_json_api::<CfModResponse>(client, &format!("/mods/{id}"), prefer_mirror)
        .await
        .ok()
        .map(|response| response.data.class_id)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfGameVersion {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    version_string: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    date_modified: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CfGameVersionsResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    data: Vec<CfGameVersion>,
}

/// 拉取某资源大类下的分类列表，供类型筛选下拉使用。
pub async fn categories(client: &reqwest::Client, class_id: i64) -> Result<Vec<CfCategoryView>> {
    let mut url = reqwest::Url::parse(&format!("{BASE}/categories"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("gameId", "432")
            .append_pair("classId", &class_id.to_string());
    }
    let response: CfCategoryListResponse =
        get_json_api(client, &relative_path(url.as_str()), true).await?;
    let mut list: Vec<CfCategoryView> = response
        .data
        .into_iter()
        .map(|raw| CfCategoryView {
            id: raw.id,
            name: raw.name,
        })
        .collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(list)
}

/// 供版本下拉框使用的正式版列表，按发布时间倒序。
pub async fn game_versions(client: &reqwest::Client) -> Result<Vec<String>> {
    let response: CfGameVersionsResponse =
        get_json_api(client, "/minecraft/version", true).await?;
    let mut list: Vec<CfGameVersion> = response
        .data
        .into_iter()
        .filter(|entry| {
            let value = &entry.version_string;
            value.contains('.')
                && value
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.')
        })
        .collect();
    list.sort_by(|a, b| b.date_modified.cmp(&a.date_modified));
    Ok(list
        .into_iter()
        .map(|entry| entry.version_string)
        .take(60)
        .collect())
}

pub async fn files(
    client: &reqwest::Client,
    mod_id: i64,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Result<Vec<CfFileView>> {
    let mut url = reqwest::Url::parse(&format!("{BASE}/mods/{mod_id}/files"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("pageSize", "50");
        if let Some(version) = game_version {
            if !version.is_empty() {
                pairs.append_pair("gameVersion", version);
            }
        }
        if let Some(loader) = loader.and_then(loader_id) {
            pairs.append_pair("modLoaderType", loader);
        }
    }
    let response: CfFilesResponse = get_json_api(client, &relative_path(url.as_str()), true).await?;
    let mut files: Vec<CfFileView> = response.data.into_iter().map(cf_file_view).collect();
    files.sort_by(|a, b| b.file_date.cmp(&a.file_date));
    files.truncate(25);
    Ok(files)
}

/// 把 CurseForge 文件响应整理成前端展示模型。
fn cf_file_view(file: CfFile) -> CfFileView {
    CfFileView {
        id: file.id.to_string(),
        name: if file.display_name.is_empty() {
            file.file_name.clone()
        } else {
            file.display_name
        },
        file_name: file.file_name,
        file_date: file.file_date,
        size: file.file_length,
        download_url: file.download_url,
        game_versions: file.game_versions,
        loaders: Vec::new(),
        release_type: file.release_type,
        is_server_pack: file.is_server_pack,
        server_pack_file_id: file
            .server_pack_file_id
            .filter(|value| *value > 0)
            .map(|value| value.to_string()),
        dependencies: file
            .dependencies
            .into_iter()
            .filter(|dep| dep.relation_type == 3 && dep.mod_id > 0)
            .map(|dep| dep.mod_id.to_string())
            .collect(),
        disk_only: false,
        disk_platform: None,
        disk_url: None,
        disk_display: None,
        needs_link: false,
        links: Vec::new(),
    }
}

/// 单个文件的元数据（外链解析展示版本信息用）；接口失败返回 None，不阻塞下载。
pub async fn file_view(
    client: &reqwest::Client,
    mod_id: i64,
    file_id: i64,
    prefer_mirror: bool,
) -> Option<CfFileView> {
    #[derive(Deserialize)]
    struct CfFileResponse {
        data: CfFile,
    }
    let path = format!("/mods/{mod_id}/files/{file_id}");
    get_json_api::<CfFileResponse>(client, &path, prefer_mirror)
        .await
        .ok()
        .map(|response| cf_file_view(response.data))
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDownload {
    /// 所属项目 ID，用于判断是 Mod 还是光影/资源包
    pub project_id: i64,
    pub url: String,
    pub name: String,
    pub sha1: Option<String>,
    pub size: u64,
    /// 压缩包顶层条目，项目大类缺失时用于猜测目标目录
    pub modules: Vec<String>,
}

/// 解析 cursemaven 的 /test 调试输出：里面有服务端解析出来的直链与文件大小。
/// 形如：
/// ```text
/// Found: https://edge.forgecdn.net/files/7125/700/indestructible-20.13.0.jar
///      Content-Length: 264932
/// ```
fn parse_cursemaven(text: &str) -> Option<(String, u64)> {
    let mut url: Option<String> = None;
    let mut size = 0u64;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Found:") {
            let value = rest.trim();
            if value.starts_with("https://") || value.starts_with("http://") {
                url = Some(value.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("Content-Length:") {
            size = rest.trim().parse().unwrap_or(0);
        }
    }
    url.map(|value| (value, size))
}

/// 只接受已知 CDN 主机：第三方解析结果不能随便把启动器引到任意地址下载
fn trusted_cdn_url(url: &str) -> bool {
    const PREFIXES: [&str; 5] = [
        "https://edge.forgecdn.net/",
        "https://mediafilez.forgecdn.net/",
        "https://media.forgecdn.net/",
        "https://mod.mcimirror.top/",
        "https://cdn.modrinth.com/",
    ];
    PREFIXES.iter().any(|prefix| url.starts_with(prefix))
}

/// 兜底解析文件直链：cursemaven 服务端带 API Key 调官方接口，
/// 能拿到 MCIM 未收录、国内又直连不了的文件的真实文件名。
/// 这是国内可用网络下拿到「文件名」的最后一条路（文件本体走 MCIM CDN 代理）。
async fn cursemaven_download(
    client: &reqwest::Client,
    mod_id: i64,
    file_id: i64,
) -> Option<FileDownload> {
    let url = format!("https://cursemaven.com/test/{mod_id}/{file_id}");
    let response = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.text().await.ok()?;
    let (download_url, size) = parse_cursemaven(&text)?;
    if !trusted_cdn_url(&download_url) {
        return None;
    }
    let path = download_url.split('?').next().unwrap_or("").trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or_default().to_string();
    if name.is_empty() {
        return None;
    }
    Some(FileDownload {
        project_id: mod_id,
        url: download_url,
        name,
        // cursemaven 不提供哈希；大小来自 CDN 的 Content-Length，拿不到时为 0（不校验）
        sha1: None,
        size,
        modules: Vec::new(),
    })
}

/// 按 fileId 分段拼出官方 CDN 直链。文件名里的空格、`#`、`?` 必须转义：
/// 不转义会被当成片段或查询串，地址直接失效，而失败现象和作者限制下载一模一样。
fn cdn_url(file_id: i64, file_name: &str) -> Option<String> {
    let name = file_name.trim();
    if name.is_empty() {
        return None;
    }
    // 结尾不能带 `/`：path_segments_mut().push 会再补一个，拼出 `//` 这种无效地址
    let mut url = reqwest::Url::parse(&format!(
        "https://edge.forgecdn.net/files/{}/{}",
        file_id / 1000,
        file_id % 1000
    ))
    .ok()?;
    url.path_segments_mut().ok()?.push(name);
    Some(url.to_string())
}

/// 读取文件详情并取出下载直链。
/// 403/404 属于服务端明确拒绝，原地重试没有意义，像 PCL 一样直接换源：
/// 先试配置偏好的源，失败再换另一个；每个源内部仍有一次重试。
pub async fn file_download(
    client: &reqwest::Client,
    mod_id: i64,
    file_id: i64,
    prefer_mirror: bool,
) -> Result<FileDownload> {
    #[derive(Deserialize)]
    struct CfFileResponse {
        data: CfFile,
    }

    let path = format!("/mods/{mod_id}/files/{file_id}");
    let file = match get_json_api::<CfFileResponse>(client, &path, prefer_mirror).await {
        Ok(response) => response.data,
        Err(err) => {
            // 两个信息源都拿不到时，试 cursemaven 的服务端解析（只影响极少数文件）
            if let Some(file) = cursemaven_download(client, mod_id, file_id).await {
                #[cfg(debug_assertions)]
                eprintln!("[curseforge] {mod_id}/{file_id} 通过 cursemaven 兜底解析成功");
                return Ok(file);
            }
            return Err(err);
        }
    };

    let file_name = file.file_name.clone();
    // 作者关闭第三方分发时接口会把 downloadUrl 置空，但 CDN 仍按 fileId 分段可直达。
    // 官方 CDN 对这情况返回 404，镜像能取到，交给下载层的镜像轮换处理。
    let download_url = match file.download_url.filter(|url| !url.trim().is_empty()) {
        Some(url) => url,
        None => cdn_url(file.id, &file_name)
            .ok_or_else(|| anyhow!("作者未开放第三方下载，且接口未返回文件名"))?,
    };
    let name = if file_name.is_empty() {
        format!("{mod_id}-{file_id}.jar")
    } else {
        file_name
    };
    let sha1 = file
        .hashes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|hash| hash.algo == 1 && !hash.value.is_empty())
        .map(|hash| hash.value.clone());
    Ok(FileDownload {
        project_id: mod_id,
        url: download_url,
        name,
        sha1,
        size: file.file_length,
        modules: file
            .modules
            .iter()
            .map(|module| module.name.clone())
            .filter(|name| !name.is_empty())
            .collect(),
    })
}

#[derive(Debug, Serialize)]
pub struct FileLink {
    pub url: String,
    pub file_name: String,
}

/// 前端一键下载服务端包时使用：按项目 + 文件 ID 取直链。
pub async fn file_link(
    client: &reqwest::Client,
    mod_id: &str,
    file_id: &str,
    prefer_mirror: bool,
) -> Result<FileLink> {
    let mod_id: i64 = mod_id.parse().context("项目 ID 无效")?;
    let file_id: i64 = file_id.parse().context("文件 ID 无效")?;
    let download = file_download(client, mod_id, file_id, prefer_mirror).await?;
    Ok(FileLink {
        url: download.url,
        file_name: download.name,
    })
}

#[derive(Debug, Serialize)]
pub struct InstallOutcome {
    pub path: String,
    pub dependencies: crate::moddeps::DependencyReport,
}

pub async fn install_file(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    kind: &str,
    url: &str,
    file_name: &str,
    progress: Arc<ProgressState>,
) -> Result<InstallOutcome> {
    let name = Path::new(file_name)
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "download.bin".to_string());
    let dir = crate::instance::content_dir(cfg, instance_id, kind)?;
    let dest = dir.join(&name);
    let task = FileTask {
        alternates: Vec::new(),
        url: url.to_string(),
        dest: dest.clone(),
        sha1: None,
        size: 0,
        label: name,
    };
    download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await?;

    // 模组装好后顺手补齐它声明的必需前置，装不上的留给前端提示
    let mut dependencies = crate::moddeps::DependencyReport::default();
    if matches!(kind, "mods" | "mod") {
        progress.set_message("检查模组前置…");
        download::emit_now(app, &progress);
        dependencies = crate::moddeps::install_missing(
            app,
            client,
            cfg,
            instance_id,
            &dest,
            progress.clone(),
        )
        .await;
    }

    // 前置检查结束后必须改写进度文案，否则面板会一直停在「检查模组前置…」
    let done = if !dependencies.installed.is_empty() {
        format!("安装完成，已补齐前置 {}", dependencies.installed.join("、"))
    } else if !dependencies.unresolved.is_empty() {
        format!("安装完成，缺少前置 {}", dependencies.unresolved.join("、"))
    } else {
        "安装完成".to_string()
    };
    progress.set_message(done);

    Ok(InstallOutcome {
        path: dest.to_string_lossy().to_string(),
        dependencies,
    })
}

/// 地图项目（CurseForge Worlds）下载的是压缩包，解压到实例的 saves 目录。
/// 返回最终存档文件夹路径。
pub async fn install_world(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    url: &str,
    file_name: &str,
    progress: Arc<ProgressState>,
) -> Result<String> {
    let saves = crate::instance::content_dir(cfg, instance_id, "saves")?;
    let stem = world_file_stem(file_name);
    let zip_path = saves.join(format!(".download-{stem}.zip"));
    let task = FileTask {
        alternates: Vec::new(),
        url: url.to_string(),
        dest: zip_path.clone(),
        sha1: None,
        size: 0,
        label: file_name.to_string(),
    };
    progress.set_message(format!("正在下载地图 {file_name}…"));
    download::run_tasks(app, client, vec![task], 1, cfg.use_mirror(), progress.clone()).await?;

    progress.set_message("解压地图…");
    download::emit_now(app, &progress);

    // 先解到临时目录，确认哪一层才是存档根，再把整个文件夹搬进 saves
    let staging = saves.join(format!(".download-{stem}"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging).ok();
    }
    let extracted = extract_world_archive(&zip_path, &staging);
    std::fs::remove_file(&zip_path).ok();
    extracted?;

    let source = find_world_root(&staging)?;
    progress.set_message("正在安装地图存档…");
    download::emit_now(app, &progress);
    // 存档根就是临时目录本身时，用压缩包文件名当存档名，别把临时目录名带出去
    let base = if source == staging {
        stem.clone()
    } else {
        source
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| stem.clone())
    };
    let name = unique_world_name(&saves, &clean_world_name(&base, &stem));
    let dest = saves.join(&name);
    std::fs::rename(&source, &dest)
        .with_context(|| format!("无法把地图移动到 {}", dest.display()))?;
    if staging.exists() {
        std::fs::remove_dir_all(&staging).ok();
    }
    progress.set_message("地图安装完成");
    Ok(dest.to_string_lossy().to_string())
}

/// 把 saves 目录里已经下载好的地图 zip 解压成存档文件夹。
/// 整合包清单里的地图（classId 17）就是这种 zip，PCL 也是在收尾阶段统一解压。
pub(crate) fn install_world_zip(
    zip_path: &Path,
    saves: &Path,
) -> Result<std::path::PathBuf> {
    let file_name = zip_path
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    let stem = world_file_stem(&file_name);
    let staging = saves.join(format!(".install-{stem}"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging).ok();
    }
    let outcome = (|| -> Result<std::path::PathBuf> {
        extract_world_archive(zip_path, &staging)?;
        let source = find_world_root(&staging)?;
        let base = if source == staging {
            stem.clone()
        } else {
            source
                .file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| stem.clone())
        };
        let name = unique_world_name(saves, &clean_world_name(&base, &stem));
        let dest = saves.join(&name);
        std::fs::rename(&source, &dest)
            .with_context(|| format!("无法把地图移动到 {}", dest.display()))?;
        Ok(dest)
    })();
    if staging.exists() {
        std::fs::remove_dir_all(&staging).ok();
    }
    outcome
}

fn world_file_stem(file_name: &str) -> String {
    let stem = Path::new(file_name)
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    let cleaned = clean_world_name(&stem, "新地图");
    // 以点开头的隐藏文件名不适合当存档文件夹名
    if cleaned.starts_with('.') {
        "新地图".to_string()
    } else {
        cleaned
    }
}

/// Windows 文件名不能含 `<>:"/\|?*`，地图名里带这些字符时替换掉
fn clean_world_name(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    let cleaned = cleaned
        .trim()
        .trim_end_matches(['.', ' '])
        .to_string();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn unique_world_name(saves: &Path, name: &str) -> String {
    if !saves.join(name).exists() {
        return name.to_string();
    }
    for index in 2..1000 {
        let candidate = format!("{name} ({index})");
        if !saves.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{name} ({})", std::process::id())
}

/* ---------- 详情页 ---------- */

fn push_unique(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.iter().any(|item| item == &value) {
        list.push(value);
    }
}

/// CurseForge 的 modLoaderType 编号
fn cf_loader_name(code: i32) -> Option<&'static str> {
    match code {
        1 => Some("forge"),
        3 => Some("liteloader"),
        4 => Some("fabric"),
        5 => Some("quilt"),
        6 => Some("neoforge"),
        _ => None,
    }
}

/// CurseForge 文件 `gameVersions` 里混有加载器 / 环境标记，从中识别加载器
fn cf_token_loader(token: &str) -> Option<&'static str> {
    match token.trim().to_ascii_lowercase().as_str() {
        "forge" => Some("forge"),
        "fabric" => Some("fabric"),
        "quilt" => Some("quilt"),
        "neoforge" => Some("neoforge"),
        "liteloader" => Some("liteloader"),
        _ => None,
    }
}

fn looks_like_mc_version(value: &str) -> bool {
    let value = value.trim();
    value.chars().next().is_some_and(|ch| ch.is_ascii_digit())
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '-' || ch == '_')
        && value.contains('.')
}

fn usable_cf_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with("https://") || value.starts_with("http://") {
        Some(value.to_string())
    } else {
        None
    }
}

fn build_detail(info: &CfMod, files: Vec<CfFile>) -> ProjectDetail {
    let project = to_project(info.clone());
    let links_info = info.links.clone().unwrap_or_default();
    let mut links = Vec::new();
    for (label, url) in [
        ("Wiki", links_info.wiki_url.as_str()),
        ("问题反馈", links_info.issues_url.as_str()),
        ("源码仓库", links_info.source_url.as_str()),
    ] {
        if let Some(url) = usable_cf_url(url) {
            links.push(ProjectLink {
                label: label.to_string(),
                url,
            });
        }
    }
    let authors = info
        .authors
        .iter()
        .filter_map(|author| {
            let name = author.name.trim();
            if name.is_empty() {
                return None;
            }
            Some(ProjectAuthor {
                name: name.to_string(),
                role: "作者".into(),
                avatar_url: String::new(),
                url: usable_cf_url(&author.url).unwrap_or_default(),
            })
        })
        .collect();
    let gallery = info
        .screenshots
        .iter()
        .filter_map(|shot| {
            let url = usable_cf_url(&shot.url)?;
            let thumbnail = usable_cf_url(&shot.thumbnail_url).unwrap_or_else(|| url.clone());
            Some(GalleryImage {
                url,
                thumbnail,
                title: if shot.title.trim().is_empty() {
                    "截图".into()
                } else {
                    shot.title.trim().to_string()
                },
                description: shot.description.trim().to_string(),
                featured: false,
            })
        })
        .collect();
    let mut game_versions: Vec<String> = Vec::new();
    let mut loaders: Vec<String> = Vec::new();
    for index in &info.latest_files_indexes {
        if looks_like_mc_version(&index.game_version) {
            push_unique(&mut game_versions, index.game_version.trim().to_string());
        }
        if let Some(loader) = index.mod_loader.and_then(cf_loader_name) {
            push_unique(&mut loaders, loader.to_string());
        }
    }
    for version in &info.game_versions {
        if looks_like_mc_version(version) {
            push_unique(&mut game_versions, version.trim().to_string());
        }
    }
    let mut file_rows = files;
    // 文件列表的游戏版本 / 加载器 token 用于兜底补全兼容性信息
    for file in &file_rows {
        for token in &file.game_versions {
            if looks_like_mc_version(token) {
                push_unique(&mut game_versions, token.trim().to_string());
            } else if let Some(loader) = cf_token_loader(token) {
                push_unique(&mut loaders, loader.to_string());
            }
        }
    }
    file_rows.sort_by(|a, b| b.file_date.cmp(&a.file_date));
    let versions = file_rows
        .into_iter()
        .take(30)
        .map(|file| {
            let mut version_game_versions = Vec::new();
            let mut version_loaders = Vec::new();
            for token in &file.game_versions {
                if looks_like_mc_version(token) {
                    push_unique(&mut version_game_versions, token.trim().to_string());
                } else if let Some(loader) = cf_token_loader(token) {
                    push_unique(&mut version_loaders, loader.to_string());
                }
            }
            let changelog = file.changelog.unwrap_or_default();
            DetailVersion {
                id: file.id.to_string(),
                name: if file.display_name.trim().is_empty() {
                    file.file_name.clone()
                } else {
                    file.display_name
                },
                version_number: file.file_name,
                date: file.file_date,
                release_type: file.release_type,
                downloads: (file.download_count > 0).then_some(file.download_count),
                game_versions: version_game_versions,
                loaders: version_loaders,
                changelog_format: if changelog.trim().is_empty() {
                    "text".into()
                } else {
                    "html".into()
                },
                changelog,
            }
        })
        .collect();
    let body = info
        .description
        .clone()
        .unwrap_or_default()
        .trim()
        .to_string();
    ProjectDetail {
        source: "curseforge".into(),
        id: info.id.to_string(),
        title: project.name,
        summary: project.summary,
        body_format: if body.is_empty() {
            "text".into()
        } else {
            "html".into()
        },
        body,
        icon_url: project.logo_url,
        website_url: project.website_url,
        published: info.date_created.clone(),
        updated: project.updated,
        downloads: project.download_count,
        followers: 0,
        license: String::new(),
        license_url: String::new(),
        loaders,
        game_versions,
        categories: project.categories,
        authors,
        links,
        gallery,
        versions,
    }
}

/// 获取 CurseForge 项目详情；文件列表失败时仍返回项目基础信息。
pub async fn project_detail(client: &reqwest::Client, mod_id: i64) -> Result<ProjectDetail> {
    #[derive(Deserialize)]
    struct CfModResponse {
        data: CfMod,
    }
    let mod_path = format!("/mods/{mod_id}");
    let files_path = format!("/mods/{mod_id}/files?pageSize=50");
    // 基础信息与文件列表互不依赖，并行请求并给单源 8 秒超时，
    // 避免串行请求把两个源各等满 12 秒
    let (mod_result, files_result) = tokio::join!(
        get_json_api_timeout::<CfModResponse>(client, &mod_path, 8),
        get_json_api_timeout::<CfFilesResponse>(client, &files_path, 8),
    );
    let response = mod_result?;
    let files = files_result.map(|response| response.data).unwrap_or_default();
    Ok(build_detail(&response.data, files))
}

/// 用公开的 cfwidget 接口补取 CurseForge 项目简介（原始 CF 镜像接口不返回正文）。
pub async fn fetch_description(client: &reqwest::Client, mod_id: i64) -> Result<ProjectBody> {
    #[derive(Deserialize)]
    struct CfWidget {
        #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
        description: String,
    }
    const MAX_RESPONSE_BYTES: u64 = 12 * 1024 * 1024;
    let url = format!("https://api.cfwidget.com/{mod_id}");
    let description = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        let response = client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .with_context(|| "请求 CurseForge 简介失败")?;
        if !response.status().is_success() {
            bail!("CurseForge 简介接口返回 HTTP {}", response.status());
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES)
        {
            bail!("CurseForge 简介响应过大");
        }
        let bytes = response
            .bytes()
            .await
            .with_context(|| "读取 CurseForge 简介失败")?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            bail!("CurseForge 简介响应过大");
        }
        let parsed: CfWidget =
            serde_json::from_slice(&bytes).context("解析 CurseForge 简介失败")?;
        Ok::<_, anyhow::Error>(parsed.description)
    })
    .await
    .map_err(|_| anyhow!("获取 CurseForge 简介超时"))??;
    let body = description.trim().to_string();
    Ok(ProjectBody {
        format: if body.is_empty() {
            "text".into()
        } else {
            "html".into()
        },
        body,
    })
}

/// 存档根目录：优先根上的 level.dat，其次逐层向下找，最多三层
/// （地图 zip 常见「说明目录 / 世界目录」的套法，有的作者还会再套一层）。
/// 每层内按目录名排序，保证同一层有多个候选时结果可复现。
fn find_world_root(staging: &Path) -> Result<std::path::PathBuf> {
    if staging.join("level.dat").is_file() {
        return Ok(staging.to_path_buf());
    }
    let mut queue: Vec<std::path::PathBuf> = vec![staging.to_path_buf()];
    for _ in 0..3 {
        let mut next: Vec<std::path::PathBuf> = Vec::new();
        for dir in &queue {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut dirs: Vec<std::path::PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                if dir.join("level.dat").is_file() {
                    return Ok(dir);
                }
                next.push(dir);
            }
        }
        queue = next;
    }
    Err(anyhow!("压缩包里没有找到存档（缺少 level.dat）"))
}

fn extract_world_archive(zip_path: &Path, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(zip_path)
        .with_context(|| format!("无法打开地图压缩包：{}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("地图压缩包损坏或格式不支持")?;
    std::fs::create_dir_all(dest)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        // 跳过多余的 macOS 资源分叉目录
        if relative.to_string_lossy().starts_with("__MACOSX") {
            continue;
        }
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

#[cfg(test)]
mod tests {
    use super::{
        clean_world_name, find_world_root, parse_cursemaven, unique_world_name, world_file_stem,
    };
    use std::path::Path;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("docl-test-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 压缩包外层套一个存档文件夹时，要认到 folder 这一层
    #[test]
    fn finds_world_dir_with_level_dat() {
        let root = temp_dir("world-root");
        let world = root.join("My World");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"data").unwrap();
        std::fs::write(root.join("readme.txt"), b"note").unwrap();
        assert_eq!(find_world_root(&root).unwrap(), world);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 多套一层（World/World/level.dat）也要能找到
    #[test]
    fn finds_nested_world_dir() {
        let root = temp_dir("world-nested");
        let world = root.join("outer").join("inner");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"data").unwrap();
        assert_eq!(find_world_root(&root).unwrap(), world);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 有的作者把世界套三层目录（说明 / 世界集 / 世界），也要能认到
    #[test]
    fn finds_deeply_nested_world_dir() {
        let root = temp_dir("world-deep");
        let world = root.join("Pack").join("Worlds").join("Adventure");
        std::fs::create_dir_all(&world).unwrap();
        std::fs::write(world.join("level.dat"), b"data").unwrap();
        // 同层另一个目录没有 level.dat，排序后不干扰结果
        std::fs::create_dir_all(root.join("Pack").join("Docs")).unwrap();
        assert_eq!(find_world_root(&root).unwrap(), world);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 根目录就是存档时返回临时目录本身
    #[test]
    fn finds_world_at_archive_root() {
        let root = temp_dir("world-flat");
        std::fs::write(root.join("level.dat"), b"data").unwrap();
        assert_eq!(find_world_root(&root).unwrap(), root);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_archive_without_level_dat() {
        let root = temp_dir("world-empty");
        std::fs::write(root.join("readme.txt"), b"note").unwrap();
        assert!(find_world_root(&root).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sanitizes_world_folder_names() {
        assert_eq!(clean_world_name("a:b/c*?", "fallback"), "a_b_c__");
        assert_eq!(clean_world_name("  末尾点. . ", "fallback"), "末尾点");
        assert_eq!(clean_world_name("   ", "fallback"), "fallback");
        assert_eq!(world_file_stem("地图.zip"), "地图");
        assert_eq!(world_file_stem(".zip"), "新地图");
    }

    #[test]
    fn duplicate_world_names_get_suffix() {
        let root = temp_dir("world-dup");
        std::fs::create_dir_all(root.join("world")).unwrap();
        std::fs::create_dir_all(root.join("world (2)")).unwrap();
        assert_eq!(unique_world_name(Path::new(&root), "world"), "world (3)");
        assert_eq!(unique_world_name(Path::new(&root), "fresh"), "fresh");
        std::fs::remove_dir_all(&root).ok();
    }

    /// cursemaven 的调试输出里同时有直链和 Content-Length
    #[test]
    fn parses_cursemaven_output() {
        let text = "Raw URL: /test/915201/7125700\n\
ProjectDescriptor: 915201\n\
FileIds: 7125700\n\
Found: https://edge.forgecdn.net/files/7125/700/indestructible-20.13.0.jar\n\
 - GET Response: 200\n\
     Content-Type: application/java-archive\n\
     Content-Length: 264932\n";
        let (url, size) = parse_cursemaven(text).unwrap();
        assert_eq!(url, "https://edge.forgecdn.net/files/7125/700/indestructible-20.13.0.jar");
        assert_eq!(size, 264932);
    }

    /// 解析失败（例如接口返回错误信息）时不能返回假地址
    #[test]
    fn rejects_cursemaven_without_url() {
        assert!(parse_cursemaven("Response: 404\nNot found").is_none());
    }

    /// 第三方解析结果只允许落到已知 CDN 主机
    #[test]
    fn only_trusts_known_cdn_hosts() {
        assert!(super::trusted_cdn_url(
            "https://edge.forgecdn.net/files/7125/700/indestructible-20.13.0.jar"
        ));
        assert!(super::trusted_cdn_url(
            "https://mod.mcimirror.top/files/7125/700/indestructible-20.13.0.jar"
        ));
        assert!(!super::trusted_cdn_url("https://evil.example.com/steal.jar"));
    }

    /// downloadUrl 为空时按 fileId 拼直链：普通文件名原样，没有文件名就不给假地址
    #[test]
    fn builds_cdn_url_from_file_id() {
        assert_eq!(
            super::cdn_url(4728761, "gto-seal-runtime-1.20.1-1.0.0.jar").as_deref(),
            Some("https://edge.forgecdn.net/files/4728/761/gto-seal-runtime-1.20.1-1.0.0.jar")
        );
        assert!(super::cdn_url(4728761, "  ").is_none());
    }

    /// 文件名里的空格、#、? 和中文必须转义，否则会被截成片段或查询串
    #[test]
    fn escapes_special_characters_in_cdn_url() {
        let url = super::cdn_url(5_500_001, "GT Seal #1 (final)?.jar").unwrap();
        assert!(url.ends_with("/files/5500/1/GT%20Seal%20%231%20(final)%3F.jar"), "{url}");
        let unicode = super::cdn_url(5_500_001, "模组.jar").unwrap();
        assert!(unicode.ends_with("/%E6%A8%A1%E7%BB%84.jar"), "{unicode}");
    }

    /// 官方 CDN 对这类直链返回 403/404 时要能换到 MCIM 镜像：
    /// 候选里必须同时有官方与镜像，且路径一致
    #[test]
    fn cdn_url_has_mirror_candidate_for_403() {
        let official = super::cdn_url(4728761, "gto-seal-runtime-1.20.1-1.0.0.jar").unwrap();
        for use_mirror in [true, false] {
            let list = crate::sources::candidates(&official, use_mirror);
            assert_eq!(list[0], official, "forgecdn 官方通常更快，应排在前面");
            let mirror = list
                .iter()
                .find(|item| item.contains("mod.mcimirror.top"))
                .expect("必须有 MCIM 镜像候选");
            assert!(mirror.ends_with("/files/4728/761/gto-seal-runtime-1.20.1-1.0.0.jar"));
        }
    }

    #[test]
    fn maps_curseforge_detail_with_gallery_and_versions() {
        let info: super::CfMod = serde_json::from_str(
            r#"{
              "id": 238222,
              "name": "Just Enough Items",
              "slug": "jei",
              "summary": "View Items and Recipes",
              "description": "<p>JEI is an item and recipe viewing mod.</p>",
              "downloadCount": 659483029,
              "classId": 6,
              "dateCreated": "2015-11-23T23:00:41Z",
              "dateModified": "2026-12-20T13:19:53Z",
              "gameVersions": ["1.20.1", "Forge"],
              "categories": [{"name": "Map and Information"}, {"name": "API and Library"}],
              "authors": [{"name": "mezz", "url": "https://www.curseforge.com/members/mezz"}],
              "logo": {"thumbnailUrl": "https://media.forgecdn.net/logo.png", "url": "https://media.forgecdn.net/logo-full.png"},
              "links": {
                "websiteUrl": "https://www.curseforge.com/minecraft/mc-mods/jei",
                "wikiUrl": "https://example.com/wiki",
                "issuesUrl": "https://github.com/mezz/JustEnoughItems/issues",
                "sourceUrl": "https://github.com/mezz/JustEnoughItems"
              },
              "screenshots": [{
                "title": "JEI Recipe GUI",
                "description": "Recipe screen",
                "thumbnailUrl": "https://media.forgecdn.net/thumb.png",
                "url": "https://media.forgecdn.net/full.png"
              }],
              "latestFilesIndexes": [
                {"gameVersion": "1.20.1", "modLoader": 6},
                {"gameVersion": "1.19.2", "modLoader": 1}
              ]
            }"#,
        )
        .unwrap();
        let files: Vec<super::CfFile> = serde_json::from_str(
            r#"[
              {
                "id": 1001,
                "displayName": "jei-1.20.1-neoforge-1.0.jar",
                "fileName": "jei-1.20.1-neoforge-1.0.jar",
                "fileDate": "2026-12-20T13:10:45Z",
                "releaseType": 1,
                "downloadCount": 12345,
                "gameVersions": ["1.20.1", "NeoForge", "Client", "Server"]
              },
              {
                "id": 1000,
                "displayName": "jei-1.19.2-forge-0.9.jar",
                "fileName": "jei-1.19.2-forge-0.9.jar",
                "fileDate": "2025-01-01T00:00:00Z",
                "releaseType": 2,
                "gameVersions": ["1.19.2", "Forge"]
              }
            ]"#,
        )
        .unwrap();
        let detail = super::build_detail(&info, files);
        assert_eq!(detail.source, "curseforge");
        assert_eq!(detail.body_format, "html");
        assert!(detail.body.contains("JEI is an item"));
        assert_eq!(detail.website_url, "https://www.curseforge.com/minecraft/mc-mods/jei");
        assert_eq!(detail.published, "2015-11-23T23:00:41Z");
        assert_eq!(detail.downloads, 659483029);
        assert_eq!(detail.authors.len(), 1);
        assert_eq!(detail.authors[0].name, "mezz");
        assert_eq!(detail.links.len(), 3);
        assert_eq!(detail.links[0].label, "Wiki");
        assert_eq!(detail.gallery.len(), 1);
        assert_eq!(detail.gallery[0].url, "https://media.forgecdn.net/full.png");
        assert_eq!(detail.gallery[0].thumbnail, "https://media.forgecdn.net/thumb.png");
        assert!(detail.loaders.contains(&"neoforge".to_string()));
        assert!(detail.game_versions.contains(&"1.20.1".to_string()));
        assert_eq!(detail.versions.len(), 2);
        assert_eq!(detail.versions[0].id, "1001");
        assert_eq!(detail.versions[0].downloads, Some(12345));
        assert_eq!(detail.versions[0].game_versions, vec!["1.20.1"]);
        assert_eq!(detail.versions[0].loaders, vec!["neoforge"]);
        assert!(detail.versions[0].changelog.is_empty());
    }

    /// CurseForge 的 links.sourceUrl 实测会返回 null，截图标题/描述也可能为 null。
    #[test]
    fn tolerates_null_fields_in_project_detail() {
        let info: super::CfMod = serde_json::from_str(
            r#"{
              "id": 32274,
              "name": "Null Test",
              "slug": "null-test",
              "summary": null,
              "description": null,
              "downloadCount": null,
              "classId": 6,
              "dateCreated": null,
              "dateModified": null,
              "gameVersions": null,
              "categories": null,
              "authors": [{"name": "a", "url": null}],
              "logo": null,
              "links": {
                "websiteUrl": null,
                "wikiUrl": null,
                "issuesUrl": null,
                "sourceUrl": null
              },
              "screenshots": [{
                "title": null,
                "description": null,
                "thumbnailUrl": null,
                "url": "https://media.forgecdn.net/full.png"
              }],
              "latestFilesIndexes": null
            }"#,
        )
        .unwrap();
        let detail = super::build_detail(&info, Vec::new());
        assert_eq!(detail.title, "Null Test");
        assert!(detail.links.is_empty());
        assert_eq!(detail.gallery.len(), 1);
        assert_eq!(detail.gallery[0].title, "截图");
        assert_eq!(detail.gallery[0].description, "");
        assert_eq!(detail.authors.len(), 1);
        assert_eq!(detail.authors[0].url, "");
    }
}
