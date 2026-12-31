use crate::config;
use crate::download::ProgressState;
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// SakuraFrp 官方 API v4；文档：https://api.natfrp.com/docs/
const BASE: &str = "https://api.natfrp.com/v4";
const TUNNEL_NAME: &str = "DOCL-Minecraft";
const TUNNEL_NOTE: &str = "由 DOCL 启动器创建，用于 Minecraft 局域网联机";
const FRPC_VERSION_FALLBACK: &str = "0.51.0-sakura-15.1";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn sakurafrp_dir() -> PathBuf {
    config::data_dir().join("sakurafrp")
}

/* ---------- API 错误与请求 ---------- */

#[derive(Debug, Deserialize, Default)]
struct ApiErrorBody {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    code: i64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    msg: String,
}

fn api_error(code: i64, msg: &str) -> anyhow::Error {
    let detail = msg.trim();
    match code {
        401 => anyhow!("访问密钥无效或已失效，请在 SakuraFrp 管理面板重新复制访问密钥"),
        403 => {
            if detail.is_empty() {
                anyhow!("没有权限执行该操作：可能未实名认证、隧道数量已达上限或节点不可用")
            } else {
                anyhow!("没有权限执行该操作（{detail}）：可能未实名认证、隧道数量已达上限或节点不可用")
            }
        }
        429 => anyhow!("请求过于频繁，请稍后再试"),
        _ => {
            if detail.is_empty() {
                anyhow!("SakuraFrp 接口错误（{code}）")
            } else {
                anyhow!("SakuraFrp 接口错误：{detail}")
            }
        }
    }
}

