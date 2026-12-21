//! 项目中文文案与详情内容翻译。
//!
//! - 列表 / 详情顶部的一句话简介：走 MCIM 的 `/translate/{source}/{id}` 接口；
//! - 详情页正文与更新日志：`translate_content` 分段翻译（保护代码、链接、图片与 HTML 标签），
//!   优先使用用户配置的 OpenAI 兼容 LLM 接口，失败或未配置时回退免费在线翻译，
//!   结果按内容哈希落盘缓存到 `data/cache/translations/`。

use crate::config::{self, Config};
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use futures::{StreamExt, TryStreamExt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

#[derive(Debug, Clone, Serialize, Default)]
pub struct TranslatedProject {
    /// 中文简介
    pub summary: String,
}

fn cache() -> &'static Mutex<HashMap<String, Option<TranslatedProject>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<TranslatedProject>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(source: &str, id: &str) -> String {
    format!("{source}:{id}")
}

/// 批量取中文名；未命中缓存的会更新的，失败结果也会缓存避免重复请求。
pub async fn batch(
    client: &reqwest::Client,
    source: &str,
    ids: &[String],
) -> HashMap<String, TranslatedProject> {
    let mut result = HashMap::new();
    let mut pending: Vec<String> = Vec::new();
    {
        let guard = cache().lock().unwrap();
        for id in ids {
            match guard.get(&cache_key(source, id)) {
                Some(Some(value)) => {
                    result.insert(id.clone(), value.clone());
                }
                Some(None) => {}
                None => pending.push(id.clone()),
            }
        }
    }
    if pending.is_empty() {
        return result;
    }

    let mut set = tokio::task::JoinSet::new();
    let mut queue = pending.into_iter().take(40);
    // 最多 8 个并发，避免对镜像站点瞬时压力过大
    for _ in 0..8 {
        let Some(id) = queue.next() else { break };
        spawn_translate(&mut set, client.clone(), source.to_string(), id);
    }
    while let Some(joined) = set.join_next().await {
        let Ok((id, value)) = joined else {
            continue;
        };
        cache()
            .lock()
            .unwrap()
            .insert(cache_key(source, &id), value.clone());
        if let Some(value) = value {
            result.insert(id, value);
        }
        if let Some(next) = queue.next() {
            spawn_translate(&mut set, client.clone(), source.to_string(), next);
        }
    }
    result
}

fn spawn_translate(
    set: &mut tokio::task::JoinSet<(String, Option<TranslatedProject>)>,
    client: reqwest::Client,
    source: String,
    id: String,
) {
    set.spawn(async move {
        let value = fetch(&client, &source, &id).await;
        (id, value)
    });
}

async fn fetch(
    client: &reqwest::Client,
    source: &str,
    id: &str,
) -> Option<TranslatedProject> {
    let url = format!("https://mod.mcimirror.top/translate/{source}/{id}");
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let value: serde_json::Value = resp.json().await.ok()?;
    // 实际返回：{"modid":238222,"translated":"查看物品和配方","original":"View Items and Recipes"}
    // translated 是简介（summary）的中文，不是项目名
    let summary = extract(&value, &["translated"])?;
    let summary = summary.trim().to_string();
    if summary.is_empty() {
        return None;
    }
    Some(TranslatedProject { summary })
}

fn extract(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let obj = value.as_object()?;
    for key in keys {
        if let Some(text) = obj.get(*key).and_then(|value| value.as_str()) {
            if !text.trim().is_empty() {
                return Some(text.to_string());
            }
        }
    }
    // 接口可能把结果包在 translated / data 里，递归一层
    for wrapper in ["translated", "data", "result"] {
        if let Some(inner) = obj.get(wrapper) {
            if let Some(found) = extract(inner, keys) {
                return Some(found);
            }
        }
    }
    None
}

/* ---------- 详情正文 / 更新日志翻译 ---------- */

/// 单次翻译内容上限 400 KB
const MAX_TRANSLATE_BYTES: usize = 400 * 1024;
/// 单个文本片段上限（免费接口走 GET，片段太长会超 URL 限制）
const MAX_PIECE_BYTES: usize = 1200;
/// 本地译文缓存上限 64 MB
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

fn query_limit() -> &'static Semaphore {
    static LIMIT: OnceLock<Semaphore> = OnceLock::new();
    LIMIT.get_or_init(|| Semaphore::new(2))
}

/// Google 免费接口失败后的冷却截止时间：国内直连 Google 会被墙，
/// 不能每一批文本都白等一次超时，失败后短时间内直接跳过它。
fn google_cooldown() -> &'static Mutex<Option<Instant>> {
    static COOLDOWN: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    COOLDOWN.get_or_init(|| Mutex::new(None))
}

fn google_in_cooldown() -> bool {
    google_cooldown()
        .lock()
        .ok()
        .and_then(|value| *value)
        .is_some_and(|until| until > Instant::now())
}

fn mark_google_down() {
    if let Ok(mut guard) = google_cooldown().lock() {
        *guard = Some(Instant::now() + Duration::from_secs(120));
    }
}

fn clear_google_down() {
    if let Ok(mut guard) = google_cooldown().lock() {
        *guard = None;
    }
}

const MYMEMORY_QUOTA_ERROR: &str = "MYMEMORY_QUOTA_EXHAUSTED";

/// MyMemory 匿名接口每个 IP 每天约 5000 字符，触发 429 后短时间内不再重复请求
fn mymemory_cooldown() -> &'static Mutex<Option<Instant>> {
    static COOLDOWN: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    COOLDOWN.get_or_init(|| Mutex::new(None))
}

fn mymemory_in_cooldown() -> bool {
    mymemory_cooldown()
        .lock()
        .ok()
        .and_then(|value| *value)
        .is_some_and(|until| until > Instant::now())
}

fn mark_mymemory_quota() {
    if let Ok(mut guard) = mymemory_cooldown().lock() {
        *guard = Some(Instant::now() + Duration::from_secs(600));
    }
}

fn clear_mymemory_cooldown() {
    if let Ok(mut guard) = mymemory_cooldown().lock() {
        *guard = None;
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Piece {
    /// 原样保留的 Markdown / HTML 结构、代码、链接地址等
    Fixed(String),
    /// 需要翻译的自然语言文本
    Text(String),
}

fn push_fixed(pieces: &mut Vec<Piece>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Piece::Fixed(last)) = pieces.last_mut() {
        last.push_str(text);
    } else {
        pieces.push(Piece::Fixed(text.to_string()));
    }
}

fn split_text_chunks(text: &str, max_bytes: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let rest = &text[start..];
        if rest.len() <= max_bytes {
            chunks.push(rest.to_string());
            break;
        }
        let mut limit = 0usize;
        let mut last_break: Option<usize> = None;
        for (offset, ch) in rest.char_indices() {
            let next = offset + ch.len_utf8();
            if next > max_bytes {
                break;
            }
            limit = next;
            if ch.is_whitespace()
                || matches!(
                    ch,
                    '.' | '!' | '?' | ';' | ',' | '，' | '。' | '！' | '？' | '；'
                )
            {
                last_break = Some(next);
            }
        }
        if limit == 0 {
            limit = rest
                .chars()
                .next()
                .map(|ch| ch.len_utf8())
                .unwrap_or(rest.len());
        }
        let cut = last_break
            .filter(|pos| *pos >= limit / 2)
            .unwrap_or(limit);
        chunks.push(rest[..cut].to_string());
        start += cut;
    }
    chunks
}

fn push_text(pieces: &mut Vec<Piece>, text: &str) {
    if text.is_empty() {
        return;
    }
    for chunk in split_text_chunks(text, MAX_PIECE_BYTES) {
        if chunk.is_empty() {
            continue;
        }
        if let Some(Piece::Text(last)) = pieces.last_mut() {
            if last.len() + chunk.len() <= MAX_PIECE_BYTES {
                last.push_str(&chunk);
                continue;
            }
        }
        pieces.push(Piece::Text(chunk));
    }
}

