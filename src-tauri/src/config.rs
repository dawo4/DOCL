use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameDirEntry {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerEntry {
    pub address: String,
    pub last_used: u64,
}

/// 用户创建的主题：只存关键色，其余颜色在应用时按它们派生
/// 一个 AI 服务商配置（OpenAI 兼容接口）：端点、密钥与可用模型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AiProviderConfig {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<String>,
    /// 被关闭、不参与翻译模型下拉的模型 id
    #[serde(default)]
    pub disabled_models: Vec<String>,
    #[serde(default)]
    pub active_model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    /// 页面底色
    pub paper: String,
    /// 卡片底色
    pub panel: String,
    /// 主色（按钮、链接）
    pub primary: String,
    /// 强调色（选中态、进度条）
    pub accent: String,
    /// 标题文字
    pub title: String,
    /// 正文文字
    pub text: String,
    /// 次要文字
    pub muted: String,
    /// 边框线
    pub line: String,
}

/// 启动台组件栏第三版布局项：组件 ID 与固定尺寸档位
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HomeWidgetLayoutItem {
    pub id: String,
    #[serde(default)]
    pub size: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 当前使用的游戏根目录（含 versions / assets / libraries）
    pub game_dir: String,
    /// 保存过的游戏目录，可在设置里切换
    pub game_dirs: Vec<GameDirEntry>,
    /// 最近连接过的服务器
    pub recent_servers: Vec<ServerEntry>,
    /// 房间大厅数据地址（返回 JSON 列表），留空表示不启用大厅
    pub hall_url: String,
    /// 附加的 EasyTier 公共节点（逗号或空格分隔），开房/加入时传给陶瓦
    pub terracotta_nodes: String,
    /// 自更新清单地址，留空表示不检查更新
    pub update_url: String,
    /// 启动器更新策略：auto（自动下载）/ notify（提示）/ off（关闭）
    pub update_mode: String,
    /// 手动指定的 java.exe
    pub java_path: Option<String>,
    /// 手动添加过的 Java 列表（自动检测不到的自定义安装），退出后仍保留
    pub extra_java_paths: Vec<String>,
    /// 启动器下载 Java 时的安装根目录，留空表示用内置 runtime 目录
    pub java_install_dir: Option<String>,
    /// 下载 Java 运行时的版本下拉只显示长期支持（LTS）大版本；关闭后显示全部版本
    #[serde(default = "default_true")]
    pub java_runtime_lts_only: bool,
    /// 最大内存（MB）
    pub memory_mb: u32,
    /// 自动按系统内存推荐分配
    pub memory_auto: bool,
    /// auto / g1gc / zgc / custom
    pub memory_mode: String,
    /// 额外 JVM 参数
    pub java_args: String,
    /// 额外 classpath 前置项（jar 或目录）。相对路径按游戏目录解析；
    /// 启动时会放在启动器生成的 classpath 最前面，GTNH / lwjgl3ify 用它固定
    /// RfbSystemClassLoader 所在 jar 的顺序。
    #[serde(default)]
    pub extra_classpath: Vec<String>,
    /// 额外游戏参数
    pub game_args: String,
    /// 启动前执行的命令
    pub pre_launch: String,
    /// 不再向游戏注入 DOCL 启动器标识
    pub disable_launch_wrapper: bool,
    /// 不再注入 Java 24+ 的 LWJGL Unsafe 兼容参数
    pub disable_lwjgl_unsafe: bool,
    /// 为所选 Java 写入高性能显卡偏好
    pub prefer_gpu: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub fullscreen: bool,
    /// auto / official / mirror
    pub download_source: String,
    /// 分来源偏好（留空表示跟随 download_source）：auto / official / mirror / cernet
    #[serde(default)]
    pub source_metadata: String,
    #[serde(default)]
    pub source_files: String,
    #[serde(default)]
    pub source_modrinth: String,
    #[serde(default)]
    pub source_curseforge: String,
    pub concurrency: u32,
    /// 全局下载限速（MiB/s），0 表示不限速
    pub speed_limit: u32,
    /// 链接下载默认保存目录；空表示启动器数据目录下的 downloads
    #[serde(default)]
    pub link_download_dir: String,
    /// 链接下载时是否识别 MC 内容并提示导入实例（默认关闭）
    #[serde(default)]
    pub link_smart_detect: bool,
    /// 链接下载的分块连接数：1 表示单连接
    #[serde(default = "default_link_segments")]
    pub link_segments: u32,
    /// 链接下载单文件大小上限（MB），0 表示不限
    #[serde(default)]
    pub link_max_size_mb: u32,
    /// 链接下载域名黑名单，逗号或换行分隔
    #[serde(default)]
    pub link_domain_blacklist: String,
    /// 是否启用 BT / 磁力下载（默认关闭，启用后才会创建 BT 会话）
    #[serde(default)]
    pub bt_enabled: bool,
    /// BT 下载保存目录；空表示跟随链接下载目录，再空则用数据目录下的 downloads
    #[serde(default)]
    pub bt_download_dir: String,
    /// BT 下载限速（KB/s），0 表示不限速
    #[serde(default)]
    pub bt_down_limit: u32,
    /// BT 上传限速（KB/s），0 表示不限速
    #[serde(default)]
    pub bt_up_limit: u32,
    pub animations: bool,
    /// 界面动效是否跟随系统「减少动态效果」设置
    #[serde(default = "default_true")]
    pub animations_follow_system: bool,
    pub version_isolation: bool,
    pub selected_version: Option<String>,
    pub selected_account: Option<String>,
    /// paper / celadon / terracotta / moon / sakura / ocean / lavender / graphite /
    /// forge / ink / neon / launcher
    pub theme: String,
    pub background_image: Option<String>,
    /// 背景图文件夹：设置后每次启动从中随机选一张（与 background_image 互斥）
    pub background_dir: Option<String>,
    /// 背景适应方式：cover（铺满裁剪）/ contain（完整显示）/ stretch（拉伸）/ center（原始大小）
    pub background_fit: String,
    pub background_blur: u32,
    pub glass_opacity: u32,
    pub glass_blur: u32,
    /// 启动台主卡片玻璃模糊覆盖值；None 表示跟随全局 glass_blur
    #[serde(default)]
    pub home_glass_blur: Option<u32>,
    /// 启动台主卡片玻璃不透明度覆盖值（12-95）；None 表示跟随全局 glass_opacity
    #[serde(default)]
    pub home_glass_opacity: Option<u32>,
    /// 组件栏玻璃模糊覆盖值；None 表示跟随全局 glass_blur
    #[serde(default)]
    pub widgets_glass_blur: Option<u32>,
    /// 组件栏玻璃不透明度覆盖值（12-95）；None 表示跟随全局 glass_opacity
    #[serde(default)]
    pub widgets_glass_opacity: Option<u32>,
    /// 背景遮罩暗度（0-60）
    pub background_dim: u32,
    /// 版本页「游玩档案」卡片底图，空表示用内置图
    #[serde(default)]
    pub profile_hero_image: Option<String>,
    /// 版本页「最常玩版本」卡片底图，空表示用内置图
    #[serde(default)]
    pub profile_card_image: Option<String>,
    /// 版本页两张卡片的文字颜色，空表示跟随主题
    #[serde(default)]
    pub profile_text_color: Option<String>,
    /// 自定义主题列表；theme 为 `custom:<id>` 时启用对应主题
    #[serde(default)]
    pub custom_themes: Vec<CustomTheme>,
    /// default / sharp / round
    pub ui_radius: String,
    /// default / yahei / songti / kaiti
    pub ui_font: String,
    /// compact / normal / comfy
    pub ui_density: String,
    /// 启动台简洁模式：只保留当前版本、启动按钮与版本切换，隐藏动态流和次要信息
    #[serde(default)]
    pub home_simple: bool,
    /// 启动台右侧组件栏：按顺序保存启用的组件 ID（兼容旧版本读取）
    #[serde(default = "default_home_widgets")]
    pub home_widgets: Vec<String>,
    /// 启动台组件栏布局（第三版）：保存尺寸与顺序；为空时由前端按 home_widgets 兼容迁移
    #[serde(default)]
    pub home_widget_layout: Vec<HomeWidgetLayoutItem>,
    /// 启动台便签组件的内容
    #[serde(default)]
    pub home_note: String,
    /// 界面缩放百分比：90 / 100 / 110 / 120
    #[serde(default = "default_ui_scale")]
    pub ui_scale: u32,
    /// 背景木纹强度（0-100）
    #[serde(default = "default_wood_grain")]
    pub wood_grain: u32,
    /// 阴影强度（0-100）
    #[serde(default = "default_shadow_strength")]
    pub shadow_strength: u32,
    /// 高对比度模式：提高次要文字与边框对比度
    #[serde(default)]
    pub high_contrast: bool,
    /// Windows Acrylic：窗口毛玻璃化，透出桌面实时画面
    pub window_vibrancy: bool,
    /// XyeBBS 开发者 API 凭证：用户在 XyeBBS 账号下自行创建，不内置任何密钥
    #[serde(default)]
    pub xyebbs_api_key: String,
    /// XyeBBS 开发者 API 密钥；落盘使用 DPAPI 加密
    #[serde(default)]
    pub xyebbs_api_secret: String,
    /// SakuraFrp 访问密钥；由用户在管理面板复制，落盘使用 DPAPI 加密
    #[serde(default)]
    pub sakurafrp_token: String,
    /// DOCL 创建并复用的 SakuraFrp 隧道 ID；非敏感信息
    #[serde(default)]
    pub sakurafrp_tunnel_id: Option<u64>,
    /// 低内存模式：降低 WebView2 缓存与 JS 堆上限，并关闭毛玻璃/动效（重启后生效）
    pub low_memory: bool,
    /// 从 MC 百科补全模组中文名（会访问 search.mcmod.cn，已做节流与缓存）
    pub mcmod_names: bool,
    /// 详情页简介正文与更新日志自动翻译为中文
    #[serde(default = "default_true")]
    pub translate_detail: bool,
    /// 可选：OpenAI 兼容翻译接口地址；留空只使用免费在线翻译
    #[serde(default)]
    pub translate_api_base: String,
    /// 可选：LLM 翻译接口密钥（只保存在本机配置）
    #[serde(default)]
    pub translate_api_key: String,
    /// 可选：LLM 翻译模型名；留空默认为 deepseek-chat
    #[serde(default)]
    pub translate_model: String,
    /// 翻译优先级：model（优先 LLM）/ free（优先免费接口）
    #[serde(default = "default_translate_priority")]
    pub translate_priority: String,
    /// 可选：MyMemory 免费接口联系邮箱，填写后匿名额度约 5000 字符/天提升到 50000 字符/天
    #[serde(default)]
    pub translate_mymemory_email: String,
    /// 本地崩溃规则命中统计（只记规则 id / 置信度 / 是否被忽略，默认关闭）
    #[serde(default)]
    pub crash_rule_stats: bool,
    /// 可选：官方免费额度翻译接口：""（不启用）/ baidu / tencent / xunfei
    #[serde(default)]
    pub translate_official: String,
    /// 百度翻译开放平台 AppID / 密钥
    #[serde(default)]
    pub translate_baidu_app_id: String,
    #[serde(default)]
    pub translate_baidu_secret: String,
    /// 腾讯云机器翻译 SecretId / SecretKey
    #[serde(default)]
    pub translate_tencent_secret_id: String,
    #[serde(default)]
    pub translate_tencent_secret_key: String,
    /// 讯飞机器翻译 AppID / APIKey / APISecret
    #[serde(default)]
    pub translate_xunfei_app_id: String,
    #[serde(default)]
    pub translate_xunfei_api_key: String,
    #[serde(default)]
    pub translate_xunfei_api_secret: String,
    /// 当前选中的 AI 服务商 id
    #[serde(default)]
    pub ai_provider: String,
    /// AI 服务商配置列表
    #[serde(default)]
    pub ai_providers: Vec<AiProviderConfig>,
    /// 记住启动器窗口大小：关闭时保存，下次打开恢复
    #[serde(default = "default_true")]
    pub remember_window: bool,
    /// 上次关闭时的窗口尺寸（逻辑像素），0 表示还没记录过
    #[serde(default)]
    pub launcher_window_w: u32,
    #[serde(default)]
    pub launcher_window_h: u32,
    /// 上次保存时便携版的根目录（exe 所在目录）。
    /// 便携包被剪走/换盘/改名后，加载时据此把旧绝对路径重写到新位置。
    #[serde(default)]
    pub portable_root: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_translate_priority() -> String {
    "model".into()
}

fn default_link_segments() -> u32 {
    8
}

fn default_home_widgets() -> Vec<String> {
    vec!["news".into(), "terracotta".into()]
}

fn default_ui_scale() -> u32 {
    100
}

fn default_wood_grain() -> u32 {
    50
}

fn default_shadow_strength() -> u32 {
    50
}

impl Default for Config {
    fn default() -> Self {
        Self {
            game_dir: default_game_dir().to_string_lossy().to_string(),
            game_dirs: Vec::new(),
            recent_servers: Vec::new(),
            hall_url: String::new(),
            terracotta_nodes: String::new(),
            // 默认走国内加速；玩家可在设置里切到 GitHub 原地址
            update_url: "https://cdn.jsdelivr.net/gh/dawo4/DOCL@main/update.json".into(),
            update_mode: "notify".into(),
            java_path: None,
            extra_java_paths: Vec::new(),
            java_install_dir: None,
            java_runtime_lts_only: true,
            memory_mb: 4096,
            memory_auto: true,
            memory_mode: "auto".into(),
            java_args: String::new(),
            extra_classpath: Vec::new(),
            game_args: String::new(),
            pre_launch: String::new(),
            disable_launch_wrapper: false,
            disable_lwjgl_unsafe: false,
            prefer_gpu: false,
            window_width: 1280,
            window_height: 720,
            fullscreen: false,
            download_source: "auto".into(),
            source_metadata: String::new(),
            source_files: String::new(),
            source_modrinth: String::new(),
            source_curseforge: String::new(),
            // 32 是安装资源（几千个小文件）与日常下载的平衡点；
            // 全局并发闸门直接按这个值封顶
            concurrency: 32,
            speed_limit: 0,
            link_download_dir: String::new(),
            link_smart_detect: false,
            link_segments: 8,
            link_max_size_mb: 0,
            link_domain_blacklist: String::new(),
            bt_enabled: false,
            bt_download_dir: String::new(),
            bt_down_limit: 0,
            bt_up_limit: 0,
            animations: true,
            animations_follow_system: true,
            version_isolation: true,
            selected_version: None,
            selected_account: None,
            theme: "paper".into(),
            background_image: Some("builtin:forest".into()),
            background_dir: None,
            background_fit: "cover".into(),
            background_blur: 4,
            glass_opacity: 62,
            glass_blur: 18,
            home_glass_blur: None,
            home_glass_opacity: None,
            widgets_glass_blur: None,
            widgets_glass_opacity: None,
            background_dim: 0,
            profile_hero_image: None,
            profile_card_image: None,
            profile_text_color: None,
            custom_themes: Vec::new(),
            ui_radius: "default".into(),
            ui_font: "default".into(),
            ui_density: "normal".into(),
            home_simple: false,
            home_widgets: default_home_widgets(),
            home_widget_layout: Vec::new(),
            home_note: String::new(),
            ui_scale: 100,
            wood_grain: 50,
            shadow_strength: 50,
            high_contrast: false,
            // 便携版默认透出桌面：配合外带场景的玻璃质感；安装版保持实心
            window_vibrancy: is_portable(),
            xyebbs_api_key: String::new(),
            xyebbs_api_secret: String::new(),
            sakurafrp_token: String::new(),
            sakurafrp_tunnel_id: None,
            low_memory: false,
            mcmod_names: true,
            translate_detail: true,
            translate_api_base: String::new(),
            translate_api_key: String::new(),
            translate_model: String::new(),
            translate_priority: "model".into(),
            translate_mymemory_email: String::new(),
            crash_rule_stats: false,
            translate_official: String::new(),
            translate_baidu_app_id: String::new(),
            translate_baidu_secret: String::new(),
            translate_tencent_secret_id: String::new(),
            translate_tencent_secret_key: String::new(),
            translate_xunfei_app_id: String::new(),
            translate_xunfei_api_key: String::new(),
            translate_xunfei_api_secret: String::new(),
            ai_provider: String::new(),
            ai_providers: Vec::new(),
            remember_window: true,
            launcher_window_w: 0,
            launcher_window_h: 0,
            portable_root: None,
        }
    }
}

/// 便携版标记：exe 同目录存在 portable.txt 或 data 目录时启用。
/// 只读位置（Program Files、只读介质）无法写入时自动回退到用户目录，避免启动即报错。
fn portable_root() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let data = dir.join("data");
    let marked = dir.join("portable.txt").is_file() || data.is_dir();
    if !marked {
        return None;
    }
    fs::create_dir_all(&data).ok()?;
    Some(dir)
}

