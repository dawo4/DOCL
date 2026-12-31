//! 从客户端 jar / Mod jar 里解析方块贴图，供投影 3D 预览与材料清单图标使用。
//!
//! 解析顺序与游戏一致：方块状态 → 模型（递归 parent）→ 贴图引用，
//! 找不到模型时退回直接读取 `textures/block/<name>.png` 或 `textures/item/<name>.png`。

use crate::config::Config;
use crate::instance;
use crate::install;
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::PathBuf;
use zip::ZipArchive;

const MAX_TEXTURE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NAMES: usize = 600;

#[derive(Debug, Clone, Default, Serialize)]
pub struct BlockTexture {
    pub name: String,
    /// 顶面贴图 data URL
    pub top: Option<String>,
    /// 侧面贴图 data URL
    pub side: Option<String>,
    /// 底面贴图 data URL
    pub bottom: Option<String>,
    /// 材料清单用的等距方块图标 data URL
    pub icon: Option<String>,
    /// 贴图大部分透明（火把、花草、铁栏杆等）：3D 预览按交叉平面渲染
    pub cross: bool,
}

#[derive(Debug, Clone)]
struct DecodedTexture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

struct AssetPack {
    archives: Vec<ZipArchive<std::fs::File>>,
    index: HashMap<String, (usize, usize)>,
}

impl AssetPack {
    fn open(jars: &[PathBuf]) -> Self {
        let mut archives = Vec::new();
        let mut index = HashMap::new();
        for path in jars {
            let Ok(file) = std::fs::File::open(path) else {
                continue;
            };
            let Ok(archive) = ZipArchive::new(file) else {
                continue;
            };
            let archive_idx = archives.len();
            let names: Vec<String> = archive.file_names().map(str::to_string).collect();
            for (entry_idx, name) in names.into_iter().enumerate() {
                if !name.starts_with("assets/") || name.ends_with('/') {
                    continue;
                }
                // 先出现的 jar 优先：客户端 jar 在最前，之后是 mods 目录
                index.entry(name).or_insert((archive_idx, entry_idx));
            }
            archives.push(archive);
        }
        Self { archives, index }
    }

    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        let (archive_idx, entry_idx) = *self.index.get(path)?;
        let archive = self.archives.get_mut(archive_idx)?;
        let mut entry = archive.by_index(entry_idx).ok()?;
        if entry.size() > MAX_TEXTURE_BYTES {
            return None;
        }
        // 中央目录里的 size 可能不可信，实际读取也限制上限，避免异常 jar 解压出超大内容
        let mut bytes = Vec::with_capacity(entry.size().min(MAX_TEXTURE_BYTES) as usize);
        (&mut entry)
            .take(MAX_TEXTURE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_TEXTURE_BYTES {
            return None;
        }
        Some(bytes)
    }

    fn read_text(&mut self, path: &str) -> Option<String> {
        String::from_utf8(self.read(path)?).ok()
    }
}

fn jar_paths(cfg: &Config, version_id: &str) -> Vec<PathBuf> {
    let mut jars = Vec::new();
    let direct = install::resolve_version_dir(cfg, version_id).join(format!("{version_id}.jar"));
    if direct.is_file() {
        jars.push(direct);
    }
    if let Ok((game_version, _)) = install::instance_context(cfg, version_id) {
        if game_version != version_id {
            let fallback = cfg
                .game_root()
                .join("versions")
                .join(&game_version)
                .join(format!("{game_version}.jar"));
            if fallback.is_file() {
                jars.push(fallback);
            }
        }
    }
    if let Ok(mods) = instance::content_dir(cfg, version_id, "mods") {
        if let Ok(entries) = std::fs::read_dir(mods) {
            let mut mod_jars: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    (path.is_file() && name.ends_with(".jar")).then_some(path)
                })
                .collect();
            mod_jars.sort();
            jars.extend(mod_jars);
        }
    }
    jars
}

