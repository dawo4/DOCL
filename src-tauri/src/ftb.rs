//! FTB 模组整合包源：搜索、版本列表与一键导入。
//!
//! FTB 公开接口已迁移到 <https://api.feed-the-beast.com/v1/modpacks/public>，
//! 旧域名 api.modpacks.ch 返回的版本列表已停留在旧版本且拿不到更新日志与文件，
//! 因此统一使用新接口（返回的下载地址包含 files.feed-the-beast.com 与
//! edge.forgecdn.net，后者还会走 MCIM 镜像）。
//! 原生包数量不多（约 100 个），首次搜索时并发拉取详情并缓存到数据目录，
//! 之后按关键词 / 版本 / 加载器在本地筛选与分页，避免把搜索抖动传给源站。

use crate::config::{self, Config};
use crate::curseforge::{CfFileView, CfProject, CfSearchResult};
use crate::download::{self, ProgressState};
use crate::modpack::{self, ImportOptions, ImportResult, PackFilePreview, PackPreview};
use crate::projectdetail::{
    DetailVersion, GalleryImage, ProjectAuthor, ProjectDetail, ProjectLink,
};
use anyhow::{anyhow, bail, Context, Result};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::AppHandle;

const BASE: &str = "https://api.feed-the-beast.com/v1/modpacks/public";
const PAGE_SIZE: usize = 20;
const CACHE_FILE: &str = "ftb-packs.json";
const CACHE_TTL_SECS: u64 = 6 * 3600;

/* ---------- 源站响应 ---------- */