fn portable_base() -> Option<&'static PathBuf> {
    static CACHE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CACHE.get_or_init(portable_root).as_ref()
}

/// 当前是否为便携版（配置、账号、实例索引都放在 exe 同目录的 data 下）。
pub fn is_portable() -> bool {
    portable_base().is_some()
}

pub fn data_dir() -> PathBuf {
    if let Some(root) = portable_base() {
        return root.join("data");
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("McLauncher")
}

pub fn runtime_dir() -> PathBuf {
    data_dir().join("runtime")
}

pub fn default_game_dir() -> PathBuf {
    if let Some(root) = portable_base() {
        return root.join("data").join(".minecraft");
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".minecraft")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// 便携版的锚点：exe 所在目录。非便携版返回 None。
fn portable_anchor() -> Option<String> {
    portable_base().map(|root| {
        root.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string()
    })
}

/// value 是否位于 root 之下；是则返回去掉根之后的部分（大小写不敏感）。
fn strip_root_ci(value: &str, root: &str) -> Option<String> {
    let value = value.trim();
    let root = root.trim_end_matches(['\\', '/']);
    if root.is_empty() || value.len() < root.len() {
        return None;
    }
    let head = value.get(..root.len())?;
    if !head.eq_ignore_ascii_case(root) {
        return None;
    }
    let rest = &value[root.len()..];
    if rest.is_empty() {
        return Some(String::new());
    }
    // 必须是真正的子路径，避免 D:\DOCL2 误命中 D:\DOCL
    if !rest.starts_with(['\\', '/']) {
        return None;
    }
    Some(rest.trim_start_matches(['\\', '/']).to_string())
}

fn rebase_path(value: &str, old_root: &str, new_root: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.starts_with("builtin:") {
        return None;
    }
    let rest = strip_root_ci(value, old_root)?;
    let mut out = new_root.trim_end_matches(['\\', '/']).to_string();
    if !rest.is_empty() {
        out.push('\\');
        out.push_str(&rest);
    }
    Some(out)
}


fn dir_label(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    std::path::Path::new(trimmed)
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| path.to_string())
}

fn same_path(a: &str, b: &str) -> bool {
    a.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(b.trim_end_matches(['\\', '/']))
}

pub fn accounts_path() -> PathBuf {
    data_dir().join("accounts.json")
}

/// 配置文件中的 API 密钥使用 DPAPI 加密后写入，内存里始终保存明文。
const SECRET_PREFIX: &str = "dpapi:";

fn protect_secret(value: &str) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    #[cfg(windows)]
    {
        let encrypted = crate::auth::dpapi::protect(value.as_bytes())?;
        Ok(format!("{SECRET_PREFIX}{}", STANDARD.encode(encrypted)))
    }
    #[cfg(not(windows))]
    {
        Ok(value.to_string())
    }
}

