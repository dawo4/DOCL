/// BMCLAPI 镜像地址重写。
/// 文档：https://bmclapidoc.bangbang93.com/

/// GitHub 在国内经常直连失败，这几个公开加速站按「前缀代理」拼接原地址。
/// 更新包下载、Cleanroom 安装包与版本列表共用同一份候选顺序。
pub const GITHUB_PROXIES: &[&str] = &[
    "https://gh-proxy.com/",
    "https://ghfast.top/",
    "https://ghproxy.net/",
];

const HOST_MAPPINGS: &[(&str, &str)] = &[
    (
        "https://launchermeta.mojang.com/",
        "https://bmclapi2.bangbang93.com/",
    ),
    (
        "https://launcher.mojang.com/",
        "https://bmclapi2.bangbang93.com/",
    ),
    (
        "https://piston-meta.mojang.com/",
        "https://bmclapi2.bangbang93.com/",
    ),
    (
        "https://piston-data.mojang.com/",
        "https://bmclapi2.bangbang93.com/",
    ),
    (
        "https://libraries.minecraft.net/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    // Forge 的规范路径带 /releases/，必须先于通用主机映射匹配，
    // 否则会被拼成 /maven/net/minecraftforge/releases/... 这个不存在的地址
    (
        "https://maven.minecraftforge.net/releases/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    (
        "https://maven.minecraftforge.net/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    // NeoForge 安装器里的库全部指向 maven.neoforged.net；BMCLAPI 有同路径镜像，
    // 不映射的话国内会直连境外源，安装原生步骤很容易超时后回退到退出码 1
    (
        "https://maven.neoforged.net/releases/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    (
        "https://resources.download.minecraft.net/",
        "https://bmclapi2.bangbang93.com/assets/",
    ),
    (
        "https://meta.fabricmc.net/",
        "https://bmclapi2.bangbang93.com/fabric-meta/",
    ),
    (
        "https://maven.fabricmc.net/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    (
        "https://meta.quiltmc.org/",
        "https://bmclapi2.bangbang93.com/quilt-meta/",
    ),
    (
        "https://maven.quiltmc.org/repository/release/",
        "https://bmclapi2.bangbang93.com/maven/",
    ),
    // CurseForge CDN：国内直连 forgecdn 常超时或 403，走 MCIM 镜像（路径规则一致）
    ("https://edge.forgecdn.net/", "https://mod.mcimirror.top/"),
    (
        "https://mediafilez.forgecdn.net/",
        "https://mod.mcimirror.top/",
    ),
    ("https://media.forgecdn.net/", "https://mod.mcimirror.top/"),
    // Modrinth CDN：国内多数网络直接不可达，MCIM 同样按路径代理
    ("https://cdn.modrinth.com/", "https://mod.mcimirror.top/"),
    // Modrinth 接口：搜索/项目/版本查询同样常被阻断，镜像路径带 /modrinth/v2
    (
        "https://api.modrinth.com/v2/",
        "https://mod.mcimirror.top/modrinth/v2/",
    ),
    // Cleanroom 官方仓库会 307 到 jsdu 的 Nexus；直接走 Nexus 省一次跳转
    (
        "https://repo.cleanroommc.com/releases/",
        "https://nexus.jsdu.cn/repository/",
    ),
    // Cleanroom 清单里大量依赖指向 Maven Central，Aliyun 公共仓库国内更快
    (
        "https://repo.maven.apache.org/maven2/",
        "https://maven.aliyun.com/repository/public/",
    ),
    (
        "https://repo1.maven.org/maven2/",
        "https://maven.aliyun.com/repository/public/",
    ),
];

fn mapped(url: &str) -> Option<String> {
    for (from, to) in HOST_MAPPINGS {
        if let Some(rest) = url.strip_prefix(from) {
            return Some(format!("{to}{rest}"));
        }
    }
    None
}

/// 返回某个地址的全部镜像候选（可能多个，按推荐顺序）。
/// GitHub 走公开加速站前缀代理；其余按主机映射表重写。
pub fn mirrors(url: &str) -> Vec<String> {
    // BMCLAPI 不代理 Java 运行时索引：会 302 到一个连不上的地址，实测挂满 25 秒。
    // 官方源本身 0.36 秒就能返回，保持原样。
    if url.contains("/v1/products/java-runtime/") {
        return Vec::new();
    }
    if url.starts_with("https://github.com/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://raw.githubusercontent.com/")
    {
        return GITHUB_PROXIES
            .iter()
            .map(|proxy| format!("{proxy}{url}"))
            .collect();
    }
    mapped(url).into_iter().collect()
}

pub fn rewrite(url: &str) -> String {
    match mirrors(url).into_iter().next() {
        Some(target) => target,
        // 未收录的主机不做改写，避免把外部 API 拼成镜像子路径
        None => url.to_string(),
    }
}

/// 该地址是否应该镜像优先。
/// 只有 CurseForge 的 forgecdn 官方通常更快（实测 1.6MB/s vs 镜像 0.6~2MB/s），改为官方优先；
/// BMCLAPI 覆盖的 maven / Mojang 资源官方在国内常常几乎不通（forge maven 实测 1KB/s），
/// Modrinth CDN 也经常连不上，这些都必须镜像优先。
pub fn prefer_mirror_first(url: &str) -> bool {
    !(url.starts_with("https://edge.forgecdn.net/")
        || url.starts_with("https://mediafilez.forgecdn.net/")
        || url.starts_with("https://media.forgecdn.net/"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rewrites_neoforged_maven_to_bmclapi() {
        let url = "https://maven.neoforged.net/releases/net/neoforged/neoforge/21.1.259/neoforge-21.1.259-installer.jar";
        assert_eq!(
            super::rewrite(url),
            "https://bmclapi2.bangbang93.com/maven/net/neoforged/neoforge/21.1.259/neoforge-21.1.259-installer.jar"
        );
    }

    /// Forge 的 /releases/ 是仓库根路径的别名，镜像地址不能带这段
    #[test]
    fn rewrites_forge_releases_path_without_duplicating() {
        let url = "https://maven.minecraftforge.net/releases/net/minecraftforge/forge/1.20.1-47.4.20/forge-1.20.1-47.4.20-installer.jar";
        assert_eq!(
            super::rewrite(url),
            "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/1.20.1-47.4.20/forge-1.20.1-47.4.20-installer.jar"
        );
    }

    /// Modrinth 接口也要能落到 MCIM 镜像
    #[test]
    fn rewrites_modrinth_api_to_mcim() {
        assert_eq!(
            super::rewrite("https://api.modrinth.com/v2/search?query=sodium"),
            "https://mod.mcimirror.top/modrinth/v2/search?query=sodium"
        );
    }

    #[test]
    fn rewrites_cleanroom_and_maven_central() {
        assert_eq!(
            super::rewrite("https://repo.cleanroommc.com/releases/com/cleanroommc/cleanmix/0.7.2/cleanmix-0.7.2.jar"),
            "https://nexus.jsdu.cn/repository/com/cleanroommc/cleanmix/0.7.2/cleanmix-0.7.2.jar"
        );
        assert_eq!(
            super::rewrite("https://repo.maven.apache.org/maven2/org/ow2/asm/asm/9.8/asm-9.8.jar"),
            "https://maven.aliyun.com/repository/public/org/ow2/asm/asm/9.8/asm-9.8.jar"
        );
        assert_eq!(
            super::rewrite("https://repo1.maven.org/maven2/org/ow2/asm/asm/9.8/asm-9.8.jar"),
            "https://maven.aliyun.com/repository/public/org/ow2/asm/asm/9.8/asm-9.8.jar"
        );
    }

    /// Java 运行时索引不能走 BMCLAPI（会 302 到不可达地址并长时间挂起）
    #[test]
    fn java_runtime_index_has_no_mirror() {
        let url = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
        assert!(super::mirrors(url).is_empty());
        assert_eq!(super::rewrite(url), url);
    }

    /// GitHub 发布页与 Release 资源要给出全部前缀代理候选
    #[test]
    fn github_urls_get_all_proxy_candidates() {
        let url = "https://github.com/CleanroomMC/Cleanroom/releases/download/0.6.13-alpha/cleanroom-0.6.13-alpha-installer.jar";
        let list = super::mirrors(url);
        assert_eq!(list.len(), super::GITHUB_PROXIES.len());
        assert!(list[0].starts_with("https://gh-proxy.com/"));
        assert!(list.iter().all(|item| item.ends_with(url)));
        assert!(super::mirrors("https://example.com/a.jar").is_empty());
    }
}