fn flush_text(buffer: &mut String, pieces: &mut Vec<Piece>) {
    if !buffer.is_empty() {
        push_text(pieces, buffer);
        buffer.clear();
    }
}

fn is_ref_def(trimmed: &str) -> bool {
    if !trimmed.starts_with('[') {
        return false;
    }
    let Some(close) = trimmed.find("]:") else {
        return false;
    };
    let label = &trimmed[1..close];
    !label.is_empty() && !label.contains('\n')
}

/// Markdown 行首需要原样保留的缩进、标题 / 引用 / 列表标记。
fn markdown_prefix_len(body: &str) -> usize {
    let mut idx = 0usize;
    while let Some(ch) = body[idx..].chars().next() {
        if ch == ' ' || ch == '\t' {
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    loop {
        let rest = &body[idx..];
        if rest.is_empty() {
            break;
        }
        if rest.starts_with('#') {
            let count = rest.chars().take_while(|ch| *ch == '#').count();
            if count <= 6 {
                let after = &rest[count..];
                if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
                    idx += count;
                    while let Some(ch) = body[idx..].chars().next() {
                        if ch == ' ' || ch == '\t' {
                            idx += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
            break;
        }
        if rest.starts_with('>') {
            idx += 1;
            if body[idx..].starts_with(' ') || body[idx..].starts_with('\t') {
                idx += 1;
            }
            while let Some(ch) = body[idx..].chars().next() {
                if ch == ' ' || ch == '\t' {
                    idx += ch.len_utf8();
                } else {
                    break;
                }
            }
            continue;
        }
        let bytes = rest.as_bytes();
        let mut marker_len = 0usize;
        if matches!(bytes[0], b'-' | b'*' | b'+') {
            marker_len = 1;
        } else if bytes[0].is_ascii_digit() {
            let mut pos = 0usize;
            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos <= 9 && pos < bytes.len() && matches!(bytes[pos], b'.' | b')') {
                marker_len = pos + 1;
            }
        }
        if marker_len > 0 {
            let after = &rest[marker_len..];
            if after.starts_with(' ') || after.starts_with('\t') {
                idx += marker_len + 1;
                while let Some(ch) = body[idx..].chars().next() {
                    if ch == ' ' || ch == '\t' {
                        idx += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                continue;
            }
        }
        break;
    }
    idx.min(body.len())
}

/// `rest` 以 `![` 开头，返回整个图片语法（含链接地址）的字节长度。
fn parse_image_len(rest: &str) -> Option<usize> {
    let label_end = rest[2..].find("](")? + 2;
    let after = label_end + 2;
    let url_end = rest[after..].find(')')?;
    if rest[2..label_end].contains('\n') {
        return None;
    }
    Some(after + url_end + 1)
}

/// `rest` 以 `[` 开头，返回（label 长度，从 `]` 开始的尾部长度）。
fn parse_link_parts(rest: &str) -> Option<(usize, usize)> {
    let close = rest[1..].find("](")? + 1;
    let after = close + 2;
    let url_end = rest[after..].find(')')?;
    let end = after + url_end + 1;
    if rest[1..close].contains('\n') {
        return None;
    }
    Some((close - 1, end - close))
}

/// `rest` 以 `[![` 开头（图片外面包链接），整体保护。
fn parse_linked_image_len(rest: &str) -> Option<usize> {
    let image_len = parse_image_len(&rest[1..])?;
    let after_image = 1 + image_len;
    if !rest[after_image..].starts_with("](") {
        return None;
    }
    let after = after_image + 2;
    let url_end = rest[after..].find(')')?;
    Some(after + url_end + 1)
}

fn split_inline_into(text: &str, pieces: &mut Vec<Piece>) {
    let mut buffer = String::new();
    let mut idx = 0usize;
    while idx < text.len() {
        let rest = &text[idx..];
        let ch = rest.chars().next().unwrap();
        if ch == '\\' {
            if let Some(next) = rest[1..].chars().next() {
                buffer.push('\\');
                buffer.push(next);
                idx += 1 + next.len_utf8();
                continue;
            }
        }
        if ch == '`' {
            let ticks = rest.chars().take_while(|item| *item == '`').count();
            let marker = "`".repeat(ticks);
            if let Some(found) = rest[ticks..].find(&marker) {
                let end = idx + ticks + found + ticks;
                flush_text(&mut buffer, pieces);
                push_fixed(pieces, &text[idx..end]);
                idx = end;
                continue;
            }
        }
        if rest.starts_with("[![") {
            if let Some(end) = parse_linked_image_len(rest) {
                flush_text(&mut buffer, pieces);
                push_fixed(pieces, &rest[..end]);
                idx += end;
                continue;
            }
        }
        if rest.starts_with("![") {
            if let Some(end) = parse_image_len(rest) {
                flush_text(&mut buffer, pieces);
                push_fixed(pieces, &rest[..end]);
                idx += end;
                continue;
            }
        }
        if ch == '[' {
            if let Some((label_len, tail_len)) = parse_link_parts(rest) {
                flush_text(&mut buffer, pieces);
                push_fixed(pieces, "[");
                split_inline_into(&rest[1..1 + label_len], pieces);
                push_fixed(pieces, &rest[1 + label_len..1 + label_len + tail_len]);
                idx += 1 + label_len + tail_len;
                continue;
            }
        }
        if ch == '<' {
            if let Some(pos) = rest.find('>') {
                if pos <= 512 {
                    flush_text(&mut buffer, pieces);
                    push_fixed(pieces, &rest[..pos + 1]);
                    idx += pos + 1;
                    continue;
                }
            }
        }
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end = rest
                .find(|item: char| {
                    item.is_whitespace() || matches!(item, ')' | '>' | '"' | ']' | '}')
                })
                .unwrap_or(rest.len());
            if end > 0 {
                flush_text(&mut buffer, pieces);
                push_fixed(pieces, &rest[..end]);
                idx += end;
                continue;
            }
        }
        if ch == '&' {
            if let Some(pos) = rest.find(';') {
                if pos > 1
                    && pos <= 12
                    && rest[1..pos]
                        .chars()
                        .all(|item| item.is_ascii_alphanumeric() || item == '#')
                {
                    flush_text(&mut buffer, pieces);
                    push_fixed(pieces, &rest[..pos + 1]);
                    idx += pos + 1;
                    continue;
                }
            }
        }
        buffer.push(ch);
        idx += ch.len_utf8();
    }
    flush_text(&mut buffer, pieces);
}

fn split_markdown(text: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        let (body, newline) = if let Some(stripped) = line.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = line.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (line, "")
        };
        let trimmed = body.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            push_fixed(&mut pieces, line);
            continue;
        }
        if in_fence || trimmed.is_empty() || is_ref_def(trimmed) {
            push_fixed(&mut pieces, line);
            continue;
        }
        let prefix_len = markdown_prefix_len(body);
        let (prefix, rest) = body.split_at(prefix_len);
        push_fixed(&mut pieces, prefix);
        split_inline_into(rest, &mut pieces);
        push_fixed(&mut pieces, newline);
    }
    pieces
}

fn parse_tag(tag: &str) -> (String, bool, bool) {
    let inner = tag.trim_start_matches('<').trim_end_matches('>').trim_start();
    let closing = inner.starts_with('/');
    let inner = inner.trim_start_matches('/');
    let name: String = inner
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .collect();
    let self_closing = tag.trim_end().ends_with("/>");
    (name.to_ascii_lowercase(), closing, self_closing)
}

fn split_html_text_into(text: &str, pieces: &mut Vec<Piece>) {
    let mut buffer = String::new();
    let mut idx = 0usize;
    while idx < text.len() {
        let rest = &text[idx..];
        if rest.starts_with('&') {
            if let Some(pos) = rest.find(';') {
                if pos > 1
                    && pos <= 12
                    && rest[1..pos]
                        .chars()
                        .all(|item| item.is_ascii_alphanumeric() || item == '#')
                {
                    flush_text(&mut buffer, pieces);
                    push_fixed(pieces, &rest[..pos + 1]);
                    idx += pos + 1;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        buffer.push(ch);
        idx += ch.len_utf8();
    }
    flush_text(&mut buffer, pieces);
}

fn split_html(text: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut idx = 0usize;
    let mut skip_tag: Option<String> = None;
    let mut skip_depth = 0usize;
    while idx < text.len() {
        if text.as_bytes()[idx] == b'<' {
            if let Some(rel) = text[idx..].find('>') {
                let end = idx + rel + 1;
                let tag = &text[idx..end];
                push_fixed(&mut pieces, tag);
                let (name, closing, self_closing) = parse_tag(tag);
                if !name.is_empty() {
                    if skip_depth > 0 {
                        if Some(&name) == skip_tag.as_ref() {
                            if closing {
                                skip_depth -= 1;
                                if skip_depth == 0 {
                                    skip_tag = None;
                                }
                            } else if !self_closing {
                                skip_depth += 1;
                            }
                        }
                    } else if !closing
                        && !self_closing
                        && matches!(name.as_str(), "code" | "pre" | "script" | "style" | "textarea")
                    {
                        skip_tag = Some(name);
                        skip_depth = 1;
                    }
                }
                idx = end;
                continue;
            }
            let rest = &text[idx..];
            if skip_tag.is_some() {
                push_fixed(&mut pieces, rest);
            } else {
                split_html_text_into(rest, &mut pieces);
            }
            break;
        }
        let next_lt = text[idx..]
            .find('<')
            .map(|pos| idx + pos)
            .unwrap_or(text.len());
        let segment = &text[idx..next_lt];
        if skip_tag.is_some() {
            push_fixed(&mut pieces, segment);
        } else {
            split_html_text_into(segment, &mut pieces);
        }
        idx = next_lt;
    }
    pieces
}

fn split_ws(text: &str) -> (String, String, String) {
    let start = text
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    let end = text
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(start);
    (
        text[..start].to_string(),
        text[start..end].to_string(),
        text[end..].to_string(),
    )
}

fn needs_translation(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let has_ascii = text.chars().any(|ch| ch.is_ascii_alphabetic());
    let has_cjk = text
        .chars()
        .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch));
    has_ascii && !has_cjk
}

fn reassemble(pieces: &[Piece], outputs: &[Option<String>]) -> String {
    let mut out = String::new();
    for (index, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Fixed(text) => out.push_str(text),
            Piece::Text(raw) => {
                if let Some(value) = &outputs[index] {
                    out.push_str(value);
                } else {
                    out.push_str(raw);
                }
            }
        }
    }
    out
}

struct LlmTarget {
    base: String,
    key: String,
    model: String,
}

fn is_local_url(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

/// 解析当前生效的 LLM 目标：存在 AI 服务商配置时只使用选中的那一个；
/// 只有完全没有新配置时才回退旧版 `translate_api_*` 字段，
/// 避免用户禁用/清空服务商后仍偷偷使用旧密钥。
fn llm_target(cfg: &Config) -> Option<LlmTarget> {
    let selected_id = cfg.ai_provider.trim();
    if !cfg.ai_providers.is_empty() {
        let provider = cfg.ai_providers.iter().find(|item| {
            item.enabled
                && !selected_id.is_empty()
                && item.id == selected_id
                && !item.base_url.trim().is_empty()
                && (is_local_url(&item.base_url) || !item.api_key.trim().is_empty())
        })?;
        let base = provider.base_url.trim().trim_end_matches('/').to_string();
        let key = provider.api_key.trim().to_string();
        let is_enabled_model = |model: &str| {
            !model.trim().is_empty()
                && !provider
                    .disabled_models
                    .iter()
                    .any(|disabled| disabled.trim() == model.trim())
        };
        let model = if is_enabled_model(&provider.active_model) {
            provider.active_model.trim().to_string()
        } else if let Some(first) = provider
            .models
            .iter()
            .find(|item| is_enabled_model(item))
        {
            first.trim().to_string()
        } else {
            "deepseek-flash".into()
        };
        return Some(LlmTarget { base, key, model });
    }
    let base = cfg.translate_api_base.trim().trim_end_matches('/');
    if !base.is_empty() && (is_local_url(base) || !cfg.translate_api_key.trim().is_empty()) {
        let model = if cfg.translate_model.trim().is_empty() {
            "deepseek-flash".to_string()
        } else {
            cfg.translate_model.trim().to_string()
        };
        return Some(LlmTarget {
            base: base.to_string(),
            key: cfg.translate_api_key.trim().to_string(),
            model,
        });
    }
    None
}

fn llm_configured(cfg: &Config) -> bool {
    llm_target(cfg).is_some()
}

fn strip_code_fence(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest.trim_start();
        let rest = if rest.len() >= 4
            && rest.is_char_boundary(4)
            && rest[..4].eq_ignore_ascii_case("json")
        {
            &rest[4..]
        } else {
            rest
        };
        if let Some(body) = rest.trim_end().strip_suffix("```") {
            return body.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn extract_google_item(item: &Value) -> Option<String> {
    match item {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            if let Some(text) = parts.first().and_then(Value::as_str) {
                return Some(text.to_string());
            }
            if let Some(inner) = parts.first().and_then(Value::as_array) {
                let mut out = String::new();
                for part in inner {
                    if let Some(text) = part
                        .as_array()
                        .and_then(|items| items.first())
                        .and_then(Value::as_str)
                    {
                        out.push_str(text);
                    }
                }
                if !out.is_empty() {
                    return Some(out);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_google_response(value: &Value, expected: usize) -> Option<Vec<String>> {
    let arr = value.as_array()?;
    if expected == 1 && arr.len() == 2 && arr[0].is_string() && arr[1].is_string() {
        return Some(vec![arr[0].as_str()?.to_string()]);
    }
    if arr.len() != expected {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    for item in arr {
        out.push(extract_google_item(item)?);
    }
    Some(out)
}

async fn translate_google(
    client: &reqwest::Client,
    texts: &[String],
) -> Result<Vec<String>> {
    let mut url = reqwest::Url::parse("https://clients5.google.com/translate_a/t")?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("client", "dict-chrome-ex")
            .append_pair("sl", "auto")
            .append_pair("tl", "zh-CN");
        for text in texts {
            pairs.append_pair("q", text);
        }
    }
    // 国内直连 Google 通常是被丢弃而不是立刻拒绝，超时不宜过长
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "Mozilla/5.0")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context("请求免费翻译接口失败")?;
    if !response.status().is_success() {
        bail!("免费翻译接口返回 HTTP {}", response.status());
    }
    let value: Value = response.json().await.context("免费翻译接口返回非 JSON")?;
    parse_google_response(&value, texts.len()).ok_or_else(|| anyhow!("免费翻译结果格式异常"))
}

/// MyMemory 匿名接口单次约 500 字节，单块翻译；填写 de 邮箱后每日额度从 5000 提升到 50000 字符。
/* ---------- 官方免费额度翻译接口（百度 / 腾讯云 / 讯飞） ---------- */

fn value_as_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        text.to_string()
    } else if let Some(number) = value.as_i64() {
        number.to_string()
    } else {
        String::new()
    }
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://localhost/").expect("固定 URL 解析失败");
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
    }
    url.query().unwrap_or("").to_string()
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn sha256_hex(data: &[u8]) -> String {
    hex_lower(&sha256_bytes(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut normalized = [0u8; 64];
    if key.len() > 64 {
        normalized[..32].copy_from_slice(&sha256_bytes(key));
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for index in 0..64 {
        ipad[index] = normalized[index] ^ 0x36;
        opad[index] = normalized[index] ^ 0x5c;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// 把 Unix 秒数拆成 UTC 年月日时分秒与星期（0=周日）。
fn utc_parts(secs: u64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let days = (secs / 86400) as i64;
    let rem = (secs % 86400) as u32;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let weekday = ((days + 4).rem_euclid(7)) as usize;
    (
        year,
        month as u32,
        day as u32,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        weekday,
    )
}

fn utc_ymd(secs: u64) -> String {
    let (year, month, day, ..) = utc_parts(secs);
    format!("{year:04}-{month:02}-{day:02}")
}

fn utc_rfc1123(secs: u64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day, hour, minute, second, weekday) = utc_parts(secs);
    let month_name = MONTHS[(month as usize).saturating_sub(1).min(11)];
    format!(
        "{}, {day:02} {month_name} {year:04} {hour:02}:{minute:02}:{second:02} GMT",
        WEEKDAYS[weekday]
    )
}

/// 百度翻译开放平台通用文本翻译：支持多行 q，按行返回 trans_result。
async fn translate_baidu(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
) -> Result<Vec<String>> {
    let app_id = cfg.translate_baidu_app_id.trim();
    let secret = cfg.translate_baidu_secret.trim();
    if app_id.is_empty() || secret.is_empty() {
        bail!("未填写百度翻译 AppID 或密钥");
    }
    struct BaiduRow {
        core: String,
        ending: String,
        line: Option<usize>,
    }
    let mut layout: Vec<Vec<BaiduRow>> = Vec::with_capacity(texts.len());
    let mut lines: Vec<String> = Vec::new();
    for text in texts {
        let mut rows = Vec::new();
        if !text.is_empty() {
            for part in text.split_inclusive('\n') {
                let (core, ending) = if let Some(stripped) = part.strip_suffix("\r\n") {
                    (stripped.to_string(), "\r\n".to_string())
                } else if let Some(stripped) = part.strip_suffix('\n') {
                    (stripped.to_string(), "\n".to_string())
                } else {
                    (part.to_string(), String::new())
                };
                let line = if core.trim().is_empty() {
                    None
                } else {
                    let index = lines.len();
                    lines.push(core.clone());
                    Some(index)
                };
                rows.push(BaiduRow {
                    core,
                    ending,
                    line,
                });
            }
        }
        layout.push(rows);
    }
    if lines.is_empty() {
        return Ok(texts.to_vec());
    }
    let q = lines.join("\n");
    // 标准版免费额度 QPS=1，连续批次遇到 54003 时短退避重试，避免直接失败回退
    let mut attempts = 0usize;
    let value = loop {
        attempts += 1;
        let salt = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_millis() as u64)
            .unwrap_or(0)
            .to_string();
        let sign = format!(
            "{:x}",
            md5::compute(format!("{app_id}{q}{salt}{secret}").as_bytes())
        );
        let body = form_body(&[
            ("q", q.as_str()),
            ("from", "auto"),
            ("to", "zh"),
            ("appid", app_id),
            ("salt", salt.as_str()),
            ("sign", sign.as_str()),
        ]);
        let response = client
            .post("https://fanyi-api.baidu.com/api/trans/vip/translate")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .timeout(Duration::from_secs(20))
            .body(body)
            .send()
            .await
            .context("请求百度翻译失败")?;
        let http_status = response.status();
        let value: Value = response.json().await.context("解析百度翻译响应失败")?;
        let error_code = value
            .get("error_code")
            .map(value_as_text)
            .unwrap_or_default();
        let success_code =
            error_code.is_empty() || error_code == "0" || error_code == "52000";
        if http_status.is_success() && success_code {
            break value;
        }
        if error_code == "54003" && attempts < 3 {
            tokio::time::sleep(Duration::from_millis(1100)).await;
            continue;
        }
        let message = value
            .get("error_msg")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        bail!("百度翻译错误 {error_code}：{message}");
    };
    let results = value
        .get("trans_result")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("百度翻译响应缺少结果"))?;
    if results.len() != lines.len() {
        bail!("百度翻译结果数量不匹配");
    }
    let translated: Vec<String> = results
        .iter()
        .map(|item| {
            item.get("dst")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let mut output = Vec::with_capacity(texts.len());
    for rows in layout {
        let mut text = String::new();
        for row in rows {
            if let Some(index) = row.line {
                text.push_str(&translated[index]);
            } else {
                text.push_str(&row.core);
            }
            text.push_str(&row.ending);
        }
        output.push(text);
    }
    Ok(output)
}

/// 腾讯云机器翻译 TextTranslateBatch，使用 TC3-HMAC-SHA256 签名。
async fn translate_tencent(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
) -> Result<Vec<String>> {
    let secret_id = cfg.translate_tencent_secret_id.trim();
    let secret_key = cfg.translate_tencent_secret_key.trim();
    if secret_id.is_empty() || secret_key.is_empty() {
        bail!("未填写腾讯云 SecretId 或 SecretKey");
    }
    let host = "tmt.tencentcloudapi.com";
    let service = "tmt";
    let action = "TextTranslateBatch";
    let content_type = "application/json; charset=utf-8";
    let mut output = Vec::with_capacity(texts.len());
    for chunk in texts.chunks(20) {
        let payload = json!({
            "SourceTextList": chunk,
            "Source": "auto",
            "Target": "zh",
            "ProjectId": 0
        });
        let payload_text = serde_json::to_string(&payload)?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0);
        let date = utc_ymd(timestamp);
        let canonical_headers = format!(
            "content-type:{content_type}\nhost:{host}\nx-tc-action:{}\n",
            action.to_ascii_lowercase()
        );
        let signed_headers = "content-type;host;x-tc-action";
        let canonical_request = format!(
            "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{}",
            sha256_hex(payload_text.as_bytes())
        );
        let credential_scope = format!("{date}/{service}/tc3_request");
        let string_to_sign = format!(
            "TC3-HMAC-SHA256\n{timestamp}\n{credential_scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let secret_date = hmac_sha256(
            format!("TC3{secret_key}").as_bytes(),
            date.as_bytes(),
        );
        let secret_service = hmac_sha256(&secret_date, service.as_bytes());
        let secret_signing = hmac_sha256(&secret_service, b"tc3_request");
        let signature = hex_lower(&hmac_sha256(
            &secret_signing,
            string_to_sign.as_bytes(),
        ));
        let authorization = format!(
            "TC3-HMAC-SHA256 Credential={secret_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
        );
        let response = client
            .post("https://tmt.tencentcloudapi.com/")
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .header("X-TC-Action", action)
            .header("X-TC-Timestamp", timestamp.to_string())
            .header("X-TC-Version", "2018-03-21")
            .header("X-TC-Region", "ap-guangzhou")
            .timeout(Duration::from_secs(20))
            .body(payload_text)
            .send()
            .await
            .context("请求腾讯云翻译失败")?;
        let http_status = response.status();
        let value: Value = response.json().await.context("解析腾讯云翻译响应失败")?;
        let response_obj = value
            .get("Response")
            .ok_or_else(|| anyhow!("腾讯云翻译响应异常"))?;
        if let Some(error) = response_obj.get("Error") {
            let code = error.get("Code").and_then(Value::as_str).unwrap_or("");
            let message = error.get("Message").and_then(Value::as_str).unwrap_or("");
            bail!("腾讯云翻译错误 {code}：{message}");
        }
        if !http_status.is_success() {
            bail!("腾讯云翻译返回 HTTP {http_status}");
        }
        let list = response_obj
            .get("TargetTextList")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("腾讯云翻译响应缺少结果"))?;
        if list.len() != chunk.len() {
            bail!("腾讯云翻译结果数量不匹配");
        }
        for item in list {
            output.push(item.as_str().unwrap_or("").to_string());
        }
    }
    Ok(output)
}

async fn translate_xunfei_chunk(
    client: &reqwest::Client,
    cfg: &Config,
    core: &str,
) -> Result<String> {
    let app_id = cfg.translate_xunfei_app_id.trim();
    let api_key = cfg.translate_xunfei_api_key.trim();
    let api_secret = cfg.translate_xunfei_api_secret.trim();
    if app_id.is_empty() || api_key.is_empty() || api_secret.is_empty() {
        bail!("未填写讯飞翻译 AppID / APIKey / APISecret");
    }
    let body = json!({
        "common": { "app_id": app_id },
        "business": { "from": "en", "to": "cn" },
        "data": { "text": STANDARD.encode(core.as_bytes()) }
    });
    let body_text = serde_json::to_string(&body)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let date = utc_rfc1123(now);
    let digest = format!(
        "SHA-256={}",
        STANDARD.encode(sha256_bytes(body_text.as_bytes()))
    );
    let host = "itrans.xfyun.cn";
    let signature_origin = format!(
        "host: {host}\ndate: {date}\nPOST /v2/its HTTP/1.1\ndigest: {digest}"
    );
    let signature = STANDARD.encode(hmac_sha256(
        api_secret.as_bytes(),
        signature_origin.as_bytes(),
    ));
    let authorization = format!(
        "api_key=\"{api_key}\", algorithm=\"hmac-sha256\", headers=\"host date request-line digest\", signature=\"{signature}\""
    );
    let response = client
        .post("https://itrans.xfyun.cn/v2/its")
        .header(reqwest::header::HOST, host)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json,version=1.0")
        .header(reqwest::header::DATE, date)
        .header("Digest", digest)
        .header("Authorization", authorization)
        .timeout(Duration::from_secs(20))
        .body(body_text)
        .send()
        .await
        .context("请求讯飞翻译失败")?;
    let http_status = response.status();
    let value: Value = response.json().await.context("解析讯飞翻译响应失败")?;
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if !http_status.is_success() || code != 0 {
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        bail!("讯飞翻译错误 {code}：{message}");
    }
    value
        .pointer("/data/result/trans_result/dst")
        .and_then(Value::as_str)
        .map(|text| text.to_string())
        .ok_or_else(|| anyhow!("讯飞翻译响应缺少结果"))
}

async fn translate_xunfei(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
) -> Result<Vec<String>> {
    struct ChunkJob {
        text_index: usize,
        chunk_index: usize,
        leading: String,
        core: String,
        trailing: String,
    }
    let mut jobs: Vec<ChunkJob> = Vec::new();
    let mut counts: Vec<usize> = Vec::with_capacity(texts.len());
    for (text_index, text) in texts.iter().enumerate() {
        let mut count = 0usize;
        for chunk in split_text_chunks(text, 700) {
            let (leading, core, trailing) = split_ws(&chunk);
            jobs.push(ChunkJob {
                text_index,
                chunk_index: count,
                leading: leading.to_string(),
                core: core.to_string(),
                trailing: trailing.to_string(),
            });
            count += 1;
        }
        counts.push(count);
    }
    let mut outputs: Vec<Vec<Option<String>>> =
        counts.iter().map(|count| vec![None; *count]).collect();
    let results: Vec<(usize, usize, String)> = futures::stream::iter(jobs)
        .map(|job| async move {
            let translated = if job.core.is_empty() {
                String::new()
            } else {
                translate_xunfei_chunk(client, cfg, &job.core).await?
            };
            Ok::<_, anyhow::Error>((
                job.text_index,
                job.chunk_index,
                format!("{}{}{}", job.leading, translated, job.trailing),
            ))
        })
        .buffer_unordered(3)
        .try_collect()
        .await?;
    for (text_index, chunk_index, value) in results {
        outputs[text_index][chunk_index] = Some(value);
    }
    Ok(outputs
        .into_iter()
        .map(|chunks| chunks.into_iter().flatten().collect())
        .collect())
}

/// 按设置尝试官方免费额度接口（百度 / 腾讯云 / 讯飞），未配置或失败返回 None 回退其它免费接口。
async fn translate_official(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
    errors: &mut Vec<String>,
) -> Option<Vec<String>> {
    let provider = cfg.translate_official.trim().to_ascii_lowercase();
    let result = match provider.as_str() {
        "baidu" => Some((
            "百度翻译",
            translate_baidu(client, cfg, texts).await,
        )),
        "tencent" => Some((
            "腾讯云翻译",
            translate_tencent(client, cfg, texts).await,
        )),
        "xunfei" => Some((
            "讯飞翻译",
            translate_xunfei(client, cfg, texts).await,
        )),
        _ => None,
    };
    match result {
        Some((_, Ok(translated))) => Some(translated),
        Some((name, Err(_error))) => {
            #[cfg(debug_assertions)]
            eprintln!("[translate] {name}失败：{_error}");
            errors.push(format!("{name}失败"));
            None
        }
        None => None,
    }
}

async fn translate_mymemory_chunk(
    client: &reqwest::Client,
    core: &str,
    email: &str,
) -> Result<String> {
    let mut url = reqwest::Url::parse("https://api.mymemory.translated.net/get")?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("q", core)
            .append_pair("langpair", "en|zh-CN");
        let email = email.trim();
        if !email.is_empty() && email.contains('@') {
            pairs.append_pair("de", email);
        }
    }
    let response = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .context("请求 MyMemory 翻译失败")?;
    let http_status = response.status();
    let value: Value = response
        .json()
        .await
        .context("解析 MyMemory 翻译失败")?;
    let status = value
        .get("responseStatus")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let translated = value
        .pointer("/responseData/translatedText")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let quota_finished = value
        .get("quotaFinished")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let warning = translated.to_ascii_uppercase().contains("MYMEMORY WARNING");
    // 额度用完时 MyMemory 返回 HTTP 429 + 额度提示，单独标记以便给出可读提示
    if http_status.as_u16() == 429 || quota_finished || warning {
        bail!(MYMEMORY_QUOTA_ERROR);
    }
    if !http_status.is_success() || status != 200 || translated.is_empty() {
        bail!("MyMemory 翻译失败");
    }
    Ok(translated.to_string())
}

/// 把一批文本切成 MyMemory 小段后并发翻译（最多 4 路），避免逐块串行等待。
async fn translate_mymemory(
    client: &reqwest::Client,
    email: &str,
    texts: &[String],
) -> Result<Vec<String>> {
    struct ChunkJob {
        text_index: usize,
        chunk_index: usize,
        leading: String,
        core: String,
        trailing: String,
    }
    let mut jobs: Vec<ChunkJob> = Vec::new();
    let mut counts: Vec<usize> = Vec::with_capacity(texts.len());
    for (text_index, text) in texts.iter().enumerate() {
        let mut count = 0usize;
        for chunk in split_text_chunks(text, 420) {
            let (leading, core, trailing) = split_ws(&chunk);
            jobs.push(ChunkJob {
                text_index,
                chunk_index: count,
                leading: leading.to_string(),
                core: core.to_string(),
                trailing: trailing.to_string(),
            });
            count += 1;
        }
        counts.push(count);
    }
    let mut outputs: Vec<Vec<Option<String>>> =
        counts.iter().map(|count| vec![None; *count]).collect();
    let email = email.trim().to_string();
    let results: Vec<(usize, usize, String)> = futures::stream::iter(jobs)
        .map(|job| {
            let email = email.clone();
            async move {
                let translated = if job.core.is_empty() {
                    String::new()
                } else {
                    translate_mymemory_chunk(client, &job.core, &email).await?
                };
                Ok::<_, anyhow::Error>((
                    job.text_index,
                    job.chunk_index,
                    format!("{}{}{}", job.leading, translated, job.trailing),
                ))
            }
        })
        .buffer_unordered(4)
        .try_collect()
        .await?;
    for (text_index, chunk_index, value) in results {
        outputs[text_index][chunk_index] = Some(value);
    }
    Ok(outputs
        .into_iter()
        .map(|chunks| chunks.into_iter().flatten().collect())
        .collect())
}

fn chat_url(base: &str) -> String {
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

async fn translate_llm(
    client: &reqwest::Client,
    target: &LlmTarget,
    texts: &[String],
) -> Result<Vec<String>> {
    let url = chat_url(&target.base);
    let system = "你是一名 Minecraft 模组与整合包文档翻译器。用户会提供一个 JSON 字符串数组，请把每一项翻译成自然、准确的简体中文：保留模组名、命令、链接、占位符与原有换行，不要添加解释，不要改变数组长度。只返回翻译后的 JSON 字符串数组。";
    let user = serde_json::to_string(texts)?;
    // 不显式传 temperature：Kimi K3 等新模型固定采样参数，传入会被拒绝
    let body = json!({
        "model": target.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user}
        ]
    });
    let mut request = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(90));
    if !target.key.is_empty() {
        request = request.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", target.key),
        );
    }
    let response = request
        .json(&body)
        .send()
        .await
        .context("请求 LLM 翻译接口失败")?;
    let status = response.status();
    if !status.is_success() {
        let detail: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        bail!("LLM 翻译接口返回 HTTP {status}：{detail}");
    }
    let value: Value = response.json().await.context("解析 LLM 翻译响应失败")?;
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("LLM 翻译响应缺少内容"))?;
    let parsed: Vec<String> =
        serde_json::from_str(&strip_code_fence(content)).context("LLM 翻译结果不是 JSON 字符串数组")?;
    if parsed.len() != texts.len() {
        bail!("LLM 翻译结果数量不匹配");
    }
    Ok(parsed)
}

fn models_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        return format!("{}/models", prefix.trim_end_matches('/'));
    }
    if trimmed.ends_with("/models") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/models")
    }
}

fn is_chat_model_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with('~') || lower.contains(":batch") || lower.contains(":tee") {
        return false;
    }
    const EXCLUDED: &[&str] = &[
        "embed",
        "rerank",
        "whisper",
        "tts",
        "speech",
        "audio",
        "transcribe",
        "moderation",
        "dall-e",
        "sora",
        "veo",
        "lyria",
        "nano-banana",
        "imagen",
        "image",
        "ocr",
        "guard",
        "safety",
        "realtime",
        "search",
    ];
    !EXCLUDED.iter().any(|keyword| lower.contains(keyword))
}

