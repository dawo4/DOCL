use crate::config::Config;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use quartz_nbt::io::{read_nbt, Flavor};
#[cfg(test)]
use quartz_nbt::io::write_nbt;
use quartz_nbt::{NbtCompound, NbtTag};
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 超过这个大小的 litematic 只显示格式与体积，不读进内存解析。
const MAX_PARSE_BYTES: u64 = 64 * 1024 * 1024;
/// gzip 解压后的上限：压缩炸弹能把几十 MB 解成几十 GB，必须在解压时截住。
const MAX_INFLATE_BYTES: u64 = 512 * 1024 * 1024;
/// `.schem` 调色板索引上限：超过这个值基本都是损坏文件，不能直接拿去分配内存。
const MAX_PALETTE_INDEX: i64 = u16::MAX as i64;
/// 非 litematic 格式在列表里只补尺寸，超过这个大小就不读盘，避免进目录卡顿。
const MAX_LIGHT_BYTES: u64 = 8 * 1024 * 1024;
const ALLOWED_EXT: &[&str] = &["litematic", "schem", "schematic", "nbt"];
/// 单个投影最多解码的方块数，避免超大文件把内存打满。
const MAX_DECODE_VOLUME: i64 = 16_000_000;
/// 生成 3D 场景时最多保留的方块数（用于剔除内部方块）。
const MAX_STORED_BLOCKS: usize = 400_000;
/// 返回给前端的最大方块数，超出后抽稀。
const MAX_SCENE_BLOCKS: usize = 120_000;