#[derive(Debug, Clone, Deserialize, Default)]
struct RawAuthor {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(rename = "type", default, deserialize_with = "crate::projectdetail::null_to_default")]
    kind: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    website: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawLink {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    link: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawArt {
    #[serde(rename = "type", default, deserialize_with = "crate::projectdetail::null_to_default")]
    kind: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawTag {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawTarget {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    version: String,
    #[serde(rename = "type", default, deserialize_with = "crate::projectdetail::null_to_default")]
    kind: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawFile {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    path: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    mirrors: Vec<String>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    sha1: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    size: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    clientonly: bool,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    serveronly: bool,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    optional: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawVersion {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(rename = "type", default, deserialize_with = "crate::projectdetail::null_to_default")]
    kind: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    updated: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    targets: Vec<RawTarget>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    files: Vec<RawFile>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawPack {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    synopsis: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    installs: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    plays: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    updated: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    released: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    authors: Vec<RawAuthor>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    art: Vec<RawArt>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    tags: Vec<RawTag>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    links: Vec<RawLink>,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    versions: Vec<RawVersion>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct RawChangelog {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    content: String,
}

#[derive(Debug, Deserialize)]
struct RawAll {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    packs: Vec<u64>,
}

/* ---------- 缓存 ---------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FtbPackSummary {
    id: u64,
    name: String,
    synopsis: String,
    author: String,
    logo_url: String,
    website_url: String,
    installs: u64,
    updated: u64,
    tags: Vec<String>,
    game_versions: Vec<String>,
    loaders: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedPacks {
    refreshed: u64,
    packs: Vec<FtbPackSummary>,
}

impl FtbPackSummary {
    fn to_project(&self) -> CfProject {
        CfProject {
            source: "ftb".into(),
            id: self.id.to_string(),
            name: self.name.clone(),
            slug: modpack::slugify(&self.name),
            website_url: self.website_url.clone(),
            summary: self.synopsis.clone(),
            download_count: self.installs,
            class_id: 4471,
            logo_url: self.logo_url.clone(),
            author: self.author.clone(),
            updated: unix_to_iso(self.updated),
            categories: self.tags.clone(),
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    config::data_dir().join("cache").join(CACHE_FILE)
}

fn read_cache(path: &Path) -> Option<CachedPacks> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_cache(path: &Path, cached: &CachedPacks) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(cached) {
        let _ = config::write_atomic(path, &bytes);
    }
}

/* ---------- 纯函数 ---------- */

/// 把 Unix 秒转成前端 `formatDate` 能直接解析的 ISO 时间。
pub fn unix_to_iso(ts: u64) -> String {
    if ts == 0 {
        return String::new();
    }
    let days = (ts / 86_400) as i64;
    let secs = ts % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

fn version_meta(version: &RawVersion) -> (String, String, String) {
    let game = version
        .targets
        .iter()
        .find(|target| target.kind.eq_ignore_ascii_case("game"))
        .map(|target| target.version.trim().to_string())
        .unwrap_or_default();
    let loader_target = version
        .targets
        .iter()
        .find(|target| target.kind.eq_ignore_ascii_case("modloader"));
    let loader = loader_target
        .map(|target| target.name.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let loader_version = loader_target
        .map(|target| target.version.trim().to_string())
        .unwrap_or_default();
    (game, loader, loader_version)
}

fn release_number(kind: &str) -> i32 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "beta" => 2,
        "alpha" => 3,
        _ => 1,
    }
}

/// FTB 的 `path` 是目录（如 `./config`）、`name` 是文件名，拼成整合包内的相对路径。
fn ftb_relative_path(file: &RawFile) -> Option<String> {
    let name = file.name.trim().replace('\\', "/");
    let name = name.trim_start_matches('/');
    if name.is_empty() {
        return None;
    }
    let dir = file.path.trim().replace('\\', "/");
    let dir = dir.trim_start_matches("./").trim_matches('/');
    let path = if dir.is_empty() || dir == "." {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    };
    if path.starts_with('/')
        || path.contains(':')
        || path.split('/').any(|part| part == ".." || part.is_empty())
    {
        return None;
    }
    Some(path)
}

#[derive(Debug, Clone)]
struct BuiltFile {
    path: String,
    downloads: Vec<String>,
    sha1: Option<String>,
    size: u64,
    optional: bool,
    client_env: &'static str,
    server_env: &'static str,
}

struct BuiltIndex {
    files: Vec<BuiltFile>,
    total_bytes: u64,
    optional_count: u32,
    server_skips: u32,
}

fn env_label(value: &str) -> &'static str {
    match value {
        "optional" => "optional",
        "unsupported" => "unsupported",
        _ => "required",
    }
}

fn build_index_files(version: &RawVersion, server: bool) -> BuiltIndex {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut total_bytes = 0u64;
    let mut optional_count = 0u32;
    let mut server_skips = 0u32;
    for file in &version.files {
        let client_env = env_label(if file.serveronly {
            "unsupported"
        } else if file.optional {
            "optional"
        } else {
            "required"
        });
        let server_env = env_label(if file.clientonly {
            "unsupported"
        } else if file.optional {
            "optional"
        } else {
            "required"
        });
        if !server && client_env == "unsupported" {
            continue;
        }
        if server && server_env == "unsupported" {
            continue;
        }
        if server_env == "unsupported" {
            server_skips = server_skips.saturating_add(1);
        }
        let Some(path) = ftb_relative_path(file) else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let mut downloads: Vec<String> = Vec::new();
        for url in std::iter::once(&file.url).chain(file.mirrors.iter()) {
            let trimmed = url.trim();
            if !trimmed.is_empty() && !downloads.iter().any(|item| item == trimmed) {
                downloads.push(trimmed.to_string());
            }
        }
        if downloads.is_empty() {
            continue;
        }
        let optional = if server {
            server_env == "optional"
        } else {
            client_env == "optional"
        };
        let sha1 = {
            let value = file.sha1.trim();
            (!value.is_empty()).then(|| value.to_ascii_lowercase())
        };
        total_bytes = total_bytes.saturating_add(file.size);
        if optional {
            optional_count = optional_count.saturating_add(1);
        }
        files.push(BuiltFile {
            path,
            downloads,
            sha1,
            size: file.size,
            optional,
            client_env,
            server_env,
        });
    }
    BuiltIndex {
        files,
        total_bytes,
        optional_count,
        server_skips,
    }
}

fn built_files_to_index(files: &[BuiltFile]) -> Vec<Value> {
    files
        .iter()
        .map(|file| {
            let mut hashes = serde_json::Map::new();
            if let Some(sha1) = &file.sha1 {
                hashes.insert("sha1".into(), Value::String(sha1.clone()));
            }
            json!({
                "path": file.path,
                "downloads": file.downloads,
                "hashes": Value::Object(hashes),
                "fileSize": file.size,
                "env": {
                    "client": file.client_env,
                    "server": file.server_env,
                },
            })
        })
        .collect()
}

fn pack_summary(raw: &RawPack) -> FtbPackSummary {
    let author = raw
        .authors
        .iter()
        .map(|item| item.name.trim())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join("、");
    let logo_url = raw
        .art
        .iter()
        .find(|item| item.kind.eq_ignore_ascii_case("square"))
        .or_else(|| raw.art.iter().find(|item| item.kind.eq_ignore_ascii_case("icon")))
        .or_else(|| raw.art.first())
        .map(|item| item.url.trim().to_string())
        .unwrap_or_default();
    let tags: Vec<String> = raw
        .tags
        .iter()
        .map(|tag| tag.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let mut game_versions: Vec<String> = Vec::new();
    let mut loaders: Vec<String> = Vec::new();
    for version in &raw.versions {
        let (game, loader, _) = version_meta(version);
        if !game.is_empty() && !game_versions.iter().any(|item| item == &game) {
            game_versions.push(game);
        }
        if !loader.is_empty() && !loaders.iter().any(|item| item == &loader) {
            loaders.push(loader);
        }
    }
    FtbPackSummary {
        id: raw.id,
        name: raw.name.clone(),
        synopsis: raw.synopsis.clone(),
        author,
        logo_url,
        website_url: format!("https://www.feed-the-beast.com/modpacks/{}", raw.id),
        installs: if raw.installs > 0 { raw.installs } else { raw.plays },
        updated: raw.updated,
        tags,
        game_versions,
        loaders,
    }
}

fn filter_sort_packs(
    packs: &[FtbPackSummary],
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    offset: u32,
    sort_field: u32,
) -> CfSearchResult {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|token| token.to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect();
    let game = game_version.map(str::trim).filter(|value| !value.is_empty());
    let loader = loader
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let mut list: Vec<FtbPackSummary> = packs
        .iter()
        .filter(|pack| {
            if let Some(game) = game {
                if !pack
                    .game_versions
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(game))
                {
                    return false;
                }
            }
            if let Some(loader) = &loader {
                let ok = pack
                    .loaders
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(loader));
                if !ok {
                    return false;
                }
            }
            if tokens.is_empty() {
                return true;
            }
            let haystack = format!(
                "{} {} {} {} {}",
                pack.name,
                pack.synopsis,
                pack.author,
                pack.tags.join(" "),
                pack.game_versions.join(" ")
            )
            .to_ascii_lowercase();
            tokens.iter().all(|token| haystack.contains(token))
        })
        .cloned()
        .collect();
    list.sort_by(|a, b| {
        if sort_field == 3 {
            b.updated
                .cmp(&a.updated)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        } else {
            b.installs
                .cmp(&a.installs)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }
    });
    let total = list.len() as u64;
    let items: Vec<CfProject> = list
        .into_iter()
        .skip(offset as usize)
        .take(PAGE_SIZE)
        .map(|pack| pack.to_project())
        .collect();
    CfSearchResult { items, total }
}

fn parse_pack_id(raw: &str) -> Result<u64> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| anyhow!("无效的 FTB 整合包 ID"))
}

fn parse_version_id(raw: &str) -> Result<u64> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| anyhow!("无效的 FTB 版本 ID"))
}