fn collect_model_ids(value: &Value) -> Vec<String> {
    let items = value
        .as_array()
        .or_else(|| value.get("data").and_then(Value::as_array))
        .or_else(|| value.get("models").and_then(Value::as_array));
    let Some(items) = items else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let id = match item {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Object(map) => ["id", "model", "name"]
                .iter()
                .find_map(|key| map.get(*key).and_then(Value::as_str))
                .map(|text| text.trim().to_string()),
            _ => None,
        };
        let Some(id) = id else { continue };
        if id.is_empty() || !is_chat_model_id(&id) {
            continue;
        }
        if seen.insert(id.to_ascii_lowercase()) {
            out.push(id);
        }
        if out.len() >= 300 {
            break;
        }
    }
    out
}

/// 从 OpenAI 兼容服务商的 `/models` 接口获取可用文本模型列表。
pub async fn fetch_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>> {
    let base = base_url.trim();
    if base.is_empty() {
        bail!("请先填写接口地址");
    }
    let url = models_url(base);
    let mut request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(25));
    if !api_key.trim().is_empty() {
        request = request.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api_key.trim()),
        );
    }
    let response = request.send().await.context("请求模型列表接口失败")?;
    let status = response.status();
    if !status.is_success() {
        let detail: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        bail!("模型列表接口返回 HTTP {status}：{detail}");
    }
    let value: Value = response.json().await.context("解析模型列表失败")?;
    let models = collect_model_ids(&value);
    if models.is_empty() {
        bail!("接口没有返回可用的文本模型");
    }
    Ok(models)
}

