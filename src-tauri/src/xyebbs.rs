//! XyeBBS（xyebbs.com）开发者 API 客户端。
//!
//! 接口文档：<https://www.xyebbs.com/developer/docs>
//! 资源 API 基础地址 `https://resource-api.xyeidc.com`，所有 `/api/**` 请求都需要
//! `Api-Key` 与 `Api-Secret`。XyeBBS 的使用条款明确禁止把密钥放进可下载客户端，
//! 所以凭证只从用户本机配置读取（设置页由用户自行填写，`Api-Secret` 落盘走 DPAPI 加密）。

use crate::config::Config;
use crate::curseforge::{CfFileView, CfProject, CfSearchResult, ExternalLink};
use crate::projectdetail::{
    DetailVersion, ProjectAuthor, ProjectDetail, ProjectLink,
};
use anyhow::{anyhow, bail, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE: &str = "https://resource-api.xyeidc.com";
const PAGE_SIZE: u32 = 20;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn credentials(cfg: &Config) -> Result<(String, String)> {
    let key = cfg.xyebbs_api_key.trim().to_string();
    let secret = cfg.xyebbs_api_secret.trim().to_string();
    if key.is_empty() || secret.is_empty() {
        bail!("请先在社区资源页点击「配置 XyeBBS 凭证」填写 API 凭证");
    }
    Ok((key, secret))
}

#[derive(Debug, Clone, Deserialize)]
struct XyResponse<T> {
    /// 成功响应可能省略 code/msg，只返回 data；存在时才按业务码处理
    #[serde(default)]
    code: Option<i64>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    msg: String,
    data: Option<T>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct XyPage<T> {
    #[serde(default)]
    data: Vec<T>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    per_page: u32,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    current_page: u32,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    total_pages: u32,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    count: u64,
}

async fn parse_response<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    let status = resp.status();
    let text = resp.text().await?;
    let value: XyResponse<T> = serde_json::from_str(&text).map_err(|err| {
        anyhow!(
            "XyeBBS 返回异常（HTTP {}）：{}（{}）",
            status.as_u16(),
            text.chars().take(160).collect::<String>(),
            err
        )
    })?;
    match value.code {
        None | Some(200) => value.data.ok_or_else(|| anyhow!("XyeBBS 接口返回空数据")),
        Some(401) => bail!("XyeBBS 凭证无效或已过期，请重新配置凭证"),
        Some(404) => bail!("XyeBBS 凭证无效或资源不存在"),
        Some(501) => bail!(
            "XyeBBS 拒绝了请求：{}",
            if value.msg.trim().is_empty() {
                "没有权限或未开放下载".to_string()
            } else {
                value.msg
            }
        ),
        Some(other) => bail!("XyeBBS 接口错误（{}）：{}", other, value.msg),
    }
}

async fn get_api<T: DeserializeOwned>(
    client: &reqwest::Client,
    cfg: &Config,
    path: &str,
    query: &[(&str, String)],
) -> Result<T> {
    let (key, secret) = credentials(cfg)?;
    let mut url = reqwest::Url::parse(&format!("{BASE}{path}"))?;
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            if !value.is_empty() {
                pairs.append_pair(name, value);
            }
        }
    }
    let resp = client
        .get(url)
        .header("Api-Key", key)
        .header("Api-Secret", secret)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    parse_response::<T>(resp).await
}

async fn post_api<T: DeserializeOwned>(
    client: &reqwest::Client,
    cfg: &Config,
    path: &str,
) -> Result<T> {
    let (key, secret) = credentials(cfg)?;
    let resp = client
        .post(format!("{BASE}{path}"))
        .header("Api-Key", key)
        .header("Api-Secret", secret)
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    parse_response::<T>(resp).await
}