/* ---------- 网络 ---------- */

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    path: &str,
) -> Result<T> {
    let url = format!("{BASE}{path}");
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        download::get_json::<T>(client, &url, false),
    )
    .await
    .map_err(|_| anyhow!("FTB 接口超时，请检查网络或代理"))?;
    outcome.with_context(|| format!("请求 FTB 接口失败：{path}"))
}

async fn fetch_pack(client: &reqwest::Client, id: u64) -> Result<RawPack> {
    let pack: RawPack = get_json(client, &format!("/modpack/{id}")).await?;
    if pack.id == 0 {
        bail!("FTB 没有返回这个整合包（ID {id}）");
    }
    Ok(pack)
}

async fn fetch_version(
    client: &reqwest::Client,
    pack_id: u64,
    version_id: u64,
) -> Result<RawVersion> {
    let version: RawVersion = get_json(client, &format!("/modpack/{pack_id}/{version_id}")).await?;
    if version.id == 0 {
        bail!("FTB 没有返回这个整合包版本（{pack_id}/{version_id}）");
    }
    Ok(version)
}

async fn fetch_all_summaries(client: &reqwest::Client) -> Result<Vec<FtbPackSummary>> {
    let all: RawAll = get_json(client, "/modpack/all").await?;
    if all.packs.is_empty() {
        bail!("FTB 没有返回整合包列表");
    }
    let client_ref = client.clone();
    let fetched: Vec<FtbPackSummary> = stream::iter(all.packs.into_iter().map(|id| {
        let client = client_ref.clone();
        async move { fetch_pack(&client, id).await.ok().map(|raw| pack_summary(&raw)) }
    }))
    .buffer_unordered(12)
    .filter_map(|item| async move { item })
    .collect()
    .await;
    if fetched.is_empty() {
        bail!("获取 FTB 整合包列表失败，请检查网络或代理");
    }
    Ok(fetched)
}