#[derive(Debug, Clone, Serialize)]
pub struct SchematicRegion {
    pub name: String,
    pub size: [i32; 3],
    pub position: [i32; 3],
    pub volume: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SchematicInfo {
    /// 投影内部名称（Metadata.Name）；缺失时用文件名
    pub name: String,
    pub author: String,
    pub description: String,
    pub format: String,
    pub data_version: i64,
    pub width: i32,
    pub height: i32,
    pub length: i32,
    pub region_count: i32,
    pub total_blocks: i64,
    pub total_volume: i64,
    /// Litematica 记录的是毫秒时间戳
    pub time_created: i64,
    pub time_modified: i64,
    /// litematic 里是否带内嵌预览图
    pub has_preview: bool,
    pub regions: Vec<SchematicRegion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchematicEntry {
    pub name: String,
    pub display_name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub info: Option<SchematicInfo>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn extension_of(path: &Path) -> String {
    path.extension()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn numeric_tag(tag: &NbtTag) -> Option<i64> {
    match tag {
        NbtTag::Byte(value) => Some(i64::from(*value)),
        NbtTag::Short(value) => Some(i64::from(*value)),
        NbtTag::Int(value) => Some(i64::from(*value)),
        NbtTag::Long(value) => Some(*value),
        NbtTag::Float(value) => Some(*value as i64),
        NbtTag::Double(value) => Some(*value as i64),
        _ => None,
    }
}

fn number(compound: &NbtCompound, key: &str) -> i64 {
    compound
        .get::<_, &NbtTag>(key)
        .ok()
        .and_then(numeric_tag)
        .unwrap_or(0)
}

fn text(compound: &NbtCompound, key: &str) -> String {
    match compound.get::<_, &NbtTag>(key) {
        Ok(NbtTag::String(value)) => value.clone(),
        _ => String::new(),
    }
}

fn xyz(compound: &NbtCompound, key: &str) -> [i32; 3] {
    let Ok(tag) = compound.get::<_, &NbtCompound>(key) else {
        return [0, 0, 0];
    };
    [
        number(tag, "x") as i32,
        number(tag, "y") as i32,
        number(tag, "z") as i32,
    ]
}

fn light_info(path: &Path, format: &str) -> Option<SchematicInfo> {
    if !ALLOWED_EXT.contains(&format) {
        return None;
    }
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let mut info = SchematicInfo {
        name: file_stem(path),
        format: format.to_string(),
        ..Default::default()
    };
    if size > MAX_LIGHT_BYTES {
        return Some(info);
    }
    // 其它格式没有 Metadata，但都带尺寸；读一份 NBT 就能把列表填得更完整
    let Ok(root) = read_nbt_file(path) else {
        return Some(info);
    };
    match format {
        "schem" => {
            info.width = number(&root, "Width") as i32;
            info.height = number(&root, "Height") as i32;
            info.length = number(&root, "Length") as i32;
        }
        "schematic" => {
            info.width = number(&root, "Width") as i32;
            info.height = number(&root, "Height") as i32;
            info.length = number(&root, "Length") as i32;
        }
        "nbt" => {
            let size = int_list(&root, "size");
            if size.len() >= 3 {
                info.width = size[0].max(0);
                info.height = size[1].max(0);
                info.length = size[2].max(0);
            }
            info.data_version = number(&root, "DataVersion");
        }
        _ => {}
    }
    if info.width > 0 && info.height > 0 && info.length > 0 {
        info.total_volume = i64::from(info.width) * i64::from(info.height) * i64::from(info.length);
    }
    Some(info)
}

/// 解析 litematic 的 gzip NBT；不读取区块方块数据，只取 Metadata 与 Regions 的尺寸信息。
fn parse_litematic(path: &Path) -> Result<SchematicInfo> {
    let raw = std::fs::read(path).with_context(|| format!("无法读取投影：{}", path.display()))?;
    let (root, _) = read_nbt(&mut Cursor::new(raw), Flavor::GzCompressed)
        .with_context(|| format!("{} 不是有效的 litematic", path.display()))?;

    let mut info = SchematicInfo {
        name: file_stem(path),
        format: "litematic".into(),
        ..Default::default()
    };
    if let Ok(meta) = root.get::<_, &NbtCompound>("Metadata") {
        let name = text(meta, "Name");
        if !name.trim().is_empty() {
            info.name = name;
        }
        info.author = text(meta, "Author");
        info.description = text(meta, "Description");
        let size = xyz(meta, "EnclosingSize");
        // saturating_abs：损坏文件里写 i32::MIN 时 abs() 会在 debug 构建直接 panic
        info.width = size[0].saturating_abs();
        info.height = size[1].saturating_abs();
        info.length = size[2].saturating_abs();
        info.region_count = number(meta, "RegionCount") as i32;
        info.total_blocks = number(meta, "TotalBlocks");
        info.total_volume = number(meta, "TotalVolume");
        info.time_created = number(meta, "TimeCreated");
        info.time_modified = number(meta, "TimeModified");
        info.has_preview = matches!(
            meta.get::<_, &NbtTag>("PreviewImageData"),
            Ok(NbtTag::IntArray(values)) if !values.is_empty()
        );
    }

    let data_version = number(&root, "MinecraftDataVersion");
    info.data_version = if data_version == 0 {
        number(&root, "DataVersion")
    } else {
        data_version
    };

    if let Ok(regions) = root.get::<_, &NbtCompound>("Regions") {
        for (name, tag) in regions.inner() {
            let NbtTag::Compound(region) = tag else {
                continue;
            };
            let size = xyz(region, "Size");
            let position = xyz(region, "Position");
            let volume = i64::from(size[0]).abs()
                * i64::from(size[1]).abs()
                * i64::from(size[2]).abs();
            info.regions.push(SchematicRegion {
                name: name.clone(),
                size,
                position,
                volume,
            });
        }
    }
    if info.region_count <= 0 {
        info.region_count = info.regions.len() as i32;
    }
    if info.total_volume <= 0 {
        info.total_volume = info.regions.iter().map(|item| item.volume).sum();
    }
    if info.width <= 0 || info.height <= 0 || info.length <= 0 {
        let mut min = [i32::MAX; 3];
        let mut max = [i32::MIN; 3];
        for region in &info.regions {
            for axis in 0..3 {
                let start = region.position[axis];
                let end = start.saturating_add(region.size[axis]);
                min[axis] = min[axis].min(start).min(end);
                max[axis] = max[axis].max(start).max(end);
            }
        }
        if min[0] != i32::MAX {
            info.width = max[0].saturating_sub(min[0]).saturating_abs();
            info.height = max[1].saturating_sub(min[1]).saturating_abs();
            info.length = max[2].saturating_sub(min[2]).saturating_abs();
        }
    }
    Ok(info)
}

/* ---------- 方块数据：材料清单与 3D 预览 ---------- */

#[derive(Debug, Clone, Serialize)]
pub struct MaterialCount {
    pub name: String,
    /// 中文显示名（没有对应翻译时为空）
    pub display_name: Option<String>,
    pub count: i64,
    /// 找不到贴图时前端回退用的颜色
    pub color: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchematicMaterials {
    pub total: i64,
    pub items: Vec<MaterialCount>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchematicScene {
    pub width: i32,
    pub height: i32,
    pub length: i32,
    /// 每个方块打包为 x(12) | y(12) | z(12) | palette(16)
    pub blocks: Vec<u64>,
    /// 调色板颜色，`#rrggbb`
    pub palette: Vec<String>,
    /// 调色板对应的方块名（与 `palette` 下标一致），供解析贴图
    pub palette_names: Vec<String>,
    pub visible: u32,
    pub total: i64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateGroup {
    /// hash = 同哈希；name = 同名不同内容
    pub kind: String,
    pub hash: String,
    pub size: u64,
    pub files: Vec<String>,
}

#[derive(Debug, Clone)]
struct RawBlock {
    x: i32,
    y: i32,
    z: i32,
    palette: u32,
}

struct SchematicDoc {
    width: i32,
    height: i32,
    length: i32,
    blocks: Vec<RawBlock>,
    palette: Vec<String>,
    counts: Vec<i64>,
    truncated: bool,
    total: i64,
}

fn clean_block(name: &str) -> String {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    name.split('[').next().unwrap_or(name).to_string()
}

fn is_air(name: &str) -> bool {
    matches!(name, "air" | "cave_air" | "void_air" | "structure_void")
}

fn bits_for(palette_len: usize) -> u32 {
    let mut bits = 2u32;
    while (1usize << bits) < palette_len {
        bits += 1;
    }
    bits
}

fn packed_index(longs: &[i64], bits: u32, index: usize) -> usize {
    let bit = index * bits as usize;
    let start = bit / 64;
    let offset = bit % 64;
    if start >= longs.len() {
        return 0;
    }
    let mut value = longs[start] as u64 as u128;
    if offset + bits as usize > 64 && start + 1 < longs.len() {
        value |= (longs[start + 1] as u64 as u128) << 64;
    }
    ((value >> offset) & ((1u128 << bits) - 1)) as usize
}

fn local_coord(axis_size: i32, index: i32) -> i32 {
    if axis_size >= 0 {
        index
    } else {
        index + axis_size + 1
    }
}

fn read_nbt_file(path: &Path) -> Result<NbtCompound> {
    let size = std::fs::metadata(path)
        .with_context(|| format!("无法读取投影：{}", path.display()))?
        .len();
    // 列表里只解析 64MB 以内；预览 / 材料 / 3D 也走这里，同样不能整份读进内存
    if size > MAX_PARSE_BYTES {
        bail!(
            "投影文件过大（{} MB），暂不支持解析：{}",
            size / (1024 * 1024),
            path.display()
        );
    }
    let raw = std::fs::read(path).with_context(|| format!("无法读取投影：{}", path.display()))?;
    // 自己解 gzip：解压后体积要有上限，避免小文件解出几十 GB
    let mut inflated = Vec::new();
    let mut decoder = flate2::read::GzDecoder::new(Cursor::new(&raw));
    if decoder
        .by_ref()
        .take(MAX_INFLATE_BYTES + 1)
        .read_to_end(&mut inflated)
        .is_ok()
    {
        if inflated.len() as u64 > MAX_INFLATE_BYTES {
            bail!("投影解压后体积过大，已停止解析：{}", path.display());
        }
        if let Ok((root, _)) = read_nbt(&mut Cursor::new(&inflated), Flavor::Uncompressed) {
            return Ok(root);
        }
    }
    if let Ok((root, _)) = read_nbt(&mut Cursor::new(&raw), Flavor::Uncompressed) {
        return Ok(root);
    }
    bail!("{} 不是有效的 NBT 文件", path.display())
}

fn int_list(compound: &NbtCompound, key: &str) -> Vec<i32> {
    match compound.get::<_, &NbtTag>(key) {
        Ok(NbtTag::List(values)) => values
            .iter()
            .filter_map(|tag| numeric_tag(tag).map(|value| value as i32))
            .collect(),
        Ok(NbtTag::IntArray(values)) => values.clone(),
        _ => Vec::new(),
    }
}

fn long_array(compound: &NbtCompound, key: &str) -> Vec<i64> {
    match compound.get::<_, &NbtTag>(key) {
        Ok(NbtTag::LongArray(values)) => values.clone(),
        _ => Vec::new(),
    }
}

fn litematic_palette(region: &NbtCompound) -> Vec<String> {
    let Ok(NbtTag::List(values)) = region.get::<_, &NbtTag>("BlockStatePalette") else {
        return Vec::new();
    };
    values
        .iter()
        .map(|tag| match tag {
            NbtTag::Compound(entry) => clean_block(&text(entry, "Name")),
            NbtTag::String(name) => clean_block(name),
            _ => String::new(),
        })
        .collect()
}

fn embedded_preview(root: &NbtCompound) -> Option<Vec<u8>> {
    let meta = root.get::<_, &NbtCompound>("Metadata").ok()?;
    let NbtTag::IntArray(values) = meta.get::<_, &NbtTag>("PreviewImageData").ok()? else {
        return None;
    };
    let len = values.len();
    if len == 0 {
        return None;
    }
    let side = (len as f64).sqrt().round() as usize;
    let (width, height) = if side * side == len {
        (side, side)
    } else if len % 128 == 0 {
        (128, len / 128)
    } else if len % 64 == 0 {
        (64, len / 64)
    } else {
        return None;
    };
    let any_alpha = values.iter().any(|value| (value >> 24) & 0xff != 0);
    let mut rgba = Vec::with_capacity(len * 4);
    for value in values {
        let value = *value as u32;
        let alpha = if any_alpha { (value >> 24) & 0xff } else { 255 };
        rgba.push(((value >> 16) & 0xff) as u8);
        rgba.push(((value >> 8) & 0xff) as u8);
        rgba.push((value & 0xff) as u8);
        rgba.push(alpha as u8);
    }
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    Some(output)
}

/// 16 种染色变体：羊毛、地毯、混凝土、陶瓦、染色玻璃等共用同一套颜色顺序。
const DYE_COLORS: [(&str, u32); 16] = [
    ("white", 0xf0f0f0),
    ("orange", 0xd97828),
    ("magenta", 0xc554b0),
    ("light_blue", 0x5aa9d6),
    ("yellow", 0xe0c645),
    ("lime", 0x6bbf46),
    ("pink", 0xe48aa8),
    ("gray", 0x4a4f55),
    ("light_gray", 0x9a9a94),
    ("cyan", 0x2b8a96),
    ("purple", 0x7a2fa8),
    ("blue", 0x334c9e),
    ("brown", 0x6b4a2f),
    ("green", 0x4a6b2a),
    ("red", 0xa52b2b),
    ("black", 0x1b1b1b),
];

/// 带染色前缀的方块名（red_wool / blue_concrete 等）按颜色表取色。
fn dyed_color(name: &str) -> Option<u32> {
    let dyed = [
        "_wool",
        "_carpet",
        "_concrete",
        "_concrete_powder",
        "_terracotta",
        "_stained_glass",
        "_stained_glass_pane",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix));
    if !dyed {
        return None;
    }
    DYE_COLORS
        .iter()
        .find(|(color, _)| name.starts_with(color) && name.as_bytes().get(color.len()) == Some(&b'_'))
        .map(|(_, value)| *value)
}

fn block_color(name: &str) -> u32 {
    if let Some(color) = dyed_color(name) {
        return color;
    }
    match name {
        "stone" => 0x7f7f7f,
        "cobblestone" => 0x8a8a8a,
        "stone_bricks" => 0x777777,
        "deepslate" => 0x4b4b50,
        "tuff" => 0x6d6d60,
        "dirt" => 0x8b5a2b,
        "coarse_dirt" => 0x7a4f2a,
        "grass_block" => 0x6a9c3e,
        "podzol" => 0x6b4a24,
        "sand" => 0xe0d6a8,
        "sandstone" => 0xd8c98e,
        "gravel" => 0x9a948c,
        "clay" => 0xa7a8b4,
        "snow" | "snow_block" => 0xf4f8ff,
        "ice" => 0xa9d7f5,
        "water" => 0x3f6fce,
        "lava" => 0xff8a1f,
        "bedrock" => 0x333333,
        "obsidian" => 0x1d1a2b,
        "netherrack" => 0x7a3a3a,
        "end_stone" => 0xdbd9a0,
        "oak_planks" => 0xb8945f,
        "spruce_planks" => 0x7b5a34,
        "birch_planks" => 0xd7c58e,
        "oak_log" => 0x9c7a4a,
        "spruce_log" => 0x5a4027,
        "birch_log" => 0xd8d2bd,
        "oak_leaves" | "leaves" => 0x5a8f3c,
        "glass" | "glass_pane" => 0xcfe8f0,
        "white_wool" => 0xf0f0f0,
        "black_wool" => 0x1b1b1b,
        "red_wool" => 0xa52b2b,
        "blue_wool" => 0x334c9e,
        "green_wool" => 0x3d5c2a,
        "bricks" => 0x9c5a4a,
        "nether_bricks" => 0x2e1a1a,
        "quartz_block" => 0xece5dc,
        "iron_block" => 0xd8d8d8,
        "gold_block" => 0xf5d84a,
        "redstone_block" => 0xa31d1d,
        "bookshelf" => 0x9a7b4f,
        "crafting_table" => 0x8c6136,
        "furnace" => 0x6f6f6f,
        "chest" => 0xa67c3c,
        "glowstone" => 0xf2d58a,
        "sea_lantern" => 0xd8eee8,
        _ => {
            let mut hash: u32 = 2166136261;
            for byte in name.as_bytes() {
                hash ^= *byte as u32;
                hash = hash.wrapping_mul(16777619);
            }
            let r = 80 + (hash & 0x7f);
            let g = 80 + ((hash >> 7) & 0x7f);
            let b = 80 + ((hash >> 14) & 0x7f);
            (r << 16) | (g << 8) | b
        }
    }
}

fn scene_color(name: &str) -> String {
    format!("#{:06x}", block_color(name))
}

fn make_doc(
    width: i32,
    height: i32,
    length: i32,
    palette: Vec<String>,
    counts: Vec<i64>,
    blocks: Vec<RawBlock>,
    truncated: bool,
) -> SchematicDoc {
    let total = counts.iter().sum();
    SchematicDoc {
        width: width.max(1),
        height: height.max(1),
        length: length.max(1),
        blocks,
        palette,
        counts,
        truncated,
        total,
    }
}

fn doc_from_litematic(root: &NbtCompound) -> Result<SchematicDoc> {
    let Ok(regions) = root.get::<_, &NbtCompound>("Regions") else {
        bail!("litematic 缺少 Regions");
    };
    let mut palette: Vec<String> = Vec::new();
    let mut palette_index: HashMap<String, u32> = HashMap::new();
    let mut counts: Vec<i64> = Vec::new();
    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut min = [i32::MAX; 3];
    let mut max = [i32::MIN; 3];
    let mut truncated = false;
    let mut total_volume: i64 = 0;

    for (_, tag) in regions.inner() {
        let NbtTag::Compound(region) = tag else {
            continue;
        };
        let size = xyz(region, "Size");
        let position = xyz(region, "Position");
        let width = size[0].saturating_abs();
        let height = size[1].saturating_abs();
        let length = size[2].saturating_abs();
        if width == 0 || height == 0 || length == 0 {
            continue;
        }
        let volume = i64::from(width) * i64::from(height) * i64::from(length);
        // 按累加算：单个区域合法但几十个区域加起来能跑上亿次内层循环，表现为长时间无响应
        total_volume = total_volume.saturating_add(volume);
        if total_volume > MAX_DECODE_VOLUME {
            bail!(
                "投影体积过大（{total_volume} 格），暂不支持生成 3D 预览与材料清单"
            );
        }
        let local_palette = litematic_palette(region);
        if local_palette.is_empty() {
            continue;
        }
        let bits = bits_for(local_palette.len());
        let longs = long_array(region, "BlockStates");
        let mut local_to_global = Vec::with_capacity(local_palette.len());
        for name in &local_palette {
            if is_air(name) {
                local_to_global.push(u32::MAX);
                continue;
            }
            let index = if let Some(index) = palette_index.get(name) {
                *index
            } else {
                let index = palette.len() as u32;
                palette.push(name.clone());
                counts.push(0);
                palette_index.insert(name.clone(), index);
                index
            };
            local_to_global.push(index);
        }

        for y in 0..height {
            for z in 0..length {
                for x in 0..width {
                    let index = ((y * length + z) * width + x) as usize;
                    let local = packed_index(&longs, bits, index);
                    let Some(&global) = local_to_global.get(local) else {
                        continue;
                    };
                    if global == u32::MAX {
                        continue;
                    }
                    counts[global as usize] += 1;
                    let ax = position[0] + local_coord(size[0], x);
                    let ay = position[1] + local_coord(size[1], y);
                    let az = position[2] + local_coord(size[2], z);
                    min[0] = min[0].min(ax);
                    min[1] = min[1].min(ay);
                    min[2] = min[2].min(az);
                    max[0] = max[0].max(ax);
                    max[1] = max[1].max(ay);
                    max[2] = max[2].max(az);
                    if blocks.len() < MAX_STORED_BLOCKS {
                        blocks.push(RawBlock {
                            x: ax,
                            y: ay,
                            z: az,
                            palette: global,
                        });
                    } else {
                        truncated = true;
                    }
                }
            }
        }
    }

    let (width, height, length) = if min[0] == i32::MAX {
        let size = root
            .get::<_, &NbtCompound>("Metadata")
            .ok()
            .map(|meta| xyz(meta, "EnclosingSize"))
            .unwrap_or([1, 1, 1]);
        (
            size[0].saturating_abs().max(1),
            size[1].saturating_abs().max(1),
            size[2].saturating_abs().max(1),
        )
    } else {
        (
            max[0] - min[0] + 1,
            max[1] - min[1] + 1,
            max[2] - min[2] + 1,
        )
    };
    for block in &mut blocks {
        block.x -= min[0];
        block.y -= min[1];
        block.z -= min[2];
    }
    Ok(make_doc(
        width,
        height,
        length,
        palette,
        counts,
        blocks,
        truncated,
    ))
}

fn read_varint(bytes: &[u8], cursor: &mut usize) -> u32 {
    let mut value = 0u32;
    let mut shift = 0;
    while *cursor < bytes.len() {
        let byte = bytes[*cursor];
        *cursor += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            break;
        }
    }
    value
}

fn doc_from_schem(root: &NbtCompound) -> Result<SchematicDoc> {
    let width = number(root, "Width") as i32;
    let height = number(root, "Height") as i32;
    let length = number(root, "Length") as i32;
    if width <= 0 || height <= 0 || length <= 0 {
        bail!("schem 尺寸无效");
    }
    let volume = i64::from(width) * i64::from(height) * i64::from(length);
    if volume > MAX_DECODE_VOLUME {
        bail!("投影体积过大（{volume} 格），暂不支持生成 3D 预览与材料清单");
    }

    let Ok(palette_tag) = root.get::<_, &NbtCompound>("Palette") else {
        bail!("schem 缺少 Palette");
    };
    let mut max_index = 0u32;
    let mut entries: Vec<(String, u32)> = Vec::new();
    for (name, tag) in palette_tag.inner() {
        if let Some(index) = numeric_tag(tag) {
            // 索引直接决定下面的 Vec 长度，损坏或恶意文件写个天文数字会直接撑爆内存
            if !(0..=MAX_PALETTE_INDEX).contains(&index) {
                bail!("schem 调色板索引非法（{index}），文件可能已损坏");
            }
            let index = index as u32;
            max_index = max_index.max(index);
            entries.push((clean_block(name), index));
        }
    }
    let mut palette = vec![String::new(); max_index as usize + 1];
    for (name, index) in entries {
        palette[index as usize] = name;
    }

    let Ok(NbtTag::ByteArray(raw)) = root.get::<_, &NbtTag>("BlockData") else {
        bail!("schem 缺少 BlockData");
    };
    let bytes: Vec<u8> = raw.iter().map(|value| *value as u8).collect();
    let version = number(root, "Version");
    let mut cursor = 0usize;
    let mut names: Vec<String> = Vec::new();
    let mut name_index: HashMap<String, u32> = HashMap::new();
    let mut counts: Vec<i64> = Vec::new();
    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut inner_palette = vec![u32::MAX; palette.len()];
    for (index, name) in palette.iter().enumerate() {
        if name.is_empty() || is_air(name) {
            continue;
        }
        let global = if let Some(value) = name_index.get(name) {
            *value
        } else {
            let value = names.len() as u32;
            names.push(name.clone());
            counts.push(0);
            name_index.insert(name.clone(), value);
            value
        };
        inner_palette[index] = global;
    }

    let mut truncated = false;
    for y in 0..height {
        for z in 0..length {
            for x in 0..width {
                let index = if version >= 2 {
                    read_varint(&bytes, &mut cursor) as usize
                } else {
                    let value = bytes.get(cursor).copied().unwrap_or(0) as usize;
                    cursor += 1;
                    value
                };
                let Some(&global) = inner_palette.get(index) else {
                    continue;
                };
                if global == u32::MAX {
                    continue;
                }
                counts[global as usize] += 1;
                if blocks.len() < MAX_STORED_BLOCKS {
                    blocks.push(RawBlock {
                        x,
                        y,
                        z,
                        palette: global,
                    });
                } else {
                    truncated = true;
                }
            }
        }
    }
    Ok(make_doc(
        width, height, length, names, counts, blocks, truncated,
    ))
}

/// 1.12 及之前的染色方块：数字 ID + 元数据 0..15 还原成具体颜色名称。
/// 其它方块的元数据（台阶朝向、木头种类等）仍按通用名统计。
fn legacy_colored_name(id: u32, data: u8) -> Option<String> {
    let color = DYE_COLORS.get(usize::from(data & 0x0f))?.0;
    let suffix = match id {
        35 => "wool",
        95 => "stained_glass",
        159 => "terracotta",
        160 => "stained_glass_pane",
        171 => "carpet",
        251 => "concrete",
        252 => "concrete_powder",
        _ => return None,
    };
    Some(format!("{color}_{suffix}"))
}

/// 旧版 `.schematic`（WorldEdit / MCEdit，1.12 及之前）没有调色板：
/// `Blocks` 是单字节数字 ID，`AddBlocks` 用半字节补高位，`Data` 存变体元数据。
/// 染色方块按 `Data` 还原颜色变体，其余方块仍按 1.12 数字 ID 表给通用名。
fn doc_from_schematic(root: &NbtCompound) -> Result<SchematicDoc> {
    let width = number(root, "Width") as i32;
    let height = number(root, "Height") as i32;
    let length = number(root, "Length") as i32;
    if width <= 0 || height <= 0 || length <= 0 {
        bail!("schematic 尺寸无效");
    }
    let volume = i64::from(width) * i64::from(height) * i64::from(length);
    if volume > MAX_DECODE_VOLUME {
        bail!("投影体积过大（{volume} 格），暂不支持生成 3D 预览与材料清单");
    }
    let Ok(NbtTag::ByteArray(raw)) = root.get::<_, &NbtTag>("Blocks") else {
        bail!("schematic 缺少 Blocks");
    };
    let ids: Vec<u8> = raw.iter().map(|value| *value as u8).collect();
    let add: Vec<u8> = match root.get::<_, &NbtTag>("AddBlocks") {
        Ok(NbtTag::ByteArray(raw)) => raw.iter().map(|value| *value as u8).collect(),
        _ => Vec::new(),
    };
    // Data 在标准 .schematic 里每格一字节；少数工具按半字节压缩，两种都兼容
    let data: Vec<u8> = match root.get::<_, &NbtTag>("Data") {
        Ok(NbtTag::ByteArray(raw)) => raw.iter().map(|value| *value as u8).collect(),
        _ => Vec::new(),
    };
    let volume_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(length as usize);

    let mut palette: Vec<String> = Vec::new();
    let mut palette_index: HashMap<String, u32> = HashMap::new();
    let mut counts: Vec<i64> = Vec::new();
    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut truncated = false;
    for y in 0..height {
        for z in 0..length {
            for x in 0..width {
                let index = (x + z * width + y * width * length) as usize;
                let Some(&low) = ids.get(index) else {
                    continue;
                };
                let mut id = u32::from(low);
                if !add.is_empty() {
                    let byte = add.get(index / 2).copied().unwrap_or(0);
                    let high = if index % 2 == 0 { byte >> 4 } else { byte & 0x0f };
                    id |= u32::from(high) << 8;
                }
                let block_data = if data.len() >= volume_len && volume_len > 0 {
                    data.get(index).copied().unwrap_or(0)
                } else if !data.is_empty() {
                    let byte = data.get(index / 2).copied().unwrap_or(0);
                    // 与 AddBlocks 一致：偶数索引在第一个字节的高四位
                    if index % 2 == 0 {
                        byte >> 4
                    } else {
                        byte & 0x0f
                    }
                } else {
                    0
                };
                let name: String = if let Some(colored) = legacy_colored_name(id, block_data) {
                    colored
                } else {
                    let Some(base) = legacy_name(id) else {
                        continue;
                    };
                    base.to_string()
                };
                let global = match palette_index.get(&name) {
                    Some(value) => *value,
                    None => {
                        let value = palette.len() as u32;
                        palette.push(name.clone());
                        counts.push(0);
                        palette_index.insert(name, value);
                        value
                    }
                };
                counts[global as usize] += 1;
                if blocks.len() < MAX_STORED_BLOCKS {
                    blocks.push(RawBlock {
                        x,
                        y,
                        z,
                        palette: global,
                    });
                } else {
                    truncated = true;
                }
            }
        }
    }
    Ok(make_doc(
        width, height, length, palette, counts, blocks, truncated,
    ))
}

/// 数字 ID → 方块名；未收录的 ID 返回 None 直接跳过。
fn legacy_name(id: u32) -> Option<&'static str> {
    let name = LEGACY_NAMES.get(id as usize).copied()?;
    if name.is_empty() || is_air(name) {
        None
    } else {
        Some(name)
    }
}

/// 1.12 及之前的数字方块 ID 表；空字符串表示未收录或已废弃。
/// 带颜色的方块（羊毛、染色玻璃、陶瓦、混凝土等）只能给出通用名，元数据已被丢弃。
const LEGACY_NAMES: [&str; 256] = [
    "air", "stone", "grass_block", "dirt",
    "cobblestone", "oak_planks", "oak_sapling", "bedrock",
    "water", "water", "lava", "lava",
    "sand", "gravel", "gold_ore", "iron_ore",
    "coal_ore", "oak_log", "oak_leaves", "sponge",
    "glass", "lapis_ore", "lapis_block", "dispenser",
    "sandstone", "note_block", "red_bed", "powered_rail",
    "detector_rail", "sticky_piston", "cobweb", "grass",
    "dead_bush", "piston", "piston_head", "wool",
    "piston_head", "dandelion", "poppy", "brown_mushroom",
    "red_mushroom", "gold_block", "iron_block", "stone_slab",
    "stone_slab", "bricks", "tnt", "bookshelf",
    "mossy_cobblestone", "obsidian", "torch", "fire",
    "spawner", "oak_stairs", "chest", "redstone_wire",
    "diamond_ore", "diamond_block", "crafting_table", "wheat",
    "farmland", "furnace", "furnace", "oak_sign",
    "oak_door", "ladder", "rail", "stone_stairs",
    "oak_sign", "lever", "stone_pressure_plate", "iron_door",
    "oak_pressure_plate", "redstone_ore", "redstone_ore", "redstone_torch",
    "redstone_torch", "stone_button", "snow", "ice",
    "snow_block", "cactus", "clay", "sugar_cane",
    "jukebox", "oak_fence", "pumpkin", "netherrack",
    "soul_sand", "glowstone", "nether_portal", "jack_o_lantern",
    "cake", "repeater", "repeater", "stained_glass",
    "oak_trapdoor", "infested_stone", "stone_bricks", "brown_mushroom_block",
    "red_mushroom_block", "iron_bars", "glass_pane", "melon",
    "pumpkin_stem", "melon_stem", "vine", "oak_fence_gate",
    "brick_stairs", "stone_brick_stairs", "mycelium", "lily_pad",
    "nether_bricks", "nether_brick_fence", "nether_brick_stairs", "nether_wart",
    "enchanting_table", "brewing_stand", "cauldron", "end_portal",
    "end_portal_frame", "end_stone", "dragon_egg", "redstone_lamp",
    "redstone_lamp", "oak_slab", "oak_slab", "cocoa",
    "sandstone_stairs", "emerald_ore", "ender_chest", "tripwire_hook",
    "tripwire", "emerald_block", "spruce_stairs", "birch_stairs",
    "jungle_stairs", "command_block", "beacon", "cobblestone_wall",
    "flower_pot", "carrots", "potatoes", "oak_button",
    "skeleton_skull", "anvil", "trapped_chest", "light_weighted_pressure_plate",
    "heavy_weighted_pressure_plate", "comparator", "comparator", "daylight_detector",
    "redstone_block", "nether_quartz_ore", "hopper", "quartz_block",
    "quartz_stairs", "activator_rail", "dropper", "stained_terracotta",
    "stained_glass_pane", "acacia_leaves", "acacia_log", "acacia_stairs",
    "dark_oak_stairs", "slime_block", "barrier", "iron_trapdoor",
    "prismarine", "sea_lantern", "hay_block", "carpet",
    "terracotta", "coal_block", "packed_ice", "tall_grass",
    "white_banner", "white_banner", "daylight_detector", "red_sandstone",
    "red_sandstone_stairs", "red_sandstone_slab", "red_sandstone_slab", "spruce_fence_gate",
    "birch_fence_gate", "jungle_fence_gate", "dark_oak_fence_gate", "acacia_fence_gate",
    "spruce_fence", "birch_fence", "jungle_fence", "dark_oak_fence",
    "acacia_fence", "spruce_door", "birch_door", "jungle_door",
    "acacia_door", "dark_oak_door", "end_rod", "chorus_plant",
    "chorus_flower", "purpur_block", "purpur_pillar", "purpur_stairs",
    "purpur_slab", "purpur_slab", "end_stone_bricks", "beetroots",
    "dirt_path", "end_gateway", "repeating_command_block", "chain_command_block",
    "frosted_ice", "magma_block", "nether_wart_block", "red_nether_bricks",
    "bone_block", "structure_void", "observer", "white_shulker_box",
    "orange_shulker_box", "magenta_shulker_box", "light_blue_shulker_box", "yellow_shulker_box",
    "lime_shulker_box", "pink_shulker_box", "gray_shulker_box", "light_gray_shulker_box",
    "cyan_shulker_box", "purple_shulker_box", "blue_shulker_box", "brown_shulker_box",
    "green_shulker_box", "red_shulker_box", "black_shulker_box", "white_glazed_terracotta",
    "orange_glazed_terracotta", "magenta_glazed_terracotta", "light_blue_glazed_terracotta", "yellow_glazed_terracotta",
    "lime_glazed_terracotta", "pink_glazed_terracotta", "gray_glazed_terracotta", "light_gray_glazed_terracotta",
    "cyan_glazed_terracotta", "purple_glazed_terracotta", "blue_glazed_terracotta", "brown_glazed_terracotta",
    "green_glazed_terracotta", "red_glazed_terracotta", "black_glazed_terracotta", "concrete",
    "concrete_powder", "", "", "structure_block",
];

fn doc_from_structure(root: &NbtCompound) -> Result<SchematicDoc> {
    let size = int_list(root, "size");
    if size.len() < 3 {
        bail!("结构文件缺少 size");
    }
    let width = size[0].max(1);
    let height = size[1].max(1);
    let length = size[2].max(1);
    let volume = i64::from(width) * i64::from(height) * i64::from(length);
    if volume > MAX_DECODE_VOLUME {
        bail!("投影体积过大（{volume} 格），暂不支持生成 3D 预览与材料清单");
    }

    let Ok(NbtTag::List(palette_tags)) = root.get::<_, &NbtTag>("palette") else {
        bail!("结构文件缺少 palette");
    };
    let palette: Vec<String> = palette_tags
        .iter()
        .map(|tag| match tag {
            NbtTag::Compound(entry) => clean_block(&text(entry, "Name")),
            _ => String::new(),
        })
        .collect();

    let Ok(NbtTag::List(block_tags)) = root.get::<_, &NbtTag>("blocks") else {
        bail!("结构文件缺少 blocks");
    };
    let mut names: Vec<String> = Vec::new();
    let mut name_index: HashMap<String, u32> = HashMap::new();
    let mut counts: Vec<i64> = Vec::new();
    let mut blocks: Vec<RawBlock> = Vec::new();
    let mut inner_palette = vec![u32::MAX; palette.len()];
    for (index, name) in palette.iter().enumerate() {
        if name.is_empty() || is_air(name) {
            continue;
        }
        let global = if let Some(value) = name_index.get(name) {
            *value
        } else {
            let value = names.len() as u32;
            names.push(name.clone());
            counts.push(0);
            name_index.insert(name.clone(), value);
            value
        };
        inner_palette[index] = global;
    }

    let mut truncated = false;
    for tag in block_tags {
        let NbtTag::Compound(entry) = tag else {
            continue;
        };
        let state = number(entry, "state") as usize;
        let Some(&global) = inner_palette.get(state) else {
            continue;
        };
        if global == u32::MAX {
            continue;
        }
        let pos = int_list(entry, "pos");
        if pos.len() < 3 {
            continue;
        }
        counts[global as usize] += 1;
        if blocks.len() < MAX_STORED_BLOCKS {
            blocks.push(RawBlock {
                x: pos[0],
                y: pos[1],
                z: pos[2],
                palette: global,
            });
        } else {
            truncated = true;
        }
    }
    Ok(make_doc(
        width, height, length, names, counts, blocks, truncated,
    ))
}

fn read_doc(path: &Path) -> Result<SchematicDoc> {
    let format = extension_of(path);
    let root = read_nbt_file(path)?;
    match format.as_str() {
        "litematic" => doc_from_litematic(&root),
        "schem" => doc_from_schem(&root),
        "schematic" => doc_from_schematic(&root),
        "nbt" => doc_from_structure(&root),
        _ => bail!("暂不支持解析 .{format} 的方块数据"),
    }
}

fn resolve_file(cfg: &Config, version_id: &str, subdir: &str, name: &str) -> Result<PathBuf> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let path = dir.join(safe_name(name)?);
    if !path.is_file() {
        bail!("投影文件不存在：{name}");
    }
    Ok(path)
}

pub fn preview(cfg: &Config, version_id: &str, subdir: &str, name: &str) -> Result<Option<String>> {
    let path = resolve_file(cfg, version_id, subdir, name)?;
    if extension_of(&path) != "litematic" {
        return Ok(None);
    }
    let root = read_nbt_file(&path)?;
    let Some(bytes) = embedded_preview(&root) else {
        return Ok(None);
    };
    Ok(Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )))
}

pub fn materials(
    cfg: &Config,
    version_id: &str,
    subdir: &str,
    name: &str,
) -> Result<SchematicMaterials> {
    let path = resolve_file(cfg, version_id, subdir, name)?;
    let doc = read_doc(&path)?;
    let names: Vec<String> = doc
        .palette
        .iter()
        .zip(doc.counts.iter())
        .filter(|(_, count)| **count > 0)
        .map(|(name, _)| name.clone())
        .collect();
    let translations = crate::blocktextures::localized_names(cfg, version_id, &names);
    let mut items: Vec<MaterialCount> = doc
        .palette
        .iter()
        .zip(doc.counts.iter())
        .filter(|(_, count)| **count > 0)
        .map(|(name, count)| MaterialCount {
            name: name.clone(),
            display_name: translations.get(name).cloned(),
            count: *count,
            color: scene_color(name),
        })
        .collect();
    items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    Ok(SchematicMaterials {
        total: doc.total,
        items,
    })
}

/// 导出材料清单 CSV；返回写入的条目数。
pub fn export_materials(
    cfg: &Config,
    version_id: &str,
    subdir: &str,
    name: &str,
    target: &str,
) -> Result<u32> {
    let materials = materials(cfg, version_id, subdir, name)?;
    if target.trim().is_empty() {
        bail!("请选择保存位置");
    }
    let mut text = String::from("\u{feff}方块,数量\r\n");
    for item in &materials.items {
        text.push_str(&format!("{},{}\r\n", item.name, item.count));
    }
    std::fs::write(target.trim(), text)?;
    Ok(materials.items.len() as u32)
}

fn pack_block(block: &RawBlock, scale: f64) -> u64 {
    let x = ((block.x as f64) * scale).round().clamp(0.0, 4095.0) as u64;
    let y = ((block.y as f64) * scale).round().clamp(0.0, 4095.0) as u64;
    let z = ((block.z as f64) * scale).round().clamp(0.0, 4095.0) as u64;
    let palette = (block.palette as u64) & 0xffff;
    x | (y << 12) | (z << 24) | (palette << 36)
}

pub fn scene(cfg: &Config, version_id: &str, subdir: &str, name: &str) -> Result<SchematicScene> {
    let path = resolve_file(cfg, version_id, subdir, name)?;
    let doc = read_doc(&path)?;
    let total = doc.total;
    // 不再剔除被六面包围的内部方块：逐层预览需要看到每一层的完整截面
    let mut blocks = doc.blocks;
    let mut truncated = doc.truncated;
    if blocks.len() > MAX_SCENE_BLOCKS {
        let stride = (blocks.len() as f64 / MAX_SCENE_BLOCKS as f64).ceil() as usize;
        blocks = blocks.into_iter().step_by(stride.max(1)).collect();
        truncated = true;
    }
    let max_dim = doc.width.max(doc.height).max(doc.length).max(1);
    let scale = if max_dim > 4096 {
        4095.0 / max_dim as f64
    } else {
        1.0
    };
    let palette: Vec<String> = doc.palette.iter().map(|name| scene_color(name)).collect();
    let palette_names = doc.palette.clone();
    let packed: Vec<u64> = blocks.iter().map(|block| pack_block(block, scale)).collect();
    Ok(SchematicScene {
        width: doc.width,
        height: doc.height,
        length: doc.length,
        visible: packed.len() as u32,
        blocks: packed,
        palette,
        palette_names,
        total,
        truncated,
    })
}

fn file_sha1(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

pub fn duplicates(cfg: &Config, version_id: &str, subdir: &str) -> Result<Vec<DuplicateGroup>> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let mut by_hash: HashMap<String, Vec<(String, u64)>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<(String, String, u64)>> = HashMap::new();
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let format = extension_of(&path);
        if !ALLOWED_EXT.contains(&format.as_str()) {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if size > MAX_PARSE_BYTES {
            continue;
        }
        let Some(hash) = file_sha1(&path) else {
            continue;
        };
        by_hash
            .entry(hash.clone())
            .or_default()
            .push((name.clone(), size));
        if let Some(info) = read_info(&path) {
            by_name
                .entry(info.name)
                .or_default()
                .push((name, hash, size));
        }
    }

    let mut groups = Vec::new();
    for (hash, files) in by_hash {
        if files.len() > 1 {
            groups.push(DuplicateGroup {
                kind: "hash".into(),
                hash,
                size: files[0].1,
                files: files.into_iter().map(|item| item.0).collect(),
            });
        }
    }
    for (display, files) in by_name {
        if files.len() > 1 {
            let different = {
                let hashes: HashSet<&String> = files.iter().map(|item| &item.1).collect();
                hashes.len() > 1
            };
            if different {
                groups.push(DuplicateGroup {
                    kind: "name".into(),
                    hash: display,
                    size: files.iter().map(|item| item.2).max().unwrap_or(0),
                    files: files.into_iter().map(|item| item.0).collect(),
                });
            }
        }
    }
    groups.sort_by(|a, b| b.files.len().cmp(&a.files.len()));
    Ok(groups)
}

fn read_info(path: &Path) -> Option<SchematicInfo> {
    let format = extension_of(path);
    if !ALLOWED_EXT.contains(&format.as_str()) {
        return None;
    }
    if format != "litematic" {
        return light_info(path, &format);
    }
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if size > MAX_PARSE_BYTES {
        return light_info(path, &format);
    }
    parse_litematic(path)
        .ok()
        .or_else(|| light_info(path, &format))
}

fn safe_name(name: &str) -> Result<String> {
    // 尾部点与空格在 Windows 上会被静默吃掉，落盘后与列表里显示的名字对不上
    let name = name.trim().trim_end_matches(['.', ' ']);
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name
            .chars()
            .any(|ch| matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        bail!("名称不能为空，也不能包含路径分隔符或特殊字符");
    }
    // Windows 保留名建目录 / 改名会直接抛系统错误，提前拦下换成可读提示
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        bail!("「{name}」是系统保留名，请换一个名称");
    }
    Ok(name.to_string())
}