fn resource_type(kind: &str) -> Result<u32> {
    match kind {
        "modpacks" => Ok(2),
        "mods" => Ok(4),
        "shaders" => Ok(28),
        "datapacks" => Ok(29),
        "resourcepacks" => Ok(30),
        "worlds" => Ok(31),
        "languages" => Ok(34),
        _ => bail!("该分类暂不支持 XyeBBS：{kind}"),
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

/// 分类列表（版本 / 核心）做短时缓存：搜索时按名称查 ID，避免每次请求都重新拉。
struct ClassCacheEntry {
    at: u64,
    items: Vec<(u32, String)>,
}

static CLASS_CACHE: OnceLock<Mutex<HashMap<String, ClassCacheEntry>>> = OnceLock::new();

async fn class_list(
    client: &reqwest::Client,
    cfg: &Config,
    kind: &str,
    resource_type_id: u32,
) -> Result<Vec<(u32, String)>> {
    let key = format!("{kind}:{resource_type_id}");
    let cache = CLASS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(&key) {
            if now_unix().saturating_sub(entry.at) < 600 {
                return Ok(entry.items.clone());
            }
        }
    }
    let path = format!("/api/class_type/{kind}");
    let mut items: Vec<(u32, String)> = Vec::new();
    let mut page = 1u32;
    loop {
        let page_data: XyPage<XyNamed> = get_api(
            client,
            cfg,
            &path,
            &[
                ("resourceTypeId", resource_type_id.to_string()),
                ("page", page.to_string()),
                ("per", "200".to_string()),
            ],
        )
        .await?;
        for item in page_data.data {
            items.push((item.id, item.name));
        }
        if page >= page_data.total_pages.max(1) || page >= 3 {
            break;
        }
        page += 1;
    }
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            key,
            ClassCacheEntry {
                at: now_unix(),
                items: items.clone(),
            },
        );
    }
    Ok(items)
}

async fn lookup_class_id(
    client: &reqwest::Client,
    cfg: &Config,
    kind: &str,
    resource_type_id: u32,
    name: &str,
) -> Option<u32> {
    let wanted = name.trim().to_ascii_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let items = class_list(client, cfg, kind, resource_type_id).await.ok()?;
    items
        .into_iter()
        .find(|(_, item)| item.trim().to_ascii_lowercase() == wanted)
        .map(|(id, _)| id)
}

#[derive(Debug, Clone, Deserialize, Default)]
struct XyNamed {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u32,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct XyLink {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(default, rename = "linkType", deserialize_with = "crate::projectdetail::null_to_default")]
    link_type: String,
    #[serde(default, rename = "displayType", deserialize_with = "crate::projectdetail::null_to_default")]
    display_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    info: String,
    #[serde(default, rename = "orderNum", deserialize_with = "crate::projectdetail::null_to_default")]
    order_num: i32,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct XyResource {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    identify: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    english_name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    /// 接口可能返回字符串、数组或 null，按 Value 宽松读取
    #[serde(default)]
    custom_tags: Option<Value>,
    #[serde(default)]
    logo_img_uuid: Option<String>,
    #[serde(default)]
    logo_img_url: Option<String>,
    #[serde(default)]
    owner: Option<Value>,
    #[serde(default)]
    meta: Option<Value>,
    #[serde(default)]
    stat: Option<Value>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    tags: Vec<XyNamed>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    versions: Vec<XyNamed>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    cores: Vec<XyNamed>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    links: Vec<XyLink>,
    #[serde(default)]
    create_date: Option<String>,
    #[serde(default)]
    update_date: Option<String>,
}

fn value_str(value: &Option<Value>, keys: &[&str]) -> String {
    let Some(Value::Object(map)) = value else {
        return String::new();
    };
    for key in keys {
        if let Some(text) = map.get(*key).and_then(|item| item.as_str()) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

fn value_u64(value: &Option<Value>, keys: &[&str]) -> u64 {
    let Some(Value::Object(map)) = value else {
        return 0;
    };
    for key in keys {
        match map.get(*key) {
            Some(Value::Number(number)) => {
                if let Some(count) = number.as_u64() {
                    return count;
                }
            }
            Some(Value::String(text)) => {
                if let Ok(count) = text.trim().parse::<u64>() {
                    return count;
                }
            }
            _ => {}
        }
    }
    0
}

fn logo_url(resource: &XyResource) -> String {
    if let Some(url) = resource
        .logo_img_url
        .as_deref()
        .map(str::trim)
        .filter(|value| value.starts_with("http"))
    {
        return url.to_string();
    }
    resource
        .logo_img_uuid
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|uuid| format!("https://resource-api.xyeidc.com/client/members/pics/{uuid}/mini"))
        .unwrap_or_default()
}

fn resource_website(resource: &XyResource) -> String {
    let identify = resource.identify.trim();
    if identify.is_empty() {
        format!("https://www.xyebbs.com/resources/{}", resource.id)
    } else {
        format!("https://www.xyebbs.com/res-id/{identify}")
    }
}

fn resource_categories(resource: &XyResource) -> Vec<String> {
    let mut categories: Vec<String> = Vec::new();
    for tag in &resource.tags {
        let name = tag.name.trim();
        if !name.is_empty() && !categories.iter().any(|item| item == name) {
            categories.push(name.to_string());
        }
    }
    if categories.is_empty() {
        if let Some(value) = resource.custom_tags.as_ref() {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Array(items) => items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(";"),
                _ => String::new(),
            };
            for part in text.split([';', ',', '，']) {
                let name = part.trim();
                if !name.is_empty() && !categories.iter().any(|item| item == name) {
                    categories.push(name.to_string());
                }
            }
        }
    }
    for core in &resource.cores {
        let name = core.name.trim();
        if !name.is_empty()
            && loader_tag(&name.to_ascii_lowercase()).is_none()
            && !categories.iter().any(|item| item == name)
        {
            categories.push(name.to_string());
        }
    }
    categories
}

fn resource_to_project(resource: XyResource) -> CfProject {
    let author = value_str(&resource.owner, &["name", "nickname", "username", "nickName"]);
    let downloads = value_u64(&resource.stat, &["downloadCount", "downloads", "download_count"]);
    let updated = resource
        .update_date
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            let meta = value_str(&resource.meta, &["updateDate", "updatedAt", "updateTime"]);
            (!meta.is_empty()).then_some(meta)
        })
        .or_else(|| resource.create_date.clone())
        .unwrap_or_default();
    let name = if resource.name.trim().is_empty() {
        resource.english_name.clone()
    } else {
        resource.name.clone()
    };
    CfProject {
        source: "xyebbs".into(),
        id: resource.id.to_string(),
        name,
        slug: resource.identify.clone(),
        website_url: resource_website(&resource),
        summary: resource.description.clone(),
        download_count: downloads,
        class_id: 0,
        logo_url: logo_url(&resource),
        author,
        updated,
        categories: resource_categories(&resource),
    }
}