/// 方块名拆成命名空间与路径；原版方块名不带命名空间，默认按 minecraft 处理。
fn block_key(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let (ns, rest) = match trimmed.split_once(':') {
        Some((ns, rest)) if !ns.is_empty() => (ns.to_ascii_lowercase(), rest.to_string()),
        _ => ("minecraft".to_string(), trimmed.to_string()),
    };
    let path = rest
        .split('[')
        .next()
        .unwrap_or(&rest)
        .trim_matches('/')
        .to_ascii_lowercase();
    (ns, path)
}

/// 模型 / 贴图引用：没写命名空间时沿用当前文件的命名空间。
fn asset_ref(raw: &str, default_ns: &str) -> (String, String) {
    let trimmed = raw.trim();
    let (ns, path) = match trimmed.split_once(':') {
        Some((ns, rest)) if !ns.is_empty() => (ns.to_ascii_lowercase(), rest.to_string()),
        _ => (default_ns.to_string(), trimmed.to_string()),
    };
    (ns, path.trim_matches('/').to_string())
}

fn first_model_from_variant(value: &serde_json::Value) -> Option<String> {
    if let Some(object) = value.as_object() {
        if let Some(model) = object.get("model").and_then(|item| item.as_str()) {
            return Some(model.to_string());
        }
    }
    if let Some(list) = value.as_array() {
        for item in list {
            if let Some(model) = item.get("model").and_then(|entry| entry.as_str()) {
                return Some(model.to_string());
            }
        }
    }
    None
}

fn blockstate_model(pack: &mut AssetPack, ns: &str, path: &str) -> Option<(String, String)> {
    let text = pack.read_text(&format!("assets/{ns}/blockstates/{path}.json"))?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let model = if let Some(variants) = value.get("variants").and_then(|item| item.as_object()) {
        variants
            .values()
            .find_map(first_model_from_variant)
    } else if let Some(parts) = value.get("multipart").and_then(|item| item.as_array()) {
        parts.iter().find_map(|part| {
            let apply = part.get("apply")?;
            first_model_from_variant(apply)
        })
    } else {
        None
    }?;
    Some(asset_ref(&model, ns))
}

#[derive(Debug, Clone)]
struct TextureRef {
    value: String,
    ns: String,
}

fn collect_model_textures(
    pack: &mut AssetPack,
    ns: &str,
    model_path: &str,
    depth: usize,
    textures: &mut HashMap<String, TextureRef>,
) {
    if depth > 8 {
        return;
    }
    let Some(text) = pack.read_text(&format!("assets/{ns}/models/{model_path}.json")) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    if let Some(parent) = value.get("parent").and_then(|item| item.as_str()) {
        let (parent_ns, parent_path) = asset_ref(parent, ns);
        collect_model_textures(pack, &parent_ns, &parent_path, depth + 1, textures);
    }
    if let Some(map) = value.get("textures").and_then(|item| item.as_object()) {
        for (key, item) in map {
            if let Some(texture) = item.as_str() {
                textures.insert(
                    key.clone(),
                    TextureRef {
                        value: texture.to_string(),
                        ns: ns.to_string(),
                    },
                );
            }
        }
    }
}

fn resolve_texture_ref(
    key: &str,
    textures: &HashMap<String, TextureRef>,
    depth: usize,
) -> Option<(String, String)> {
    if depth > 8 {
        return None;
    }
    let entry = textures.get(key)?;
    if let Some(inner) = entry.value.strip_prefix('#') {
        return resolve_texture_ref(inner, textures, depth + 1);
    }
    Some(asset_ref(&entry.value, &entry.ns))
}