fn relative_parts(subdir: &str) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for raw in subdir.replace('\\', "/").split('/') {
        let part = raw.trim();
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            bail!("投影路径不能包含 ..");
        }
        parts.push(safe_name(part)?);
    }
    Ok(parts)
}

/// 把相对子目录解析到实例 schematics 内，并挡住路径穿越。
fn resolve_dir(cfg: &Config, version_id: &str, subdir: &str) -> Result<PathBuf> {
    let base = crate::instance::content_dir(cfg, version_id, "schematics")?;
    std::fs::create_dir_all(&base)?;
    let base = std::fs::canonicalize(&base)?;
    let mut path = base.clone();
    for part in relative_parts(subdir)? {
        path.push(part);
    }
    // 先校验再创建：目录联接（junction / symlink）指向外部时，先 create_dir_all
    // 会在实例目录之外留下空目录，之后才报越界
    if !path.exists() {
        let ancestor = path
            .ancestors()
            .find(|candidate| candidate.exists())
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow!("投影目录不可用"))?;
        if !std::fs::canonicalize(&ancestor)?.starts_with(&base) {
            bail!("投影路径越界");
        }
    }
    std::fs::create_dir_all(&path)?;
    let path = std::fs::canonicalize(&path)?;
    if !path.starts_with(&base) {
        bail!("投影路径越界");
    }
    Ok(path)
}

