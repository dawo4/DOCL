//! 下载源测速：并发请求各源的小文件，给出延迟与可用性，
//! 方便用户判断当前网络适合官方源还是镜像源。

use futures::future::join_all;
use serde::Serialize;
use std::time::{Duration, Instant};
use tauri::State;

use crate::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct SourceProbe {
    pub id: String,
    pub name: String,
    /// mojang = 游戏文件与加载器；mod = CurseForge / Modrinth 接口
    pub group: String,
    pub url: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub bytes: usize,
    /// 失败原因，成功时为空
    pub error: String,
}

/// (id, 名称, 分组, 探测地址)
const SOURCES: &[(&str, &str, &str, &str)] = &[
    (
        "mojang",
        "Mojang 官方",
        "mojang",
        "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
    ),
    (
        "bmclapi",
        "BMCLAPI 镜像",
        "mojang",
        "https://bmclapi2.bangbang93.com/mc/game/version_manifest_v2.json",
    ),
    (
        "bmclapi_alt",
        "BMCLAPI 备用域名",
        "mojang",
        "https://bmclapi.bangbang93.com/mc/game/version_manifest_v2.json",
    ),
    (
        "forge_maven",
        "Forge Maven 官方",
        "mojang",
        "https://maven.minecraftforge.net/releases/net/minecraftforge/forge/maven-metadata.xml",
    ),
    (
        "bmclapi_maven",
        "BMCLAPI Maven",
        "mojang",
        "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/maven-metadata.xml",
    ),
    (
        "cernet_maven",
        "CERNET 镜像",
        "mojang",
        "https://mirrors.cernet.edu.cn/bmclapi/net/minecraftforge/forge/maven-metadata.xml",
    ),
    (
        "fabric_maven",
        "Fabric Maven 官方",
        "mojang",
        "https://maven.fabricmc.net/net/fabricmc/fabric-loader/maven-metadata.xml",
    ),
    (
        "bmclapi_fabric_meta",
        "BMCLAPI Fabric Meta",
        "mojang",
        "https://bmclapi2.bangbang93.com/fabric-meta/v2/versions",
    ),
    (
        "neoforge_maven",
        "NeoForge Maven 官方",
        "mojang",
        "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml",
    ),
    (
        "bmclapi_neoforge_maven",
        "BMCLAPI NeoForge Maven",
        "mojang",
        "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/maven-metadata.xml",
    ),
    (
        "quilt_maven",
        "Quilt Maven 官方",
        "mojang",
        "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-loader/maven-metadata.xml",
    ),
    (
        "bmclapi_quilt_meta",
        "BMCLAPI Quilt Meta",
        "mojang",
        "https://bmclapi2.bangbang93.com/quilt-meta/v3/versions/loader",
    ),
    (
        "mojang_runtime",
        "Mojang Java 运行时清单",
        "runtime",
        "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json",
    ),
    (
        "adoptium",
        "Eclipse Temurin（Adoptium）",
        "runtime",
        "https://api.adoptium.net/v3/info/available_releases",
    ),
    (
        "zulu",
        "Azul Zulu",
        "runtime",
        "https://api.azul.com/metadata/v1/zulu/packages/?os=windows&arch=x64&java_package_type=jdk&archive_type=zip&release_status=ga&availability_types=CA&latest=true&page_size=1",
    ),
    (
        "corretto",
        "Amazon Corretto",
        "runtime",
        "https://corretto.github.io/corretto-downloads/latest_links/indexmap_with_checksum.json",
    ),
    (
        "aliyun_maven",
        "阿里云 Maven（Maven Central 镜像）",
        "mirror",
        "https://maven.aliyun.com/repository/public/org/ow2/asm/asm/9.8/asm-9.8.jar",
    ),
    (
        "cleanroom_nexus",
        "Cleanroom 镜像（jsdu Nexus）",
        "mirror",
        "https://nexus.jsdu.cn/repository/com/cleanroommc/cleanmix/0.7.2/cleanmix-0.7.2.jar",
    ),
    (
        "github_ghproxy",
        "GitHub 加速 · gh-proxy",
        "mirror",
        "https://gh-proxy.com/https://raw.githubusercontent.com/dawo4/DOCL/main/update.json",
    ),
    (
        "github_ghfast",
        "GitHub 加速 · ghfast",
        "mirror",
        "https://ghfast.top/https://raw.githubusercontent.com/dawo4/DOCL/main/update.json",
    ),
    (
        "github_ghproxy_net",
        "GitHub 加速 · ghproxy.net",
        "mirror",
        "https://ghproxy.net/https://raw.githubusercontent.com/dawo4/DOCL/main/update.json",
    ),
    (
        "mcim_curseforge",
        "MCIM · CurseForge",
        "mod",
        "https://mod.mcimirror.top/curseforge/v1/mods/238222",
    ),
    (
        "curse_tools",
        "curse.tools · CurseForge",
        "mod",
        "https://api.curse.tools/v1/cf/mods/238222",
    ),
    (
        "modrinth",
        "Modrinth 官方",
        "mod",
        "https://api.modrinth.com/v2/project/fabric-api",
    ),
    (
        "mcim_modrinth",
        "MCIM · Modrinth",
        "mod",
        "https://mod.mcimirror.top/modrinth/v2/project/fabric-api",
    ),
    (
        "cursemaven",
        "cursemaven 直链解析",
        "mod",
        "https://cursemaven.com/test/238222/2724420",
    ),
    (
        "bbsmc_api",
        "BBSMC API",
        "community",
        "https://api.bbsmc.net/v2/search?limit=1",
    ),
    (
        "bbsmc_cdn",
        "BBSMC 文件 CDN",
        "community",
        "https://cdn.bbsmc.net/",
    ),
    (
        "xyebbs_api",
        "XyeBBS 开发者 API",
        "community",
        "https://resource-api.xyeidc.com/api/class_type/tags",
    ),
    (
        "xyebbs_site",
        "XyeBBS 官网",
        "community",
        "https://www.xyebbs.com/",
    ),
];