fn expand_rgba(data: &[u8], channels: usize) -> Vec<u8> {
    let pixels = data.len() / channels.max(1);
    let mut out = Vec::with_capacity(pixels * 4);
    for index in 0..pixels {
        let base = index * channels;
        match channels {
            4 => out.extend_from_slice(&data[base..base + 4]),
            3 => {
                out.extend_from_slice(&data[base..base + 3]);
                out.push(255);
            }
            2 => {
                let value = data[base];
                out.extend_from_slice(&[value, value, value, data[base + 1]]);
            }
            _ => {
                let value = data[base];
                out.extend_from_slice(&[value, value, value, 255]);
            }
        }
    }
    out
}

fn decode_texture(bytes: &[u8]) -> Option<DecodedTexture> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0
        || height == 0
        || width > 1024
        || height > 8192
        || (width as u64) * (height as u64) > 4_000_000
    {
        return None;
    }
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).ok()?;
    let used = info.buffer_size();
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer[..used].to_vec(),
        png::ColorType::Rgb => expand_rgba(&buffer[..used], 3),
        png::ColorType::Grayscale => expand_rgba(&buffer[..used], 1),
        png::ColorType::GrayscaleAlpha => expand_rgba(&buffer[..used], 2),
        png::ColorType::Indexed => return None,
    };
    // 动画贴图是竖向帧条，只取第一帧，否则立方体表面会被拉成整条长图
    if height > width && height % width == 0 {
        let frame_bytes = (width * width * 4) as usize;
        if rgba.len() < frame_bytes {
            return None;
        }
        return Some(DecodedTexture {
            width,
            height: width,
            rgba: rgba[..frame_bytes].to_vec(),
        });
    }
    Some(DecodedTexture {
        width,
        height,
        rgba,
    })
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(output)
}

fn png_data_url(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    let bytes = encode_png(width, height, rgba)?;
    Some(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(bytes)
    ))
}

fn sample_pixel(texture: &DecodedTexture, u: f32, v: f32) -> [u8; 4] {
    let x = ((u.clamp(0.0, 0.9999)) * texture.width as f32).floor() as usize;
    let y = ((v.clamp(0.0, 0.9999)) * texture.height as f32).floor() as usize;
    let index = (y * texture.width as usize + x) * 4;
    if index + 4 > texture.rgba.len() {
        return [0, 0, 0, 0];
    }
    [
        texture.rgba[index],
        texture.rgba[index + 1],
        texture.rgba[index + 2],
        texture.rgba[index + 3],
    ]
}

/// 求像素在平行四边形里的 (u, v)；不在范围内返回 None。
fn face_uv(
    px: f32,
    py: f32,
    origin: (f32, f32),
    du: (f32, f32),
    dv: (f32, f32),
) -> Option<(f32, f32)> {
    let det = du.0 * dv.1 - du.1 * dv.0;
    if det.abs() < 1e-6 {
        return None;
    }
    let dx = px - origin.0;
    let dy = py - origin.1;
    let u = (dx * dv.1 - dy * dv.0) / det;
    let v = (du.0 * dy - du.1 * dx) / det;
    if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
        Some((u, v))
    } else {
        None
    }
}

fn shade(pixel: [u8; 4], factor: f32) -> [u8; 4] {
    [
        (pixel[0] as f32 * factor).min(255.0) as u8,
        (pixel[1] as f32 * factor).min(255.0) as u8,
        (pixel[2] as f32 * factor).min(255.0) as u8,
        pixel[3],
    ]
}

/// 用顶面与侧面贴图合成 32×32 等距方块图标，供材料清单显示。
fn build_icon(top: &DecodedTexture, side: &DecodedTexture) -> Option<String> {
    const SIZE: usize = 32;
    let mut canvas = vec![0u8; SIZE * SIZE * 4];
    for py in 0..SIZE {
        for px in 0..SIZE {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let pixel = if let Some((u, v)) = face_uv(fx, fy, (2.0, 10.0), (14.0, 8.0), (0.0, 14.0)) {
                shade(sample_pixel(side, u, v), 0.78)
            } else if let Some((u, v)) =
                face_uv(fx, fy, (16.0, 18.0), (14.0, -8.0), (0.0, 14.0))
            {
                shade(sample_pixel(side, 1.0 - u, v), 0.58)
            } else if let Some((u, v)) =
                face_uv(fx, fy, (16.0, 2.0), (14.0, 8.0), (-14.0, 8.0))
            {
                sample_pixel(top, u, v)
            } else {
                continue;
            };
            if pixel[3] == 0 {
                continue;
            }
            let index = (py * SIZE + px) * 4;
            canvas[index..index + 4].copy_from_slice(&pixel);
        }
    }
    png_data_url(SIZE as u32, SIZE as u32, &canvas)
}