pub fn list(cfg: &Config, version_id: &str, subdir: &str) -> Result<Vec<SchematicEntry>> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        let meta = entry.metadata().ok();
        let info = if is_dir { None } else { read_info(&path) };
        let display_name = info
            .as_ref()
            .map(|item| item.name.clone())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if is_dir {
                    name.clone()
                } else {
                    file_stem(&path)
                }
            });
        entries.push(SchematicEntry {
            name,
            display_name,
            is_dir,
            size: if is_dir {
                0
            } else {
                meta.as_ref().map(|item| item.len()).unwrap_or(0)
            },
            modified: meta
                .and_then(|item| item.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_secs())
                .unwrap_or(0),
            info,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
    });
    Ok(entries)
}

pub fn create_folder(cfg: &Config, version_id: &str, subdir: &str, name: &str) -> Result<()> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let name = safe_name(name)?;
    let target = dir.join(&name);
    if target.exists() {
        bail!("同名文件或文件夹已存在：{name}");
    }
    std::fs::create_dir(&target).with_context(|| format!("创建文件夹失败：{name}"))?;
    Ok(())
}

pub fn rename(
    cfg: &Config,
    version_id: &str,
    subdir: &str,
    name: &str,
    new_name: &str,
) -> Result<()> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let source = dir.join(safe_name(name)?);
    if !source.exists() {
        bail!("文件或文件夹不存在：{name}");
    }
    let new_name = safe_name(new_name)?;
    // 改投影文件名时不写扩展名的话，改完就再也预览不了；自动补回原扩展名
    let new_name = if source.is_file() && Path::new(&new_name).extension().is_none() {
        match Path::new(name).extension().and_then(|value| value.to_str()) {
            Some(ext) if !ext.is_empty() => format!("{new_name}.{ext}"),
            _ => new_name,
        }
    } else {
        new_name
    };
    let target = dir.join(new_name);
    if target.exists() {
        bail!("同名文件或文件夹已存在");
    }
    std::fs::rename(&source, &target).with_context(|| format!("重命名失败：{name}"))?;
    Ok(())
}

