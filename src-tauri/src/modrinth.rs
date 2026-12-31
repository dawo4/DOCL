use crate::curseforge::{CfFileView, CfProject, CfSearchResult};
use crate::projectdetail::{
    DetailVersion, GalleryImage, ProjectAuthor, ProjectDetail, ProjectLink,
};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

const BASE: &str = "https://api.modrinth.com/v2";

/// 按设置里的 Modrinth 偏好依次尝试官方 / MCIM 镜像。
async fn get_api<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
) -> Result<T> {
    get_api_timeout(client, path, 12).await
}

/// 单源超时可调的版本：官方源被墙时不能拖满底层 45 秒 × 2 次重试，
/// 与 CurseForge 接口保持一致，超时后尽快回退到 MCIM 镜像。
async fn get_api_timeout<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
    per_source_secs: u64,
) -> Result<T> {
    get_api_from_bases(client, &crate::sources::modrinth_api_bases(), path, per_source_secs).await
}

async fn get_api_from_bases<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    bases: &[&str],
    path: &str,
    per_source_secs: u64,
) -> Result<T> {
    let mut last_error: Option<anyhow::Error> = None;
    for base in bases {
        let url = format!("{base}{path}");
        // 每个源只发一次请求：不要再经 get_bytes 展开候选，
        // 否则「镜像优先」模式下镜像挂掉时第二个源还会先撞同一个镜像
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(per_source_secs),
            async {
                let resp = client
                    .get(&url)
                    .timeout(std::time::Duration::from_secs(per_source_secs))
                    .send()
                    .await
                    .with_context(|| format!("请求失败：{url}"))?;
                if !resp.status().is_success() {
                    bail!("HTTP {}：{url}", resp.status());
                }
                let bytes = resp
                    .bytes()
                    .await
                    .with_context(|| format!("读取响应失败：{url}"))?;
                serde_json::from_slice::<T>(&bytes).context("解析 JSON 失败")
            },
        )
        .await;
        match outcome {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) => {
                #[cfg(debug_assertions)]
                eprintln!("[modrinth] {base} 请求 {path} 失败: {err:#}");
                last_error = Some(err);
            }
            Err(_) => {
                #[cfg(debug_assertions)]
                eprintln!("[modrinth] {base} 请求 {path} 超时");
                last_error = Some(anyhow!("Modrinth 接口超时"));
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(last_error.unwrap_or_else(|| anyhow!("Modrinth 接口不可用")))
}

#[derive(Debug, Clone, Deserialize)]
struct MrSearchResponse {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    hits: Vec<MrHit>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    total_hits: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct MrHit {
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

#[derive(Debug, Clone, Default, Deserialize)]
struct MrHashes {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    sha1: String,
}

#[derive(Debug, Clone, Deserialize)]
struct MrFile {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    filename: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    size: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    primary: bool,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    hashes: MrHashes,
}

/// 优先取 Modrinth 标记的 primary 文件，没有时退回第一个。
fn primary_file(files: &[MrFile]) -> Option<&MrFile> {
    files
        .iter()
        .find(|file| file.primary && !file.url.trim().is_empty())
        .or_else(|| files.iter().find(|file| !file.url.trim().is_empty()))
}

#[derive(Debug, Clone, Deserialize)]
struct MrDependency {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    dependency_type: String,
}

#[derive(Debug, Clone, Deserialize)]
struct MrVersion {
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
    dependencies: Vec<MrDependency>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    files: Vec<MrFile>,
}

fn project_type(kind: &str) -> Result<&'static str> {
    match kind {
        "mods" => Ok("mod"),
        "resourcepacks" => Ok("resourcepack"),
        "shaders" => Ok("shader"),
        "modpacks" => Ok("modpack"),
        "datapacks" => Ok("datapack"),
        _ => bail!("该分类暂不支持 Modrinth：{kind}"),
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

/// 筛选值只接受字母数字、点、下划线与连字符，够覆盖版本号和分类名，
/// 拼进筛选表达式前先过滤掉引号等特殊字符，避免注入或语法错误。
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
        .collect()
}

/// 构造 Modrinth 官方接口的搜索筛选表达式（`new_filters`）。
/// 旧 `facets` 索引对 MC 1.20 返回 0 条结果，官方网页已改用 `game_versions` 新筛选。
fn search_filters(
    kind: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    category: Option<&str>,
) -> Result<String> {
    let mut filters = vec![format!(
        "project_types IN [\"{}\"]",
        project_type(kind)?
    )];
    if let Some(version) = game_version.filter(|v| !v.is_empty()) {
        filters.push(format!("game_versions IN [\"{}\"]", clean(version)));
    }
    if let Some(loader) = loader.and_then(loader_tag) {
        filters.push(format!("categories IN [\"{loader}\"]"));
    }
    if let Some(category) = category.filter(|c| !c.is_empty()) {
        filters.push(format!("categories IN [\"{}\"]", clean(category)));
    }
    Ok(filters.join(" AND "))
}

/// 旧版 `facets` 参数：MCIM 镜像不识别 `new_filters`（会忽略筛选返回全部项目），
/// 所以镜像请求只能继续用旧参数，其余版本结果与官方一致。
fn search_facets(
    kind: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    category: Option<&str>,
) -> Result<String> {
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
        facets.push(format!("[\"categories:{}\"]", clean(category)));
    }
    Ok(format!("[{}]", facets.join(",")))
}

/// 按来源构造搜索请求路径：官方用 `new_filters`，镜像用旧 `facets`。
#[allow(clippy::too_many_arguments)]
fn search_path(
    kind: &str,
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    category: Option<&str>,
    index: u32,
    page_size: u32,
    sort_field: u32,
    modern: bool,
) -> Result<String> {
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
            );
        if modern {
            pairs.append_pair(
                "new_filters",
                &search_filters(kind, game_version, loader, category)?,
            );
        } else {
            pairs.append_pair(
                "facets",
                &search_facets(kind, game_version, loader, category)?,
            );
        }
    }
    Ok(url
        .as_str()
        .strip_prefix(BASE)
        .unwrap_or("/")
        .to_string())
}