fn unprotect_secret(value: &str) -> String {
    let Some(encoded) = value.strip_prefix(SECRET_PREFIX) else {
        // 兼容旧版明文配置；下次保存时会自动转成加密格式
        return value.to_string();
    };
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return String::new();
    };
    #[cfg(windows)]
    {
        crate::auth::dpapi::unprotect(&bytes)
            .ok()
            .and_then(|plain| String::from_utf8(plain).ok())
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        let _ = bytes;
        String::new()
    }
}

pub(crate) fn encrypt_secrets(cfg: &mut Config) -> Result<()> {
    cfg.translate_api_key = protect_secret(&cfg.translate_api_key)?;
    cfg.translate_baidu_secret = protect_secret(&cfg.translate_baidu_secret)?;
    cfg.translate_tencent_secret_key = protect_secret(&cfg.translate_tencent_secret_key)?;
    cfg.translate_xunfei_api_key = protect_secret(&cfg.translate_xunfei_api_key)?;
    cfg.translate_xunfei_api_secret = protect_secret(&cfg.translate_xunfei_api_secret)?;
    cfg.xyebbs_api_secret = protect_secret(&cfg.xyebbs_api_secret)?;
    cfg.sakurafrp_token = protect_secret(&cfg.sakurafrp_token)?;
    for provider in &mut cfg.ai_providers {
        provider.api_key = protect_secret(&provider.api_key)?;
    }
    Ok(())
}

