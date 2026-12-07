use crate::auth::{self, Account};
use crate::config;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

const SKIN_SIZE: u32 = 64;
const MAX_SKIN_BYTES: usize = 2 * 1024 * 1024;

pub fn skins_dir() -> PathBuf {
    config::data_dir().join("skins")
}

fn safe_id(account_id: &str) -> String {
    account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn local_skin_path(account_id: &str) -> PathBuf {
    skins_dir().join(format!("{}.png", safe_id(account_id)))
}

pub fn to_data_url(bytes: &[u8], mime: &str) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

/// 内置的 Steve 皮肤，离线账号与未登录时使用。
pub fn default_skin() -> String {
    let entry = DEFAULT_SKINS
        .iter()
        .find(|skin| skin.id == "steve")
        .unwrap_or(&DEFAULT_SKINS[0]);
    let bytes = normalize_png(entry.bytes.to_vec()).unwrap_or_else(|_| entry.bytes.to_vec());
    to_data_url(&bytes, "image/png")
}

pub struct DefaultSkinEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub model: &'static str,
    pub bytes: &'static [u8],
}

const DEFAULT_SKINS: &[DefaultSkinEntry] = &[
    DefaultSkinEntry {
        id: "steve",
        name: "Steve",
        model: "classic",
        bytes: include_bytes!("../assets/skins/steve.png"),
    },
    DefaultSkinEntry {
        id: "alex",
        name: "Alex",
        model: "slim",
        bytes: include_bytes!("../assets/skins/alex.png"),
    },
    DefaultSkinEntry {
        id: "ari",
        name: "Ari",
        model: "slim",
        bytes: include_bytes!("../assets/skins/ari.png"),
    },
    DefaultSkinEntry {
        id: "kai",
        name: "Kai",
        model: "classic",
        bytes: include_bytes!("../assets/skins/kai.png"),
    },
    DefaultSkinEntry {
        id: "noor",
        name: "Noor",
        model: "classic",
        bytes: include_bytes!("../assets/skins/noor.png"),
    },
    DefaultSkinEntry {
        id: "sunny",
        name: "Sunny",
        model: "classic",
        bytes: include_bytes!("../assets/skins/sunny.png"),
    },
    DefaultSkinEntry {
        id: "zuri",
        name: "Zuri",
        model: "classic",
        bytes: include_bytes!("../assets/skins/zuri.png"),
    },
    DefaultSkinEntry {
        id: "makena",
        name: "Makena",
        model: "classic",
        bytes: include_bytes!("../assets/skins/makena.png"),
    },
    DefaultSkinEntry {
        id: "efe",
        name: "Efe",
        model: "classic",
        bytes: include_bytes!("../assets/skins/efe.png"),
    },
];

fn default_index(seed: &str) -> usize {
    let mut hash: u32 = 2166136261;
    for byte in seed.bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash as usize % DEFAULT_SKINS.len()
}

/// 每个账号固定挑一套默认皮肤，避免所有离线账号长一样。
pub fn default_skin_for(seed: &str) -> (String, String) {
    let entry = &DEFAULT_SKINS[default_index(seed)];
    let bytes = normalize_png(entry.bytes.to_vec()).unwrap_or_else(|_| entry.bytes.to_vec());
    (to_data_url(&bytes, "image/png"), entry.model.to_string())
}

/// 内置默认皮肤的字节，用于识别旧版本给第三方账号预装的占位皮肤。
fn builtin_skin_bytes(seed: &str) -> Option<Vec<u8>> {
    let entry = &DEFAULT_SKINS[default_index(seed)];
    normalize_png(entry.bytes.to_vec()).ok()
}

pub fn install_default(account_id: &str, seed: &str) -> Result<(PathBuf, String)> {
    let entry = &DEFAULT_SKINS[default_index(seed)];
    let bytes = normalize_png(entry.bytes.to_vec()).context("默认皮肤损坏")?;
    std::fs::create_dir_all(skins_dir())?;
    let path = local_skin_path(account_id);
    std::fs::write(&path, bytes)?;
    Ok((path, entry.model.to_string()))
}

#[derive(serde::Serialize)]
pub struct DefaultSkinView {
    pub id: String,
    pub name: String,
    pub model: String,
    pub data_url: String,
}

pub fn default_skins() -> Vec<DefaultSkinView> {
    DEFAULT_SKINS
        .iter()
        .map(|entry| {
            let bytes = normalize_png(entry.bytes.to_vec())
                .unwrap_or_else(|_| entry.bytes.to_vec());
            DefaultSkinView {
                id: entry.id.to_string(),
                name: entry.name.to_string(),
                model: entry.model.to_string(),
                data_url: to_data_url(&bytes, "image/png"),
            }
        })
        .collect()
}

fn decode_base64(raw: &str) -> Result<Vec<u8>> {
    let value = raw
        .split_once(',')
        .map(|(_, rest)| rest)
        .unwrap_or(raw)
        .trim();
    if value.len() > MAX_SKIN_BYTES * 2 {
        bail!("皮肤文件过大（上限 2 MB）");
    }
    STANDARD.decode(value).context("皮肤 base64 解码失败")
}