pub async fn search(
    client: &reqwest::Client,
    cfg: &Config,
    kind: &str,
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    _category: Option<&str>,
    index: u32,
    sort_field: u32,
) -> Result<CfSearchResult> {
    let type_id = resource_type(kind)?;
    let page = index / PAGE_SIZE + 1;
    let sort_by = match sort_field {
        3 => "UPDATE_DATE",
        6 => "DOWNLOAD_COUNT",
        _ => "HOT",
    };
    let mut pairs: Vec<(&str, String)> = vec![
        ("resourceTypeId", type_id.to_string()),
        ("page", page.to_string()),
        ("per", PAGE_SIZE.to_string()),
        ("sortBy", sort_by.to_string()),
        (
            "includes",
            "owner;meta;stat;versions;cores;tags;latestRelease".to_string(),
        ),
    ];
    if !query.trim().is_empty() {
        pairs.push(("name", query.trim().to_string()));
    }
    if let Some(version) = game_version.filter(|value| !value.trim().is_empty()) {
        if let Some(id) = lookup_class_id(client, cfg, "versions", type_id, version).await {
            pairs.push(("versions", id.to_string()));
        }
    }
    if let Some(loader) = loader.and_then(loader_tag) {
        if let Some(id) = lookup_class_id(client, cfg, "cores", type_id, loader).await {
            pairs.push(("cores", id.to_string()));
        }
    }
    let page_data: XyPage<XyResource> =
        get_api(client, cfg, "/api/resources", &pairs).await?;
    let items = page_data
        .data
        .into_iter()
        .map(resource_to_project)
        .collect();
    Ok(CfSearchResult {
        items,
        total: page_data.count,
    })
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct XyRelease {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    resource_id: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    label: String,
    #[serde(default, rename = "type", deserialize_with = "crate::projectdetail::null_to_default")]
    release_type: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    channel: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    notes: String,
    #[serde(default)]
    file_uuid: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    file_type: Option<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    download_count: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    versions: Vec<XyNamed>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    cores: Vec<XyNamed>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    links: Vec<XyLink>,
    #[serde(default)]
    create_date: Option<String>,
    #[serde(default)]
    update_date: Option<String>,
}

fn link_platform_label(platform: &str) -> &'static str {
    match platform.to_ascii_uppercase().as_str() {
        "QUARK" => "夸克网盘",
        "BAIDU_PAN" => "百度网盘",
        "PAN123" => "123 云盘",
        "LAN_ZOU" => "蓝奏云",
        "XUN_LEI" => "迅雷网盘",
        "GITHUB" => "GitHub",
        "CF" => "CurseForge",
        "MR" => "Modrinth",
        "DIRECT" => "直接下载",
        _ => "外部链接",
    }
}