async fn load_summaries(
    client: &reqwest::Client,
    force: bool,
) -> Result<Vec<FtbPackSummary>> {
    let path = cache_path();
    if !force {
        if let Some(cached) = read_cache(&path) {
            if now_unix().saturating_sub(cached.refreshed) < CACHE_TTL_SECS
                && !cached.packs.is_empty()
            {
                return Ok(cached.packs);
            }
        }
    }
    match fetch_all_summaries(client).await {
        Ok(packs) => {
            write_cache(
                &path,
                &CachedPacks {
                    refreshed: now_unix(),
                    packs: packs.clone(),
                },
            );
            Ok(packs)
        }
        Err(error) => {
            if let Some(cached) = read_cache(&path) {
                if !cached.packs.is_empty() {
                    return Ok(cached.packs);
                }
            }
            Err(error)
        }
    }
}

/* ---------- 对外接口 ---------- */

pub async fn search(
    client: &reqwest::Client,
    _cfg: &Config,
    query: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
    index: u32,
    sort_field: u32,
    force: bool,
) -> Result<CfSearchResult> {
    let packs = load_summaries(client, force).await?;
    Ok(filter_sort_packs(
        &packs,
        query,
        game_version,
        loader,
        index,
        sort_field,
    ))
}

pub async fn files(
    client: &reqwest::Client,
    pack_id: &str,
    game_version: Option<&str>,
    loader: Option<&str>,
) -> Result<Vec<CfFileView>> {
    let id = parse_pack_id(pack_id)?;
    let pack = fetch_pack(client, id).await?;
    let game = game_version.map(str::trim).filter(|value| !value.is_empty());
    let loader = loader
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let slug = modpack::slugify(&pack.name);
    let mut rows: Vec<(u64, CfFileView)> = Vec::new();
    for version in &pack.versions {
        let (mc, version_loader, _) = version_meta(version);
        if let Some(game) = game {
            if !mc.eq_ignore_ascii_case(game) {
                continue;
            }
        }
        if let Some(loader) = &loader {
            if !version_loader.eq_ignore_ascii_case(loader) {
                continue;
            }
        }
        let loaders = if version_loader.is_empty() {
            Vec::new()
        } else {
            vec![version_loader.clone()]
        };
        let mut game_versions = Vec::new();
        if !mc.is_empty() {
            game_versions.push(mc);
        }
        if !version_loader.is_empty() {
            game_versions.push(version_loader);
        }
        rows.push((
            version.updated,
            CfFileView {
                id: version.id.to_string(),
                name: version.name.clone(),
                file_name: format!("{slug}-{}.zip", version.name),
                file_date: unix_to_iso(version.updated),
                size: 0,
                download_url: Some(format!("ftb://{}/{}", id, version.id)),
                game_versions,
                loaders,
                release_type: release_number(&version.kind),
                is_server_pack: false,
                server_pack_file_id: None,
                dependencies: Vec::new(),
                disk_only: false,
                disk_platform: None,
                disk_url: None,
                disk_display: None,
                needs_link: false,
                links: Vec::new(),
            },
        ));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

pub async fn preview(client: &reqwest::Client, pack_id: &str, version_id: &str) -> Result<PackPreview> {
    let id = parse_pack_id(pack_id)?;
    let vid = parse_version_id(version_id)?;
    let (pack, version) = tokio::try_join!(fetch_pack(client, id), fetch_version(client, id, vid))?;
    let (game_version, loader, loader_version) = version_meta(&version);
    let built = build_index_files(&version, false);
    let loader_supported = crate::install::is_supported_loader(&loader);
    let mut warnings = Vec::new();
    if game_version.is_empty() {
        warnings.push("缺少 Minecraft 版本信息".into());
    }
    if loader.is_empty() {
        warnings.push("缺少加载器信息，只能按原版导入".into());
    } else if !loader_supported {
        warnings.push(format!(
            "该整合包使用{}加载器，启动器暂不支持自动安装。文件会全部导入并保留，但直接启动不会加载模组",
            crate::install::loader_display_name(&loader)
        ));
    }
    let files: Vec<PackFilePreview> = built
        .files
        .iter()
        .take(40)
        .map(|file| PackFilePreview {
            path: file.path.clone(),
            size: file.size,
            url: file.downloads.first().cloned(),
            required: !file.optional,
        })
        .collect();
    Ok(PackPreview {
        format: "ftb".into(),
        name: pack.name.clone(),
        version: version.name.clone(),
        game_version,
        loader: if loader.is_empty() {
            "vanilla".into()
        } else {
            loader
        },
        loader_version: (!loader_version.is_empty()).then_some(loader_version),
        detected_parent: None,
        file_count: built.files.len() as u32,
        download_bytes: built.total_bytes,
        override_bytes: 0,
        files,
        warnings,
        suggested_id: modpack::slugify(&format!("{}-{}", pack.name, version.name)),
        server_skips: built.server_skips,
        server_like: false,
        optional_count: built.optional_count,
        loader_supported,
    })
}

fn loader_dependency_key(loader: &str) -> String {
    match loader {
        "fabric" => "fabric-loader".into(),
        "quilt" => "quilt-loader".into(),
        other => other.to_string(),
    }
}

/// 把 FTB 版本转换成临时的 Modrinth `.mrpack` 再交给现有导入流程，
/// 复用版本隔离、加载器安装、下载重试与自包含收尾。
pub async fn import(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    pack_id: &str,
    version_id: &str,
    options: &ImportOptions,
    progress: Arc<ProgressState>,
) -> Result<ImportResult> {
    let id = parse_pack_id(pack_id)?;
    let vid = parse_version_id(version_id)?;
    progress.set_message("正在读取 FTB 整合包信息…");
    let (pack, version) = tokio::try_join!(fetch_pack(client, id), fetch_version(client, id, vid))?;
    let (game_version, loader, loader_version) = version_meta(&version);
    if game_version.is_empty() {
        bail!("FTB 整合包缺少 Minecraft 版本信息");
    }
    let built = build_index_files(&version, options.server);
    if built.files.is_empty() {
        bail!("FTB 整合包没有可下载的文件");
    }
    let mut dependencies = serde_json::Map::new();
    dependencies.insert("minecraft".into(), Value::String(game_version.clone()));
    if !loader.is_empty() {
        if loader_version.is_empty() {
            bail!("FTB 整合包缺少加载器版本信息");
        }
        dependencies.insert(
            loader_dependency_key(&loader),
            Value::String(loader_version.clone()),
        );
    }
    let index = json!({
        "formatVersion": 1,
        "game": "minecraft",
        "versionId": version.name,
        "name": pack.name,
        "summary": pack.synopsis,
        "files": built_files_to_index(&built.files),
        "dependencies": dependencies,
    });

    let dir = config::data_dir().join("temp");
    std::fs::create_dir_all(&dir).context("创建 FTB 临时目录失败")?;
    let tmp = dir.join(format!(
        "ftb-{id}-{vid}-{}.mrpack",
        uuid::Uuid::new_v4()
    ));
    {
        let file = std::fs::File::create(&tmp).context("创建 FTB 临时整合包失败")?;
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "modrinth.index.json",
            zip::write::SimpleFileOptions::default(),
        )
        .context("写入 FTB 整合包清单失败")?;
        zip.write_all(serde_json::to_string(&index)?.as_bytes())?;
        zip.finish()?;
    }

    let mut import_options = options.clone();
    if import_options
        .icon_url
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        let logo = pack_summary(&pack).logo_url;
        if !logo.is_empty() {
            import_options.icon_url = Some(logo);
        }
    }
    if import_options
        .source_label
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        import_options.source_label = Some("FTB".into());
    }
    let path = tmp.to_string_lossy().to_string();
    let result = modpack::import(app, client, cfg, &path, &import_options, progress).await;
    let _ = std::fs::remove_file(&tmp);
    result
}