/// 把任意颜色类型的 PNG 统一展成 8 位 RGBA。
fn frame_rgba(frame: &png::OutputInfo, bytes: &[u8]) -> Vec<u8> {
    let pixels = (frame.width as usize) * (frame.height as usize);
    let mut out = vec![0u8; pixels * 4];
    match frame.color_type {
        png::ColorType::Rgba => {
            let len = (pixels * 4).min(bytes.len());
            out[..len].copy_from_slice(&bytes[..len]);
        }
        png::ColorType::Rgb => {
            for index in 0..pixels {
                let src = index * 3;
                if src + 3 > bytes.len() {
                    break;
                }
                out[index * 4] = bytes[src];
                out[index * 4 + 1] = bytes[src + 1];
                out[index * 4 + 2] = bytes[src + 2];
                out[index * 4 + 3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for index in 0..pixels {
                let src = index * 2;
                if src + 2 > bytes.len() {
                    break;
                }
                let value = bytes[src];
                out[index * 4] = value;
                out[index * 4 + 1] = value;
                out[index * 4 + 2] = value;
                out[index * 4 + 3] = bytes[src + 1];
            }
        }
        // 索引色在 EXPAND 之后不会出现；灰度按不透明处理，至少不产生乱码
        png::ColorType::Grayscale | png::ColorType::Indexed => {
            for index in 0..pixels {
                if index >= bytes.len() {
                    break;
                }
                let value = bytes[index];
                out[index * 4] = value;
                out[index * 4 + 1] = value;
                out[index * 4 + 2] = value;
                out[index * 4 + 3] = 255;
            }
        }
    }
    out
}

/// 把一块矩形从源图搬到目标图；`flip_x` 时水平翻转（镜像四肢用）。
/// 矩形为 (源 x, 源 y, 宽, 高, 目标 x, 目标 y)。
fn blit_rgba(
    src: &[u8],
    src_width: u32,
    dst: &mut [u8],
    dst_width: u32,
    rect: (u32, u32, u32, u32, u32, u32),
    flip_x: bool,
) {
    let (sx, sy, w, h, dx, dy) = rect;
    for y in 0..h {
        for x in 0..w {
            let target_x = if flip_x { w - 1 - x } else { x };
            let from = (((sy + y) as usize * src_width as usize) + (sx + x) as usize) * 4;
            let to = (((dy + y) as usize * dst_width as usize) + (dx + target_x) as usize) * 4;
            if from + 4 <= src.len() && to + 4 <= dst.len() {
                dst[to..to + 4].copy_from_slice(&src[from..from + 4]);
            }
        }
    }
}

/// 64×32 旧皮肤的四肢镜像表：逐面水平翻转，并让内外侧互换。
/// 与前端 `skin.ts` 的 `mirrorLegacyLimbs`、skinview-utils 的 `convertSkinTo1_8` 一致。
/// (源 x, 源 y, 宽, 高, 目标 x, 目标 y)
const LEGACY_MIRROR: [(u32, u32, u32, u32, u32, u32); 12] = [
    // 右腿 → 左腿
    (4, 16, 4, 4, 20, 48),
    (8, 16, 4, 4, 24, 48),
    (0, 20, 4, 12, 24, 52),
    (4, 20, 4, 12, 20, 52),
    (8, 20, 4, 12, 16, 52),
    (12, 20, 4, 12, 28, 52),
    // 右臂 → 左臂
    (44, 16, 4, 4, 36, 48),
    (48, 16, 4, 4, 40, 48),
    (40, 20, 4, 12, 40, 52),
    (44, 20, 4, 12, 36, 52),
    (48, 20, 4, 12, 32, 52),
    (52, 20, 4, 12, 44, 52),
];

/// 校验 PNG 并统一为 64×64。64×32 旧皮肤会补成现代布局。
pub fn normalize_png(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if bytes.len() > MAX_SKIN_BYTES {
        bail!("皮肤文件过大（上限 2 MB）");
    }
    if bytes.len() < 33 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        bail!("不是有效的 PNG 图片");
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    // 索引色 / 16 位 / 无 alpha 的 PNG 都统一展开成 8 位 RGBA，
    // 否则按 4 字节步长读源图会整张错位（帽子和四肢会变成透明或乱码）
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("解码 PNG 失败")?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width != SKIN_SIZE || (height != SKIN_SIZE && height != 32) {
        bail!("皮肤尺寸必须是 64×64 或 64×32，当前为 {width}×{height}");
    }
    if height == SKIN_SIZE {
        return Ok(bytes);
    }

    let mut buffer = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buffer)?;
    let source = frame_rgba(&frame, &buffer[..frame.buffer_size()]);

    let mut out = vec![0u8; (SKIN_SIZE * SKIN_SIZE * 4) as usize];
    // 原样保留：头部、帽子、身体、右臂、右腿
    for rect in [
        (0, 0, 32, 16, 0, 0),
        (32, 0, 32, 16, 32, 0),
        (16, 16, 24, 16, 16, 16),
        (40, 16, 16, 16, 40, 16),
        (0, 16, 16, 16, 0, 16),
    ] {
        blit_rgba(&source, width, &mut out, SKIN_SIZE, rect, false);
    }
    for rect in LEGACY_MIRROR {
        blit_rgba(&source, width, &mut out, SKIN_SIZE, rect, true);
    }

    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, SKIN_SIZE, SKIN_SIZE);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&out)?;
    }
    Ok(encoded)
}

pub fn decode_and_normalize(raw: &str) -> Result<Vec<u8>> {
    normalize_png(decode_base64(raw)?)
}