#[derive(Debug, Clone, Deserialize)]
struct MrTag {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    project_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    header: String,
}

/// 拉取 Modrinth 某资源类型下的分类标签，供类型筛选下拉使用。
pub async fn categories(client: &reqwest::Client, kind: &str) -> Result<Vec<String>> {
    let url = reqwest::Url::parse(&format!("{BASE}/tag/category"))?;
    let path = url
        .as_str()
        .strip_prefix(BASE)
        .unwrap_or("/")
        .to_string();
    let tags: Vec<MrTag> = get_api(client, &path).await?;
    let target = project_type(kind)?;
    let mut names: Vec<String> = if target == "datapack" {
        // Modrinth 的分类标签里没有 project_type=datapack：数据包沿用 mod 的分类体系
        const DATAPACK_CATEGORIES: &[&str] = &[
            "adventure",
            "cursed",
            "datapack",
            "equipment",
            "game-mechanics",
            "mobs",
            "technology",
            "utility",
            "worldgen",
        ];
        tags.into_iter()
            .filter(|tag| {
                tag.header == "categories"
                    && tag.project_type == "mod"
                    && DATAPACK_CATEGORIES.contains(&tag.name.as_str())
            })
            .map(|tag| tag.name)
            .collect()
    } else {
        tags.into_iter()
            .filter(|tag| tag.header == "categories" && tag.project_type == target)
            .map(|tag| tag.name)
            .collect()
    };
    names.sort();
    Ok(names)
}