pub(crate) fn decrypt_secrets(cfg: &mut Config) {
    cfg.translate_api_key = unprotect_secret(&cfg.translate_api_key);
    cfg.translate_baidu_secret = unprotect_secret(&cfg.translate_baidu_secret);
    cfg.translate_tencent_secret_key = unprotect_secret(&cfg.translate_tencent_secret_key);
    cfg.translate_xunfei_api_key = unprotect_secret(&cfg.translate_xunfei_api_key);
    cfg.translate_xunfei_api_secret = unprotect_secret(&cfg.translate_xunfei_api_secret);
    cfg.xyebbs_api_secret = unprotect_secret(&cfg.xyebbs_api_secret);
    cfg.sakurafrp_token = unprotect_secret(&cfg.sakurafrp_token);
    for provider in &mut cfg.ai_providers {
        provider.api_key = unprotect_secret(&provider.api_key);
    }
}

pub fn load() -> Config {
    let mut config: Config = fs::read(config_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    decrypt_secrets(&mut config);
    // 整包搬走后先把旧根目录下的路径重写到新位置，再校验不可用的路径
    config.rebase_paths();
    config.heal_paths();
    config.sync_game_dirs();
    // 统一校正数值范围与互斥项（旧配置可能带着缩放 0 等异常值）
    config.normalize();
    config.portable_root = portable_anchor();
    config
}

pub fn save(cfg: &Config) -> Result<()> {
    // 下载偏好随配置一起生效，任何保存路径都不会漏掉
    crate::sources::apply(cfg);
    // 锚点永远以当前 exe 位置为准，避免把别处的路径带进配置文件
    let mut snapshot = cfg.clone();
    snapshot.normalize();
    snapshot.portable_root = portable_anchor();
    encrypt_secrets(&mut snapshot)?;
    fs::create_dir_all(data_dir())?;
    // 先写临时文件再替换，避免异常断电写出半截配置
    write_atomic(&config_path(), &serde_json::to_vec_pretty(&snapshot)?)?;
    Ok(())
}

/// 版本清单这类小 json 的原子写入：先写临时文件再替换，
/// 写到一半崩溃也不会留下半截文件被当成「已安装」。
/// Windows 上 rename 不能覆盖已有文件，先删旧文件；被占用时退回复制。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // 并发写入同一路径时固定 `.part` 会互相截断，带上进程号与序号保证临时文件唯一
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{}.part", std::process::id(), seq));
    let tmp = PathBuf::from(tmp);
    if let Err(error) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // 目标被其他进程短暂占用时退回复制，失败也要把临时文件清掉
            let result = fs::copy(&tmp, path);
            let _ = fs::remove_file(&tmp);
            result.map(|_| ())
        }
    }
}