/// 火把、花草这类交叉平面方块直接把原贴图放大成平面图标，
/// 不能再按六面立方体做等距映射，否则透明像素会被切成一圈碎片。
fn build_flat_icon(texture: &DecodedTexture) -> Option<String> {
    const SIZE: usize = 32;
    let mut canvas = vec![0u8; SIZE * SIZE * 4];
    let longest = texture.width.max(texture.height).max(1) as f32;
    let scale = (SIZE as f32 / longest).max(1.0);
    let draw_w = ((texture.width as f32 * scale).round() as usize).clamp(1, SIZE);
    let draw_h = ((texture.height as f32 * scale).round() as usize).clamp(1, SIZE);
    let offset_x = (SIZE - draw_w) / 2;
    let offset_y = (SIZE - draw_h) / 2;
    for py in 0..draw_h {
        for px in 0..draw_w {
            let u = (px as f32 + 0.5) / draw_w as f32;
            let v = (py as f32 + 0.5) / draw_h as f32;
            let pixel = sample_pixel(texture, u, v);
            if pixel[3] == 0 {
                continue;
            }
            let index = ((py + offset_y) * SIZE + px + offset_x) * 4;
            canvas[index..index + 4].copy_from_slice(&pixel);
        }
    }
    png_data_url(SIZE as u32, SIZE as u32, &canvas)
}

const TOP_KEYS: &[&str] = &["top", "up", "end", "all", "side", "north", "front", "particle"];
const SIDE_KEYS: &[&str] = &["side", "north", "front", "east", "west", "south", "all", "particle"];
const BOTTOM_KEYS: &[&str] = &["bottom", "down", "particle", "top", "all", "side"];

fn read_texture_cached(
    pack: &mut AssetPack,
    cache: &mut HashMap<String, Option<DecodedTexture>>,
    ns: &str,
    texture_path: &str,
) -> Option<DecodedTexture> {
    let path = if texture_path.ends_with(".png") {
        format!("assets/{ns}/textures/{texture_path}")
    } else {
        format!("assets/{ns}/textures/{texture_path}.png")
    };
    if let Some(cached) = cache.get(&path) {
        return cached.clone();
    }
    let decoded = pack.read(&path).and_then(|bytes| decode_texture(&bytes));
    cache.insert(path, decoded.clone());
    decoded
}

fn pick_texture(
    pack: &mut AssetPack,
    cache: &mut HashMap<String, Option<DecodedTexture>>,
    textures: &HashMap<String, TextureRef>,
    keys: &[&str],
) -> Option<DecodedTexture> {
    for key in keys {
        if let Some((ns, path)) = resolve_texture_ref(key, textures, 0) {
            if let Some(texture) = read_texture_cached(pack, cache, &ns, &path) {
                return Some(texture);
            }
        }
    }
    // 非标准模型（火把、箱子等）只有一个自定义键名，兜底取第一个能读到的贴图
    let remaining: Vec<String> = textures.keys().cloned().collect();
    for key in remaining {
        if let Some((ns, path)) = resolve_texture_ref(&key, textures, 0) {
            if let Some(texture) = read_texture_cached(pack, cache, &ns, &path) {
                return Some(texture);
            }
        }
    }
    None
}