/* ---------- 详情页 ---------- */

fn usable_ftb_url(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with("https://") || value.starts_with("http://") {
        Some(value.to_string())
    } else {
        None
    }
}

fn ftb_art_title(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "square" | "icon" => "封面图标".into(),
        "splash" => "宣传图".into(),
        "banner" => "横幅".into(),
        "media" => "媒体图".into(),
        "social-twitter" => "社交分享图".into(),
        "social-open-graph" => "链接预览图".into(),
        other if !other.is_empty() => other.to_string(),
        _ => "图片".into(),
    }
}

fn build_detail(pack: &RawPack, changelogs: &HashMap<u64, String>) -> ProjectDetail {
    let summary = pack_summary(pack);
    let mut versions: Vec<&RawVersion> = pack.versions.iter().collect();
    versions.sort_by(|a, b| b.updated.cmp(&a.updated));
    versions.truncate(20);
    let detail_versions = versions
        .into_iter()
        .map(|version| {
            let (mc, loader, _) = version_meta(version);
            let changelog = changelogs.get(&version.id).cloned().unwrap_or_default();
            DetailVersion {
                id: version.id.to_string(),
                name: version.name.clone(),
                version_number: version.name.clone(),
                date: unix_to_iso(version.updated),
                release_type: release_number(&version.kind),
                downloads: None,
                game_versions: if mc.is_empty() { Vec::new() } else { vec![mc] },
                loaders: if loader.is_empty() { Vec::new() } else { vec![loader] },
                changelog_format: if changelog.trim().is_empty() {
                    "text".into()
                } else {
                    "markdown".into()
                },
                changelog,
            }
        })
        .collect();
    let authors = pack
        .authors
        .iter()
        .filter_map(|author| {
            let name = author.name.trim();
            if name.is_empty() {
                return None;
            }
            Some(ProjectAuthor {
                name: name.to_string(),
                role: if author.kind.eq_ignore_ascii_case("team") {
                    "团队".into()
                } else {
                    "作者".into()
                },
                avatar_url: String::new(),
                url: usable_ftb_url(&author.website).unwrap_or_default(),
            })
        })
        .collect();
    let links = pack
        .links
        .iter()
        .filter_map(|link| {
            let url = usable_ftb_url(&link.link)?;
            Some(ProjectLink {
                label: if link.name.trim().is_empty() {
                    "相关链接".into()
                } else {
                    link.name.trim().to_string()
                },
                url,
            })
        })
        .collect();
    let gallery = pack
        .art
        .iter()
        .filter_map(|art| {
            let url = usable_ftb_url(&art.url)?;
            Some(GalleryImage {
                thumbnail: url.clone(),
                url,
                title: ftb_art_title(&art.kind),
                description: String::new(),
                featured: art.kind.eq_ignore_ascii_case("splash"),
            })
        })
        .collect();
    ProjectDetail {
        source: "ftb".into(),
        id: pack.id.to_string(),
        title: summary.name,
        summary: summary.synopsis,
        body_format: "markdown".into(),
        body: pack.description.clone(),
        icon_url: summary.logo_url,
        website_url: summary.website_url,
        published: unix_to_iso(pack.released),
        updated: unix_to_iso(pack.updated),
        downloads: if pack.installs > 0 {
            pack.installs
        } else {
            pack.plays
        },
        followers: 0,
        license: String::new(),
        license_url: String::new(),
        loaders: summary.loaders,
        game_versions: summary.game_versions,
        categories: summary.tags,
        authors,
        links,
        gallery,
        versions: detail_versions,
    }
}