fn unique_target(dir: &Path, name: &str) -> PathBuf {
    let target = dir.join(name);
    if !target.exists() {
        return target;
    }
    let lower = name.to_ascii_lowercase();
    let extension = ALLOWED_EXT
        .iter()
        .find(|ext| lower.ends_with(&format!(".{ext}")));
    for index in 2..1000 {
        let candidate = if let Some(ext) = extension {
            let stem = &name[..name.len() - ext.len() - 1];
            format!("{stem} ({index}).{ext}")
        } else {
            format!("{name} ({index})")
        };
        let path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{name} ({})", uuid::Uuid::new_v4()))
}

/// 把文件或文件夹移动到目标子目录；目标重名时自动加序号，不覆盖。
pub fn move_entries(
    cfg: &Config,
    version_id: &str,
    subdir: &str,
    names: &[String],
    target_subdir: &str,
) -> Result<u32> {
    let from = resolve_dir(cfg, version_id, subdir)?;
    let to = resolve_dir(cfg, version_id, target_subdir)?;
    if from == to {
        return Ok(0);
    }
    let mut moved = 0;
    for raw in names {
        let name = safe_name(raw)?;
        let source = from.join(&name);
        if !source.exists() {
            bail!("文件或文件夹不存在：{name}");
        }
        if source.is_dir() && (to == source || to.starts_with(&source)) {
            bail!("不能把文件夹移动到自身内部");
        }
        let target = unique_target(&to, &name);
        std::fs::rename(&source, &target)
            .with_context(|| format!("移动失败：{name}"))?;
        moved += 1;
    }
    Ok(moved)
}

/// 删除文件；删除文件夹时移入 backups/schematics，而不是直接抹掉。
pub fn delete(cfg: &Config, version_id: &str, subdir: &str, name: &str) -> Result<()> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let path = dir.join(safe_name(name)?);
    if !path.exists() {
        bail!("文件或文件夹不存在：{name}");
    }
    if path.is_dir() {
        let backup = crate::instance::game_dir(cfg, version_id)
            .join("backups")
            .join("schematics");
        std::fs::create_dir_all(&backup)?;
        let target = backup.join(format!(
            "{}-{}-{}",
            now_secs(),
            uuid::Uuid::new_v4().simple(),
            path.file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| "folder".into())
        ));
        std::fs::rename(&path, &target)
            .with_context(|| format!("移入备份失败：{}", path.display()))?;
    } else {
        std::fs::remove_file(&path).with_context(|| format!("删除失败：{}", path.display()))?;
    }
    Ok(())
}