pub fn save_local(account_id: &str, raw_base64: &str) -> Result<PathBuf> {
    let bytes = decode_and_normalize(raw_base64)?;
    std::fs::create_dir_all(skins_dir())?;
    let path = local_skin_path(account_id);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

pub fn read_local_bytes(path: &str) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

pub fn current_bytes(account: &Account) -> Option<Vec<u8>> {
    account
        .skin_path
        .as_ref()
        .and_then(|path| read_local_bytes(path))
}

#[derive(Deserialize)]
struct ProfileProperty {
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct ProfileResponse {
    #[serde(default)]
    properties: Vec<ProfileProperty>,
}

#[derive(Deserialize)]
struct TexturePayload {
    textures: TextureMap,
}

#[derive(Deserialize)]
struct TextureMap {
    #[serde(rename = "SKIN")]
    skin: Option<SkinTexture>,
    #[serde(rename = "CAPE")]
    cape: Option<SkinTexture>,
}

#[derive(Deserialize)]
struct SkinTexture {
    url: String,
    #[serde(default)]
    metadata: Option<SkinMetadata>,
}

#[derive(Deserialize)]
struct SkinMetadata {
    #[serde(default)]
    model: String,
}

/// 读取 Yggdrasil/sessionserver 档案并解出 textures 属性。
async fn profile_textures(client: &reqwest::Client, url: &str) -> Result<TextureMap> {
    let profile: ProfileResponse = client
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
        .context("读取皮肤档案失败")?;

    let property = profile
        .properties
        .iter()
        .find(|p| p.name == "textures")
        .ok_or_else(|| anyhow!("档案里没有皮肤信息"))?;
    let decoded = STANDARD
        .decode(property.value.as_bytes())
        .context("皮肤属性解码失败")?;
    let payload: TexturePayload =
        serde_json::from_slice(&decoded).context("皮肤属性解析失败")?;
    Ok(payload.textures)
}

/// 读取档案里的皮肤并下载（Mojang 与第三方皮肤站格式一致）。
async fn skin_from_profile(client: &reqwest::Client, url: &str) -> Result<(Vec<u8>, String)> {
    let textures = profile_textures(client, url).await?;
    let skin = textures
        .skin
        .ok_or_else(|| anyhow!("该账号没有设置皮肤"))?;
    let model = skin
        .metadata
        .as_ref()
        .map(|m| m.model.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "classic".into());
    let bytes = client
        .get(&skin.url)
        .timeout(Duration::from_secs(8))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?
        .to_vec();
    Ok((bytes, model))
}

pub async fn official_skin(client: &reqwest::Client, uuid: &str) -> Result<(Vec<u8>, String)> {
    skin_from_profile(
        client,
        &format!("https://sessionserver.mojang.com/session/minecraft/profile/{uuid}"),
    )
    .await
}

/// 第三方皮肤站（LittleSkin 等）的 Yggdrasil 档案接口。
pub async fn authlib_skin(
    client: &reqwest::Client,
    root: &str,
    uuid: &str,
) -> Result<(Vec<u8>, String)> {
    let root = root.trim().trim_end_matches('/');
    if root.is_empty() || uuid.is_empty() {
        bail!("皮肤站地址或角色 UUID 为空");
    }
    skin_from_profile(
        client,
        &format!("{root}/sessionserver/session/minecraft/profile/{uuid}"),
    )
    .await
}

pub async fn fallback_skin(
    client: &reqwest::Client,
    uuid: &str,
) -> Result<Vec<u8>> {
    let bytes = client
        .get(format!("https://mc-heads.net/skin/{uuid}"))
        .timeout(Duration::from_secs(8))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?
        .to_vec();
    Ok(bytes)
}

/// 官方皮肤缓存：网络正常时顺手存一份，网络不通时头像不至于变成默认皮肤。
fn cached_skin_path(uuid: &str) -> PathBuf {
    config::data_dir()
        .join("cache")
        .join("skins")
        .join(format!("{}.png", safe_id(uuid)))
}

fn save_cached_skin(uuid: &str, bytes: &[u8], model: &str) {
    let path = cached_skin_path(uuid);
    let _ = crate::config::write_atomic(&path, bytes);
    let _ = std::fs::write(path.with_extension("model"), model.as_bytes());
}

fn load_cached_skin(uuid: &str) -> Option<(Vec<u8>, String)> {
    let path = cached_skin_path(uuid);
    let bytes = std::fs::read(&path).ok()?;
    let model = std::fs::read_to_string(path.with_extension("model"))
        .unwrap_or_else(|_| "classic".into())
        .trim()
        .to_string();
    Some((bytes, if model.is_empty() { "classic".into() } else { model }))
}

/// 账号页 3D 预览所需的皮肤/披风数据。
pub struct LoadedSkin {
    pub data_url: String,
    pub model: String,
    pub source: String,
}

pub async fn load_skin(client: &reqwest::Client, account: &Account) -> LoadedSkin {
    if let Some(bytes) = current_bytes(account) {
        let model = if account.skin_model.is_empty() {
            "classic".to_string()
        } else {
            account.skin_model.clone()
        };
        // 旧版本给第三方账号写过内置默认皮肤作占位，不能让它在皮肤站皮肤之前生效
        let placeholder = account.kind == "authlib"
            && builtin_skin_bytes(&account.id)
                .map(|builtin| builtin == bytes)
                .unwrap_or(false);
        if !placeholder {
            return LoadedSkin {
                data_url: to_data_url(&bytes, "image/png"),
                model,
                source: "local".into(),
            };
        }
    }
    if account.kind == "authlib" {
        if let Some(root) = account
            .authlib_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if let Ok((bytes, model)) = authlib_skin(client, root, &account.uuid).await {
                return LoadedSkin {
                    data_url: to_data_url(&bytes, "image/png"),
                    model,
                    source: "authlib".into(),
                };
            }
        }
    }
    if account.kind == "microsoft" {
        if let Ok((bytes, model)) = official_skin(client, &account.uuid).await {
            save_cached_skin(&account.uuid, &bytes, &model);
            return LoadedSkin {
                data_url: to_data_url(&bytes, "image/png"),
                model,
                source: "official".into(),
            };
        }
        if let Ok(bytes) = fallback_skin(client, &account.uuid).await {
            save_cached_skin(&account.uuid, &bytes, "classic");
            return LoadedSkin {
                data_url: to_data_url(&bytes, "image/png"),
                model: "classic".into(),
                source: "official".into(),
            };
        }
        // 官方接口与备选站点都不通时用上次成功拉到的皮肤，别直接退回默认形象
        if let Some((bytes, model)) = load_cached_skin(&account.uuid) {
            return LoadedSkin {
                data_url: to_data_url(&bytes, "image/png"),
                model,
                source: "cache".into(),
            };
        }
    }
    let (data_url, model) = default_skin_for(&account.id);
    LoadedSkin {
        data_url,
        model,
        source: "default".into(),
    }
}

/// 上传皮肤到 Mojang，成功后返回刷新过的账号（新令牌要由调用方落盘，
/// 否则轮换后的 refresh_token 会丢失，下次刷新可能失效）。
pub async fn upload_skin(
    client: &reqwest::Client,
    account: &Account,
    raw_base64: &str,
    model: &str,
) -> Result<Account> {
    if account.kind != "microsoft" {
        bail!("只有微软账号可以上传官方皮肤");
    }
    let bytes = decode_and_normalize(raw_base64)?;
    let mut refreshed = auth::refresh(client, account)
        .await
        .context("刷新微软登录凭据失败")?;
    // 刷新可能轮换 refresh_token：先落盘，避免后续上传失败时新令牌丢失
    auth::persist(&refreshed).context("保存刷新后的登录凭据失败")?;
    let mut response =
        post_skin(client, &refreshed.access_token, &bytes, model).await?;
    // 本地记录的过期时间可能有偏差，或令牌刚被吊销：强制换一次再试
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        refreshed = auth::refresh_forced(client, &refreshed)
            .await
            .context("登录凭据已失效，请重新登录微软账号")?;
        auth::persist(&refreshed).context("保存刷新后的登录凭据失败")?;
        response = post_skin(client, &refreshed.access_token, &bytes, model).await?;
    }
    let status = response.status();
    if status.is_success() {
        return Ok(refreshed);
    }
    let text = response.text().await.unwrap_or_default();
    let detail: String = text.trim().chars().take(300).collect();
    let base = match status.as_u16() {
        401 => "登录凭据已失效，请重新登录微软账号".to_string(),
        403 => "Mojang 拒绝上传（账号可能未拥有 Java 版或令牌权限不足）".to_string(),
        429 => "上传过于频繁，请稍后再试".to_string(),
        _ => format!("上传失败（{status}）"),
    };
    if detail.is_empty() {
        bail!(base)
    }
    bail!("{base}：{detail}")
}