fn direct_texture(
    pack: &mut AssetPack,
    cache: &mut HashMap<String, Option<DecodedTexture>>,
    ns: &str,
    path: &str,
) -> Option<DecodedTexture> {
    read_texture_cached(pack, cache, ns, &format!("block/{path}"))
        .or_else(|| read_texture_cached(pack, cache, ns, &format!("item/{path}")))
}

/// 需要按生物群系 / 默认颜色染色的贴图（原版贴图本身是灰度图）。
/// 返回 (RGB 颜色, 是否只染顶面)。
fn tint_for(name: &str) -> Option<(u32, bool)> {
    let base = name.strip_prefix("minecraft:").unwrap_or(name);
    if base == "grass_block" {
        return Some((0x79c05a, true));
    }
    if matches!(
        base,
        "short_grass" | "grass" | "tall_grass" | "fern" | "large_fern" | "potted_fern"
    ) {
        return Some((0x79c05a, false));
    }
    if matches!(base, "water" | "flowing_water" | "bubble_column") {
        return Some((0x3f76e4, false));
    }
    if let Some(prefix) = base.strip_suffix("_leaves") {
        let color = match prefix {
            "spruce" => 0x619961,
            "birch" => 0x80a755,
            "jungle" => 0x30bb0b,
            "acacia" => 0xa28348,
            "dark_oak" => 0x3f7f2f,
            "mangrove" => 0x92c846,
            "cherry" => 0xe0a5b8,
            "azalea" | "flowering_azalea" => 0x7aab48,
            _ => 0x48b518,
        };
        return Some((color, false));
    }
    None
}

fn apply_tint(texture: &mut DecodedTexture, rgb: u32) {
    let factor_r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let factor_g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let factor_b = (rgb & 0xff) as f32 / 255.0;
    for pixel in texture.rgba.chunks_exact_mut(4) {
        pixel[0] = (pixel[0] as f32 * factor_r).min(255.0) as u8;
        pixel[1] = (pixel[1] as f32 * factor_g).min(255.0) as u8;
        pixel[2] = (pixel[2] as f32 * factor_b).min(255.0) as u8;
    }
}

fn resolve_one(pack: &mut AssetPack, name: &str) -> BlockTexture {
    let (ns, path) = block_key(name);
    let mut model_textures: HashMap<String, TextureRef> = HashMap::new();
    if let Some((model_ns, model_path)) = blockstate_model(pack, &ns, &path) {
        collect_model_textures(pack, &model_ns, &model_path, 0, &mut model_textures);
    }
    let mut cache: HashMap<String, Option<DecodedTexture>> = HashMap::new();
    let fallback = direct_texture(pack, &mut cache, &ns, &path);
    let mut top = pick_texture(pack, &mut cache, &model_textures, TOP_KEYS)
        .or_else(|| fallback.clone());
    let mut side = pick_texture(pack, &mut cache, &model_textures, SIDE_KEYS)
        .or_else(|| top.clone())
        .or_else(|| fallback.clone());
    let mut bottom = pick_texture(pack, &mut cache, &model_textures, BOTTOM_KEYS)
        .or_else(|| top.clone())
        .or_else(|| side.clone());
    if let Some((rgb, top_only)) = tint_for(name) {
        if let Some(texture) = top.as_mut() {
            apply_tint(texture, rgb);
        }
        if !top_only {
            if let Some(texture) = side.as_mut() {
                apply_tint(texture, rgb);
            }
            if let Some(texture) = bottom.as_mut() {
                apply_tint(texture, rgb);
            }
        }
    }
    let to_url = |texture: &Option<DecodedTexture>| {
        texture
            .as_ref()
            .and_then(|item| png_data_url(item.width, item.height, &item.rgba))
    };
    let cross = side
        .as_ref()
        .or(top.as_ref())
        .map(mostly_transparent)
        .unwrap_or(false);
    let icon = if cross {
        side.as_ref()
            .or(top.as_ref())
            .and_then(build_flat_icon)
    } else {
        match (&top, &side) {
            (Some(top), Some(side)) => build_icon(top, side),
            _ => None,
        }
    };
    BlockTexture {
        name: name.to_string(),
        top: to_url(&top),
        side: to_url(&side),
        bottom: to_url(&bottom),
        icon,
        cross,
    }
}