/// 测试一个 LLM 服务商连接：发送最小对话请求并返回模型回复内容。
pub async fn test_llm(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
) -> Result<String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        bail!("请先填写接口地址");
    }
    let model = if model.trim().is_empty() {
        "deepseek-flash"
    } else {
        model.trim()
    };
    let url = chat_url(base);
    // 不传 temperature / max_tokens，兼容固定采样参数或使用 max_completion_tokens 的新模型
    let body = json!({
        "model": model,
        "messages": [
            {"role": "user", "content": "只回复 OK"}
        ]
    });
    let mut request = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(30));
    if !api_key.trim().is_empty() {
        request = request.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api_key.trim()),
        );
    }
    let response = request
        .json(&body)
        .send()
        .await
        .context("请求 LLM 接口失败")?;
    let status = response.status();
    if !status.is_success() {
        let detail: String = response
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        bail!("接口返回 HTTP {status}：{detail}");
    }
    let value: Value = response.json().await.context("解析 LLM 响应失败")?;
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if content.is_empty() {
        Ok("连接成功".into())
    } else {
        Ok(content.chars().take(80).collect())
    }
}

/// 免费翻译链路：关闭代理时 Google 在国内直连不可达，直接优先走可直连的 MyMemory，
/// 避免每批都先等一次 Google 超时；开启代理时仍优先 Google（整批请求更快）。
async fn translate_free(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
    errors: &mut Vec<String>,
) -> Option<Vec<String>> {
    if let Some(result) = translate_official(client, cfg, texts, errors).await {
        return Some(result);
    }
    let google_first = crate::http::proxy_configured() && !google_in_cooldown();
    if google_first {
        match translate_google(client, texts).await {
            Ok(result) => {
                clear_google_down();
                return Some(result);
            }
            Err(_error) => {
                mark_google_down();
                #[cfg(debug_assertions)]
                eprintln!("[translate] Google 免费接口失败：{_error}");
                errors.push("Google 免费接口不可用".to_string());
            }
        }
    }
    if mymemory_in_cooldown() {
        errors.push("MyMemory 免费额度已用完".to_string());
    } else {
        match translate_mymemory(client, &cfg.translate_mymemory_email, texts).await {
            Ok(result) => {
                clear_mymemory_cooldown();
                return Some(result);
            }
            Err(error) => {
                #[cfg(debug_assertions)]
                eprintln!("[translate] MyMemory 翻译失败：{error}");
                if error.to_string() == MYMEMORY_QUOTA_ERROR {
                    mark_mymemory_quota();
                    errors.push("MyMemory 免费额度已用完".to_string());
                } else {
                    errors.push("MyMemory 免费接口不可用".to_string());
                }
            }
        }
    }
    if !google_first && !google_in_cooldown() {
        match translate_google(client, texts).await {
            Ok(result) => {
                clear_google_down();
                return Some(result);
            }
            Err(_error) => {
                mark_google_down();
                #[cfg(debug_assertions)]
                eprintln!("[translate] Google 免费接口失败：{_error}");
                errors.push("Google 免费接口不可用".to_string());
            }
        }
    }
    None
}