async fn post_skin(
    client: &reqwest::Client,
    token: &str,
    bytes: &[u8],
    model: &str,
) -> Result<reqwest::Response> {
    let part = reqwest::multipart::Part::bytes(bytes.to_vec())
        .file_name("skin.png")
        .mime_str("image/png")?;
    let form = reqwest::multipart::Form::new()
        .text("variant", model.to_string())
        .part("file", part);
    // Mojang 的皮肤上传接口要求 POST；用 PUT 会返回 405 Method Not Allowed
    client
        .post("https://api.minecraftservices.com/minecraft/profile/skins")
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .context("无法连接 Mojang 皮肤服务，请检查网络或代理")
}

pub fn export_bytes(account: &Account, target: &str) -> Result<()> {
    let bytes = current_bytes(account).ok_or_else(|| anyhow!("该账号还没有本地皮肤"))?;
    if let Some(parent) = std::path::Path::new(target).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(target, bytes)?;
    Ok(())
}

// ---------- 披风：本地库 / 导入导出 / 第三方上传 ----------

const CAPE_WIDTH: u32 = 64;
const CAPE_HEIGHT: u32 = 32;

fn capes_dir() -> PathBuf {
    skins_dir().join("capes")
}

/// 披风只接受 64×32 的 PNG；皮肤那套 64×32→64×64 的旧版补全不适用于披风
fn normalize_cape_png(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if bytes.len() > MAX_SKIN_BYTES {
        bail!("披风文件过大（上限 2 MB）");
    }
    if bytes.len() < 33 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        bail!("不是有效的 PNG 图片");
    }
    let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    let reader = decoder.read_info().context("解码 PNG 失败")?;
    let info = reader.info();
    if info.width != CAPE_WIDTH || info.height != CAPE_HEIGHT {
        bail!(
            "披风尺寸必须是 {CAPE_WIDTH}×{CAPE_HEIGHT}，当前为 {}×{}",
            info.width,
            info.height
        );
    }
    Ok(bytes)
}

fn decode_cape_base64(raw: &str) -> Result<Vec<u8>> {
    normalize_cape_png(decode_base64(raw)?)
}

fn cape_path(name: &str) -> PathBuf {
    capes_dir().join(format!("{}.png", safe_id(name)))
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalCapeView {
    pub name: String,
    pub saved_at: i64,
    pub data_url: String,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn save_local_cape(name: &str, raw_base64: &str) -> Result<LocalCapeView> {
    let name = name.trim();
    if name.is_empty() {
        bail!("披风名称不能为空");
    }
    let name: String = name.chars().take(32).collect();
    let bytes = decode_cape_base64(raw_base64)?;
    std::fs::create_dir_all(capes_dir())?;
    std::fs::write(cape_path(&name), &bytes).context("保存披风失败")?;
    Ok(LocalCapeView {
        name,
        saved_at: now_secs(),
        data_url: to_data_url(&bytes, "image/png"),
    })
}

pub fn list_local_capes() -> Vec<LocalCapeView> {
    let Ok(entries) = std::fs::read_dir(capes_dir()) else {
        return Vec::new();
    };
    let mut list: Vec<LocalCapeView> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().map(|ext| ext != "png").unwrap_or(true) {
                return None;
            }
            let bytes = std::fs::read(&path).ok()?;
            if normalize_cape_png(bytes.clone()).is_err() {
                return None;
            }
            let saved_at = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            Some(LocalCapeView {
                name: path.file_stem()?.to_string_lossy().to_string(),
                saved_at,
                data_url: to_data_url(&bytes, "image/png"),
            })
        })
        .collect();
    list.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
    list
}

pub fn remove_local_cape(name: &str) -> Result<()> {
    let path = cape_path(name);
    if !path.is_file() {
        bail!("披风不存在：{name}");
    }
    std::fs::remove_file(path).context("删除披风失败")
}

/// 导出为 PNG 文件
pub fn export_cape_file(target: &str, raw_base64: &str) -> Result<()> {
    let bytes = decode_cape_base64(raw_base64)?;
    if let Some(parent) = std::path::Path::new(target).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(target, bytes).context("写入披风文件失败")
}