fn map_search_response(response: MrSearchResponse, kind: &str) -> Result<CfSearchResult> {
    let expected = project_type(kind)?;
    let items = response
        .hits
        .into_iter()
        // Modrinth 搜索接口会把数据包项目的 project_type 标成 mod（数据包是带 datapack 类别的 mod 项目），
        // 不能按 hit.project_type == "datapack" 过滤，否则数据包结果会被全部丢掉
        .filter(|hit| {
            hit.project_type.is_empty()
                || hit.project_type == expected
                || (expected == "datapack" && hit.project_type == "mod")
        })
        .map(|hit| {
            let page_type = if expected == "datapack" {
                "datapack".to_string()
            } else if hit.project_type.is_empty() {
                expected.to_string()
            } else {
                hit.project_type.clone()
            };
            let slug = hit.slug.clone();
            let website_url = format!("https://modrinth.com/{}/{}", page_type, slug);
            CfProject {
                source: "modrinth".into(),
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
        })
        .collect();
    Ok(CfSearchResult {
        items,
        total: response.total_hits,
    })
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
    let mut last_error: Option<anyhow::Error> = None;
    for base in crate::sources::modrinth_api_bases() {
        // 官方接口支持 new_filters；MCIM 镜像会忽略 new_filters 直接返回全部项目，
        // 必须按来源选参数，否则镜像用户会看到未按版本 / 加载器筛选的结果
        let modern = base == BASE;
        let path = search_path(
            kind,
            query,
            game_version,
            loader,
            category,
            index,
            page_size,
            sort_field,
            modern,
        )?;
        match get_api_from_bases(client, &[base], &path, 12).await {
            Ok(response) => {
                let result = map_search_response(response, kind)?;
                // 镜像的旧 facets 对 MC 1.20 返回 0 条：再向官方 new_filters 试一次，
                // 官方可达时镜像用户也能搜到 1.20 的资源
                if !modern && result.total == 0 && game_version.map(str::trim) == Some("1.20") {
                    let official = search_path(
                        kind,
                        query,
                        game_version,
                        loader,
                        category,
                        index,
                        page_size,
                        sort_field,
                        true,
                    )?;
                    if let Ok(response) =
                        get_api_from_bases(client, &[BASE], &official, 8).await
                    {
                        if let Ok(fallback) = map_search_response(response, kind) {
                            if fallback.total > 0 {
                                return Ok(fallback);
                            }
                        }
                    }
                }
                return Ok(result);
            }
            Err(err) => last_error = Some(err),
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(last_error.unwrap_or_else(|| anyhow!("Modrinth 接口不可用")))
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
    let versions: Vec<MrVersion> = get_api(client, &path).await?;
    let mut files: Vec<CfFileView> = versions.into_iter().filter_map(version_view).collect();
    files.sort_by(|a, b| b.file_date.cmp(&a.file_date));
    files.truncate(25);
    Ok(files)
}

fn version_view(version: MrVersion) -> Option<CfFileView> {
    let file = version
        .files
        .iter()
        .find(|file| file.primary)
        .or_else(|| version.files.first())?;
    Some(CfFileView {
        id: version.id,
        name: if version.name.is_empty() {
            version.version_number
        } else {
            version.name
        },
        file_name: file.filename.clone(),
        file_date: version.date_published,
        size: file.size,
        download_url: if file.url.is_empty() {
            None
        } else {
            Some(file.url.clone())
        },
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
        disk_only: false,
        disk_platform: None,
        disk_url: None,
        disk_display: None,
        needs_link: false,
        links: Vec::new(),
    })
}

/// 按具体版本 ID 取文件，用于 `modrinth.com/mod/<slug>/version/<id>` 链接。
pub async fn version_file(
    client: &reqwest::Client,
    version_id: &str,
) -> Result<Option<CfFileView>> {
    let version_id = version_id.trim();
    if version_id.is_empty() || !version_id.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        bail!("Modrinth 版本 ID 无效");
    }
    let version: MrVersion = get_api(client, &format!("/version/{version_id}")).await?;
    Ok(version_view(version))
}

/// 哈希反查与最新版本查询的结果，用于插件的更新检查。
#[derive(Debug, Clone)]
pub struct HashMatch {
    pub project_id: String,
    pub version_id: String,
    pub version_number: String,
    pub date_published: String,
    /// 版本主文件的下载地址与校验信息；插件更新时直接用它们替换旧文件
    pub download_url: String,
    pub file_name: String,
    pub sha1: String,
}

fn match_from_version(version: MrVersion) -> HashMatch {
    let file = primary_file(&version.files);
    HashMatch {
        project_id: version.project_id,
        version_id: version.id,
        version_number: version.version_number,
        date_published: version.date_published,
        download_url: file.map(|item| item.url.clone()).unwrap_or_default(),
        file_name: file.map(|item| item.filename.clone()).unwrap_or_default(),
        sha1: file.map(|item| item.hashes.sha1.to_ascii_lowercase()).unwrap_or_default(),
    }
}

/// 按文件 SHA-1 反查 Modrinth 版本；未收录时返回 None。
pub async fn hash_match(client: &reqwest::Client, hash: &str) -> Option<HashMatch> {
    let hash = hash.trim().to_ascii_lowercase();
    if hash.len() != 40 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let version: MrVersion =
        get_api(client, &format!("/version_file/{hash}?algorithm=sha1"))
            .await
            .ok()?;
    Some(match_from_version(version))
}

/// 按文件名反查 Modrinth 版本：损坏的 jar 哈希已变，按文件名回退匹配。
/// 用去掉版本号与加载器词的名称搜索，再在候选项目的版本里找同名主文件。
pub async fn filename_match(
    client: &reqwest::Client,
    file_name: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Option<HashMatch> {
    let target = file_name.trim().to_ascii_lowercase();
    if !target.ends_with(".jar") || target.len() <= 4 {
        return None;
    }
    let stem = target.trim_end_matches(".jar");
    let tokens: Vec<&str> = stem
        .split(|ch: char| matches!(ch, '-' | '_' | ' ' | '.' | '+'))
        .filter(|token| {
            !token.is_empty()
                && !token.chars().any(|ch| ch.is_ascii_digit())
                && !matches!(
                    *token,
                    "forge" | "fabric" | "neoforge" | "quilt" | "mc" | "mod" | "release" | "beta"
                )
        })
        .collect();
    let query = if tokens.is_empty() {
        stem.to_string()
    } else {
        tokens.join(" ")
    };
    let found = search(client, "mod", &query, game_version, loader, None, 0, 5, 0)
        .await
        .ok()?;
    for item in found.items {
        // 搜索结果按相关度排序，仍要求项目名 / slug 至少命中一个文件名关键词，避免同名文件来自无关项目
        let title = item.name.to_lowercase();
        let slug = item.slug.to_lowercase();
        let relevant = tokens.is_empty()
            || tokens
                .iter()
                .any(|token| title.contains(token) || slug.contains(token));
        if !relevant {
            continue;
        }
        let path = format!("/project/{}/version", clean(&item.id));
        let Ok(versions) = get_api::<Vec<MrVersion>>(client, &path).await else {
            continue;
        };
        for version in versions {
            // 同名文件还必须是当前游戏版本与加载器可用的版本，不能拿不兼容的旧版本顶替
            let loader_ok = loader
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|tag| {
                    version
                        .loaders
                        .iter()
                        .any(|item| item.trim().eq_ignore_ascii_case(tag))
                })
                .unwrap_or(true);
            let game_ok = game_version
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|game| {
                    version.game_versions.is_empty()
                        || version
                            .game_versions
                            .iter()
                            .any(|item| item.trim().eq_ignore_ascii_case(game))
                })
                .unwrap_or(true);
            if !loader_ok || !game_ok {
                continue;
            }
            let Some(file) = version.files.iter().find(|file| {
                file.filename.eq_ignore_ascii_case(&target) && !file.url.trim().is_empty()
            }) else {
                continue;
            };
            return Some(HashMatch {
                project_id: version.project_id.clone(),
                version_id: version.id.clone(),
                version_number: version.version_number.clone(),
                date_published: version.date_published.clone(),
                download_url: file.url.clone(),
                file_name: file.filename.clone(),
                sha1: file.hashes.sha1.to_ascii_lowercase(),
            });
        }
    }
    None
}

fn json_array(items: &[String]) -> String {
    let list: Vec<String> = items.iter().map(|item| format!("\"{item}\"")).collect();
    format!("[{}]", list.join(","))
}

/// 构造 Modrinth 版本查询路径。加载器约束始终保留，不生成无过滤的查询。
fn release_query(id: &str, game_version: Option<&str>, loaders: &[String]) -> String {
    let mut url = reqwest::Url::parse(&format!("{BASE}/project/{id}/version"))
        .expect("Modrinth 基础地址应当合法");
    {
        let mut pairs = url.query_pairs_mut();
        if let Some(version) = game_version.filter(|value| !value.is_empty()) {
            pairs.append_pair("game_versions", &json_array(&[clean(version)]));
        }
        pairs.append_pair("loaders", &json_array(loaders));
    }
    url.as_str().strip_prefix(BASE).unwrap_or("/").to_string()
}

/// 在候选版本里按加载器与游戏版本再过滤一遍，优先正式版、同类按发布时间倒序。
/// 插件版本未标注 game_versions 时允许保留（兼容旧插件），但绝不放过其它加载器。
fn select_latest(
    mut versions: Vec<MrVersion>,
    game_version: Option<&str>,
    loaders: &[String],
) -> Option<MrVersion> {
    versions.retain(|version| {
        let loader_ok = version
            .loaders
            .iter()
            .any(|item| loaders.iter().any(|tag| item.trim().eq_ignore_ascii_case(tag)));
        let game_ok = match game_version.filter(|value| !value.is_empty()) {
            Some(game) => {
                version.game_versions.is_empty()
                    || version
                        .game_versions
                        .iter()
                        .any(|item| item.trim().eq_ignore_ascii_case(game))
            }
            None => true,
        };
        loader_ok && game_ok
    });
    versions.sort_by(|a, b| {
        let rank = |value: &MrVersion| match value.version_type.as_str() {
            "release" => 0,
            "beta" => 1,
            _ => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| b.date_published.cmp(&a.date_published))
    });
    versions.into_iter().next()
}

/// 取项目最新版本：优先正式版，其次 beta / alpha；同类按发布时间倒序。
/// 加载器约束不可为空；传入游戏版本时先按版本过滤，结果为空时仅去掉游戏版本过滤
/// 再按加载器查一次（兼容未标注游戏版本的插件），不会回退到所有加载器的版本。
pub async fn latest_release(
    client: &reqwest::Client,
    project_id: &str,
    game_version: Option<&str>,
    loaders: &[&str],
) -> Option<HashMatch> {
    let id = clean(project_id);
    let loaders: Vec<String> = loaders
        .iter()
        .map(|item| clean(item))
        .filter(|item| !item.is_empty())
        .collect();
    if id.is_empty() || loaders.is_empty() {
        return None;
    }
    let game_version = game_version
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(clean)
        .filter(|value| !value.is_empty());

    let path = release_query(&id, game_version.as_deref(), &loaders);
    let mut versions: Vec<MrVersion> = match get_api(client, &path).await {
        Ok(list) => list,
        Err(_) => return None,
    };
    if versions.is_empty() && game_version.is_some() {
        let fallback = release_query(&id, None, &loaders);
        versions = get_api(client, &fallback).await.ok()?;
    }
    let version = select_latest(versions, game_version.as_deref(), &loaders)?;
    Some(match_from_version(version))
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MrLicense {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MrGalleryItem {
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
struct MrDonation {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    platform: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MrTeamUser {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    username: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MrTeamMember {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    role: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    user: MrTeamUser,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MrProjectDetail {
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
    donation_urls: Vec<MrDonation>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    gallery: Vec<MrGalleryItem>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    license: Option<MrLicense>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    team: String,
}

/// 按项目 ID 取详情，用于下载页展示前置资源。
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
    let projects: Vec<MrProjectDetail> = get_api(client, &path).await?;
    Ok(projects
        .into_iter()
        .map(|project| {
            let page_type = if project.project_type.is_empty() {
                "mod".to_string()
            } else {
                project.project_type.clone()
            };
            let slug = project.slug.clone();
            let website_url = format!("https://modrinth.com/{}/{}", page_type, slug);
            let updated = if project.updated.is_empty() {
                project.date_modified
            } else {
                project.updated
            };
            CfProject {
                source: "modrinth".into(),
                id: project.id,
                name: project.title,
                slug,
                website_url,
                summary: project.description,
                download_count: project.downloads,
                class_id: 0,
                logo_url: project.icon_url.unwrap_or_default(),
                author: String::new(),
                updated,
                categories: project
                    .categories
                    .into_iter()
                    .filter(|name| loader_tag(name).is_none())
                    .collect(),
            }
        })
        .collect())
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

/// 把 Modrinth 项目详情、版本列表与团队成员映射成统一详情结构。
fn detail_from_raw(
    project: MrProjectDetail,
    versions: Vec<MrVersion>,
    members: Vec<MrTeamMember>,
) -> ProjectDetail {
    let page_type = if project.project_type.is_empty() {
        "mod".to_string()
    } else {
        project.project_type.clone()
    };
    let website = format!("https://modrinth.com/{}/{}", page_type, project.slug);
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
    for donation in &project.donation_urls {
        if let Some(url) = usable_link(Some(&donation.url)) {
            let label = if donation.platform.trim().is_empty() {
                "赞助".to_string()
            } else {
                format!("赞助（{}）", donation.platform.trim())
            };
            links.push(ProjectLink { label, url });
        }
    }
    let authors = members
        .into_iter()
        .filter(|member| !member.user.username.trim().is_empty())
        .map(|member| {
            let name = member.user.username.trim().to_string();
            ProjectAuthor {
                url: format!("https://modrinth.com/user/{name}"),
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
        source: "modrinth".into(),
        id: project.id,
        title: project.title,
        summary: project.description,
        body_format: "markdown".into(),
        body: project.body,
        icon_url: project.icon_url.unwrap_or_default(),
        website_url: website,
        published: project.published,
        updated: project.updated,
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

/// 外链解析用的轻量项目卡片：项目名、作者、简介、图标、主页。
/// 任何一步失败都返回 None，不阻塞文件解析。
pub async fn project_card(client: &reqwest::Client, project_id: &str) -> Option<CfProject> {
    let id = project_id.trim();
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        return None;
    }
    let project: MrProjectDetail = get_api(client, &format!("/project/{id}")).await.ok()?;
    let members: Vec<MrTeamMember> = if project.team.trim().is_empty() {
        Vec::new()
    } else {
        get_api_timeout::<Vec<MrTeamMember>>(
            client,
            &format!("/team/{}/members", project.team),
            6,
        )
        .await
        .unwrap_or_default()
    };
    let author = members
        .iter()
        .find(|member| member.role.eq_ignore_ascii_case("owner"))
        .or_else(|| members.first())
        .map(|member| member.user.username.trim().to_string())
        .unwrap_or_default();
    let page_type = if project.project_type.is_empty() {
        "mod".to_string()
    } else {
        project.project_type.clone()
    };
    let slug = project.slug.clone();
    let website_url = format!("https://modrinth.com/{page_type}/{slug}");
    let updated = if project.updated.is_empty() {
        project.date_modified
    } else {
        project.updated
    };
    Some(CfProject {
        source: "modrinth".into(),
        id: project.id,
        name: project.title,
        slug,
        website_url,
        summary: project.description,
        download_count: project.downloads,
        class_id: 0,
        logo_url: project.icon_url.unwrap_or_default(),
        author,
        updated,
        categories: project.categories,
    })
}

/// 获取 Modrinth 项目详情：简介 Markdown、图库、链接、作者与最近 30 个版本。
/// 版本或团队成员接口失败时不阻塞基础详情。
pub async fn project_detail(client: &reqwest::Client, project_id: &str) -> Result<ProjectDetail> {
    let id = project_id.trim();
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        bail!("无效的 Modrinth 项目 ID");
    }
    let project: MrProjectDetail = get_api(client, &format!("/project/{id}")).await?;
    let versions_path = format!("/project/{id}/version?limit=30");
    let members_path = format!("/team/{}/members", project.team);
    let (versions, members) = tokio::join!(
        async {
            get_api_timeout::<Vec<MrVersion>>(client, &versions_path, 8)
                .await
                .unwrap_or_default()
        },
        async {
            if project.team.trim().is_empty() {
                Vec::new()
            } else {
                get_api_timeout::<Vec<MrTeamMember>>(client, &members_path, 8)
                    .await
                    .unwrap_or_default()
            }
        }
    );
    Ok(detail_from_raw(project, versions, members))
}

#[cfg(test)]
mod tests {
    use super::{
        detail_from_raw, release_query, search_facets, search_filters, search_path, select_latest,
        MrProjectDetail, MrTeamMember, MrVersion,
    };
    use std::collections::HashMap;

    fn version(
        id: &str,
        version_type: &str,
        date: &str,
        game_versions: &[&str],
        loaders: &[&str],
    ) -> MrVersion {
        MrVersion {
            id: id.into(),
            project_id: "proj".into(),
            name: String::new(),
            version_number: id.into(),
            version_type: version_type.into(),
            date_published: date.into(),
            downloads: 0,
            changelog: String::new(),
            game_versions: game_versions.iter().map(|item| item.to_string()).collect(),
            loaders: loaders.iter().map(|item| item.to_string()).collect(),
            dependencies: Vec::new(),
            files: Vec::new(),
        }
    }

    /// 搜索筛选必须用 new_filters 的 game_versions：旧 facets 对 MC 1.20 返回 0 条，
    /// 且加载器 / 类型仍按 categories 过滤，与官方网页一致
    #[test]
    fn builds_new_search_filters() {
        assert_eq!(
            search_filters("mods", Some("1.20"), None, None).unwrap(),
            "project_types IN [\"mod\"] AND game_versions IN [\"1.20\"]"
        );
        assert_eq!(
            search_filters("mods", Some("1.20"), Some("forge"), Some("technology")).unwrap(),
            "project_types IN [\"mod\"] AND game_versions IN [\"1.20\"] AND categories IN [\"forge\"] AND categories IN [\"technology\"]"
        );
        assert_eq!(
            search_filters("modpacks", None, None, None).unwrap(),
            "project_types IN [\"modpack\"]"
        );
        assert_eq!(
            search_filters("datapacks", Some("1.20.1"), Some("neoforge"), None).unwrap(),
            "project_types IN [\"datapack\"] AND game_versions IN [\"1.20.1\"] AND categories IN [\"neoforge\"]"
        );
        // 引号 / 方括号等特殊字符会被过滤，不能破坏筛选表达式
        assert_eq!(
            search_filters("mods", Some("1.20\"] OR 1"), None, None).unwrap(),
            "project_types IN [\"mod\"] AND game_versions IN [\"1.20OR1\"]"
        );
        assert!(search_filters("worlds", Some("1.20"), None, None).is_err());
    }

    /// 官方用 new_filters，MCIM 镜像只能用旧 facets（镜像会忽略 new_filters）
    #[test]
    fn search_path_picks_params_per_source() {
        let official =
            search_path("mods", "", Some("1.20"), Some("forge"), None, 0, 20, 2, true).unwrap();
        assert!(official.contains("new_filters="));
        assert!(!official.contains("facets="));
        assert!(official.contains("game_versions"));

        let mirror =
            search_path("mods", "", Some("1.20"), Some("forge"), None, 0, 20, 2, false).unwrap();
        assert!(mirror.contains("facets="));
        assert!(!mirror.contains("new_filters="));
        assert!(mirror.contains("versions%3A1.20"));

        assert_eq!(
            search_facets("mods", Some("1.20.1"), Some("forge"), Some("technology")).unwrap(),
            "[[\"project_type:mod\"],[\"versions:1.20.1\"],[\"categories:forge\"],[\"categories:technology\"]]"
        );
    }

    #[test]
    fn selects_latest_for_matching_loader_and_version() {
        let versions = vec![
            version("old", "release", "2026-01-01", &["1.20.1"], &["paper"]),
            version("wrong-loader", "release", "2026-02-01", &["1.20.1"], &["fabric"]),
            version("new", "release", "2026-03-01", &["1.20.1"], &["paper", "spigot"]),
            version("other-game", "release", "2026-04-01", &["1.21.1"], &["paper"]),
        ];
        let loaders = vec!["paper".to_string(), "spigot".to_string()];
        let picked = select_latest(versions, Some("1.20.1"), &loaders).unwrap();
        assert_eq!(picked.id, "new");
    }

    #[test]
    fn allows_unversioned_plugin_but_skips_other_game_versions() {
        let versions = vec![
            version("other-game", "release", "2026-03-01", &["1.21.1"], &["paper"]),
            version("unversioned", "beta", "2026-02-01", &[], &["paper"]),
            version("wrong-loader", "release", "2026-04-01", &["1.20.1"], &["fabric"]),
        ];
        let loaders = vec!["paper".to_string()];
        let picked = select_latest(versions, Some("1.20.1"), &loaders).unwrap();
        assert_eq!(picked.id, "unversioned");
        assert!(select_latest(
            vec![version("other-game", "release", "2026-03-01", &["1.21.1"], &["paper"])],
            Some("1.20.1"),
            &loaders
        )
        .is_none());
    }

    /// 第一个源被墙挂起时必须在单源超时内切到下一个源，不能等底层 45 秒重试
    #[tokio::test]
    async fn times_out_blocked_source_and_falls_back_to_next() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 只接受连接、不回任何响应，模拟被墙后一直挂起
        let hanging = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hanging_addr = hanging.local_addr().unwrap();
        tokio::spawn(async move {
            let mut sockets = Vec::new();
            while let Ok((socket, _)) = hanging.accept().await {
                sockets.push(socket);
            }
        });

        let healthy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let healthy_addr = healthy.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = healthy.accept().await {
                let mut buffer = [0u8; 1024];
                let _ = socket.read(&mut buffer).await;
                let body = "{\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });

        #[derive(serde::Deserialize)]
        struct Sample {
            ok: bool,
        }

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let first = format!("http://{hanging_addr}");
        let second = format!("http://{healthy_addr}");
        let bases = [first.as_str(), second.as_str()];
        let started = std::time::Instant::now();
        let value: Sample = super::get_api_from_bases(&client, &bases, "/v2/test", 1)
            .await
            .unwrap();
        assert!(value.ok);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "单源超时未生效，耗时 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn release_query_keeps_loader_constraint() {
        let path = release_query(
            "proj",
            Some("1.20.1"),
            &["paper".to_string(), "spigot".to_string()],
        );
        let url = reqwest::Url::parse(&format!("https://api.modrinth.com/v2{path}")).unwrap();
        let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs.get("loaders").map(String::as_str),
            Some("[\"paper\",\"spigot\"]")
        );
        assert_eq!(
            pairs.get("game_versions").map(String::as_str),
            Some("[\"1.20.1\"]")
        );

        let fallback = release_query("proj", None, &["paper".to_string()]);
        let url = reqwest::Url::parse(&format!("https://api.modrinth.com/v2{fallback}")).unwrap();
        let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert!(pairs.get("game_versions").is_none());
        assert_eq!(pairs.get("loaders").map(String::as_str), Some("[\"paper\"]"));
    }

    #[test]
    fn maps_modrinth_detail_with_versions_and_team() {
        let project: MrProjectDetail = serde_json::from_str(
            r##"{
              "id": "AANobbMI",
              "title": "Sodium",
              "slug": "sodium",
              "project_type": "mod",
              "description": "A high-performance rendering engine",
              "body": "# Sodium\n\nImproves FPS.",
              "published": "2021-01-03T00:53:34Z",
              "updated": "2026-12-08T17:00:48Z",
              "downloads": 267319610,
              "followers": 43869,
              "categories": ["optimization", "fabric"],
              "loaders": ["fabric", "neoforge"],
              "game_versions": ["1.20.1", "1.21.1"],
              "icon_url": "https://cdn.modrinth.com/icon.webp",
              "source_url": "https://github.com/CaffeineMC/sodium",
              "issues_url": "https://github.com/CaffeineMC/sodium/issues",
              "donation_urls": [{"platform": "Ko-fi", "url": "https://caffeinemc.net/donate"}],
              "license": {"id": "MIT", "name": "MIT License", "url": "https://example.com/license"},
              "gallery": [{
                "url": "https://cdn.modrinth.com/a_350.webp",
                "raw_url": "https://cdn.modrinth.com/a.webp",
                "featured": true,
                "title": "Underwater Lighting",
                "description": "Smooth lighting"
              }],
              "team": "4reLOAKe"
            }"##,
        )
        .unwrap();
        let member: MrTeamMember = serde_json::from_str(
            r#"{"role":"Project Lead","user":{"username":"jellysquid3","avatar_url":"https://cdn.modrinth.com/user.png"}}"#,
        )
        .unwrap();
        let version: MrVersion = serde_json::from_str(
            r#"{
              "id": "Q5eO2uNw",
              "name": "Sodium 0.9.4 for Fabric 26.4",
              "version_number": "mc26.4-0.9.4-fabric",
              "version_type": "beta",
              "date_published": "2026-12-08T17:00:48Z",
              "downloads": 1020728,
              "changelog": "- Updated to Minecraft 26.4",
              "game_versions": ["26.4"],
              "loaders": ["fabric"],
              "files": []
            }"#,
        )
        .unwrap();
        let detail = detail_from_raw(project, vec![version], vec![member]);
        assert_eq!(detail.source, "modrinth");
        assert_eq!(detail.website_url, "https://modrinth.com/mod/sodium");
        assert_eq!(detail.body_format, "markdown");
        assert!(detail.body.contains("Improves FPS"));
        assert_eq!(detail.license, "MIT License");
        assert_eq!(detail.authors.len(), 1);
        assert_eq!(detail.authors[0].name, "jellysquid3");
        assert_eq!(detail.authors[0].role, "Project Lead");
        assert_eq!(detail.links.len(), 3);
        assert_eq!(detail.links[0].label, "源码仓库");
        assert_eq!(detail.gallery[0].url, "https://cdn.modrinth.com/a.webp");
        assert_eq!(detail.gallery[0].thumbnail, "https://cdn.modrinth.com/a_350.webp");
        assert_eq!(detail.versions[0].release_type, 2);
        assert_eq!(detail.versions[0].downloads, Some(1020728));
        assert_eq!(detail.versions[0].changelog_format, "markdown");
        assert!(detail.categories.contains(&"optimization".to_string()));
        assert!(!detail.categories.contains(&"fabric".to_string()));
    }

    /// 线上实测不少项目 license.url、gallery.title/description 等字段为显式 null，
    /// 必须按缺失处理，不能导致整个详情反序列化失败。
    #[test]
    fn tolerates_null_fields_in_project_detail() {
        let project: MrProjectDetail = serde_json::from_str(
            r##"{
              "id": "AANobbMI",
              "title": "Sodium",
              "slug": "sodium",
              "project_type": "mod",
              "description": "desc",
              "body": null,
              "published": "2021-01-03T00:53:34Z",
              "updated": "2026-12-08T17:00:48Z",
              "downloads": 1,
              "followers": 2,
              "categories": null,
              "loaders": ["fabric"],
              "game_versions": ["1.21.1"],
              "icon_url": null,
              "source_url": null,
              "issues_url": null,
              "wiki_url": null,
              "discord_url": null,
              "donation_urls": null,
              "gallery": [{
                "url": "https://cdn.modrinth.com/a_350.webp",
                "raw_url": "https://cdn.modrinth.com/a.webp",
                "featured": true,
                "title": null,
                "description": null
              }],
              "license": {"id": "MIT", "name": null, "url": null},
              "team": null
            }"##,
        )
        .unwrap();
        assert!(project.source_url.is_none());
        assert!(project.gallery[0].title.is_empty());
        assert!(project.license.as_ref().unwrap().url.is_empty());
        let detail = detail_from_raw(project, Vec::new(), Vec::new());
        assert_eq!(detail.license, "MIT");
        assert_eq!(detail.license_url, "");
        assert_eq!(detail.gallery.len(), 1);
        assert_eq!(detail.gallery[0].title, "");
        assert!(detail.links.is_empty());
    }
}