async fn translate_batch(
    client: &reqwest::Client,
    cfg: &Config,
    texts: &[String],
) -> Result<Vec<String>> {
    let target = llm_target(cfg);
    let prefer_free = cfg.translate_priority.trim().eq_ignore_ascii_case("free");
    let mut errors: Vec<String> = Vec::new();
    if let Some(target) = &target {
        if !prefer_free {
            match translate_llm(client, target, texts).await {
                Ok(result) => return Ok(result),
                Err(_error) => {
                    #[cfg(debug_assertions)]
                    eprintln!("[translate] LLM 翻译失败，回退免费接口：{_error}");
                    errors.push("大模型翻译失败".to_string());
                }
            }
        }
    }
    if let Some(result) = translate_free(client, cfg, texts, &mut errors).await {
        return Ok(result);
    }
    if let Some(target) = &target {
        if prefer_free {
            match translate_llm(client, target, texts).await {
                Ok(result) => return Ok(result),
                Err(_error) => {
                    #[cfg(debug_assertions)]
                    eprintln!("[translate] LLM 翻译失败：{_error}");
                    errors.push("大模型翻译失败".to_string());
                }
            }
        }
    }
    if errors.iter().any(|item| item.contains("额度已用完")) {
        if errors.iter().any(|item| item.contains("大模型")) {
            return Err(anyhow!("大模型与免费翻译均不可用，请检查 AI 配置或开启代理后重试"));
        }
        if cfg.translate_mymemory_email.trim().is_empty() {
            return Err(anyhow!(
                "免费翻译额度已用完，可在「设置 → AI 功能」填写 MyMemory 邮箱提升额度，或开启代理 / 配置大模型"
            ));
        }
        return Err(anyhow!(
            "免费翻译额度已用完，请开启代理后重试，或在「设置 → AI 功能」中配置大模型"
        ));
    }
    if errors.is_empty() {
        return Err(anyhow!("翻译服务暂不可用"));
    }
    Err(anyhow!(
        "翻译服务暂不可用（{}），可尝试开启代理或配置大模型",
        errors.join("、")
    ))
}