/// 获取 FTB 整合包详情：Markdown 简介、宣传图、链接与最近 20 个版本的更新日志。
/// 单个版本的更新日志失败时只留空，不影响整体。
pub async fn project_detail(client: &reqwest::Client, pack_id: &str) -> Result<ProjectDetail> {
    let id = parse_pack_id(pack_id)?;
    let pack = fetch_pack(client, id).await?;
    let mut latest: Vec<RawVersion> = pack.versions.clone();
    latest.sort_by(|a, b| b.updated.cmp(&a.updated));
    latest.truncate(20);
    let client_ref = client.clone();
    let pairs: Vec<(u64, String)> = stream::iter(latest.into_iter().map(|version| {
        let client = client_ref.clone();
        async move {
            let path = format!("/modpack/{id}/{}/changelog", version.id);
            let content = get_json::<RawChangelog>(&client, &path)
                .await
                .map(|item| item.content)
                .unwrap_or_default();
            (version.id, content)
        }
    }))
    .buffer_unordered(8)
    .collect()
    .await;
    let changelogs: HashMap<u64, String> = pairs.into_iter().collect();
    Ok(build_detail(&pack, &changelogs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(id: u64, name: &str, installs: u64, updated: u64, loaders: &[&str]) -> FtbPackSummary {
        FtbPackSummary {
            id,
            name: name.into(),
            synopsis: format!("{name} 简介"),
            author: "FTB".into(),
            logo_url: String::new(),
            website_url: String::new(),
            installs,
            updated,
            tags: vec!["Tech".into()],
            game_versions: vec!["1.20.1".into()],
            loaders: loaders.iter().map(|item| item.to_string()).collect(),
        }
    }

    #[test]
    fn parses_real_ftb_pack_json() {
        let raw: RawPack = serde_json::from_str(
            r#"{
              "id": 126,
              "name": "FTB Presents Direwolf20 1.21",
              "synopsis": "A classic kitchen sink pack",
              "installs": 47169,
              "updated": 1724968268,
              "status": "success",
              "authors": [{"id": 8, "name": "FTB Team"}],
              "art": [
                {"type": "square", "url": "https://example.com/square.png"},
                {"type": "splash", "url": "https://example.com/splash.png"}
              ],
              "tags": [{"id": 1, "name": "Tech"}],
              "versions": [{
                "id": 12482,
                "name": "1.0.0",
                "type": "release",
                "updated": 1724968268,
                "targets": [
                  {"name": "neoforge", "version": "21.1.51", "type": "modloader"},
                  {"name": "minecraft", "version": "1.21.1", "type": "game"}
                ]
              }]
            }"#,
        )
        .unwrap();
        let summary = pack_summary(&raw);
        assert_eq!(summary.logo_url, "https://example.com/square.png");
        assert_eq!(summary.author, "FTB Team");
        assert_eq!(summary.game_versions, vec!["1.21.1"]);
        assert_eq!(summary.loaders, vec!["neoforge"]);
        let project = summary.to_project();
        assert_eq!(project.source, "ftb");
        assert_eq!(project.updated, "2024-08-29T21:51:08Z");
        assert!(project.website_url.ends_with("/modpacks/126"));
    }

    #[test]
    fn parses_real_ftb_version_files_json() {
        let raw: RawVersion = serde_json::from_str(
            r#"{
              "id": 2,
              "name": "1.1.0",
              "type": "release",
              "updated": 1585685206,
              "targets": [
                {"version": "14.23.5.2846", "name": "forge", "type": "modloader"},
                {"version": "1.12.2", "name": "minecraft", "type": "game"}
              ],
              "files": [{
                "path": "./config",
                "name": "a.cfg",
                "url": "https://dist.modpacks.ch/a.cfg",
                "mirrors": [],
                "sha1": "a1fedc7a2e2798cf7577052db895d16a5c23aa6d",
                "size": 701,
                "type": "config",
                "clientonly": true,
                "serveronly": false,
                "optional": false
              }]
            }"#,
        )
        .unwrap();
        let built = build_index_files(&raw, false);
        assert_eq!(built.files.len(), 1);
        assert_eq!(built.files[0].path, "config/a.cfg");
        let index = built_files_to_index(&built.files);
        assert_eq!(index[0]["downloads"][0], "https://dist.modpacks.ch/a.cfg");
        assert_eq!(index[0]["env"]["server"], "unsupported");
    }

    #[test]
    fn formats_unix_time_as_iso() {
        assert_eq!(unix_to_iso(0), "");
        assert_eq!(unix_to_iso(1_584_739_200), "2020-03-20T21:20:00Z");
        assert_eq!(unix_to_iso(1_724_968_268), "2024-08-29T21:51:08Z");
    }

    #[test]
    fn builds_safe_ftb_relative_paths() {
        let file = |path: &str, name: &str| RawFile {
            path: path.into(),
            name: name.into(),
            url: "https://example.com/a".into(),
            ..Default::default()
        };
        assert_eq!(
            ftb_relative_path(&file("./config", "a.cfg")).as_deref(),
            Some("config/a.cfg")
        );
        assert_eq!(
            ftb_relative_path(&file(".", "root.txt")).as_deref(),
            Some("root.txt")
        );
        assert_eq!(
            ftb_relative_path(&file("./mods", "../evil.jar")),
            None
        );
        assert_eq!(ftb_relative_path(&file("./mods", "C:/evil.jar")), None);
    }

    #[test]
    fn filters_and_paginates_ftb_packs() {
        let packs = vec![
            summary(1, "FTB Academy", 100, 1000, &["forge"]),
            summary(2, "FTB Direwolf", 300, 3000, &["neoforge"]),
            summary(3, "Skyblock Tech", 200, 2000, &["fabric"]),
        ];
        let popular = filter_sort_packs(&packs, "", Some("1.20.1"), None, 0, 2);
        assert_eq!(popular.total, 3);
        assert_eq!(popular.items[0].name, "FTB Direwolf");
        assert_eq!(popular.items[0].source, "ftb");

        let by_loader = filter_sort_packs(&packs, "", None, Some("forge"), 0, 2);
        assert_eq!(by_loader.total, 1);
        assert_eq!(by_loader.items[0].id, "1");

        let by_query = filter_sort_packs(&packs, "skyblock", None, None, 0, 3);
        assert_eq!(by_query.total, 1);
        assert_eq!(by_query.items[0].name, "Skyblock Tech");

        let second_page = filter_sort_packs(&packs, "", None, None, 20, 2);
        assert_eq!(second_page.items.len(), 0);
        assert_eq!(second_page.total, 3);
    }

    #[test]
    fn converts_version_files_to_mrpack_index() {
        let version = RawVersion {
            id: 7,
            name: "1.2.0".into(),
            targets: vec![
                RawTarget {
                    name: "forge".into(),
                    version: "47.4.0".into(),
                    kind: "modloader".into(),
                },
                RawTarget {
                    name: "minecraft".into(),
                    version: "1.20.1".into(),
                    kind: "game".into(),
                },
            ],
            files: vec![
                RawFile {
                    path: "./mods".into(),
                    name: "a.jar".into(),
                    url: "https://example.com/a.jar".into(),
                    mirrors: vec!["https://mirror.example.com/a.jar".into()],
                    sha1: "ABCDEF".into(),
                    size: 10,
                    ..Default::default()
                },
                RawFile {
                    path: "./mods".into(),
                    name: "server.jar".into(),
                    url: "https://example.com/server.jar".into(),
                    size: 20,
                    serveronly: true,
                    ..Default::default()
                },
                RawFile {
                    path: "./config".into(),
                    name: "c.cfg".into(),
                    url: "https://example.com/c.cfg".into(),
                    size: 5,
                    optional: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let meta = version_meta(&version);
        assert_eq!(meta, ("1.20.1".into(), "forge".into(), "47.4.0".into()));
        let built = build_index_files(&version, false);
        assert_eq!(built.files.len(), 2);
        assert_eq!(built.total_bytes, 15);
        assert_eq!(built.optional_count, 1);
        let index = built_files_to_index(&built.files);
        assert_eq!(index[0]["path"], "mods/a.jar");
        assert_eq!(index[0]["downloads"].as_array().unwrap().len(), 2);
        assert_eq!(index[0]["hashes"]["sha1"], "abcdef");
        assert_eq!(index[0]["env"]["server"], "required");
        assert_eq!(index[1]["env"]["client"], "optional");
    }

    #[test]
    fn maps_ftb_detail_with_gallery_links_and_changelog() {
        let raw: RawPack = serde_json::from_str(
            r##"{
              "id": 126,
              "name": "FTB Presents Direwolf20 1.21",
              "synopsis": "A classic kitchen sink pack",
              "description": "# Direwolf20 1.21\n\nA new chapter.",
              "installs": 47169,
              "plays": 239118,
              "updated": 1724968268,
              "released": 1721000000,
              "authors": [{"name": "FTB Team", "type": "team"}],
              "links": [
                {"name": "Issue Tracker", "link": "https://github.com/FTBTeam/issues"},
                {"name": "Bad", "link": "javascript:alert(1)"}
              ],
              "art": [
                {"type": "square", "url": "https://apps.modpacks.ch/logo.png"},
                {"type": "splash", "url": "https://apps.modpacks.ch/splash.png"}
              ],
              "tags": [{"name": "Tech"}, {"name": "Exploration"}],
              "versions": [
                {
                  "id": 12482,
                  "name": "1.0.0",
                  "type": "release",
                  "updated": 1724968268,
                  "targets": [
                    {"name": "neoforge", "version": "21.1.51", "type": "modloader"},
                    {"name": "minecraft", "version": "1.21.1", "type": "game"}
                  ]
                }
              ]
            }"##,
        )
        .unwrap();
        let mut changelogs = HashMap::new();
        changelogs.insert(12482, "## 1.0.0\n\n- The Pack!".to_string());
        let detail = build_detail(&raw, &changelogs);
        assert_eq!(detail.source, "ftb");
        assert_eq!(detail.body_format, "markdown");
        assert!(detail.body.contains("A new chapter"));
        assert_eq!(detail.icon_url, "https://apps.modpacks.ch/logo.png");
        assert_eq!(detail.website_url, "https://www.feed-the-beast.com/modpacks/126");
        assert_eq!(detail.downloads, 47169);
        assert!(detail.published.starts_with("2024-07-"));
        assert_eq!(detail.authors[0].role, "团队");
        assert_eq!(detail.links.len(), 1);
        assert_eq!(detail.links[0].label, "Issue Tracker");
        assert_eq!(detail.gallery.len(), 2);
        assert_eq!(detail.gallery[0].title, "封面图标");
        assert!(detail.gallery[1].featured);
        assert_eq!(detail.categories, vec!["Tech", "Exploration"]);
        assert_eq!(detail.loaders, vec!["neoforge"]);
        assert_eq!(detail.game_versions, vec!["1.21.1"]);
        assert_eq!(detail.versions[0].changelog, "## 1.0.0\n\n- The Pack!");
        assert_eq!(detail.versions[0].changelog_format, "markdown");
        assert_eq!(detail.versions[0].release_type, 1);
        assert_eq!(detail.versions[0].loaders, vec!["neoforge"]);
    }
}