pub fn import(cfg: &Config, version_id: &str, subdir: &str, paths: &[String]) -> Result<u32> {
    let dir = resolve_dir(cfg, version_id, subdir)?;
    let mut count = 0;
    for raw in paths {
        let source = PathBuf::from(raw.trim());
        if !source.is_file() {
            continue;
        }
        let extension = extension_of(&source);
        if !ALLOWED_EXT.contains(&extension.as_str()) {
            continue;
        }
        let name = source
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let target = unique_target(&dir, &name);
        std::fs::copy(&source, &target)
            .with_context(|| format!("复制投影失败：{}", source.display()))?;
        count += 1;
    }
    Ok(count)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProjectionModStatus {
    pub litematica: Option<String>,
    pub malilib: Option<String>,
    pub worldedit: Option<String>,
    /// Forge / NeoForge 使用非官方移植 Forgematica + MaFgLib
    pub forgematica: bool,
}

/// 只读本地 jar 元数据，返回投影相关 Mod 的版本（没有版本号时返回「已安装」）。
pub fn projection_mod_status(cfg: &Config, version_id: &str) -> Result<ProjectionModStatus> {
    let mods = crate::instance::content_dir(cfg, version_id, "mods")?;
    let list = crate::moddeps::installed_meta(&mods);
    let by_file = |keyword: &str| -> Option<String> {
        let entries = std::fs::read_dir(&mods).ok()?;
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            entry.path().is_file() && name.ends_with(".jar") && name.contains(keyword)
        }).then(|| "已安装".to_string())
    };
    let version_of = |keyword: &str| -> Option<String> {
        list.iter()
            .find(|item| {
                item.file.to_ascii_lowercase().contains(keyword)
                    || item.id.to_ascii_lowercase().contains(keyword)
            })
            .map(|item| {
                item.version
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "已安装".into())
            })
            .or_else(|| by_file(keyword))
    };
    let forge_port = list.iter().any(|item| {
        let file = item.file.to_ascii_lowercase();
        let id = item.id.to_ascii_lowercase();
        file.contains("forgematica") || id.contains("forgematica")
    }) || by_file("forgematica").is_some();
    Ok(ProjectionModStatus {
        litematica: version_of("litematica")
            .or_else(|| forge_port.then(|| version_of("forgematica")).flatten()),
        malilib: version_of("malilib")
            .or_else(|| forge_port.then(|| version_of("mafglib")).flatten()),
        worldedit: version_of("worldedit"),
        forgematica: forge_port,
    })
}