async fn translate_pieces<F>(
    client: &reqwest::Client,
    cfg: &Config,
    pieces: Vec<Piece>,
    on_progress: &F,
) -> Result<String>
where
    F: Fn(usize, usize) + Sync,
{
    let mut outputs: Vec<Option<String>> = vec![None; pieces.len()];
    let mut jobs: Vec<(usize, String, String, String)> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        if let Piece::Text(raw) = piece {
            let (leading, core, trailing) = split_ws(raw);
            if needs_translation(&core) {
                jobs.push((index, leading, core, trailing));
            }
        }
    }
    if jobs.is_empty() {
        return Ok(reassemble(&pieces, &outputs));
    }
    let llm = llm_configured(cfg);
    // 优先免费接口时即使配置了 LLM，也要按 Google GET 的 URL 长度限制切小批次
    let prefer_free = cfg.translate_priority.trim().eq_ignore_ascii_case("free");
    let llm_batch = llm && !prefer_free;
    let max_items = if llm_batch { 40 } else { 32 };
    let max_bytes = if llm_batch { 3600 } else { 1800 };
    let mut batch: Vec<usize> = Vec::new();
    let mut batch_bytes = 0usize;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (job_index, (_, _, core, _)) in jobs.iter().enumerate() {
        if !batch.is_empty()
            && (batch_bytes + core.len() > max_bytes || batch.len() >= max_items)
        {
            groups.push(std::mem::take(&mut batch));
            batch_bytes = 0;
        }
        batch.push(job_index);
        batch_bytes += core.len();
    }
    if !batch.is_empty() {
        groups.push(batch);
    }
    let total_jobs = jobs.len();
    let mut done_jobs = 0usize;
    on_progress(0, total_jobs);
    for group in groups {
        let group_len = group.len();
        let texts: Vec<String> = group.iter().map(|index| jobs[*index].2.clone()).collect();
        let translated = translate_batch(client, cfg, &texts).await?;
        if translated.len() != texts.len() {
            bail!("翻译结果数量不匹配");
        }
        for (job_index, text) in group.into_iter().zip(translated.into_iter()) {
            let (piece_index, leading, _, trailing) = &jobs[job_index];
            outputs[*piece_index] = Some(format!("{leading}{text}{trailing}"));
        }
        done_jobs = (done_jobs + group_len).min(total_jobs);
        on_progress(done_jobs, total_jobs);
    }
    Ok(reassemble(&pieces, &outputs))
}