fn release_date(release: &XyRelease) -> String {
    release
        .create_date
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| release.update_date.clone())
        .unwrap_or_default()
}

fn release_to_file(release: XyRelease) -> CfFileView {
    let label = if release.label.trim().is_empty() {
        format!("版本 {}", release.id)
    } else {
        release.label.clone()
    };
    let has_file = release
        .file_uuid
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    let date = release_date(&release);
    let links: Vec<ExternalLink> = release
        .links
        .into_iter()
        .filter(|link| link.url.trim().starts_with("http"))
        .map(|link| ExternalLink {
            platform: link.link_type.trim().to_string(),
            url: link.url.trim().to_string(),
            info: link.info.trim().to_string(),
            display: link.display_type.trim().to_string(),
        })
        .collect();
    let primary_link = links.first().map(|link| link.url.clone());
    let file_name = release
        .file_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if has_file {
                label.clone()
            } else if !links.is_empty() {
                format!("{label}（{}）", link_platform_label(&links[0].platform))
            } else {
                label.clone()
            }
        });
    let loaders: Vec<String> = release
        .cores
        .iter()
        .map(|item| item.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    CfFileView {
        id: release.id.to_string(),
        name: label,
        file_name,
        file_date: date,
        size: 0,
        download_url: if has_file { None } else { primary_link },
        game_versions: release.versions.into_iter().map(|item| item.name).collect(),
        loaders,
        release_type: match release.channel.to_ascii_uppercase().as_str() {
            "RELEASE" => 1,
            "BETA" | "PREVIEW" => 2,
            "ALPHA" => 3,
            _ => 1,
        },
        is_server_pack: release.release_type.eq_ignore_ascii_case("SERVER"),
        server_pack_file_id: None,
        dependencies: Vec::new(),
        disk_only: false,
        disk_platform: None,
        disk_url: None,
        disk_display: None,
        needs_link: has_file,
        links,
    }
}