/// 透明像素占比高的贴图通常是火把 / 植物 / 栏杆这类非立方体方块，
/// 直接贴在六面立方体上会出现一圈碎片，前端改用交叉平面渲染。
fn mostly_transparent(texture: &DecodedTexture) -> bool {
    let total = texture.rgba.len() / 4;
    if total == 0 {
        return false;
    }
    let transparent = texture
        .rgba
        .chunks_exact(4)
        .filter(|pixel| pixel[3] < 128)
        .count();
    transparent * 100 >= total * 42
}

fn parse_lang(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return out;
    };
    let Some(map) = value.as_object() else {
        return out;
    };
    for (key, value) in map {
        if let Some(text) = value.as_str() {
            out.insert(key.clone(), text.to_string());
        }
    }
    out
}

/// 原版语言文件在 assets 对象库里，按 assetIndex 找到 zh_cn.json 的哈希读取。
fn vanilla_lang(cfg: &Config, version_id: &str) -> HashMap<String, String> {
    let Ok(merged) = install::resolve_detail(cfg, version_id) else {
        return HashMap::new();
    };
    let Some(index_id) = merged.detail.asset_index.as_ref().map(|item| item.id.clone()) else {
        return HashMap::new();
    };
    let index_path = cfg
        .game_root()
        .join("assets")
        .join("indexes")
        .join(format!("{index_id}.json"));
    let Ok(index_text) = std::fs::read_to_string(index_path) else {
        return HashMap::new();
    };
    let Ok(index) = serde_json::from_str::<serde_json::Value>(&index_text) else {
        return HashMap::new();
    };
    let Some(hash) = index
        .get("objects")
        .and_then(|objects| objects.get("minecraft/lang/zh_cn.json"))
        .and_then(|entry| entry.get("hash"))
        .and_then(|value| value.as_str())
    else {
        return HashMap::new();
    };
    if hash.len() < 2 {
        return HashMap::new();
    }
    let path = cfg
        .game_root()
        .join("assets")
        .join("objects")
        .join(&hash[..2])
        .join(hash);
    // 原版语言文件正常约 1 MB；异常大文件直接跳过，避免读取占满内存
    if std::fs::metadata(&path)
        .map(|meta| meta.len() > 16 * 1024 * 1024)
        .unwrap_or(true)
    {
        return HashMap::new();
    }
    std::fs::read_to_string(path)
        .map(|text| parse_lang(&text))
        .unwrap_or_default()
}

fn lookup_display_name(
    name: &str,
    lang: &HashMap<String, String>,
) -> Option<String> {
    let (ns, path) = block_key(name);
    let candidates = [
        format!("block.{ns}.{path}"),
        format!("item.{ns}.{path}"),
        format!("tile.{path}.name"),
        format!("item.{path}.name"),
    ];
    candidates
        .iter()
        .find_map(|key| lang.get(key).cloned())
        .filter(|value| !value.trim().is_empty())
}