async fn probe_one(client: &reqwest::Client, source: &(&str, &str, &str, &str)) -> SourceProbe {
    let (id, name, group, url) = *source;
    let started = Instant::now();
    let result = client
        .get(url)
        // 只取头部一小段，测的是「能否连上 + 首包延迟」，不浪费流量。
        // 必须要求明文：压缩响应叠加 Range 会拿到半截 gzip，误报「读取响应失败」
        .header(reqwest::header::RANGE, "bytes=0-65535")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    let elapsed = started.elapsed().as_millis() as u64;
    let mut probe = SourceProbe {
        id: id.to_string(),
        name: name.to_string(),
        group: group.to_string(),
        url: url.to_string(),
        ok: false,
        latency_ms: elapsed,
        bytes: 0,
        error: String::new(),
    };
    match result {
        Ok(response) => {
            let status = response.status();
            // BBSMC CDN 根路径本身返回 403/404；XyeBBS 开发者 API 未带凭证时返回 401/403/404，
            // 只要服务有响应就说明节点可达
            let reachable = status.is_success()
                || (id == "bbsmc_cdn" && matches!(status.as_u16(), 403 | 404))
                || (id == "xyebbs_api" && matches!(status.as_u16(), 401 | 403 | 404));
            if reachable {
                match response.bytes().await {
                    Ok(body) => {
                        probe.ok = true;
                        probe.bytes = body.len();
                    }
                    Err(err) => probe.error = format!("读取响应失败：{err}"),
                }
            } else {
                probe.error = format!("HTTP {status}");
            }
        }
        Err(err) => probe.error = err.to_string(),
    }
    probe
}

#[tauri::command]
pub async fn probe_download_sources(state: State<'_, AppState>) -> Result<Vec<SourceProbe>, String> {
    let client = state.client.clone();
    let results = join_all(SOURCES.iter().map(|source| probe_one(&client, source))).await;
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::SOURCES;
    use std::collections::HashSet;

    #[test]
    fn sources_have_unique_ids_and_https_urls() {
        let mut ids = HashSet::new();
        for (id, name, group, url) in SOURCES {
            assert!(ids.insert(*id), "duplicate probe id: {id}");
            assert!(!name.is_empty(), "{id} has empty name");
            assert!(!group.is_empty(), "{id} has empty group");
            assert!(url.starts_with("https://"), "{id} url is not https");
        }
        assert!(SOURCES.len() >= 30);
    }
}
