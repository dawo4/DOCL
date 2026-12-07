//! 启动次数统计、赞助提示与远程赞助墙名单。
//!
//! 启动次数只用于判断「该不该温和地提一次支持」，不参与任何功能限制；
//! 用户点过「我这就去」后不再提示，点「下次一定」则顺延到下一个节点。

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// 提示节点：第 20 次启动首次提示，之后顺延；走到最后一个节点后不再打扰
const STEPS: &[u32] = &[20, 50, 100, 200, 300];

/// 赞助墙名单：优先 jsDelivr（国内相对稳定），失败再试 GitHub raw
const SPONSORS_URLS: &[&str] = &[
    "https://cdn.jsdelivr.net/gh/dawo4/DOCL@main/sponsors.json",
    "https://raw.githubusercontent.com/dawo4/DOCL/main/sponsors.json",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SupportState {
    /// 启动器累计启动次数
    pub launches: u32,
    /// 下一次弹出提示的启动次数
    pub next_at: u32,
    /// 用户已经点过「我这就去」，此后不再提示
    pub supported: bool,
}

impl Default for SupportState {
    fn default() -> Self {
        Self {
            launches: 0,
            next_at: STEPS[0],
            supported: false,
        }
    }
}

/// 给前端的提示状态
#[derive(Debug, Clone, Serialize)]
pub struct SupportPrompt {
    pub show: bool,
    pub launches: u32,
    pub next_at: u32,
    pub supported: bool,
}

fn state_path() -> PathBuf {
    crate::config::data_dir().join("support.json")
}

fn load() -> SupportState {
    let parsed: SupportState = std::fs::read(state_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    normalized(parsed)
}

/// 手改过或旧格式的文件可能缺 next_at（serde 会给 0），归一到第一个节点，
/// 否则 `launches >= 0` 会让提示在每次启动都弹
fn normalized(state: SupportState) -> SupportState {
    let mut state = state;
    if state.next_at == 0 {
        state.next_at = STEPS[0];
    }
    state
}

fn save(state: &SupportState) -> Result<()> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 先写临时文件再改名：写一半崩溃时不会把启动次数清零
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, serde_json::to_vec_pretty(state)?)?;
    // Windows 上 rename 不能覆盖已有文件，先删旧文件
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn view(state: SupportState) -> SupportPrompt {
    SupportPrompt {
        show: !state.supported && state.launches >= state.next_at,
        launches: state.launches,
        next_at: state.next_at,
        supported: state.supported,
    }
}

/// 顺延到当前节点之后的下一个提示点；已经到最后一个时返回 u32::MAX（不再提示）
fn next_step(current: u32) -> u32 {
    STEPS
        .iter()
        .copied()
        .find(|step| *step > current)
        .unwrap_or(u32::MAX)
}

/// 每次启动调用一次：累加启动次数并落盘
pub fn record_launch() {
    let mut state = load();
    state.launches = state.launches.saturating_add(1);
    let _ = save(&state);
}

pub fn prompt() -> SupportPrompt {
    view(load())
}

/// 用户点了「下次一定」：顺延到下一个节点。
/// 已经顺延过（`next_at` 还在将来）就不再推进，避免重复触发连跳两个节点。
pub fn dismiss() -> SupportPrompt {
    let mut state = load();
    let next = advanced_next_at(&state);
    if next != state.next_at {
        state.next_at = next;
        let _ = save(&state);
    }
    view(state)
}

fn advanced_next_at(state: &SupportState) -> u32 {
    if state.next_at <= state.launches {
        next_step(state.next_at)
    } else {
        state.next_at
    }
}

/// 用户点了「我这就去」：此后不再提示
pub fn confirm() -> SupportPrompt {
    let mut state = load();
    state.supported = true;
    let _ = save(&state);
    view(state)
}

/* ---------- 赞助墙 ---------- */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Sponsor {
    pub name: String,
    pub message: String,
    pub date: String,
    /// iron / gold / diamond；空字符串表示未标注档位
    pub tier: String,
    /// 置顶展示
    pub pinned: bool,
    /// 匿名支持者：不向前端发送真实昵称
    pub anonymous: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct SponsorsFile {
    updated: String,
    sponsors: Vec<Sponsor>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SponsorsView {
    pub items: Vec<Sponsor>,
    /// remote / cache / none
    pub source: String,
    pub updated: String,
}

fn cache_path() -> PathBuf {
    crate::config::data_dir().join("cache").join("sponsors.json")
}

fn save_cache(file: &SponsorsFile) {
    let path = cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.part");
    if let Ok(raw) = serde_json::to_vec_pretty(file) {
        if std::fs::write(&tmp, raw).is_ok() {
            // Windows 上 rename 不能覆盖已有文件，先删旧缓存
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn load_cache() -> Option<SponsorsFile> {
    let bytes = std::fs::read(cache_path()).ok()?;
    let mut file: SponsorsFile = serde_json::from_slice(&bytes).ok()?;
    // 旧版本缓存没有 tier / anonymous 字段，读出来后也要重新归一化，
    // 避免匿名支持者的真实昵称从旧缓存直接下发
    file.sponsors = normalize(file.sponsors);
    Some(file)
}

/// 名字、留言、日期都来自公开名单：截断长度、跳过空名字，避免脏数据撑破界面
fn normalize(items: Vec<Sponsor>) -> Vec<Sponsor> {
    items
        .into_iter()
        .filter_map(|item| {
            // 匿名支持者不把真实昵称带到前端与缓存里
            let anonymous = item.anonymous;
            let name: String = if anonymous {
                String::new()
            } else {
                item.name.trim().chars().take(24).collect()
            };
            if name.is_empty() && !anonymous {
                return None;
            }
            // 兼容旧写法：supporter → 铁块，plus → 金块；新数据可用 iron / gold / diamond
            let tier = match item.tier.trim().to_ascii_lowercase().as_str() {
                "diamond" => "diamond",
                "gold" | "plus" => "gold",
                "iron" | "supporter" => "iron",
                _ => "",
            };
            Some(Sponsor {
                name,
                message: item.message.trim().chars().take(80).collect(),
                date: item.date.trim().chars().take(16).collect(),
                tier: tier.to_string(),
                pinned: item.pinned,
                anonymous,
            })
        })
        .take(200)
        .collect()
}

/// 兼容 `{"sponsors": [...]}` 与裸数组两种写法；单条数据坏掉只跳过该条
fn parse_sponsors(text: &str) -> Result<SponsorsFile> {
    let value: Value = serde_json::from_str(text).context("sponsors.json 不是合法 JSON")?;
    let updated: String = value
        .get("updated")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .chars()
        .take(20)
        .collect();
    let raw = match value {
        Value::Array(items) => items,
        other => other
            .get("sponsors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    };
    let items = raw
        .into_iter()
        .filter_map(|item| serde_json::from_value::<Sponsor>(item).ok())
        .collect();
    Ok(SponsorsFile {
        updated,
        sponsors: normalize(items),
    })
}

/// 拉取赞助墙名单；远端不可用时退回本地缓存，再不行返回空列表
pub async fn sponsors(client: &reqwest::Client) -> SponsorsView {
    for url in SPONSORS_URLS {
        if let Ok(file) = fetch_sponsors(client, url).await {
            save_cache(&file);
            return SponsorsView {
                items: file.sponsors,
                source: "remote".into(),
                updated: file.updated,
            };
        }
    }
    match load_cache() {
        Some(file) => SponsorsView {
            items: file.sponsors,
            source: "cache".into(),
            updated: file.updated,
        },
        None => SponsorsView {
            items: Vec::new(),
            source: "none".into(),
            updated: String::new(),
        },
    }
}

async fn fetch_sponsors(client: &reqwest::Client, url: &str) -> Result<SponsorsFile> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    if !response.status().is_success() {
        bail!("HTTP {}", response.status());
    }
    let text = response.text().await?;
    // 名单是外部文件：限制大小，避免异常内容把内存撑爆
    if text.len() > 512 * 1024 {
        bail!("名单文件过大");
    }
    parse_sponsors(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 提示节点依次顺延，走完后不再打扰
    #[test]
    fn steps_advance_and_stop() {
        assert_eq!(next_step(20), 50);
        assert_eq!(next_step(50), 100);
        assert_eq!(next_step(100), 200);
        assert_eq!(next_step(300), u32::MAX);
        // 还没到节点时不提示；到了才提示；点过支持后永远不提示
        let mut state = SupportState::default();
        assert!(!view(state.clone()).show);
        state.launches = 20;
        assert!(view(state.clone()).show);
        state.supported = true;
        assert!(!view(state.clone()).show);
    }

    /// 重复点「下次一定」只顺延一次，不会连跳两个节点
    #[test]
    fn dismiss_advances_only_once() {
        let state = SupportState {
            launches: 20,
            next_at: 20,
            supported: false,
        };
        assert_eq!(advanced_next_at(&state), 50);
        let advanced = SupportState {
            next_at: 50,
            ..state
        };
        assert_eq!(advanced_next_at(&advanced), 50);
    }

    /// 缺少 next_at 的旧文件按第一个节点处理，不会每次启动都弹
    #[test]
    fn zero_next_at_falls_back_to_first_step() {
        let state = normalized(SupportState {
            launches: 999,
            next_at: 0,
            supported: false,
        });
        assert_eq!(state.next_at, 20);
    }

    /// 名单解析：两种格式都认，空名字丢弃，超长字段截断
    #[test]
    fn parses_sponsor_lists_leniently() {
        let wrapped = parse_sponsors(
            r#"{"updated":"2026-12-01","sponsors":[{"name":" 小明 ","message":"加油","date":"2026-12"},
                            {"name":"","message":"匿名"}]}"#,
        )
        .unwrap();
        assert_eq!(wrapped.updated, "2026-12-01");
        assert_eq!(wrapped.sponsors.len(), 1);
        assert_eq!(wrapped.sponsors[0].name, "小明");

        let bare = parse_sponsors(r#"[{"name":"A"},{"name":"B","message":"hi"}]"#).unwrap();
        assert_eq!(bare.sponsors.len(), 2);
        assert_eq!(bare.sponsors[1].message, "hi");

        let long = parse_sponsors(&format!(
            r#"{{"sponsors":[{{"name":"{}","message":"{}"}}]}}"#,
            "n".repeat(50),
            "m".repeat(200)
        ))
        .unwrap();
        assert_eq!(long.sponsors[0].name.chars().count(), 24);
        assert_eq!(long.sponsors[0].message.chars().count(), 80);
    }

    /// 档位、置顶、匿名字段：未知档位归空，匿名记录不暴露真实昵称
    #[test]
    fn parses_sponsor_tier_and_privacy_fields() {
        let parsed = parse_sponsors(
            r#"{"sponsors":[
                {"name":"小明","tier":"diamond","pinned":true},
                {"name":"小红","tier":"plus"},
                {"name":"小刚","tier":"unknown"},
                {"name":"真名","anonymous":true,"tier":"supporter"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(parsed.sponsors.len(), 4);
        assert_eq!(parsed.sponsors[0].tier, "diamond");
        assert!(parsed.sponsors[0].pinned);
        assert!(!parsed.sponsors[0].anonymous);
        // 旧写法 plus / supporter 仍兼容到金块 / 铁块
        assert_eq!(parsed.sponsors[1].tier, "gold");
        assert_eq!(parsed.sponsors[2].tier, "");
        assert!(!parsed.sponsors[2].pinned);

        let anonymous = &parsed.sponsors[3];
        assert!(anonymous.anonymous);
        assert!(anonymous.name.is_empty());
        assert_eq!(anonymous.tier, "iron");
    }

    #[test]
    fn rejects_broken_sponsor_json() {
        assert!(parse_sponsors("not json").is_err());
        // 结构合法但没有 sponsors 字段时按空列表处理
        assert!(parse_sponsors("{}").unwrap().sponsors.is_empty());
    }
}