/// 从本地 PNG 导入，返回 data URL 供画布直接加载
pub fn import_cape_file(path: &str) -> Result<String> {
    let bytes = std::fs::read(path).context("读取披风文件失败")?;
    let bytes = normalize_cape_png(bytes)?;
    Ok(to_data_url(&bytes, "image/png"))
}

/// 材质上传接口挂在站点根上（`{站点}/api/user/profile/{uuid}/{type}`），
/// 而 authlib_url 通常带着 `/api/yggdrasil` 前缀，需要先退回站点根再拼路径。
fn site_root(authlib_url: &str) -> String {
    let root = authlib_url.trim().trim_end_matches('/');
    for suffix in ["/api/yggdrasil", "/api/yggdrasil/v2", "/api"] {
        if let Some(stripped) = root.strip_suffix(suffix) {
            return stripped.trim_end_matches('/').to_string();
        }
    }
    root.to_string()
}

/// 上传到 authlib 第三方皮肤站（LittleSkin 等）。
/// 微软账号没有自定义披风上传接口，只能选择账号已拥有的披风。
pub async fn upload_cape(
    client: &reqwest::Client,
    account: &Account,
    raw_base64: &str,
) -> Result<()> {
    let bytes = decode_cape_base64(raw_base64)?;
    let Some(root) = account
        .authlib_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        bail!("微软账号不支持上传自定义披风，请在账号页选择已拥有的披风");
    };
    if account.access_token.is_empty() {
        bail!("登录凭据缺失，请先重新登录该皮肤站账号");
    }
    let part = reqwest::multipart::Part::bytes(bytes)
        .file_name("cape.png")
        .mime_str("image/png")?;
    let form = reqwest::multipart::Form::new().part("file", part);
    let url = format!(
        "{}/api/user/profile/{}/cape",
        site_root(root),
        account.uuid
    );
    let response = client
        .put(url)
        .bearer_auth(&account.access_token)
        .multipart(form)
        .send()
        .await
        .context("连接皮肤站失败")?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    let message = match status.as_u16() {
        401 | 403 => "皮肤站拒绝上传：登录已过期或令牌权限不足，请重新登录该账号".to_string(),
        404 => format!(
            "该皮肤站没有开放材质上传接口，请到 {}/user/player 网页上传披风",
            site_root(root)
        ),
        413 => "披风文件超出皮肤站限制".to_string(),
        _ => format!("上传失败（{status}）：{text}"),
    };
    bail!(message)
}

// ---------- 皮肤库 ----------

fn library_dir() -> PathBuf {
    skins_dir().join("library")
}

fn library_index_path() -> PathBuf {
    library_dir().join("library.json")
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct LibraryEntry {
    pub id: String,
    pub name: String,
    pub model: String,
    pub source: String,
    pub created_at: i64,
}

#[derive(serde::Serialize)]
pub struct LibraryItemView {
    pub id: String,
    pub name: String,
    pub model: String,
    pub source: String,
    pub created_at: i64,
    pub data_url: String,
}

pub fn load_library() -> Vec<LibraryEntry> {
    let raw = match std::fs::read(library_index_path()) {
        Ok(raw) => raw,
        Err(_) => return Vec::new(),
    };
    serde_json::from_slice(&raw).unwrap_or_default()
}

fn save_library(entries: &[LibraryEntry]) -> Result<()> {
    std::fs::create_dir_all(library_dir())?;
    let raw = serde_json::to_vec_pretty(entries)?;
    std::fs::write(library_index_path(), raw)?;
    Ok(())
}

fn library_png_path(id: &str) -> PathBuf {
    library_dir().join(format!("{}.png", safe_id(id)))
}

fn new_library_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}", nanos)
}

pub fn library_add(
    name: &str,
    model: &str,
    bytes: Vec<u8>,
    source: &str,
) -> Result<LibraryEntry> {
    let name = name.trim();
    if name.is_empty() {
        bail!("名称不能为空");
    }
    let bytes = normalize_png(bytes)?;
    let entry = LibraryEntry {
        id: new_library_id(),
        name: name.chars().take(32).collect(),
        model: if model == "slim" { "slim".into() } else { "classic".into() },
        source: source.to_string(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    };
    std::fs::create_dir_all(library_dir())?;
    std::fs::write(library_png_path(&entry.id), bytes)?;
    let mut entries = load_library();
    entries.retain(|item| item.name != entry.name);
    entries.push(entry.clone());
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    save_library(&entries)?;
    Ok(entry)
}

pub fn library_rename(id: &str, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("名称不能为空");
    }
    let mut entries = load_library();
    let entry = entries
        .iter_mut()
        .find(|item| item.id == id)
        .ok_or_else(|| anyhow!("皮肤不存在"))?;
    entry.name = name.chars().take(32).collect();
    save_library(&entries)
}

pub fn library_remove(id: &str) -> Result<()> {
    let mut entries = load_library();
    let before = entries.len();
    entries.retain(|item| item.id != id);
    if entries.len() == before {
        bail!("皮肤不存在");
    }
    save_library(&entries)?;
    let _ = std::fs::remove_file(library_png_path(id));
    Ok(())
}

pub fn library_bytes(id: &str) -> Result<Vec<u8>> {
    std::fs::read(library_png_path(id)).context("读取皮肤文件失败")
}

pub fn library_views() -> Vec<LibraryItemView> {
    load_library()
        .into_iter()
        .filter_map(|entry| {
            let bytes = library_bytes(&entry.id).ok()?;
            Some(LibraryItemView {
                id: entry.id,
                name: entry.name,
                model: entry.model,
                source: entry.source,
                created_at: entry.created_at,
                data_url: to_data_url(&bytes, "image/png"),
            })
        })
        .collect()
}

// ---------- 按玩家名抓取 ----------

#[derive(Deserialize)]
struct PlayerLookup {
    id: String,
    name: String,
}