/// 批量查询方块的中文显示名（原版从 assets 对象库，Mod 从各自 jar 的 zh_cn / en_us）。
pub fn localized_names(
    cfg: &Config,
    version_id: &str,
    names: &[String],
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if names.is_empty() || instance::validate_existing_id(version_id).is_err() {
        return out;
    }
    let mut namespaces: Vec<String> = Vec::new();
    for name in names {
        let (ns, _) = block_key(name);
        if !namespaces.contains(&ns) {
            namespaces.push(ns);
        }
    }
    let jars = jar_paths(cfg, version_id);
    let mut pack = AssetPack::open(&jars);
    let mut langs: HashMap<String, HashMap<String, String>> = HashMap::new();
    for ns in namespaces {
        let mut lang = if ns == "minecraft" {
            vanilla_lang(cfg, version_id)
        } else {
            HashMap::new()
        };
        if lang.is_empty() {
            for file in ["zh_cn.json", "en_us.json"] {
                if let Some(text) = pack.read_text(&format!("assets/{ns}/lang/{file}")) {
                    lang = parse_lang(&text);
                    if !lang.is_empty() {
                        break;
                    }
                }
            }
        }
        langs.insert(ns, lang);
    }
    for name in names {
        let (ns, _) = block_key(name);
        if let Some(lang) = langs.get(&ns) {
            if let Some(display) = lookup_display_name(name, lang) {
                out.insert(name.clone(), display);
            }
        }
    }
    out
}