fn translation_cache_dir() -> PathBuf {
    config::data_dir().join("cache").join("translations")
}

/// 当前翻译后端的指纹：服务商、端点、模型与优先级。
/// 切换模型 / 服务商 / 优先级后缓存键随之变化，旧译文不会再被误用。
fn translation_backend(cfg: &Config) -> String {
    let priority = if cfg.translate_priority.trim().eq_ignore_ascii_case("free") {
        "free-first"
    } else {
        "llm-first"
    };
    let official = match cfg.translate_official.trim().to_ascii_lowercase().as_str() {
        "baidu" => format!(
            "baidu:{}:{}",
            cfg.translate_baidu_app_id.trim(),
            cfg.translate_baidu_secret.trim()
        ),
        "tencent" => format!(
            "tencent:{}:{}",
            cfg.translate_tencent_secret_id.trim(),
            cfg.translate_tencent_secret_key.trim()
        ),
        "xunfei" => format!(
            "xunfei:{}:{}",
            cfg.translate_xunfei_app_id.trim(),
            cfg.translate_xunfei_api_key.trim()
        ),
        _ => "auto".to_string(),
    };
    match llm_target(cfg) {
        Some(target) => format!(
            "{}|{}|{}|{}|official:{official}",
            cfg.ai_provider.trim(),
            target.base.to_ascii_lowercase(),
            target.model,
            priority
        ),
        None => format!("free|{priority}|official:{official}"),
    }
}

fn content_key(format: &str, backend: &str, text: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format.as_bytes());
    hasher.update(b"\n");
    hasher.update(backend.as_bytes());
    hasher.update(b"\n");
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedTranslation {
    translated: String,
}

fn read_translation_cache(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let parsed: CachedTranslation = serde_json::from_slice(&bytes).ok()?;
    if parsed.translated.trim().is_empty() {
        None
    } else {
        Some(parsed.translated)
    }
}