impl Config {
    /// 校正配置里的数值范围与互斥项：加载、保存、导入都走这里，
    /// 避免异常配置（例如缩放为 0）导致界面白屏或把脏数据写进配置文件。
    pub fn normalize(&mut self) {
        // 背景图与窗口毛玻璃互斥：两者同时开启时以背景图为准
        if self.has_background() {
            self.window_vibrancy = false;
        }
        self.ui_scale = self.ui_scale.clamp(80, 140);
        self.wood_grain = self.wood_grain.min(100);
        self.shadow_strength = self.shadow_strength.min(100);
        // 启动台 / 组件栏的独立玻璃参数与全局滑块保持同一范围
        if let Some(value) = self.home_glass_blur {
            self.home_glass_blur = Some(value.min(24));
        }
        if let Some(value) = self.home_glass_opacity {
            self.home_glass_opacity = Some(value.clamp(12, 95));
        }
        if let Some(value) = self.widgets_glass_blur {
            self.widgets_glass_blur = Some(value.min(24));
        }
        if let Some(value) = self.widgets_glass_opacity {
            self.widgets_glass_opacity = Some(value.clamp(12, 95));
        }
        self.xyebbs_api_key = self.xyebbs_api_key.trim().to_string();
        self.xyebbs_api_secret = self.xyebbs_api_secret.trim().to_string();
        self.sakurafrp_token = self.sakurafrp_token.trim().to_string();
        // 「组件栏」管理小组件已下线，旧配置里残留的条目一并清理
        self.home_widgets.retain(|id| id != "manage");
        self.home_widget_layout.retain(|item| item.id != "manage");
    }

    pub fn game_root(&self) -> PathBuf {
        PathBuf::from(&self.game_dir)
    }

    /// 是否设置了页面背景图（单图或文件夹）
    pub fn has_background(&self) -> bool {
        self.background_image
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            || self
                .background_dir
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
    }