/// 通过 Mojang 官方接口拉取指定玩家的当前皮肤，返回（玩家名，皮肤字节，模型）。
pub async fn player_skin(client: &reqwest::Client, name: &str) -> Result<(String, Vec<u8>, String)> {
    let name = name.trim();
    if name.len() < 3 || name.len() > 16 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("玩家名格式不正确（3-16 位字母、数字或下划线）");
    }
    let response = client
        .get(format!(
            "https://api.mojang.com/users/profiles/minecraft/{name}"
        ))
        .send()
        .await?;
    if response.status().as_u16() == 404 || response.status().as_u16() == 204 {
        bail!("玩家不存在（仅限正版玩家名）");
    }
    let lookup: PlayerLookup = response
        .error_for_status()?
        .json()
        .await
        .context("解析玩家信息失败")?;
    let (bytes, model) = official_skin(client, &lookup.id)
        .await
        .context("该玩家没有设置皮肤")?;
    let bytes = normalize_png(bytes)?;
    Ok((lookup.name, bytes, model))
}

// ---------- 披风 ----------

#[derive(serde::Serialize)]
pub struct CapeView {
    pub id: String,
    pub alias: String,
    pub url: String,
    pub active: bool,
}

#[derive(Deserialize)]
struct CapeInfo {
    #[serde(default)]
    id: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    alias: String,
}

#[derive(Deserialize)]
struct ProfileCapes {
    #[serde(default)]
    capes: Vec<CapeInfo>,
}

pub async fn list_capes(client: &reqwest::Client, account: &Account) -> Result<Vec<CapeView>> {    // 第三方账号：披风由皮肤站的角色档案下发，这里只读展示当前披风
    if account.kind == "authlib" {
        let root = account
            .authlib_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("第三方账号缺少皮肤站地址"))?;
        let textures = profile_textures(
            client,
            &format!(
                "{}/sessionserver/session/minecraft/profile/{}",
                root.trim_end_matches('/'),
                account.uuid
            ),
        )
        .await?;
        return Ok(textures
            .cape
            .map(|cape| {
                vec![CapeView {
                    id: "authlib".into(),
                    alias: "当前披风".into(),
                    url: cape.url,
                    active: true,
                }]
            })
            .unwrap_or_default());
    }
    if account.kind != "microsoft" {
        bail!("离线账号没有披风");
    }
    let refreshed = auth::refresh(client, account)
        .await
        .context("刷新微软登录凭据失败")?;
    let profile: ProfileCapes = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(&refreshed.access_token)
        .send()
        .await?
        .error_for_status()
        .context("读取披风列表失败")?
        .json()
        .await
        .context("解析披风列表失败")?;
    Ok(profile
        .capes
        .into_iter()
        .map(|cape| CapeView {
            id: cape.id,
            alias: cape.alias,
            url: cape.url,
            active: cape.state == "ACTIVE",
        })
        .collect())
}

/// 当前生效披风的 data URL。
/// 远程贴图直接给前端 3D 预览会污染画布（CORS），所以由后端代下再转 data URL。
pub async fn active_cape_data(
    client: &reqwest::Client,
    account: &Account,
) -> Result<Option<String>> {
    let capes = list_capes(client, account).await?;
    let Some(active) = capes.into_iter().find(|cape| cape.active) else {
        return Ok(None);
    };
    Ok(Some(cape_data_url(client, &active.url).await?))
}

/// 微软档案返回的披风地址是 http，第三方皮肤站也常用 http。
/// Mojang 贴图同时支持 https，优先升级，避免 WebView 混合内容拦截；
/// 其他地址保持原协议，否则皮肤站的 http 图会直接读不到。
fn normalize_texture_url(url: &str) -> Result<String> {
    let target = url.trim();
    if let Some(rest) = target.strip_prefix("http://") {
        if rest.starts_with("textures.minecraft.net/") {
            return Ok(format!("https://{rest}"));
        }
        return Ok(target.to_string());
    }
    if target.starts_with("https://") {
        return Ok(target.to_string());
    }
    bail!("披风贴图地址不合法")
}

/// 把披风贴图 URL 转成 data URL。
/// 前端 3D 预览需要 data URL，直接使用远程地址会因跨域污染画布。
pub async fn cape_data_url(client: &reqwest::Client, url: &str) -> Result<String> {
    let target = normalize_texture_url(url)?;
    let response = client
        .get(&target)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .context("下载披风贴图失败")?;
    if !response.status().is_success() {
        bail!("下载披风贴图失败：HTTP {}", response.status());
    }
    let bytes = response.bytes().await?.to_vec();
    // 披风贴图只有几 KB，限制大小避免任意地址把大文件读进内存
    if bytes.len() > 2 * 1024 * 1024 {
        bail!("披风贴图过大");
    }
    if !looks_like_image(&bytes) {
        bail!("披风贴图不是有效图片");
    }
    Ok(to_data_url(&bytes, "image/png"))
}

fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"BM")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

pub async fn set_cape(
    client: &reqwest::Client,
    account: &Account,
    cape_id: Option<&str>,
) -> Result<()> {    if account.kind == "authlib" {
        bail!("第三方账号的披风需要在皮肤站切换");
    }
    if account.kind != "microsoft" {
        bail!("离线账号没有披风");
    }
    let refreshed = auth::refresh(client, account)
        .await
        .context("刷新微软登录凭据失败")?;
    let url = "https://api.minecraftservices.com/minecraft/profile/capes/active";
    let response = match cape_id {
        Some(id) => {
            client
                .put(url)
                .bearer_auth(&refreshed.access_token)
                .json(&serde_json::json!({ "capeId": id }))
                .send()
                .await?
        }
        None => {
            client
                .delete(url)
                .bearer_auth(&refreshed.access_token)
                .send()
                .await?
        }
    };
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let text = response.text().await.unwrap_or_default();
    let message = match status.as_u16() {
        401 => "登录凭据已失效，请重新登录微软账号".to_string(),
        429 => "操作过于频繁，请稍后再试".to_string(),
        _ => format!("披风设置失败（{status}）：{text}"),
    };
    bail!(message)
}