/// 解析一批方块的贴图；找不到贴图的方块返回全空字段，由前端回退到纯色。
pub fn resolve_textures(
    cfg: &Config,
    version_id: &str,
    names: &[String],
) -> Result<Vec<BlockTexture>> {
    instance::validate_existing_id(version_id)?;
    let jars = jar_paths(cfg, version_id);
    if jars.is_empty() {
        return Ok(names
            .iter()
            .take(MAX_NAMES)
            .map(|name| BlockTexture {
                name: name.clone(),
                ..Default::default()
            })
            .collect());
    }
    let mut pack = AssetPack::open(&jars);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for name in names {
        let key = name.trim();
        if key.is_empty() || !seen.insert(key.to_string()) {
            continue;
        }
        if out.len() >= MAX_NAMES {
            break;
        }
        out.push(resolve_one(&mut pack, key));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        encode_png(width, height, rgba).unwrap()
    }

    fn write_jar(path: &std::path::Path, files: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in files {
            writer.start_file(*name, options).unwrap();
            std::io::Write::write_all(&mut writer, body).unwrap();
        }
        writer.finish().unwrap();
    }

    fn decode_data_url(url: &str) -> DecodedTexture {
        let body = url
            .strip_prefix("data:image/png;base64,")
            .expect("图标应为 PNG data URL");
        let bytes = STANDARD.decode(body).unwrap();
        decode_texture(&bytes).unwrap()
    }

    #[test]
    fn decodes_model_textures_and_composes_icon() {
        let dir = std::env::temp_dir().join(format!(
            "docl-blocktex-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(dir.join("versions").join("test")).unwrap();
        let stone_png = test_png(2, 2, &[128, 128, 128, 255].repeat(4));
        let grass_top = test_png(2, 2, &[60, 160, 60, 255].repeat(4));
        let grass_side = test_png(2, 2, &[120, 90, 50, 255].repeat(4));
        // 透明贴图（火把 / 植物）应标记为 cross 交叉平面
        let torch_png = test_png(
            2,
            2,
            &[0, 0, 0, 0, 255, 200, 60, 255, 0, 0, 0, 0, 255, 200, 60, 255],
        );
        let jar = dir.join("versions").join("test").join("test.jar");
        write_jar(
            &jar,
            &[
                (
                    "assets/minecraft/blockstates/grass_block.json",
                    br#"{"variants":{"":{"model":"minecraft:block/grass_block"}}}"#,
                ),
                (
                    "assets/minecraft/models/block/grass_block.json",
                    br##"{"parent":"minecraft:block/cube_bottom_top","textures":{"top":"minecraft:block/grass_block_top","side":"minecraft:block/grass_block_side"}}"##,
                ),
                (
                    "assets/minecraft/models/block/cube_bottom_top.json",
                    br##"{"textures":{"particle":"#side"}}"##,
                ),
                ("assets/minecraft/textures/block/grass_block_top.png", &grass_top),
                ("assets/minecraft/textures/block/grass_block_side.png", &grass_side),
                ("assets/minecraft/textures/block/stone.png", &stone_png),
                ("assets/minecraft/textures/block/torch.png", &torch_png),
                (
                    "assets/testmod/lang/zh_cn.json",
                    r#"{"block.testmod.foo":"测试方块"}"#.as_bytes(),
                ),
            ],
        );
        let mut cfg = Config::default();
        cfg.game_dir = dir.to_string_lossy().to_string();
        cfg.version_isolation = false;
        let result = resolve_textures(
            &cfg,
            "test",
            &[
                "grass_block".into(),
                "stone".into(),
                "missing_block".into(),
                "torch".into(),
                "testmod:foo".into(),
            ],
        )
        .unwrap();
        assert_eq!(result.len(), 5);
        let grass = &result[0];
        assert!(grass.top.as_deref().unwrap().starts_with("data:image/png;base64,"));
        assert!(grass.side.as_deref().unwrap().starts_with("data:image/png;base64,"));
        assert!(grass.icon.as_deref().unwrap().starts_with("data:image/png;base64,"));
        // stone 没有方块状态，走 textures/block/stone.png 兜底
        let stone = &result[1];
        assert!(stone.top.is_some());
        assert!(stone.icon.is_some());
        // 找不到贴图的方块返回空字段
        assert!(result[2].top.is_none());
        assert!(!result[0].cross, "草方块应按立方体渲染");
        assert!(result[3].cross, "火把这类透明贴图应按交叉平面渲染");
        let torch_icon = decode_data_url(result[3].icon.as_deref().unwrap());
        assert_eq!((torch_icon.width, torch_icon.height), (32, 32));
        let opaque = torch_icon
            .rgba
            .chunks_exact(4)
            .filter(|pixel| pixel[3] > 0)
            .count();
        assert_eq!(
            opaque, 512,
            "火把图标应把 2×2 原图等比放大成平面图标，而不是等距立方体碎片"
        );
        let names = localized_names(&cfg, "test", &["testmod:foo".into()]);
        assert_eq!(names.get("testmod:foo").map(String::as_str), Some("测试方块"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crops_animated_texture_to_first_frame() {
        let frame_a = [255u8, 0, 0, 255].repeat(4);
        let frame_b = [0u8, 0, 255, 255].repeat(4);
        let mut strip = frame_a.clone();
        strip.extend_from_slice(&frame_b);
        let png = test_png(2, 4, &strip);
        let decoded = decode_texture(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.rgba, frame_a);
    }

    /// 手动验收：DOCL_TEST_JAR 指向一个原版客户端 jar，确认真实模型链能解析出贴图
    #[test]
    #[ignore]
    fn live_resolves_vanilla_client_jar() {
        let jar = std::env::var("DOCL_TEST_JAR").expect("需要设置 DOCL_TEST_JAR");
        let dir = std::env::temp_dir().join(format!(
            "docl-blocktex-live-{}",
            uuid::Uuid::new_v4()
        ));
        let version_dir = dir.join("versions").join("test");
        std::fs::create_dir_all(&version_dir).unwrap();
        std::fs::copy(&jar, version_dir.join("test.jar")).unwrap();
        let mut cfg = Config::default();
        cfg.game_dir = dir.to_string_lossy().to_string();
        cfg.version_isolation = false;
        let names: Vec<String> = [
            "grass_block",
            "stone",
            "oak_log",
            "torch",
            "chest",
            "water",
            "glass",
            "oak_stairs",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let result = resolve_textures(&cfg, "test", &names).unwrap();
        for item in &result {
            eprintln!(
                "{} top={} side={} bottom={} icon={}",
                item.name,
                item.top.is_some(),
                item.side.is_some(),
                item.bottom.is_some(),
                item.icon.is_some()
            );
        }
        assert!(result.iter().all(|item| item.top.is_some()), "每个方块都应解析到贴图");
        assert!(result.iter().all(|item| item.icon.is_some()), "每个方块都应生成图标");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