async fn request_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    token: &str,
    method: Method,
    path: &str,
    form: Option<&[(&str, String)]>,
) -> Result<T> {
    let url = format!("{BASE}{path}");
    let mut request = client.request(method, &url).timeout(Duration::from_secs(20));
    if !token.is_empty() {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    if let Some(form) = form {
        request = request.form(form);
    }
    let response = request
        .send()
        .await
        .map_err(|error| anyhow!("无法连接 SakuraFrp API，请检查网络或系统代理（{error}）"))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .context("读取 SakuraFrp 响应失败")?;
    if !status.is_success() {
        if let Ok(body) = serde_json::from_slice::<ApiErrorBody>(&bytes) {
            return Err(api_error(body.code, &body.msg));
        }
        return Err(api_error(status.as_u16() as i64, ""));
    }
    serde_json::from_slice::<T>(&bytes).context("解析 SakuraFrp 响应失败")
}

async fn request_no_content(
    client: &reqwest::Client,
    token: &str,
    path: &str,
    form: &[(&str, String)],
) -> Result<()> {
    let url = format!("{BASE}{path}");
    let response = client
        .request(Method::POST, &url)
        .timeout(Duration::from_secs(20))
        .header("Authorization", format!("Bearer {token}"))
        .form(form)
        .send()
        .await
        .map_err(|error| anyhow!("无法连接 SakuraFrp API，请检查网络或系统代理（{error}）"))?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let bytes = response.bytes().await.unwrap_or_default();
    if let Ok(body) = serde_json::from_slice::<ApiErrorBody>(&bytes) {
        return Err(api_error(body.code, &body.msg));
    }
    Err(api_error(status.as_u16() as i64, ""))
}

/* ---------- 账号 ---------- */

#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraGroup {
    pub name: String,
    pub level: u32,
    pub expires: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraSign {
    pub signed: bool,
    pub days: i64,
    pub traffic: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SakuraBan {
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    pub title: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    pub reason: String,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    pub expires: u64,
    #[serde(default, deserialize_with = "crate::projectdetail::null_to_default")]
    pub expires_text: String,
}

/// 返回给前端的账号信息；刻意不包含 /user/info 响应里的 token 字段。
#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraAccount {
    pub id: u64,
    pub name: String,
    pub avatar: String,
    pub speed: String,
    pub tunnels: u32,
    pub realname: i32,
    pub group: SakuraGroup,
    pub traffic_today: u64,
    pub traffic_left: u64,
    pub sign: SakuraSign,
    pub ban: Option<SakuraBan>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawGroup {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    level: u32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    expires: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawSign {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    signed: bool,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    days: i64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    traffic: f64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawUserInfo {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    avatar: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    speed: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    tunnels: u32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    realname: i32,
    group: Option<RawGroup>,
    traffic: Option<Vec<u64>>,
    sign: Option<RawSign>,
    ban: Option<SakuraBan>,
}

fn convert_account(raw: RawUserInfo) -> SakuraAccount {
    let group = raw.group.unwrap_or_default();
    let sign = raw.sign.unwrap_or_default();
    let traffic = raw.traffic.unwrap_or_default();
    SakuraAccount {
        id: raw.id,
        name: raw.name,
        avatar: raw.avatar,
        speed: raw.speed,
        tunnels: raw.tunnels,
        realname: raw.realname,
        group: SakuraGroup {
            name: group.name,
            level: group.level,
            expires: group.expires,
        },
        traffic_today: traffic.first().copied().unwrap_or(0),
        traffic_left: traffic.get(1).copied().unwrap_or(0),
        sign: SakuraSign {
            signed: sign.signed,
            days: sign.days,
            traffic: sign.traffic,
        },
        ban: raw.ban,
    }
}

pub async fn account(client: &reqwest::Client, token: &str) -> Result<SakuraAccount> {
    if token.trim().is_empty() {
        bail!("请先填写 SakuraFrp 访问密钥");
    }
    let raw: RawUserInfo = request_json(client, token, Method::GET, "/user/info", None).await?;
    Ok(convert_account(raw))
}

/* ---------- 节点 ---------- */

#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraNode {
    pub id: u32,
    pub name: String,
    pub host: String,
    pub description: String,
    pub vip: u32,
    pub flag: u32,
    pub online: bool,
    pub load: u32,
    pub uptime: u64,
    pub is_cn: bool,
    pub can_create: bool,
    pub is_private: bool,
    pub allow_public_game: bool,
    pub allow_udp: bool,
    pub force_auth: bool,
    pub beta: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RawNode {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    host: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    description: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    vip: u32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    flag: u32,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawNodeStat {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    id: u32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    online: i64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    uptime: u64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    load: f64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawNodeStats {
    nodes: Vec<RawNodeStat>,
}

async fn fetch_nodes_map(
    client: &reqwest::Client,
    token: &str,
) -> Result<BTreeMap<String, RawNode>> {
    request_json(client, token, Method::GET, "/nodes", None).await
}

fn merge_nodes(
    nodes: BTreeMap<String, RawNode>,
    stats: RawNodeStats,
    group_level: u32,
    public_only: bool,
) -> Vec<SakuraNode> {
    let stat_map: HashMap<u32, RawNodeStat> = stats
        .nodes
        .into_iter()
        .map(|stat| (stat.id, stat))
        .collect();
    let mut list: Vec<SakuraNode> = nodes
        .into_iter()
        .filter_map(|(key, node)| {
            let id = key.parse::<u32>().ok()?;
            let stat = stat_map.get(&id);
            let online = stat.map(|value| value.online >= 0).unwrap_or(false);
            let load = stat
                .map(|value| value.load.max(0.0).round().min(100.0) as u32)
                .unwrap_or(0);
            let uptime = stat.map(|value| value.uptime).unwrap_or(0);
            let flag = node.flag;
            let is_private = (flag & (1 << 6)) != 0;
            let can_create = (flag & (1 << 2)) != 0;
            // 官方规则：flag 带 1<<11，或节点名称包含「多线」，都算允许公开游戏
            let allow_public_game = (flag & (1 << 11)) != 0 || node.name.contains("多线");
            let allow_udp = (flag & (1 << 5)) != 0;
            let force_auth = (flag & (1 << 8)) != 0;
            let beta = (flag & (1 << 10)) != 0;
            let is_cn = (flag & (1 << 3)) != 0;
            Some(SakuraNode {
                id,
                name: node.name,
                host: node.host,
                description: node.description,
                vip: node.vip,
                flag,
                online,
                load,
                uptime,
                is_cn,
                can_create,
                is_private,
                allow_public_game,
                allow_udp,
                force_auth,
                beta,
            })
        })
        // 私有节点、不可创建、离线、VIP 等级不足的节点不展示
        .filter(|node| {
            !node.is_private
                && node.can_create
                && node.online
                && node.vip <= group_level
                && (!public_only || node.allow_public_game)
        })
        .collect();
    list.sort_by(|a, b| {
        b.is_cn
            .cmp(&a.is_cn)
            .then_with(|| a.load.cmp(&b.load))
            .then_with(|| a.vip.cmp(&b.vip))
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

pub async fn nodes(
    client: &reqwest::Client,
    token: &str,
    group_level: u32,
    public_only: bool,
) -> Result<Vec<SakuraNode>> {
    let map = fetch_nodes_map(client, token).await?;
    // 节点状态接口临时失败时不能把所有节点都判成离线，否则用户会看到「没有可用节点」
    let stats: RawNodeStats = match request_json(client, token, Method::GET, "/node/stats", None).await
    {
        Ok(stats) => stats,
        Err(_) => RawNodeStats {
            nodes: map
                .keys()
                .filter_map(|key| key.parse::<u32>().ok())
                .map(|id| RawNodeStat {
                    id,
                    online: 0,
                    uptime: 0,
                    load: 0.0,
                })
                .collect(),
        },
    };
    Ok(merge_nodes(map, stats, group_level, public_only))
}

/* ---------- 隧道 ---------- */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SakuraTunnelLocks {
    pub edit: bool,
    pub delete: bool,
    pub migrate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SakuraTunnel {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub id: u64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub name: String,
    #[serde(
        rename = "type",
        deserialize_with = "crate::projectdetail::null_to_default"
    )]
    pub kind: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub node: u32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub online: bool,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub status: i32,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub status_reason: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub note: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub extra: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub local_ip: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub local_port: u16,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub remote: String,
    /// 以下字段由 DOCL 补充，不来自 SakuraFrp API
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub node_name: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub node_host: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub managed: bool,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    pub locks: SakuraTunnelLocks,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawCreateTunnel {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    id: u64,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    name: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    remote: String,
    important_warning_for_ai: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawDeleteTunnel {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    deleted: Vec<u64>,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    failed: Vec<u64>,
}

fn pick_reusable(tunnels: &[SakuraTunnel], saved_id: Option<u64>) -> Option<SakuraTunnel> {
    let id = saved_id?;
    tunnels
        .iter()
        .find(|tunnel| tunnel.id == id && tunnel.kind == "tcp" && tunnel.status == 0)
        .cloned()
}

pub async fn list_tunnels(
    client: &reqwest::Client,
    token: &str,
    managed_id: Option<u64>,
) -> Result<Vec<SakuraTunnel>> {
    let mut list: Vec<SakuraTunnel> = request_json(client, token, Method::GET, "/tunnels", None).await?;
    let nodes = fetch_nodes_map(client, token).await.unwrap_or_default();
    for tunnel in &mut list {
        tunnel.managed = managed_id == Some(tunnel.id);
        if let Some(node) = nodes.get(&tunnel.node.to_string()) {
            tunnel.node_name = node.name.clone();
            tunnel.node_host = node.host.clone();
        }
    }
    list.sort_by(|a, b| {
        b.managed
            .cmp(&a.managed)
            .then_with(|| b.online.cmp(&a.online))
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(list)
}

async fn create_tunnel(
    client: &reqwest::Client,
    token: &str,
    node_id: u32,
    local_port: u16,
) -> Result<RawCreateTunnel> {
    let form = vec![
        ("name", TUNNEL_NAME.to_string()),
        ("type", "tcp".to_string()),
        ("node", node_id.to_string()),
        ("local_ip", "127.0.0.1".to_string()),
        ("local_port", local_port.to_string()),
        ("note", TUNNEL_NOTE.to_string()),
    ];
    request_json(client, token, Method::POST, "/tunnels", Some(&form)).await
}

pub async fn edit_tunnel(
    client: &reqwest::Client,
    token: &str,
    id: u64,
    local_port: u16,
    note: &str,
) -> Result<()> {
    let form = vec![
        ("id", id.to_string()),
        ("local_ip", "127.0.0.1".to_string()),
        ("local_port", local_port.to_string()),
        ("note", note.to_string()),
    ];
    let _: serde_json::Value =
        request_json(client, token, Method::POST, "/tunnel/edit", Some(&form)).await?;
    Ok(())
}

pub async fn migrate_tunnel(
    client: &reqwest::Client,
    token: &str,
    id: u64,
    node_id: u32,
) -> Result<()> {
    let form = vec![("id", id.to_string()), ("node", node_id.to_string())];
    request_no_content(client, token, "/tunnel/migrate", &form).await
}

/// SakuraFrp 删除接口一次最多接收 10 条隧道 ID，超过时拆成多批。
fn delete_id_batches(ids: &[u64]) -> Vec<String> {
    ids.chunks(10)
        .map(|chunk| {
            chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect()
}

pub async fn delete_tunnels(
    client: &reqwest::Client,
    token: &str,
    ids: &[u64],
) -> Result<(Vec<u64>, Vec<u64>)> {
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    for batch in delete_id_batches(ids) {
        let form = vec![("ids", batch)];
        let result: RawDeleteTunnel =
            request_json(client, token, Method::POST, "/tunnel/delete", Some(&form)).await?;
        deleted.extend(result.deleted);
        failed.extend(result.failed);
    }
    Ok((deleted, failed))
}

pub async fn delete_tunnel(
    client: &reqwest::Client,
    token: &str,
    id: u64,
) -> Result<(Vec<u64>, Vec<u64>)> {
    delete_tunnels(client, token, &[id]).await
}

/// 绑定前校验：隧道必须属于当前账号、类型为 TCP 且未被封禁。
pub async fn validate_bindable(
    client: &reqwest::Client,
    token: &str,
    id: u64,
) -> Result<SakuraTunnel> {
    let tunnels: Vec<SakuraTunnel> = request_json(client, token, Method::GET, "/tunnels", None).await?;
    let tunnel = tunnels
        .into_iter()
        .find(|tunnel| tunnel.id == id)
        .ok_or_else(|| anyhow!("隧道不存在或不属于当前账号"))?;
    if tunnel.kind != "tcp" {
        bail!(
            "只能把 TCP 隧道设为 Minecraft 联机隧道（当前类型：{}）",
            if tunnel.kind.is_empty() {
                "未知"
            } else {
                tunnel.kind.as_str()
            }
        );
    }
    if tunnel.status == 2 {
        bail!("该隧道已被封禁，无法绑定");
    }
    Ok(tunnel)
}

/// 编辑已有隧道：按 API 能力更新本地端口、备注，并在需要时迁移节点。
pub async fn update_tunnel(
    client: &reqwest::Client,
    token: &str,
    id: u64,
    local_port: u16,
    note: &str,
    node_id: Option<u32>,
) -> Result<()> {
    if local_port == 0 {
        bail!("本地端口必须在 1-65535 之间");
    }
    let tunnels: Vec<SakuraTunnel> = request_json(client, token, Method::GET, "/tunnels", None).await?;
    let tunnel = tunnels
        .into_iter()
        .find(|tunnel| tunnel.id == id)
        .ok_or_else(|| anyhow!("隧道不存在或不属于当前账号"))?;
    if tunnel.status == 2 {
        bail!("该隧道已被封禁，无法编辑");
    }
    let next_note = note.trim();
    let next_note = if next_note.is_empty() {
        tunnel.note.as_str()
    } else {
        next_note
    };
    let edit_changed = local_port != tunnel.local_port
        || next_note != tunnel.note
        || tunnel.local_ip != "127.0.0.1";
    if edit_changed && tunnel.locks.edit {
        bail!("该隧道已锁定编辑，请先在 SakuraFrp 管理面板解除锁定");
    }
    if let Some(target_node) = node_id {
        if target_node != tunnel.node {
            if tunnel.locks.migrate {
                bail!("该隧道已锁定迁移节点，请先在 SakuraFrp 管理面板解除锁定");
            }
            migrate_tunnel(client, token, id, target_node)
                .await
                .context("迁移隧道节点失败")?;
        }
    }
    if edit_changed {
        edit_tunnel(client, token, id, local_port, next_note)
            .await
            .context("更新隧道失败")?;
    }
    Ok(())
}

/* ---------- frpc 下载与校验 ---------- */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FrpcInfo {
    pub version: String,
    pub url: String,
    pub hash: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct FrpcMeta {
    version: String,
    hash: String,
    size: u64,
    downloaded_at: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawClientArch {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    url: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    hash: String,
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    size: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawClientCategory {
    #[serde(deserialize_with = "crate::projectdetail::null_to_default")]
    ver: String,
    archs: HashMap<String, RawClientArch>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawClients {
    frpc: Option<RawClientCategory>,
}

fn arch_key() -> &'static str {
    if cfg!(windows) {
        if cfg!(target_arch = "x86_64") {
            "windows_amd64"
        } else if cfg!(target_arch = "x86") {
            "windows_386"
        } else if cfg!(target_arch = "aarch64") {
            "windows_arm64"
        } else {
            "windows_amd64"
        }
    } else if cfg!(target_arch = "x86_64") {
        "linux_amd64"
    } else if cfg!(target_arch = "x86") {
        "linux_386"
    } else if cfg!(target_arch = "aarch64") {
        "linux_arm64"
    } else {
        "linux_amd64"
    }
}

async fn frpc_info(client: &reqwest::Client) -> Result<FrpcInfo> {
    let raw: RawClients =
        request_json(client, "", Method::GET, "/system/clients?download=true", None).await?;
    let category = raw
        .frpc
        .ok_or_else(|| anyhow!("SakuraFrp 接口未返回 frpc 下载信息"))?;
    let arch = category
        .archs
        .get(arch_key())
        .or_else(|| category.archs.get("windows_amd64"))
        .ok_or_else(|| anyhow!("SakuraFrp 未提供当前系统的 frpc 下载地址"))?;
    if arch.url.trim().is_empty() {
        bail!("SakuraFrp 返回的 frpc 下载地址为空");
    }
    Ok(FrpcInfo {
        version: if category.ver.trim().is_empty() {
            FRPC_VERSION_FALLBACK.to_string()
        } else {
            category.ver
        },
        url: arch.url.clone(),
        hash: arch.hash.clone(),
        size: arch.size,
    })
}

async fn download_frpc(
    client: &reqwest::Client,
    url: &str,
    progress: Option<&Arc<ProgressState>>,
) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .context("下载樱花联机组件失败，请检查网络或系统代理")?;
    if !response.status().is_success() {
        bail!("下载樱花联机组件失败：HTTP {}", response.status());
    }
    let total = response.content_length().unwrap_or(0);
    if let Some(progress) = progress {
        progress.set_message("正在下载樱花联机组件…");
        progress.begin_phase(1, total);
    }
    let mut stream = response.bytes_stream();
    let mut bytes: Vec<u8> = Vec::with_capacity(total as usize);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("下载樱花联机组件中断")?;
        if let Some(progress) = progress {
            progress
                .bytes_done
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        bytes.extend_from_slice(&chunk);
    }
    if let Some(progress) = progress {
        progress.files_done.store(1, Ordering::Relaxed);
    }
    Ok(bytes)
}

pub async fn ensure_frpc(
    client: &reqwest::Client,
    progress: Option<&Arc<ProgressState>>,
) -> Result<FrpcInfo> {
    let info = frpc_info(client).await?;
    let dir = sakurafrp_dir();
    std::fs::create_dir_all(&dir).context("创建樱花联机数据目录失败")?;
    let exe = dir.join("frpc.exe");
    let meta_path = dir.join("frpc.json");
    if let Ok(text) = std::fs::read_to_string(&meta_path) {
        if let Ok(meta) = serde_json::from_str::<FrpcMeta>(&text) {
            let meta_matches = meta.version == info.version
                && meta.hash.eq_ignore_ascii_case(&info.hash)
                && meta.size == info.size;
            if meta_matches && exe.is_file() {
                if let Ok(bytes) = std::fs::read(&exe) {
                    let size_ok = info.size == 0 || bytes.len() as u64 == info.size;
                    let hash_ok = info.hash.trim().is_empty()
                        || format!("{:x}", md5::compute(bytes.as_slice()))
                            .eq_ignore_ascii_case(info.hash.trim());
                    if size_ok && hash_ok {
                        return Ok(info);
                    }
                }
            }
        }
    }
    let bytes = download_frpc(client, &info.url, progress).await?;
    if info.size > 0 && bytes.len() as u64 != info.size {
        bail!(
            "樱花联机组件大小校验失败（期望 {} 字节，实际 {} 字节）",
            info.size,
            bytes.len()
        );
    }
    let digest = format!("{:x}", md5::compute(bytes.as_slice()));
    if !info.hash.trim().is_empty() && !digest.eq_ignore_ascii_case(info.hash.trim()) {
        bail!("樱花联机组件校验失败（MD5 不匹配），请重试或检查网络");
    }
    config::write_atomic(&exe, &bytes).context("写入樱花联机组件失败")?;
    let meta = FrpcMeta {
        version: info.version.clone(),
        hash: info.hash.clone(),
        size: info.size,
        downloaded_at: now_secs(),
    };
    let meta_text = serde_json::to_string_pretty(&meta)?;
    config::write_atomic(&meta_path, meta_text.as_bytes())?;
    Ok(info)
}

fn local_frpc_version() -> String {
    std::fs::read_to_string(sakurafrp_dir().join("frpc.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<FrpcMeta>(&text).ok())
        .map(|meta| meta.version)
        .unwrap_or_default()
}

/* ---------- frpc 进程与日志 ---------- */

#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraStatus {
    pub running: bool,
    pub connected: bool,
    pub tunnel_id: Option<u64>,
    pub node_id: Option<u32>,
    pub node_name: String,
    pub local_port: Option<u16>,
    pub public_address: String,
    pub detected_lan_port: Option<u16>,
    pub frpc_version: String,
    pub warning: Option<String>,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SakuraStartResult {
    pub status: SakuraStatus,
    pub tunnel_id: Option<u64>,
}

struct SakuraRuntime {
    child: Child,
    tunnel_id: u64,
    node_id: u32,
    node_name: String,
    local_port: u16,
    public_address: String,
    connected: bool,
    detected_lan_port: Option<u16>,
    frpc_version: String,
    warning: Option<String>,
    notice: Option<String>,
    logs: VecDeque<String>,
}

impl SakuraRuntime {
    fn push_log(&mut self, raw: &str) {
        let line = strip_ansi(raw).trim().to_string();
        if line.is_empty() {
            return;
        }
        if let Some(address) = parse_public_address(&line) {
            self.public_address = address;
            self.connected = true;
        }
        if let Some(port) = parse_detected_port(&line) {
            self.detected_lan_port = Some(port);
            self.warning = None;
        }
        if line.contains("login to server success") || line.contains("start proxy success") {
            self.connected = true;
        }
        if line.contains("连接映射目标") && line.contains("失败") {
            self.warning = Some(
                "还没有发现本地局域网世界：请先在游戏里进入存档 → Esc → 对局域网开放；整合包异常时可切到手动端口。"
                    .to_string(),
            );
        }
        self.logs.push_back(line);
        while self.logs.len() > 120 {
            self.logs.pop_front();
        }
    }

    fn to_status(&self, running: bool) -> SakuraStatus {
        SakuraStatus {
            running,
            connected: self.connected,
            tunnel_id: Some(self.tunnel_id),
            node_id: Some(self.node_id),
            node_name: self.node_name.clone(),
            local_port: Some(self.local_port),
            public_address: self.public_address.clone(),
            detected_lan_port: self.detected_lan_port,
            frpc_version: self.frpc_version.clone(),
            warning: self.warning.clone(),
            notice: self.notice.clone(),
            error: None,
            logs: self.logs.iter().cloned().collect(),
        }
    }
}

type RuntimeSlot = Arc<Mutex<SakuraRuntime>>;

static SLOT: OnceLock<Mutex<Option<RuntimeSlot>>> = OnceLock::new();
/// frpc 退出后的最后一条错误：进程槽位清空后仍要让界面能显示断线原因
static LAST_ERROR: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<RuntimeSlot>> {
    SLOT.get_or_init(|| Mutex::new(None))
}

fn last_error_slot() -> &'static Mutex<Option<String>> {
    LAST_ERROR.get_or_init(|| Mutex::new(None))
}

fn set_last_error(message: Option<String>) {
    if let Ok(mut guard) = last_error_slot().lock() {
        *guard = message;
    }
}

fn last_error() -> Option<String> {
    last_error_slot()
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

fn prepare_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn parse_public_address(line: &str) -> Option<String> {
    let start = line.find("使用 >>")? + "使用 >>".len();
    let rest = &line[start..];
    let end = rest.find("<<")?;
    let address = rest[..end].trim();
    if address.is_empty() {
        None
    } else {
        Some(address.to_string())
    }
}

fn parse_detected_port(line: &str) -> Option<u16> {
    if !(line.contains("发现 Minecraft 局域网游戏")
        || (line.contains("Minecraft") && line.contains("LAN")))
    {
        return None;
    }
    let index = line.rfind(':')?;
    let digits: String = line[index + 1..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse::<u16>().ok().filter(|port| *port > 0)
}

fn spawn_log_reader<R: std::io::Read + Send + 'static>(runtime: RuntimeSlot, reader: R) {
    std::thread::spawn(move || {
        let reader = BufReader::new(reader);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(mut guard) = runtime.lock() {
                guard.push_log(&line);
            }
        }
    });
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x08000000);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

fn spawn_frpc(exe: &Path, dir: &Path, token: &str, tunnel_id: u64) -> Result<Child> {
    let mut command = Command::new(exe);
    command
        .arg("-n")
        .arg("--disable_log_color")
        .env("NATFRP_TOKEN", token)
        .env("NATFRP_TARGET", tunnel_id.to_string())
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    command.spawn().context("启动樱花联机组件失败")
}

fn frpc_failure_message(code: Option<i32>, tail: &[String], prefix: &str) -> String {
    let joined = tail.join(" ");
    if joined.contains("访问密钥无效") || joined.contains("[401]") {
        return "访问密钥无效或已失效，请在 SakuraFrp 管理面板重新复制访问密钥".to_string();
    }
    let code = code
        .map(|value| value.to_string())
        .unwrap_or_else(|| "未知".to_string());
    let detail = if tail.is_empty() {
        String::new()
    } else {
        format!("：{}", tail.join(" | "))
    };
    format!("{prefix}（frpc 退出码 {code}）{detail}")
}

fn computed_public_address(node_host: &str, remote: &str) -> String {
    let host = node_host.trim();
    let remote = remote.trim();
    // 远程端口为空时不要只显示节点域名：等 frpc 日志给出完整地址再展示
    if host.is_empty() || remote.is_empty() {
        return String::new();
    }
    if remote.contains(':') {
        remote.to_string()
    } else {
        format!("{host}:{remote}")
    }
}

/// 只清掉仍然指向这个运行态的槽位，避免并发轮询误清刚启动的新实例
fn clear_runtime_if_same(runtime: &RuntimeSlot) {
    let mut guard = slot().lock().unwrap();
    if let Some(current) = guard.as_ref() {
        if Arc::ptr_eq(current, runtime) {
            *guard = None;
        }
    }
}

fn stop_runtime_inner() {
    let runtime = { slot().lock().unwrap().take() };
    if let Some(runtime) = runtime {
        if let Ok(mut guard) = runtime.lock() {
            let _ = guard.child.kill();
            let _ = guard.child.wait();
        }
    }
}

pub fn stop() -> SakuraStatus {
    stop_runtime_inner();
    set_last_error(None);
    let mut status = SakuraStatus::default();
    status.frpc_version = local_frpc_version();
    status
}

pub fn shutdown_blocking() {
    stop_runtime_inner();
}

pub fn status() -> SakuraStatus {
    let runtime = { slot().lock().unwrap().clone() };
    let Some(runtime) = runtime else {
        let mut status = SakuraStatus::default();
        status.frpc_version = local_frpc_version();
        status.error = last_error();
        return status;
    };
    let mut guard = match runtime.lock() {
        Ok(guard) => guard,
        Err(_) => return SakuraStatus::default(),
    };
    if let Ok(Some(exit)) = guard.child.try_wait() {
        let mut status = guard.to_status(false);
        let tail: Vec<String> = guard
            .logs
            .iter()
            .rev()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let message = frpc_failure_message(exit.code(), &tail, "樱花联机已断开");
        status.error = Some(message.clone());
        set_last_error(Some(message));
        drop(guard);
        clear_runtime_if_same(&runtime);
        return status;
    }
    guard.to_status(true)
}

pub async fn start(
    client: &reqwest::Client,
    token: &str,
    saved_tunnel_id: Option<u64>,
    node_id: Option<u32>,
    local_port: Option<u16>,
    public_server: bool,
    progress: Option<Arc<ProgressState>>,
) -> Result<SakuraStartResult> {
    let _guard = prepare_lock().lock().await;
    set_last_error(None);
    let token = token.trim();
    if token.is_empty() {
        bail!("请先填写 SakuraFrp 访问密钥");
    }
    let local_port = local_port.unwrap_or(25565);
    if local_port == 0 {
        bail!("本地端口必须在 1-65535 之间");
    }

    let account = account(client, token).await?;
    if let Some(ban) = &account.ban {
        let title = if ban.title.trim().is_empty() {
            "账号已被冻结"
        } else {
            ban.title.trim()
        };
        let reason = if ban.reason.trim().is_empty() {
            String::new()
        } else {
            format!("（{}）", ban.reason.trim())
        };
        bail!("{title}{reason}");
    }

    let available = nodes(client, token, account.group.level, public_server).await?;
    if available.is_empty() {
        if public_server {
            bail!("没有可用的公开游戏专用节点，请关闭「公开服务器」后重试");
        }
        bail!("没有可用节点：请检查账号等级、实名状态，或刷新节点列表后重试");
    }
    let node = match node_id {
        Some(id) => available
            .iter()
            .find(|node| node.id == id)
            .cloned()
            .ok_or_else(|| {
                if public_server {
                    anyhow!(
                        "公开游戏服务器只能使用「多线」或带公开游戏标记的专用节点，请重新选择节点"
                    )
                } else {
                    anyhow!("所选节点不可用，请刷新节点列表后重新选择")
                }
            })?,
        None => available[0].clone(),
    };

    stop_runtime_inner();

    let frpc = ensure_frpc(client, progress.as_ref()).await?;
    if let Some(progress) = progress.as_ref() {
        progress.set_message("正在启动樱花联机…");
    }

    let mut saved_id = saved_tunnel_id;
    let mut created_new = false;
    let mut notice: Option<String> = None;
    let mut remote = String::new();
    let mut active_tunnel: Option<SakuraTunnel> = None;
    let existing: Vec<SakuraTunnel> =
        request_json(client, token, Method::GET, "/tunnels", None).await?;

    if let Some(tunnel) = pick_reusable(&existing, saved_id) {
        if tunnel.online {
            notice = Some(format!(
                "隧道 #{} 当前显示在线，可能正在其他设备或官方启动器运行；如启动失败请先关闭那边的 frpc。",
                tunnel.id
            ));
        }
        if tunnel.node != node.id {
            migrate_tunnel(client, token, tunnel.id, node.id)
                .await
                .context("迁移隧道节点失败，请确认隧道未被锁定")?;
        }
        let note = if tunnel.note.trim().is_empty() {
            TUNNEL_NOTE.to_string()
        } else {
            tunnel.note.clone()
        };
        if tunnel.local_port != local_port || tunnel.local_ip != "127.0.0.1" {
            edit_tunnel(client, token, tunnel.id, local_port, &note)
                .await
                .context("更新隧道本地端口失败")?;
        }
        remote = tunnel.remote.clone();
        active_tunnel = Some(SakuraTunnel {
            node: node.id,
            local_port,
            local_ip: "127.0.0.1".to_string(),
            ..tunnel
        });
    } else {
        let quota = account.tunnels as usize;
        if quota > 0 && existing.len() >= quota {
            bail!(
                "隧道数量已达上限（{}/{}）。请先在 SakuraFrp 管理面板删除不需要的隧道，或升级账号后再试。",
                existing.len(),
                quota
            );
        }
        saved_id = None;
        let created = create_tunnel(client, token, node.id, local_port)
            .await
            .context("创建隧道失败")?;
        if let Some(warning) = created
            .important_warning_for_ai
            .filter(|text| !text.trim().is_empty())
        {
            notice = Some(warning);
        }
        remote = created.remote.clone();
        saved_id = Some(created.id);
        created_new = true;
        active_tunnel = Some(SakuraTunnel {
            id: created.id,
            name: if created.name.trim().is_empty() {
                TUNNEL_NAME.to_string()
            } else {
                created.name
            },
            kind: "tcp".to_string(),
            node: node.id,
            online: false,
            status: 0,
            status_reason: String::new(),
            note: TUNNEL_NOTE.to_string(),
            extra: String::new(),
            local_ip: "127.0.0.1".to_string(),
            local_port,
            remote: created.remote,
            node_name: node.name.clone(),
            node_host: node.host.clone(),
            managed: true,
            locks: SakuraTunnelLocks::default(),
        });
    }

    let tunnel = active_tunnel.ok_or_else(|| anyhow!("未能准备樱花联机隧道"))?;
    let tunnel_id = tunnel.id;
    let dir = sakurafrp_dir();
    let exe = dir.join("frpc.exe");
    if !exe.is_file() {
        bail!("樱花联机组件缺失，请重试");
    }
    let mut child = match spawn_frpc(&exe, &dir, token, tunnel_id) {
        Ok(child) => child,
        Err(error) => {
            if created_new {
                let _ = delete_tunnel(client, token, tunnel_id).await;
            }
            return Err(error);
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let initial_address = computed_public_address(&node.host, &remote);
    let runtime: RuntimeSlot = Arc::new(Mutex::new(SakuraRuntime {
        child,
        tunnel_id,
        node_id: node.id,
        node_name: node.name.clone(),
        local_port,
        public_address: initial_address,
        connected: false,
        detected_lan_port: None,
        frpc_version: frpc.version.clone(),
        warning: None,
        notice,
        logs: VecDeque::new(),
    }));
    if let Some(stdout) = stdout {
        spawn_log_reader(runtime.clone(), stdout);
    }
    if let Some(stderr) = stderr {
        spawn_log_reader(runtime.clone(), stderr);
    }
    *slot().lock().unwrap() = Some(runtime.clone());

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let exited = {
            let mut guard = runtime.lock().unwrap();
            match guard.child.try_wait() {
                Ok(Some(exit)) => Some(exit),
                _ => {
                    if guard.connected {
                        break;
                    }
                    None
                }
            }
        };
        if let Some(exit) = exited {
            // 给日志读取线程一点时间把 frpc 的错误输出收进缓冲
            tokio::time::sleep(Duration::from_millis(150)).await;
            let tail: Vec<String> = {
                let guard = runtime.lock().unwrap();
                guard
                    .logs
                    .iter()
                    .rev()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect()
            };
            clear_runtime_if_same(&runtime);
            if created_new {
                let _ = delete_tunnel(client, token, tunnel_id).await;
            }
            bail!(
                "{}",
                frpc_failure_message(exit.code(), &tail, "樱花联机启动失败")
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    Ok(SakuraStartResult {
        status: status(),
        tunnel_id: Some(tunnel_id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_account_json() -> &'static str {
        r#"{
            "id": 10,
            "name": "DemoUser",
            "avatar": "https://example.com/a.png",
            "token": "wdnmdtoken666666",
            "speed": "10 Mbps",
            "tunnels": 10,
            "realname": 1,
            "group": { "name": "VIP", "level": 2, "expires": 123456 },
            "traffic": [1024, 2048],
            "sign": { "config": [1, 2], "signed": true, "last": "2023-01-01", "days": 3, "traffic": 12.5 }
        }"#
    }

    #[test]
    fn parses_account_and_never_exposes_token() {
        let raw: RawUserInfo = serde_json::from_str(sample_account_json()).unwrap();
        let account = convert_account(raw);
        assert_eq!(account.id, 10);
        assert_eq!(account.name, "DemoUser");
        assert_eq!(account.group.level, 2);
        assert_eq!(account.traffic_today, 1024);
        assert_eq!(account.traffic_left, 2048);
        assert!(account.sign.signed);
        assert!(account.ban.is_none());
        let serialized = serde_json::to_string(&account).unwrap();
        assert!(!serialized.contains("wdnmdtoken666666"));
        assert!(!serialized.contains("token"));
    }

    #[test]
    fn parses_banned_account() {
        let raw: RawUserInfo = serde_json::from_str(
            r#"{ "id": 11, "name": "Bad", "avatar": "", "ban": { "title": "该账户已被冻结", "reason": "违规", "expires": 0 } }"#,
        )
        .unwrap();
        let account = convert_account(raw);
        let ban = account.ban.expect("缺少冻结信息");
        assert_eq!(ban.title, "该账户已被冻结");
        assert_eq!(ban.reason, "违规");
    }

    #[test]
    fn merges_and_filters_nodes() {
        let mut map = BTreeMap::new();
        let node = |name: &str, vip: u32, flag: u32| RawNode {
            name: name.to_string(),
            host: format!("{name}.example.com"),
            description: String::new(),
            vip,
            flag,
        };
        // 0b100 允许创建；0b1000 内地；0b100_0000 私有；0b1000_0000_0000 公开游戏
        map.insert("1".into(), node("普通", 0, (1 << 2) | (1 << 3)));
        map.insert("2".into(), node("私有", 0, (1 << 2) | (1 << 6)));
        map.insert("3".into(), node("不可创建", 0, 1 << 3));
        map.insert("4".into(), node("离线", 0, (1 << 2) | (1 << 3)));
        map.insert("5".into(), node("高等级", 5, (1 << 2) | (1 << 3)));
        map.insert("6".into(), node("多线", 0, (1 << 2) | (1 << 3) | (1 << 11)));
        let stats = RawNodeStats {
            nodes: vec![
                RawNodeStat { id: 1, online: 0, uptime: 10, load: 30.0 },
                RawNodeStat { id: 2, online: 0, uptime: 10, load: 1.0 },
                RawNodeStat { id: 3, online: 0, uptime: 10, load: 1.0 },
                RawNodeStat { id: 4, online: -1, uptime: 0, load: 0.0 },
                RawNodeStat { id: 5, online: 0, uptime: 10, load: 1.0 },
                RawNodeStat { id: 6, online: 0, uptime: 10, load: 5.0 },
            ],
        };
        let list = merge_nodes(map.clone(), stats, 1, false);
        let ids: Vec<u32> = list.iter().map(|node| node.id).collect();
        assert_eq!(ids, vec![6, 1]);

        let public = merge_nodes(map, RawNodeStats::default(), 1, true);
        assert_eq!(public.len(), 0, "缺少 stats 时按离线处理");

        let stats = RawNodeStats {
            nodes: vec![RawNodeStat { id: 6, online: 0, uptime: 10, load: 5.0 }],
        };
        let public = merge_nodes(
            BTreeMap::from([(
                "6".into(),
                RawNode {
                    name: "多线".into(),
                    host: "multi.example.com".into(),
                    description: String::new(),
                    vip: 0,
                    flag: (1 << 2) | (1 << 11),
                },
            )]),
            stats,
            0,
            true,
        );
        assert_eq!(public.len(), 1);
        assert!(public[0].allow_public_game);

        // 名称含「多线」但 flag 未置位也算公开游戏节点；「三线」不算
        let name_only = merge_nodes(
            BTreeMap::from([
                (
                    "7".into(),
                    RawNode {
                        name: "多线-测试".into(),
                        host: "multi2.example.com".into(),
                        description: String::new(),
                        vip: 0,
                        flag: 1 << 2,
                    },
                ),
                (
                    "8".into(),
                    RawNode {
                        name: "三线-测试".into(),
                        host: "tri.example.com".into(),
                        description: String::new(),
                        vip: 0,
                        flag: 1 << 2,
                    },
                ),
            ]),
            RawNodeStats {
                nodes: vec![
                    RawNodeStat { id: 7, online: 0, uptime: 1, load: 1.0 },
                    RawNodeStat { id: 8, online: 0, uptime: 1, load: 1.0 },
                ],
            },
            0,
            true,
        );
        assert_eq!(name_only.len(), 1);
        assert_eq!(name_only[0].id, 7);
    }

    #[test]
    fn picks_only_reusable_tcp_tunnel() {
        let tunnels = vec![
            SakuraTunnel {
                id: 1,
                kind: "tcp".into(),
                status: 0,
                ..Default::default()
            },
            SakuraTunnel {
                id: 2,
                kind: "http".into(),
                status: 0,
                ..Default::default()
            },
            SakuraTunnel {
                id: 3,
                kind: "tcp".into(),
                status: 2,
                ..Default::default()
            },
        ];
        assert_eq!(pick_reusable(&tunnels, Some(1)).map(|t| t.id), Some(1));
        assert!(pick_reusable(&tunnels, Some(2)).is_none());
        assert!(pick_reusable(&tunnels, Some(3)).is_none());
        assert!(pick_reusable(&tunnels, None).is_none());
    }

    #[test]
    fn parses_frpc_logs() {
        let mut runtime = SakuraRuntime {
            child: Command::new("cmd").arg("/C").arg("exit 0").spawn().unwrap(),
            tunnel_id: 1,
            node_id: 1,
            node_name: "n".into(),
            local_port: 25565,
            public_address: String::new(),
            connected: false,
            detected_lan_port: None,
            frpc_version: String::new(),
            warning: None,
            notice: None,
            logs: VecDeque::new(),
        };
        runtime.push_log("2026-12-29 使用 >>frp-abc.example.com:12345<< 来连接到你的隧道");
        assert_eq!(runtime.public_address, "frp-abc.example.com:12345");
        assert!(runtime.connected);
        runtime.push_log("发现 Minecraft 局域网游戏, 本地 IP/端口 已经设置为: 127.0.0.1:61259");
        assert_eq!(runtime.detected_lan_port, Some(61259));
        runtime.push_log("连接映射目标 [127.0.0.1:25565] 失败, 请检查本地服务是否可访问");
        assert!(runtime.warning.is_some());
        runtime.push_log("发现 Minecraft 局域网游戏, 本地 IP/端口 已经设置为: 127.0.0.1:61259");
        assert!(runtime.warning.is_none());
        let _ = runtime.child.wait();
    }

    #[test]
    fn maps_api_errors_to_chinese() {
        assert!(api_error(401, "x").to_string().contains("访问密钥无效"));
        assert!(api_error(403, "no").to_string().contains("没有权限"));
        assert!(api_error(429, "").to_string().contains("频繁"));
        assert!(api_error(500, "boom").to_string().contains("boom"));
        assert!(frpc_failure_message(Some(0), &["[401] 访问密钥无效".to_string()], "启动失败")
            .contains("访问密钥无效"));
        assert!(frpc_failure_message(Some(1), &["boom".to_string()], "已断开").contains("退出码 1"));
        assert!(frpc_failure_message(Some(1), &["boom".to_string()], "已断开").contains("已断开"));
    }

    #[test]
    fn batches_delete_ids_by_ten() {
        let ids: Vec<u64> = (1..=23).collect();
        let batches = delete_id_batches(&ids);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0], "1,2,3,4,5,6,7,8,9,10");
        assert_eq!(batches[1], "11,12,13,14,15,16,17,18,19,20");
        assert_eq!(batches[2], "21,22,23");
        assert!(delete_id_batches(&[]).is_empty());
    }

    #[test]
    fn computes_public_address_fallback() {
        assert_eq!(
            computed_public_address("node.example.com", "12345"),
            "node.example.com:12345"
        );
        assert_eq!(computed_public_address("node.example.com", ""), "");
        assert_eq!(computed_public_address("", "12345"), "");
    }

    #[test]
    fn strips_ansi_and_keeps_arch_key() {
        assert_eq!(strip_ansi("\u{1b}[32mhello\u{1b}[0m"), "hello");
        assert!(!arch_key().is_empty());
    }
}