/// CustomSkinLoader 默认把 LocalSkin 排在 loadlist 靠后位置，还会缓存
/// 「没找到皮肤」的结果。只写图片不改配置、不清缓存，游戏里会继续显示默认皮肤，
/// 所以这里把 LocalSkin 提到首位并清掉相关缓存。
pub fn prepare_customskinloader(instance_dir: &std::path::Path, assets_root: &std::path::Path) {
    let data_dir = instance_dir.join("CustomSkinLoader");
    let _ = std::fs::create_dir_all(&data_dir);

    let config_path = data_dir.join("CustomSkinLoader.json");
    if let Ok(text) = std::fs::read_to_string(&config_path) {
        if let Ok(mut config) = serde_json::from_str::<serde_json::Value>(&text) {
            let mut changed = false;
            // 关掉贴图缓存，避免上一次「未找到皮肤」的结果继续生效
            if config.get("forceDisableCache").and_then(|v| v.as_bool()) != Some(true) {
                config["forceDisableCache"] = serde_json::Value::Bool(true);
                changed = true;
            }
            let local_entry = serde_json::json!({
                "name": "LocalSkin",
                "type": "Legacy",
                "checkPNG": false,
                "skin": "LocalSkin/skins/{USERNAME}.png",
                "model": "auto",
                "cape": "LocalSkin/capes/{USERNAME}.png",
                "elytra": "LocalSkin/elytras/{USERNAME}.png"
            });
            let mut list = config
                .get("loadlist")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            // 已有的 LocalSkin 条目（无论在第几位）先摘出来，再放回最前面
            let existing = list
                .iter()
                .position(|item| item.get("name").and_then(|v| v.as_str()) == Some("LocalSkin"));
            let entry = match existing {
                Some(index) => list.remove(index),
                None => local_entry,
            };
            let misplaced = existing != Some(0);
            list.insert(0, entry);
            if misplaced || config.get("loadlist").is_none() {
                config["loadlist"] = serde_json::Value::Array(list);
                changed = true;
            }
            if changed {
                // 保留原文件里的其他字段（version / buildNumber 等），只改这两项
                if let Ok(pretty) = serde_json::to_string_pretty(&config) {
                    let _ = std::fs::write(&config_path, pretty);
                }
            }
        }
    }

    // 清掉 CSL 自己的请求缓存，以及游戏侧的皮肤贴图缓存
    let _ = std::fs::remove_dir_all(data_dir.join("caches"));
    let _ = std::fs::remove_dir_all(assets_root.join("skins"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&vec![0u8; (width * height * 4) as usize])
                .unwrap();
        }
        out
    }

    /// 微软档案给的是 http 贴图地址，不能因为强制 https 让披风预览空白
    #[test]
    fn cape_texture_url_accepts_http_and_upgrades_mojang() {
        assert_eq!(
            normalize_texture_url("http://textures.minecraft.net/texture/abc").unwrap(),
            "https://textures.minecraft.net/texture/abc"
        );
        // 第三方皮肤站可能只有 http，保持原协议
        assert_eq!(
            normalize_texture_url("http://skin.example.com/cape.png").unwrap(),
            "http://skin.example.com/cape.png"
        );
        assert!(normalize_texture_url("ftp://example.com/a.png").is_err());
    }

    /// 披风只接受 64×32，皮肤那套 64×64 不能被当成披风混进来
    #[test]
    fn cape_png_must_be_64x32() {
        assert!(normalize_cape_png(png_of(64, 32)).is_ok());
        assert!(normalize_cape_png(png_of(64, 64)).is_err());
        assert!(normalize_cape_png(b"not a png".to_vec()).is_err());
    }

    /// 材质上传要退回站点根，不能把 authlib 的 /api/yggdrasil 前缀再拼一遍
    #[test]
    fn site_root_strips_authlib_prefix() {
        assert_eq!(
            site_root("https://littleskin.cn/api/yggdrasil"),
            "https://littleskin.cn"
        );
        assert_eq!(
            site_root("https://littleskin.cn/api/yggdrasil/"),
            "https://littleskin.cn"
        );
        assert_eq!(site_root("https://littleskin.cn/api"), "https://littleskin.cn");
        assert_eq!(
            site_root("https://skin.example.com"),
            "https://skin.example.com"
        );
    }

    /// 64×32 旧皮肤转 64×64 时帽子图层不能丢，否则头发/头盔消失，看起来像换了个皮肤
    #[test]
    fn legacy_skin_keeps_hat_layer() {
        let mut raw = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut raw, 64, 32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let mut data = vec![0u8; (64 * 32 * 4) as usize];
            let idx = ((64 + 33) * 4) as usize;
            data[idx..idx + 4].copy_from_slice(&[255, 0, 0, 255]);
            writer.write_image_data(&data).unwrap();
        }
        let normalized = normalize_png(raw).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&normalized));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size()];
        let frame = reader.next_frame(&mut buffer).unwrap();
        buffer.truncate(frame.buffer_size());
        let idx = ((64 + 33) * 4) as usize;
        assert_eq!(&buffer[idx..idx + 4], &[255, 0, 0, 255]);
    }

    fn encode_png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(data).unwrap();
        }
        out
    }

    fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size()];
        let frame = reader.next_frame(&mut buffer).unwrap();
        buffer.truncate(frame.buffer_size());
        (frame.width, frame.height, buffer)
    }

    fn set_pixel(data: &mut [u8], width: u32, x: u32, y: u32, color: [u8; 4]) {
        let index = ((y * width + x) * 4) as usize;
        data[index..index + 4].copy_from_slice(&color);
    }

    fn pixel(data: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * width + x) * 4) as usize;
        data[index..index + 4].try_into().unwrap()
    }

    /// 64×32 → 64×64 的左臂/左腿必须逐面水平翻转并互换内外侧；
    /// 整块 16×16 翻转会把顶面/底面与内外侧面全搬错，表现就是手脚贴图错乱
    #[test]
    fn legacy_skin_mirrors_left_limbs_by_face() {
        let mut data = vec![0u8; (64 * 32 * 4) as usize];
        set_pixel(&mut data, 64, 4, 20, [10, 20, 30, 255]); // 右腿正面
        set_pixel(&mut data, 64, 8, 20, [40, 50, 60, 255]); // 右腿内侧
        set_pixel(&mut data, 64, 44, 20, [70, 80, 90, 255]); // 右臂正面
        set_pixel(&mut data, 64, 40, 20, [11, 22, 33, 255]); // 右臂外侧

        let normalized = normalize_png(encode_png(64, 32, png::ColorType::Rgba, &data)).unwrap();
        let (width, height, out) = decode_png(&normalized);
        assert_eq!((width, height), (64, 64));
        // 正面落到左腿正面并左右翻转：源 x=4 → 目标 x=23
        assert_eq!(pixel(&out, width, 23, 52), [10, 20, 30, 255]);
        assert_eq!(pixel(&out, width, 20, 52), [0, 0, 0, 0]);
        // 右腿内侧 → 左腿外侧
        assert_eq!(pixel(&out, width, 19, 52), [40, 50, 60, 255]);
        // 右臂正面 → 左臂正面
        assert_eq!(pixel(&out, width, 39, 52), [70, 80, 90, 255]);
        // 右臂外侧 → 左臂内侧
        assert_eq!(pixel(&out, width, 43, 52), [11, 22, 33, 255]);
    }

    /// RGB（无 alpha）的旧皮肤也要正确转换，帽子不能因步长错位而变成透明
    #[test]
    fn legacy_rgb_skin_is_expanded() {
        let mut data = vec![0u8; (64 * 32 * 3) as usize];
        let index = ((64 + 33) * 3) as usize;
        data[index..index + 3].copy_from_slice(&[200, 10, 20]);
        let normalized = normalize_png(encode_png(64, 32, png::ColorType::Rgb, &data)).unwrap();
        let (width, _, out) = decode_png(&normalized);
        assert_eq!(pixel(&out, width, 33, 1), [200, 10, 20, 255]);
    }

    /// 索引色 PNG（pngquant 之类压缩过的皮肤很常见）同样要按 RGBA 正确展开
    #[test]
    fn legacy_indexed_skin_is_expanded() {
        let mut data = vec![0u8; (64 * 32) as usize];
        data[(64 + 33) as usize] = 1;
        let mut raw = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut raw, 64, 32);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(vec![0, 0, 0, 200, 10, 20]);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&data).unwrap();
        }
        let normalized = normalize_png(raw).unwrap();
        let (width, _, out) = decode_png(&normalized);
        assert_eq!(pixel(&out, width, 33, 1), [200, 10, 20, 255]);
    }

    /// 联网实测：能从官方档案解析出皮肤与模型。
    /// cargo test --lib skins::tests::live_official_skin -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_official_skin() {
        let client = crate::http::client();
        // jeb_ 的官方皮肤
        let (bytes, model) = official_skin(&client, "853c80ef3c3749fdaa49938b674adae6")
            .await
            .expect("读取皮肤失败");
        println!("皮肤 {} 字节，模型 {model}", bytes.len());
        assert!(!bytes.is_empty());
        assert_eq!(model, "classic");
    }

    /// LocalSkin 必须被提到 loadlist 首位，否则本地皮肤会被前面的来源遮住
    #[test]
    fn customskinloader_puts_local_skin_first() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("docl-csl-config-{stamp}"));
        let data_dir = base.join("CustomSkinLoader");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            data_dir.join("CustomSkinLoader.json"),
            r#"{
  "version": "15.1",
  "buildNumber": 41,
  "loadlist": [
    { "name": "GameProfile", "type": "GameProfile" },
    { "name": "LocalSkin", "type": "Legacy", "checkPNG": false, "skin": "LocalSkin/skins/{USERNAME}.png", "model": "slim" },
    { "name": "Mojang", "type": "MojangAPI" }
  ],
  "forceDisableCache": false
}"#,
        )
        .unwrap();

        prepare_customskinloader(&base, &base.join("assets"));
        let text = std::fs::read_to_string(data_dir.join("CustomSkinLoader.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["loadlist"][0]["name"], "LocalSkin");
        // 用户原来的 LocalSkin 参数（比如 slim 模型）要保留，不能被默认值覆盖
        assert_eq!(value["loadlist"][0]["model"], "slim");
        assert_eq!(value["loadlist"].as_array().unwrap().len(), 3);
        assert_eq!(value["forceDisableCache"], true);
        assert_eq!(value["version"], "15.1");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 配置里没有 LocalSkin 时补一个默认条目到首位
    #[test]
    fn customskinloader_adds_missing_local_skin() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("docl-csl-add-{stamp}"));
        let data_dir = base.join("CustomSkinLoader");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            data_dir.join("CustomSkinLoader.json"),
            r#"{"loadlist":[{"name":"Mojang","type":"MojangAPI"}]}"#,
        )
        .unwrap();

        prepare_customskinloader(&base, &base.join("assets"));
        let text = std::fs::read_to_string(data_dir.join("CustomSkinLoader.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["loadlist"][0]["name"], "LocalSkin");
        assert_eq!(value["loadlist"][0]["skin"], "LocalSkin/skins/{USERNAME}.png");
        assert_eq!(value["loadlist"].as_array().unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 写入皮肤后，CSL 缓存和游戏皮肤缓存都要清掉
    #[test]
    fn customskinloader_clears_stale_caches() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("docl-csl-cache-{stamp}"));
        let csl_caches = base.join("CustomSkinLoader").join("caches");
        let game_skins = base.join("assets").join("skins").join("17");
        std::fs::create_dir_all(&csl_caches).unwrap();
        std::fs::create_dir_all(&game_skins).unwrap();

        prepare_customskinloader(&base, &base.join("assets"));
        assert!(!csl_caches.exists());
        assert!(!base.join("assets").join("skins").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