/// 一键安装投影 Mod 的目标：Fabric / Quilt 用官方 Litematica + MaLiLib，
/// Forge / NeoForge 用非官方移植 Forgematica + MaFgLib（官方没有现代 Forge 构建）。
fn projection_targets(
    loader: &str,
) -> Option<&'static [(&'static str, &'static str, &'static str)]> {
    match loader {
        "fabric" | "quilt" => Some(&[
            ("malilib", "MaLiLib", "malilib"),
            ("litematica", "Litematica", "litematica"),
        ]),
        "forge" | "neoforge" => Some(&[
            ("mafglib", "MaFgLib", "mafglib"),
            ("forgematica", "Forgematica", "forgematica"),
        ]),
        _ => None,
    }
}

/// 一键安装 Litematica + MaLiLib；已存在的文件会被跳过，不重复下载。
pub async fn install_projection_mods(
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    cfg: &Config,
    instance_id: &str,
    progress: std::sync::Arc<crate::download::ProgressState>,
) -> Result<Vec<String>> {
    let (_, loader) = crate::install::instance_context(cfg, instance_id)?;
    if loader.is_empty() || loader == "vanilla" {
        bail!("原版实例不能安装投影 Mod，请先安装 Fabric / Forge / NeoForge");
    }
    let Some(targets) = projection_targets(&loader) else {
        bail!("当前加载器 {loader} 不支持一键安装投影 Mod，请手动安装 Litematica / Forgematica");
    };
    let mods_dir = crate::instance::content_dir(cfg, instance_id, "mods")?;
    let has_mod = |keyword: &str| -> bool {
        std::fs::read_dir(&mods_dir)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    entry.path().is_file()
                        && !name.ends_with(".disabled")
                        && name.contains(keyword)
                })
            })
            .unwrap_or(false)
    };
    let mut ready = Vec::new();
    for &(slug, label, keyword) in targets {
        // 已经装过（文件名可能随版本变化）就不再下载一份
        if !has_mod(keyword) {
            crate::moddeps::install_project(
                app,
                client,
                cfg,
                instance_id,
                slug,
                label,
                progress.clone(),
            )
            .await?;
        }
        ready.push(label.to_string());
    }
    Ok(ready)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("docl-schem-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg_for(root: &Path) -> Config {
        let mut cfg = Config::default();
        cfg.game_dir = root.to_string_lossy().to_string();
        cfg.version_isolation = false;
        cfg
    }

    fn write_litematic(path: &Path) {
        let mut size = NbtCompound::new();
        size.insert("x", NbtTag::Int(10));
        size.insert("y", NbtTag::Int(6));
        size.insert("z", NbtTag::Int(4));

        let mut region = NbtCompound::new();
        region.insert("Size", NbtTag::Compound(size.clone()));
        region.insert("Position", NbtTag::Compound(NbtCompound::new()));

        let mut regions = NbtCompound::new();
        regions.insert("Main", NbtTag::Compound(region));

        let mut meta = NbtCompound::new();
        meta.insert("Name", NbtTag::String("测试小屋".into()));
        meta.insert("Author", NbtTag::String("Tank".into()));
        meta.insert("Description", NbtTag::String("单区域测试".into()));
        meta.insert("RegionCount", NbtTag::Int(1));
        meta.insert("TotalBlocks", NbtTag::Long(120));
        meta.insert("TotalVolume", NbtTag::Long(240));
        meta.insert("EnclosingSize", NbtTag::Compound(size));
        meta.insert("TimeCreated", NbtTag::Long(1_700_000_000_000));
        meta.insert("TimeModified", NbtTag::Long(1_700_000_100_000));

        let mut root = NbtCompound::new();
        root.insert("MinecraftDataVersion", NbtTag::Int(3955));
        root.insert("Metadata", NbtTag::Compound(meta));
        root.insert("Regions", NbtTag::Compound(regions));

        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &root, Flavor::GzCompressed).unwrap();
        std::fs::write(path, out).unwrap();
    }

    fn write_litematic_blocks(path: &Path) {
        let mut size = NbtCompound::new();
        size.insert("x", NbtTag::Int(2));
        size.insert("y", NbtTag::Int(1));
        size.insert("z", NbtTag::Int(2));

        let mut air = NbtCompound::new();
        air.insert("Name", NbtTag::String("minecraft:air".into()));
        let mut stone = NbtCompound::new();
        stone.insert("Name", NbtTag::String("minecraft:stone".into()));

        let mut region = NbtCompound::new();
        region.insert("Size", NbtTag::Compound(size.clone()));
        region.insert("Position", NbtTag::Compound(NbtCompound::new()));
        region.insert(
            "BlockStatePalette",
            NbtTag::List(vec![NbtTag::Compound(air), NbtTag::Compound(stone)].into()),
        );
        // 2×1×2，索引 [石, 石, 空气, 石]，每项 2 bit，LSB 优先
        region.insert("BlockStates", NbtTag::LongArray(vec![69]));

        let mut regions = NbtCompound::new();
        regions.insert("Main", NbtTag::Compound(region));

        let mut meta = NbtCompound::new();
        meta.insert("Name", NbtTag::String("方块测试".into()));
        meta.insert("Author", NbtTag::String("Tank".into()));
        meta.insert("RegionCount", NbtTag::Int(1));
        meta.insert("TotalBlocks", NbtTag::Long(3));
        meta.insert("EnclosingSize", NbtTag::Compound(size));
        meta.insert(
            "PreviewImageData",
            NbtTag::IntArray(vec![
                0xffff0000u32 as i32,
                0xff00ff00u32 as i32,
                0xff0000ffu32 as i32,
                0xffffffffu32 as i32,
            ]),
        );

        let mut root = NbtCompound::new();
        root.insert("MinecraftDataVersion", NbtTag::Int(3955));
        root.insert("Metadata", NbtTag::Compound(meta));
        root.insert("Regions", NbtTag::Compound(regions));

        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &root, Flavor::GzCompressed).unwrap();
        std::fs::write(path, out).unwrap();
    }

    fn write_schematic(path: &Path) {
        let mut root = NbtCompound::new();
        root.insert("Width", NbtTag::Short(2));
        root.insert("Height", NbtTag::Short(1));
        root.insert("Length", NbtTag::Short(1));
        // 1 = 石头，4 = 圆石
        root.insert("Blocks", NbtTag::ByteArray(vec![1, 4]));

        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &root, Flavor::GzCompressed).unwrap();
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn decodes_legacy_schematic_blocks() {
        let root = temp_dir("schematic");
        let schematics = root.join("schematics");
        std::fs::create_dir_all(&schematics).unwrap();
        let path = schematics.join("legacy.schematic");
        write_schematic(&path);
        let cfg = cfg_for(&root);

        let materials = materials(&cfg, "1.12.2", "", "legacy.schematic").unwrap();
        assert_eq!(materials.total, 2);
        assert!(materials
            .items
            .iter()
            .any(|item| item.name == "stone" && item.count == 1));
        assert!(materials
            .items
            .iter()
            .any(|item| item.name == "cobblestone" && item.count == 1));

        let scene = scene(&cfg, "1.12.2", "", "legacy.schematic").unwrap();
        assert_eq!(scene.width, 2);
        assert_eq!(scene.visible, 2);

        let list = list(&cfg, "1.12.2", "").unwrap();
        let info = list[0].info.as_ref().unwrap();
        assert_eq!(info.width, 2);
        assert_eq!(info.total_volume, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_legacy_schematic_dye_variants() {
        let root = temp_dir("schematic-dye");
        let schematics = root.join("schematics");
        std::fs::create_dir_all(&schematics).unwrap();
        let path = schematics.join("colors.schematic");
        let mut nbt = NbtCompound::new();
        nbt.insert("Width", NbtTag::Short(3));
        nbt.insert("Height", NbtTag::Short(1));
        nbt.insert("Length", NbtTag::Short(1));
        // 35:14 = 红色羊毛，251:11 = 蓝色混凝土，35:0 = 白色羊毛
        nbt.insert("Blocks", NbtTag::ByteArray(vec![35, 251u8 as i8, 35]));
        nbt.insert("Data", NbtTag::ByteArray(vec![14, 11, 0]));
        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &nbt, Flavor::GzCompressed).unwrap();
        std::fs::write(&path, out).unwrap();

        let cfg = cfg_for(&root);
        let materials = materials(&cfg, "1.12.2", "", "colors.schematic").unwrap();
        assert_eq!(materials.total, 3);
        let names: Vec<&str> = materials.items.iter().map(|item| item.name.as_str()).collect();
        assert!(names.contains(&"red_wool"));
        assert!(names.contains(&"blue_concrete"));
        assert!(names.contains(&"white_wool"));

        let scene = scene(&cfg, "1.12.2", "", "colors.schematic").unwrap();
        assert!(scene.palette.iter().any(|color| color == "#a52b2b"));
        assert_eq!(dyed_color("light_blue_terracotta"), Some(0x5aa9d6));
        assert_eq!(dyed_color("stone"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_packed_nibble_schematic_dye_variants() {
        let root = temp_dir("schematic-packed-dye");
        let schematics = root.join("schematics");
        std::fs::create_dir_all(&schematics).unwrap();
        let path = schematics.join("packed.schematic");
        let mut nbt = NbtCompound::new();
        nbt.insert("Width", NbtTag::Short(3));
        nbt.insert("Height", NbtTag::Short(1));
        nbt.insert("Length", NbtTag::Short(1));
        // 35:14 = 红色羊毛，251:11 = 蓝色混凝土，35:0 = 白色羊毛
        nbt.insert("Blocks", NbtTag::ByteArray(vec![35, 251u8 as i8, 35]));
        // 半字节压缩的 Data 长度不足 3：偶数索引在高四位 [(14<<4)|11, 0]
        let packed = ((14u8 << 4) | 11u8) as i8;
        nbt.insert("Data", NbtTag::ByteArray(vec![packed, 0]));
        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &nbt, Flavor::GzCompressed).unwrap();
        std::fs::write(&path, out).unwrap();

        let cfg = cfg_for(&root);
        let materials = materials(&cfg, "1.12.2", "", "packed.schematic").unwrap();
        assert_eq!(materials.total, 3);
        let names: Vec<&str> = materials.items.iter().map(|item| item.name.as_str()).collect();
        assert!(names.contains(&"red_wool"), "材料清单：{names:?}");
        assert!(names.contains(&"blue_concrete"), "材料清单：{names:?}");
        assert!(names.contains(&"white_wool"), "材料清单：{names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decodes_blocks_materials_scene_and_preview() {
        let root = temp_dir("blocks");
        let schematics = root.join("schematics");
        std::fs::create_dir_all(&schematics).unwrap();
        let path = schematics.join("blocks.litematic");
        write_litematic_blocks(&path);
        let cfg = cfg_for(&root);

        let materials = materials(&cfg, "1.21.1", "", "blocks.litematic").unwrap();
        assert_eq!(materials.total, 3);
        let stone = materials
            .items
            .iter()
            .find(|item| item.name == "stone")
            .unwrap();
        assert_eq!(stone.count, 3);

        let scene = scene(&cfg, "1.21.1", "", "blocks.litematic").unwrap();
        assert_eq!(scene.width, 2);
        assert_eq!(scene.height, 1);
        assert_eq!(scene.length, 2);
        assert_eq!(scene.visible, 3);
        assert_eq!(scene.total, 3);
        assert!(scene.palette.iter().any(|color| color.starts_with('#')));
        assert!(scene.palette_names.iter().any(|name| name == "stone"));
        assert!(materials.items.iter().all(|item| item.color.starts_with('#')));

        let preview = preview(&cfg, "1.21.1", "", "blocks.litematic").unwrap();
        assert!(preview.unwrap().starts_with("data:image/png;base64,"));
        assert!(parse_litematic(&path).unwrap().has_preview);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_litematic_metadata_and_regions() {
        let dir = temp_dir("parse");
        let path = dir.join("测试.litematic");
        write_litematic(&path);

        let info = parse_litematic(&path).unwrap();
        assert_eq!(info.name, "测试小屋");
        assert_eq!(info.author, "Tank");
        assert_eq!(info.width, 10);
        assert_eq!(info.height, 6);
        assert_eq!(info.length, 4);
        assert_eq!(info.region_count, 1);
        assert_eq!(info.total_blocks, 120);
        assert_eq!(info.total_volume, 240);
        assert_eq!(info.data_version, 3955);
        assert_eq!(info.regions.len(), 1);
        assert_eq!(info.regions[0].name, "Main");
        assert_eq!(info.regions[0].volume, 240);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_escape_and_bad_names() {
        assert!(safe_name("../x").is_err());
        assert!(safe_name("a/b").is_err());
        assert!(safe_name("").is_err());
        assert!(relative_parts("foo/../../bar").is_err());

        let root = temp_dir("escape");
        let cfg = cfg_for(&root);
        assert!(list(&cfg, "1.21.1", "../outside").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_reserved_names_and_trailing_dots() {
        // Windows 保留名建目录会直接抛系统错误，提前给可读提示
        assert!(safe_name("CON").is_err());
        assert!(safe_name("com1.jar").is_err());
        assert!(safe_name("a\\b").is_err());
        // 尾随点 / 空格在 Windows 上会被静默吃掉，落盘名与列表名对不上
        assert_eq!(safe_name("abc.").unwrap(), "abc");
        assert_eq!(safe_name("abc  ").unwrap(), "abc");
    }

    /// 改投影文件名时没写扩展名的话，改完就再也预览不了；应自动补回原扩展名
    #[test]
    fn rename_keeps_extension_when_omitted() {
        let root = temp_dir("rename-ext");
        let cfg = cfg_for(&root);
        let base = root.join("schematics");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.litematic"), b"x").unwrap();

        rename(&cfg, "1.21.1", "", "a.litematic", "b").unwrap();
        assert!(base.join("b.litematic").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_move_and_delete_goes_to_backup() {
        let root = temp_dir("folder");
        let cfg = cfg_for(&root);
        let base = root.join("schematics");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.litematic"), b"not-nbt").unwrap();

        create_folder(&cfg, "1.21.1", "", "子目录").unwrap();
        let moved = move_entries(&cfg, "1.21.1", "", &["a.litematic".into()], "子目录").unwrap();
        assert_eq!(moved, 1);
        assert!(base.join("子目录").join("a.litematic").is_file());

        delete(&cfg, "1.21.1", "", "子目录").unwrap();
        assert!(!base.join("子目录").exists());
        let backup = root.join("backups").join("schematics");
        assert!(backup.is_dir());
        assert!(std::fs::read_dir(&backup).unwrap().flatten().next().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lists_folders_before_files_and_keeps_light_info() {
        let root = temp_dir("list");
        let cfg = cfg_for(&root);
        let base = root.join("schematics");
        std::fs::create_dir_all(base.join("zzz")).unwrap();
        std::fs::write(base.join("b.schem"), b"x").unwrap();
        let list = list(&cfg, "1.21.1", "").unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_dir);
        assert_eq!(list[1].info.as_ref().unwrap().format, "schem");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_absurd_palette_index() {
        let root = temp_dir("palette");
        let path = root.join("broken.schem");
        let mut root_tag = NbtCompound::new();
        root_tag.insert("Width", NbtTag::Short(1));
        root_tag.insert("Height", NbtTag::Short(1));
        root_tag.insert("Length", NbtTag::Short(1));
        let mut palette = NbtCompound::new();
        // 损坏文件里出现天文数字索引，不能直接拿去 vec! 分配
        palette.insert("minecraft:stone", NbtTag::Int(4_000_000));
        root_tag.insert("Palette", NbtTag::Compound(palette));
        root_tag.insert("BlockData", NbtTag::ByteArray(vec![0]));
        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &root_tag, Flavor::GzCompressed).unwrap();
        std::fs::write(&path, out).unwrap();

        let err = read_doc(&path).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("调色板索引"), "unexpected: {err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_oversized_projection_before_reading() {
        let root = temp_dir("oversize");
        let path = root.join("huge.litematic");
        // 稀疏文件：元数据是 64MB+1，但不真的占盘
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_PARSE_BYTES + 1).unwrap();
        drop(file);

        let err = read_doc(&path).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("过大"), "unexpected: {err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_uncompressed_nbt_as_fallback() {
        let root = temp_dir("plain");
        let path = root.join("plain.schem");
        let mut tag = NbtCompound::new();
        tag.insert("Width", NbtTag::Short(3));
        tag.insert("Height", NbtTag::Short(2));
        tag.insert("Length", NbtTag::Short(1));
        tag.insert("Version", NbtTag::Int(2));
        let mut palette = NbtCompound::new();
        palette.insert("minecraft:stone", NbtTag::Int(0));
        tag.insert("Palette", NbtTag::Compound(palette));
        tag.insert("BlockData", NbtTag::ByteArray(vec![0; 6]));
        // 未压缩的 NBT 也要能读：read_nbt_file 先试 gzip，失败再退回原始字节
        let mut out = Vec::new();
        write_nbt(&mut out, Some(""), &tag, Flavor::Uncompressed).unwrap();
        std::fs::write(&path, out).unwrap();

        let doc = read_doc(&path).unwrap();
        assert_eq!((doc.width, doc.height, doc.length), (3, 2, 1));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn projection_targets_match_loader() {
        let fabric = super::projection_targets("fabric").unwrap();
        assert!(fabric.iter().any(|(slug, ..)| *slug == "litematica"));
        assert!(super::projection_targets("quilt").is_some());
        let forge = super::projection_targets("forge").unwrap();
        assert!(forge.iter().any(|(slug, ..)| *slug == "forgematica"));
        assert!(super::projection_targets("neoforge").is_some());
        assert!(super::projection_targets("vanilla").is_none());
        assert!(super::projection_targets("liteloader").is_none());
    }

    #[test]
    fn projection_status_detects_forgematica_port() {
        let root = temp_dir("forge-port");
        let cfg = cfg_for(&root);
        let mods = root.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("Forgematica-0.1.13-mc1.20.1.jar"), b"x").unwrap();
        std::fs::write(mods.join("MaFgLib-0.1.14-mc1.20.1.jar"), b"x").unwrap();
        let status = super::projection_mod_status(&cfg, "test").unwrap();
        assert!(status.forgematica);
        assert_eq!(status.litematica.as_deref(), Some("已安装"));
        assert_eq!(status.malilib.as_deref(), Some("已安装"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