    /// 便携包换位置后，把以上次的根目录开头的绝对路径改写到当前根目录。
    pub fn rebase_paths(&mut self) {
        let Some(new_root) = portable_anchor() else {
            return;
        };
        let Some(old_root) = self.portable_root.clone() else {
            return;
        };
        if old_root.trim().is_empty() || same_path(&old_root, &new_root) {
            return;
        }
        let rebase = |value: &str| rebase_path(value, &old_root, &new_root);
        if let Some(next) = rebase(&self.game_dir) {
            self.game_dir = next;
        }
        for entry in &mut self.game_dirs {
            if let Some(next) = rebase(&entry.path) {
                entry.path = next;
            }
        }
        if let Some(next) = self.java_path.as_deref().and_then(rebase) {
            self.java_path = Some(next);
        }
        self.extra_java_paths = self
            .extra_java_paths
            .iter()
            .map(|path| rebase(path).unwrap_or_else(|| path.clone()))
            .collect();
        if let Some(next) = self.java_install_dir.as_deref().and_then(rebase) {
            self.java_install_dir = Some(next);
        }
        for slot in [
            &mut self.background_image,
            &mut self.background_dir,
            &mut self.profile_hero_image,
            &mut self.profile_card_image,
        ] {
            if let Some(next) = slot.as_deref().and_then(&rebase) {
                *slot = Some(next);
            }
        }
    }

    /// 校验关键路径：游戏目录失效时回到默认位置，保证「解压就玩」；
    /// 其余的失效路径回落到空值，让启动器重新自动选择。
    pub fn heal_paths(&mut self) {
        let game_ok = !self.game_dir.trim().is_empty()
            && std::path::Path::new(self.game_dir.trim()).is_dir();
        if !game_ok {
            self.game_dir = default_game_dir().to_string_lossy().to_string();
        }
        if let Some(dir) = self.java_install_dir.clone() {
            let dir = dir.trim().to_string();
            if dir.is_empty() || !std::path::Path::new(&dir).is_dir() {
                self.java_install_dir = None;
            }
        }
        if let Some(path) = self.java_path.clone() {
            if !std::path::Path::new(path.trim()).is_file() {
                self.java_path = None;
            }
        }
        self.extra_java_paths
            .retain(|path| std::path::Path::new(path.trim()).is_file());
        for slot in [
            &mut self.background_image,
            &mut self.background_dir,
            &mut self.profile_hero_image,
            &mut self.profile_card_image,
        ] {
            let Some(value) = slot.clone() else { continue };
            let value = value.trim().to_string();
            if value.starts_with("builtin:") || std::path::Path::new(&value).exists() {
                continue;
            }
            // 路径整体失效时按文件名在 data 目录里找回，搬家后背景图还在
            let recovered = std::path::Path::new(&value)
                .file_name()
                .map(|name| data_dir().join(name))
                .filter(|path| path.exists());
            *slot = recovered.map(|path| path.to_string_lossy().to_string());
        }
    }

    /// 确保目录列表里包含当前目录，并给缺失名称的条目补上默认名字。
    pub fn sync_game_dirs(&mut self) {
        self.game_dirs.retain(|entry| !entry.path.trim().is_empty());
        for entry in self.game_dirs.iter_mut() {
            if entry.name.trim().is_empty() {
                entry.name = dir_label(&entry.path);
            }
        }
        if !self
            .game_dirs
            .iter()
            .any(|entry| same_path(&entry.path, &self.game_dir))
        {
            self.game_dirs.insert(
                0,
                GameDirEntry {
                    name: dir_label(&self.game_dir),
                    path: self.game_dir.clone(),
                },
            );
        }
    }

    pub fn set_active_dir(&mut self, path: &str) {
        self.game_dir = path.to_string();
        self.sync_game_dirs();
    }

    /// 记住一个手动添加的 Java：去重后记入额外列表，并设为优先使用。
    /// 自动检测不到的安装（自定义目录、绿色版 JDK）靠这份列表长期保留。
    pub fn remember_java(&mut self, path: &str) {
        let path = path.trim();
        if path.is_empty() {
            return;
        }
        if !self
            .extra_java_paths
            .iter()
            .any(|item| item.eq_ignore_ascii_case(path))
        {
            self.extra_java_paths.push(path.to_string());
        }
        self.java_path = Some(path.to_string());
    }

    /// 把一个目录加入列表（已存在则跳过），不切换当前目录。
    /// 返回是否真的新增，方便调用方统计。
    pub fn add_dir(&mut self, path: &str) -> bool {
        let path = path.trim();
        if path.is_empty() {
            return false;
        }
        if self.game_dirs.iter().any(|entry| same_path(&entry.path, path)) {
            return false;
        }
        self.game_dirs.push(GameDirEntry {
            name: dir_label(path),
            path: path.to_string(),
        });
        true
    }

    pub fn use_mirror(&self) -> bool {
        self.download_source != "official"
    }

    /// Java 运行时的根目录：优先用用户指定的路径，否则回落到内置 runtime。
    pub fn java_runtime_root(&self) -> PathBuf {
        match self.java_install_dir.as_deref().map(str::trim) {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => runtime_dir(),
        }
    }