fn prune_translation_cache(dir: &Path, keep: &Path, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        total = total.saturating_add(meta.len());
        files.push((path, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// 翻译详情正文 / 更新日志：分段保护 Markdown / HTML 结构，按设置决定优先 LLM 还是免费接口，
/// 结果按内容哈希落盘缓存；`on_progress(done, total)` 在每批文本翻译完成后回调。
pub async fn translate_content_with_progress<F>(
    client: &reqwest::Client,
    cfg: &Config,
    text: &str,
    format: &str,
    on_progress: F,
) -> Result<String>
where
    F: Fn(usize, usize) + Send + Sync,
{
    if text.trim().is_empty() {
        return Ok(text.to_string());
    }
    if text.len() > MAX_TRANSLATE_BYTES {
        bail!("内容过长，暂不翻译（超过 400 KB）");
    }
    let normalized = match format.trim().to_ascii_lowercase().as_str() {
        "html" => "html",
        "text" => "text",
        _ => "markdown",
    };
    let dir = translation_cache_dir();
    let key = content_key(normalized, &translation_backend(cfg), text);
    let path = dir.join(format!("{key}.json"));
    if let Some(cached) = read_translation_cache(&path) {
        return Ok(cached);
    }
    let _permit = query_limit()
        .acquire()
        .await
        .map_err(|_| anyhow!("翻译队列不可用"))?;
    if let Some(cached) = read_translation_cache(&path) {
        return Ok(cached);
    }
    let pieces = if normalized == "html" {
        split_html(text)
    } else {
        split_markdown(text)
    };
    let translated = translate_pieces(client, cfg, pieces, &on_progress).await?;
    let payload = serde_json::to_vec(&CachedTranslation {
        translated: translated.clone(),
    })?;
    let _ = config::write_atomic(&path, &payload);
    prune_translation_cache(&dir, &path, MAX_CACHE_BYTES);
    Ok(translated)
}

#[cfg(test)]
mod tests {
    use super::{
        collect_model_ids, content_key, hex_lower, hmac_sha256, is_chat_model_id, is_local_url,
        llm_target, models_url, parse_google_response, split_html, split_markdown,
        split_text_chunks, split_ws, strip_code_fence, translation_backend, utc_rfc1123, utc_ymd,
        Piece,
    };
    use crate::config::{AiProviderConfig, Config};
    use serde_json::json;

    fn join_original(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Fixed(text) | Piece::Text(text) => text.as_str(),
            })
            .collect()
    }

    fn text_pieces(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text(text) => Some(text.as_str()),
                Piece::Fixed(_) => None,
            })
            .collect::<Vec<_>>()
            .join("|")
    }

    #[test]
    fn splits_long_text_without_losing_content() {
        let text = "This is a sentence. ".repeat(120);
        let chunks = split_text_chunks(&text, 200);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), text);
        assert!(chunks.iter().all(|chunk| chunk.len() <= 200));
    }

    #[test]
    fn markdown_segments_protect_code_links_and_images() {
        let source = "# Title\n\nSee [docs](https://example.com) and `code`.\n\n[![Badge](https://img.example/a.png)](https://example.com/go)\n\n```\nlet x = 1;\n```\n";
        let pieces = split_markdown(source);
        assert_eq!(join_original(&pieces), source);
        let texts = text_pieces(&pieces);
        assert!(texts.contains("Title"), "{texts}");
        assert!(texts.contains("docs"), "{texts}");
        assert!(texts.contains("and "), "{texts}");
        assert!(!texts.contains("https://example.com"), "{texts}");
        assert!(!texts.contains("img.example"), "{texts}");
        assert!(!texts.contains("let x = 1"), "{texts}");
        assert!(!texts.contains("code"), "{texts}");
    }

    #[test]
    fn html_segments_skip_code_and_entities() {
        let source = "<p>Hello <code>inner</code> &amp; world</p><script>alert(1)</script>";
        let pieces = split_html(source);
        assert_eq!(join_original(&pieces), source);
        let texts = text_pieces(&pieces);
        assert!(texts.contains("Hello "), "{texts}");
        assert!(texts.contains(" world"), "{texts}");
        assert!(!texts.contains("inner"), "{texts}");
        assert!(!texts.contains("alert"), "{texts}");
        assert!(!texts.contains("&amp;"), "{texts}");
    }

    #[test]
    fn parses_google_multi_and_flat_responses() {
        let multi = json!([["你好世界", "en"], ["如何安装", "en"]]);
        assert_eq!(
            parse_google_response(&multi, 2).unwrap(),
            vec!["你好世界".to_string(), "如何安装".to_string()]
        );
        let flat = json!(["如何安装", "en"]);
        assert_eq!(parse_google_response(&flat, 1).unwrap(), vec!["如何安装".to_string()]);
        assert!(parse_google_response(&multi, 3).is_none());
    }

    #[test]
    fn strips_llm_code_fences() {
        assert_eq!(
            strip_code_fence("```json\n[\"你好\"]\n```"),
            "[\"你好\"]"
        );
        assert_eq!(strip_code_fence("  [\"你好\"]  "), "[\"你好\"]");
    }

    #[test]
    fn splits_whitespace_around_core() {
        let (leading, core, trailing) = split_ws("  hello world \n");
        assert_eq!(leading, "  ");
        assert_eq!(core, "hello world");
        assert_eq!(trailing, " \n");
    }

    #[test]
    fn builds_models_url_and_parses_model_lists() {
        assert_eq!(
            models_url("https://api.deepseek.com/v1"),
            "https://api.deepseek.com/v1/models"
        );
        assert_eq!(
            models_url("https://api.deepseek.com/v1/chat/completions"),
            "https://api.deepseek.com/v1/models"
        );
        let value = json!({
            "data": [
                {"id": "deepseek-flash"},
                {"id": "deepseek-v4-pro"},
                {"id": "text-embedding-v3"},
                {"id": "openai/gpt-6.2-astra:batch"}
            ]
        });
        assert_eq!(
            collect_model_ids(&value),
            vec!["deepseek-flash".to_string(), "deepseek-v4-pro".to_string()]
        );
        let ollama = json!({"models": [{"name": "qwen3.8:27b"}, {"name": "nomic-embed-text"}]});
        assert_eq!(collect_model_ids(&ollama), vec!["qwen3.8:27b".to_string()]);
        assert!(!is_chat_model_id("whisper-1"));
    }

    #[test]
    fn local_url_check_requires_exact_loopback_host() {
        assert!(is_local_url("http://127.0.0.1:11434/v1"));
        assert!(is_local_url("http://localhost:11434/v1"));
        assert!(is_local_url("http://[::1]:11434/v1"));
        assert!(!is_local_url("http://127.0.0.1.evil.example/v1"));
        assert!(!is_local_url("http://localhost.evil.example/v1"));
        assert!(!is_local_url("https://api.deepseek.com/v1"));
    }

    #[test]
    fn llm_target_does_not_fall_back_to_legacy_when_provider_disabled() {
        let mut cfg = Config::default();
        cfg.translate_api_base = "https://legacy.example.com/v1".into();
        cfg.translate_api_key = "legacy-key".into();
        cfg.translate_model = "legacy-model".into();
        let legacy = llm_target(&cfg).expect("无新配置时应兼容旧字段");
        assert_eq!(legacy.model, "legacy-model");

        cfg.ai_provider = "deepseek".into();
        cfg.ai_providers = vec![AiProviderConfig {
            id: "deepseek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "new-key".into(),
            enabled: false,
            ..Default::default()
        }];
        assert!(llm_target(&cfg).is_none(), "禁用服务商后不能回退旧密钥");

        cfg.ai_providers[0].enabled = true;
        let target = llm_target(&cfg).expect("启用并配置后应使用新服务商");
        assert_eq!(target.base, "https://api.deepseek.com/v1");
        assert_eq!(target.key, "new-key");
        assert_eq!(target.model, "deepseek-flash");
    }

    #[test]
    fn translation_cache_key_changes_with_model_and_priority() {
        let mut cfg = Config::default();
        cfg.ai_provider = "deepseek".into();
        cfg.ai_providers = vec![AiProviderConfig {
            id: "deepseek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "key".into(),
            models: vec!["deepseek-flash".into(), "deepseek-v4-pro".into()],
            active_model: "deepseek-flash".into(),
            enabled: true,
            ..Default::default()
        }];
        let key_a = content_key("markdown", &translation_backend(&cfg), "hello");
        let mut other_model = cfg.clone();
        other_model.ai_providers[0].active_model = "deepseek-v4-pro".into();
        let key_b = content_key("markdown", &translation_backend(&other_model), "hello");
        assert_ne!(key_a, key_b);
        let mut free_first = cfg.clone();
        free_first.translate_priority = "free".into();
        assert_ne!(
            key_a,
            content_key("markdown", &translation_backend(&free_first), "hello")
        );
    }

    #[test]
    fn official_translation_signing_helpers_match_reference_vectors() {
        // UTC 日期 / RFC1123 时间戳（TLS 证书与讯飞签名都会用到）
        assert_eq!(utc_ymd(0), "1970-01-01");
        assert_eq!(utc_ymd(1_700_000_000), "2023-11-14");
        assert_eq!(utc_rfc1123(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(utc_rfc1123(1_700_000_000), "Tue, 14 Nov 2023 22:13:20 GMT");
        // RFC 4231 Test Case 2
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex_lower(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