async fn fetch_releases(
    client: &reqwest::Client,
    cfg: &Config,
    resource_id: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Result<Vec<XyRelease>> {
    let path = format!("/api/resources/{resource_id}/releases");
    let page_data: XyPage<XyRelease> = get_api(
        client,
        cfg,
        &path,
        &[
            ("page", "1".to_string()),
            ("per", "50".to_string()),
            ("includes", "versions;cores;links".to_string()),
        ],
    )
    .await?;
    let wanted_version = game_version
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let wanted_loader = loader
        .and_then(loader_tag)
        .map(|value| value.to_string());
    let mut list: Vec<XyRelease> = page_data
        .data
        .into_iter()
        .filter(|release| {
            // 版本 / 核心列表为空说明发布者没有标注，按“未知”保留，
            // 不能因为筛选项不匹配就把整个版本列表清空
            let version_ok = wanted_version.as_ref().is_none_or(|wanted| {
                release.versions.is_empty()
                    || release
                        .versions
                        .iter()
                        .any(|item| item.name.trim().eq_ignore_ascii_case(wanted))
            });
            let loader_ok = wanted_loader.as_ref().is_none_or(|wanted| {
                release.cores.is_empty()
                    || release
                        .cores
                        .iter()
                        .any(|item| item.name.trim().eq_ignore_ascii_case(wanted))
            });
            version_ok && loader_ok
        })
        .collect();
    list.sort_by(|a, b| release_date(b).cmp(&release_date(a)));
    Ok(list)
}

pub async fn files(
    client: &reqwest::Client,
    cfg: &Config,
    resource_id: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Result<Vec<CfFileView>> {
    let list = fetch_releases(client, cfg, resource_id, game_version, loader).await?;
    Ok(list.into_iter().map(release_to_file).collect())
}

/// 站内文件：按用户点击下载时再申请临时地址。
pub async fn file_link(
    client: &reqwest::Client,
    cfg: &Config,
    resource_id: &str,
    release_id: &str,
) -> Result<String> {
    let path = format!("/api/resources/{resource_id}/releases/{release_id}/file/download");
    post_api::<String>(client, cfg, &path).await
}

/// 测试当前配置里的 XyeBBS 凭证是否可用。
pub async fn test_credential(client: &reqwest::Client, cfg: &Config) -> Result<bool> {
    let _: XyPage<Value> = get_api(
        client,
        cfg,
        "/api/class_type/tags",
        &[("page", "1".to_string()), ("per", "10".to_string())],
    )
    .await?;
    Ok(true)
}

fn detail_from_resource(resource: XyResource, releases: Vec<XyRelease>) -> ProjectDetail {
    let author_name = value_str(&resource.owner, &["name", "nickname", "username", "nickName"]);
    let authors = if author_name.is_empty() {
        Vec::new()
    } else {
        vec![ProjectAuthor {
            name: author_name,
            role: "创作者".into(),
            avatar_url: String::new(),
            url: String::new(),
        }]
    };
    let links = resource
        .links
        .iter()
        .filter(|link| link.url.trim().starts_with("http"))
        .map(|link| ProjectLink {
            label: if link.info.trim().is_empty() {
                link_platform_label(&link.link_type).to_string()
            } else {
                link.info.trim().to_string()
            },
            url: link.url.trim().to_string(),
        })
        .collect();
    let versions = releases
        .into_iter()
        .map(|release| {
            let date = release_date(&release);
            DetailVersion {
            id: release.id.to_string(),
            name: if release.label.trim().is_empty() {
                format!("版本 {}", release.id)
            } else {
                release.label.clone()
            },
            version_number: release.label,
            date,
            release_type: match release.channel.to_ascii_uppercase().as_str() {
                "RELEASE" => 1,
                "BETA" | "PREVIEW" => 2,
                "ALPHA" => 3,
                _ => 1,
            },
            downloads: (release.download_count > 0).then_some(release.download_count),
            game_versions: release.versions.into_iter().map(|item| item.name).collect(),
            loaders: release
                .cores
                .into_iter()
                .map(|item| item.name.to_ascii_lowercase())
                .collect(),
            changelog_format: if release.notes.trim().is_empty() {
                "text".into()
            } else {
                "markdown".into()
            },
            changelog: release.notes,
            }
        })
        .collect();
    let body = value_str(
        &resource.meta,
        &["body", "content", "introduction", "description"],
    );
    let body = if body.trim().is_empty() {
        resource.description.clone()
    } else {
        body
    };
    let game_versions = resource.versions.iter().map(|item| item.name.clone()).collect();
    let loaders = resource
        .cores
        .iter()
        .map(|item| item.name.to_ascii_lowercase())
        .collect();
    ProjectDetail {
        source: "xyebbs".into(),
        id: resource.id.to_string(),
        title: if resource.name.trim().is_empty() {
            resource.english_name.clone()
        } else {
            resource.name.clone()
        },
        summary: resource.description.clone(),
        body_format: "text".into(),
        body,
        icon_url: logo_url(&resource),
        website_url: resource_website(&resource),
        published: resource.create_date.clone().unwrap_or_default(),
        updated: resource.update_date.clone().unwrap_or_default(),
        downloads: value_u64(&resource.stat, &["downloadCount", "downloads", "download_count"]),
        followers: 0,
        license: String::new(),
        license_url: String::new(),
        loaders,
        game_versions,
        categories: resource_categories(&resource),
        authors,
        links,
        gallery: Vec::new(),
        versions,
    }
}

/// XyeBBS 详情：正文与版本分支。凭证从本机配置读取（详情缓存命中时不会走到这里）。
pub async fn project_detail(client: &reqwest::Client, id: &str) -> Result<ProjectDetail> {
    let cfg = crate::config::load();
    let resource: XyResource = get_api(
        client,
        &cfg,
        &format!("/api/resources/{id}"),
        &[(
            "includes",
            "owner;meta;stat;tags;versions;cores;links;latestRelease".to_string(),
        )],
    )
    .await?;
    let releases = fetch_releases(client, &cfg, id, None, None)
        .await
        .unwrap_or_default();
    Ok(detail_from_resource(resource, releases))
}

#[cfg(test)]
mod tests {
    use super::{
        release_to_file, resource_to_project, XyLink, XyNamed, XyRelease, XyResource,
    };
    use serde_json::json;

    #[test]
    fn maps_resource_with_owner_and_stat() {
        let resource: XyResource = serde_json::from_value(json!({
            "id": 37418,
            "identify": "TUPN",
            "name": "涅槃",
            "description": "魔法整合包",
            "logoImgUuid": "4a6e4f8e",
            "owner": {"name": "墨言"},
            "stat": {"downloadCount": 121961},
            "tags": [{"id": 22, "name": "魔法"}, {"id": 26, "name": "任务"}],
            "cores": [{"id": 8, "name": "Forge"}],
            "versions": [{"id": 88, "name": "1.20.1"}],
            "updateDate": "2026-12-24"
        }))
        .unwrap();
        let project = resource_to_project(resource);
        assert_eq!(project.source, "xyebbs");
        assert_eq!(project.website_url, "https://www.xyebbs.com/res-id/TUPN");
        assert_eq!(project.author, "墨言");
        assert_eq!(project.download_count, 121961);
        assert_eq!(project.logo_url, "https://resource-api.xyeidc.com/client/members/pics/4a6e4f8e/mini");
        assert_eq!(project.categories, vec!["魔法", "任务"]);
        assert_eq!(project.updated, "2026-12-24");
    }

    #[test]
    fn release_with_internal_file_needs_temporary_link() {
        let release: XyRelease = serde_json::from_value(json!({
            "id": 649,
            "resourceId": 42,
            "label": "1.0.0",
            "type": "CLIENT",
            "channel": "RELEASE",
            "notes": "首个版本",
            "fileUuid": "abc",
            "fileName": "pack.mrpack",
            "downloadCount": 12,
            "versions": [{"id": 88, "name": "1.20.1"}],
            "cores": [{"id": 25, "name": "Fabric"}],
            "links": [],
            "createDate": "2026-12-01 10:00:00"
        }))
        .unwrap();
        let file = release_to_file(release);
        assert!(file.needs_link);
        assert!(file.download_url.is_none());
        assert_eq!(file.file_name, "pack.mrpack");
        assert_eq!(file.release_type, 1);
        assert_eq!(file.game_versions, vec!["1.20.1"]);
    }

    #[test]
    fn release_with_netdisk_links_keeps_platform() {
        let release: XyRelease = serde_json::from_value(json!({
            "id": 650,
            "label": "2.0.2",
            "type": "CLIENT",
            "channel": "RELEASE",
            "notes": "",
            "fileUuid": null,
            "fileName": null,
            "links": [
                {"id": 1, "linkType": "QUARK", "displayType": "URL_QR_CODE", "url": "https://pan.quark.cn/s/abc", "info": "夸克"},
                {"id": 2, "linkType": "BAIDU_PAN", "displayType": "URL", "url": "https://pan.baidu.com/s/xyz", "info": "百度"}
            ],
            "versions": [{"id": 88, "name": "1.20.1"}],
            "cores": [{"id": 8, "name": "Forge"}],
            "createDate": "2026-12-27 21:00:00"
        }))
        .unwrap();
        let file = release_to_file(release);
        assert!(!file.needs_link);
        assert_eq!(file.links.len(), 2);
        assert_eq!(file.links[0].platform, "QUARK");
        assert_eq!(file.download_url.as_deref(), Some("https://pan.quark.cn/s/abc"));
        assert!(file.file_name.contains("夸克网盘"));
    }

    #[test]
    fn parses_success_response_without_code_and_with_null_fields() {
        let raw = r#"{"data":{"data":[{"id":1209,"uuid":"bd1039e1","identify":"ImTwilightDLC","resourceTypeId":29,"memberId":3198,"groupId":null,"name":"暮色森林","englishName":null,"description":null,"customTags":[],"logoImgUuid":null,"tags":null,"versions":null,"cores":null,"links":null,"owner":{"name":"作者"},"stat":null,"meta":null}],"perPage":20,"currentPage":1,"totalPages":1,"count":1}}"#;
        let value: super::XyResponse<super::XyPage<super::XyResource>> =
            serde_json::from_str(raw).unwrap();
        assert!(value.code.is_none());
        let page = value.data.unwrap();
        assert_eq!(page.count, 1);
        let project = super::resource_to_project(page.data.into_iter().next().unwrap());
        assert_eq!(project.name, "暮色森林");
        assert_eq!(project.id, "1209");
        assert_eq!(project.author, "作者");
        assert_eq!(project.website_url, "https://www.xyebbs.com/res-id/ImTwilightDLC");
    }

    #[test]
    fn links_platform_serialization_default() {
        let link = XyLink::default();
        assert!(link.link_type.is_empty());
        let named = XyNamed::default();
        assert_eq!(named.id, 0);
    }
}