    pub fn launch_dir(&self, version_id: &str) -> PathBuf {
        if self.version_isolation {
            self.game_root().join("versions").join(version_id)
        } else {
            self.game_root()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decrypt_secrets, default_game_dir, encrypt_secrets, protect_secret, rebase_path,
        unprotect_secret, AiProviderConfig, Config, CustomTheme, HomeWidgetLayoutItem,
        SECRET_PREFIX,
    };

    fn theme() -> CustomTheme {
        CustomTheme {
            id: "theme-test".into(),
            name: "夜航".into(),
            paper: "#101820".into(),
            panel: "#182430".into(),
            primary: "#3e8c8c".into(),
            accent: "#e0a458".into(),
            title: "#eef3f7".into(),
            text: "#cfd8e0".into(),
            muted: "#8a99a8".into(),
            line: "#2c3a46".into(),
        }
    }

    /// 原子写入：重复写同一路径要能覆盖，且不留下 .part 临时文件
    #[test]
    fn write_atomic_overwrites_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("docl-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("version.json");
        super::write_atomic(&path, b"{\"a\":1}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":1}");
        super::write_atomic(&path, b"{\"a\":2}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":2}");
        // 临时文件名带进程号与序号，检查目录里不能残留任何 .part 文件
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".part"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 加载 / 保存 / 导入统一归一化：缩放与材质强度回到合法范围，背景图与毛玻璃互斥
    #[test]
    fn normalize_clamps_ranges_and_keeps_background_exclusive() {
        let mut cfg = Config::default();
        cfg.ui_scale = 0;
        cfg.wood_grain = 300;
        cfg.shadow_strength = 999;
        cfg.background_image = Some("builtin:forest".into());
        cfg.window_vibrancy = true;
        cfg.normalize();
        assert_eq!(cfg.ui_scale, 80);
        assert_eq!(cfg.wood_grain, 100);
        assert_eq!(cfg.shadow_strength, 100);
        assert!(!cfg.window_vibrancy);

        cfg.ui_scale = 500;
        cfg.background_image = None;
        cfg.window_vibrancy = true;
        cfg.home_widgets = vec!["news".into(), "manage".into()];
        cfg.home_widget_layout = vec![
            HomeWidgetLayoutItem {
                id: "manage".into(),
                size: "wide".into(),
            },
            HomeWidgetLayoutItem {
                id: "notes".into(),
                size: "tall".into(),
            },
        ];
        cfg.normalize();
        assert_eq!(cfg.ui_scale, 140);
        assert!(cfg.window_vibrancy);
        // 已下线的「组件栏」管理组件从旧配置中清理
        assert_eq!(cfg.home_widgets, vec!["news"]);
        assert_eq!(cfg.home_widget_layout.len(), 1);
        assert_eq!(cfg.home_widget_layout[0].id, "notes");
    }

    /// API 密钥落盘前用 DPAPI 加密，读回时还原，并且兼容旧版明文配置
    #[test]
    fn api_keys_are_encrypted_at_rest_and_restored() {
        #[cfg(windows)]
        {
            let encrypted = protect_secret("sk-secret-123").unwrap();
            assert!(encrypted.starts_with(SECRET_PREFIX));
            assert!(!encrypted.contains("sk-secret-123"));
            assert_eq!(unprotect_secret(&encrypted), "sk-secret-123");
        }
        assert_eq!(unprotect_secret("legacy-plain-key"), "legacy-plain-key");
        assert_eq!(unprotect_secret("dpapi:not-valid-base64"), "");

        let mut cfg = Config::default();
        cfg.translate_api_key = "legacy-key".into();
        cfg.translate_baidu_secret = "baidu-secret".into();
        cfg.translate_tencent_secret_key = "tencent-secret".into();
        cfg.translate_xunfei_api_key = "xunfei-key".into();
        cfg.translate_xunfei_api_secret = "xunfei-secret".into();
        cfg.sakurafrp_token = "sakura-token-123".into();
        cfg.ai_providers = vec![AiProviderConfig {
            id: "deepseek".into(),
            api_key: "sk-provider".into(),
            ..Default::default()
        }];
        encrypt_secrets(&mut cfg).unwrap();
        #[cfg(windows)]
        {
            assert!(cfg.translate_api_key.starts_with(SECRET_PREFIX));
            assert!(cfg.ai_providers[0].api_key.starts_with(SECRET_PREFIX));
            assert!(cfg.translate_baidu_secret.starts_with(SECRET_PREFIX));
            assert!(cfg.translate_tencent_secret_key.starts_with(SECRET_PREFIX));
            assert!(cfg.translate_xunfei_api_key.starts_with(SECRET_PREFIX));
            assert!(cfg.translate_xunfei_api_secret.starts_with(SECRET_PREFIX));
            assert!(cfg.sakurafrp_token.starts_with(SECRET_PREFIX));
            assert!(!cfg.sakurafrp_token.contains("sakura-token-123"));
            assert!(!cfg.translate_api_key.contains("legacy-key"));
            assert!(!cfg.ai_providers[0].api_key.contains("sk-provider"));
        }
        decrypt_secrets(&mut cfg);
        assert_eq!(cfg.translate_api_key, "legacy-key");
        assert_eq!(cfg.translate_baidu_secret, "baidu-secret");
        assert_eq!(cfg.translate_tencent_secret_key, "tencent-secret");
        assert_eq!(cfg.translate_xunfei_api_key, "xunfei-key");
        assert_eq!(cfg.translate_xunfei_api_secret, "xunfei-secret");
        assert_eq!(cfg.sakurafrp_token, "sakura-token-123");
        assert_eq!(cfg.ai_providers[0].api_key, "sk-provider");
    }

    /// 自定义主题要能完整存取，否则重启后主题会丢
    #[test]
    fn custom_themes_survive_roundtrip() {
        let mut cfg = Config::default();
        cfg.custom_themes.push(theme());
        cfg.theme = "custom:theme-test".into();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.custom_themes, vec![theme()]);
        assert_eq!(back.theme, "custom:theme-test");
    }

    /// 旧配置文件没有 custom_themes 字段时按空列表加载，不能整个读失败
    #[test]
    fn old_config_without_custom_themes_still_loads() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("custom_themes");
        let cfg: Config = serde_json::from_value(value).unwrap();
        assert!(cfg.custom_themes.is_empty());
    }

    /// 多次手动添加 Java 要全部保留，且大小写不同的同一路径不能重复
    #[test]
    fn manual_java_paths_accumulate() {
        let mut cfg = Config::default();
        cfg.remember_java(r"C:\Java\jdk17\bin\java.exe");
        cfg.remember_java(r"D:\jdks\jdk21\bin\java.exe");
        cfg.remember_java(r"c:\java\JDK17\bin\java.exe");
        assert_eq!(cfg.extra_java_paths.len(), 2);
        assert_eq!(cfg.extra_java_paths[0], r"C:\Java\jdk17\bin\java.exe");
        assert_eq!(cfg.java_path.as_deref(), Some(r"c:\java\JDK17\bin\java.exe"));
    }

    /// 旧配置没有 extra_java_paths 字段时也要能加载
    #[test]
    fn old_config_without_extra_java_paths_still_loads() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("extra_java_paths");
        let cfg: Config = serde_json::from_value(value).unwrap();
        assert!(cfg.extra_java_paths.is_empty());
    }

    /// 旧配置没有 Java 下载筛选字段时默认只看 LTS 版本
    #[test]
    fn old_config_without_java_lts_filter_defaults_to_lts_only() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("java_runtime_lts_only");
        let cfg: Config = serde_json::from_value(value).unwrap();
        assert!(cfg.java_runtime_lts_only);
    }

    /// 整包搬家：旧根目录下的路径要改成新根，且不能误伤前缀相同的兄弟目录
    #[test]
    fn rebases_paths_between_roots() {
        let old = r"C:\Users\me\Desktop\DOCL";
        let new = r"D:\Games\DOCL";
        assert_eq!(
            rebase_path(r"C:\Users\me\Desktop\DOCL\data\.minecraft", old, new).as_deref(),
            Some(r"D:\Games\DOCL\data\.minecraft")
        );
        // 大小写不敏感
        assert_eq!(
            rebase_path(r"c:\users\ME\desktop\docl\data\bg.png", old, new).as_deref(),
            Some(r"D:\Games\DOCL\data\bg.png")
        );
        // 前缀相同但不是子路径，不能替换
        assert!(rebase_path(r"C:\Users\me\Desktop\DOCL2\data", old, new).is_none());
        // 外部路径、内置背景保持原样
        assert!(rebase_path(r"E:\Other\.minecraft", old, new).is_none());
        assert!(rebase_path("builtin:forest", old, new).is_none());
    }

    /// 游戏目录不存在时回落到默认位置，存在的自定义目录保持不变
    #[test]
    fn heals_missing_game_dir() {
        let mut cfg = Config::default();
        cfg.game_dir = r"Z:\nowhere\.minecraft".into();
        cfg.heal_paths();
        assert_eq!(cfg.game_dir, default_game_dir().to_string_lossy());

        let existing = std::env::temp_dir().join("docl-heal-test");
        std::fs::create_dir_all(&existing).unwrap();
        cfg.game_dir = existing.to_string_lossy().to_string();
        cfg.heal_paths();
        assert_eq!(cfg.game_dir, existing.to_string_lossy());
        let _ = std::fs::remove_dir_all(&existing);
    }

    /// 启动台简洁模式：旧配置缺字段时默认关闭，新配置能正常保存与读回
    #[test]
    fn home_simple_defaults_to_false_and_roundtrips() {
        let legacy: Config = serde_json::from_str("{}").unwrap();
        assert!(!legacy.home_simple);

        let mut cfg = Config::default();
        assert!(!cfg.home_simple);
        cfg.home_simple = true;
        let encoded = serde_json::to_string(&cfg).unwrap();
        let decoded: Config = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.home_simple);
    }

    /// 启动台组件栏：旧配置缺字段时使用默认组件列表，自定义列表与便签能读回
    #[test]
    fn home_widgets_and_note_defaults_and_roundtrip() {
        let legacy: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.home_widgets, vec!["news", "terracotta"]);
        assert!(legacy.home_widget_layout.is_empty());
        assert!(legacy.home_note.is_empty());

        let mut cfg = Config::default();
        cfg.home_widgets = vec!["notes".into(), "downloads".into()];
        cfg.home_widget_layout = vec![
            HomeWidgetLayoutItem {
                id: "notes".into(),
                size: "tall".into(),
            },
            HomeWidgetLayoutItem {
                id: "downloads".into(),
                size: "wide".into(),
            },
        ];
        cfg.home_note = "先装 Java".into();
        let encoded = serde_json::to_string(&cfg).unwrap();
        let decoded: Config = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.home_widgets, vec!["notes", "downloads"]);
        assert_eq!(
            decoded.home_widget_layout,
            vec![
                HomeWidgetLayoutItem {
                    id: "notes".into(),
                    size: "tall".into(),
                },
                HomeWidgetLayoutItem {
                    id: "downloads".into(),
                    size: "wide".into(),
                },
            ]
        );
        assert_eq!(decoded.home_note, "先装 Java");
    }
}
