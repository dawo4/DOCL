use anyhow::{anyhow, bail, Context, Result};
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

#[derive(Clone, Debug)]
pub struct FileTask {
    pub url: String,
    /// 清单里附带的备用下载地址（例如 Modrinth `.mrpack` 的 `downloads` 数组）：
    /// 主地址失效时按顺序接着试，不再只依赖主地址和镜像
    pub alternates: Vec<String>,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: u64,
    pub label: String,
}

#[derive(Debug)]
pub struct ProgressState {
    pub stage: String,
    /// 所属任务 ID，前端据此把进度分派到任务列表里的对应条目
    pub job: String,
    message: Mutex<String>,
    /// 依次经过的安装阶段，供下载面板显示成步骤列表
    steps: Mutex<Vec<ProgressStep>>,
    pub files_done: AtomicU64,
    pub files_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub cancel: AtomicBool,
    /// 用户暂停：下载循环会在分块之间停下，保留断点
    pub paused: AtomicBool,
    pub active: AtomicBool,
    /// 是否已有刷新联动的任务，避免重复起多个
    ticking: AtomicBool,
    /// 总进度高水位（百分比 × 100）。步骤列表会裁剪旧条目，用它保证进度不倒退
    overall_high: AtomicU64,
    /// 当前阶段的计时基准，进入新阶段会重置
    started: Mutex<Instant>,
    /// 速度采样窗口：(采样时刻, 累计字节)。由 ticker 每 180ms 推一次，
    /// 用它算瞬时速度，避免前端拿「累计字节 / 累计耗时」把长任务的读数拖住
    samples: Mutex<VecDeque<(Instant, u64)>>,
    /// 分段下载的各连接明细；空表示单连接或非分段任务
    segments: Mutex<Vec<SegmentTrack>>,
    /// 目标磁盘可用空间（字节），0 表示未知
    disk_free: AtomicU64,
}

/// 单个分段的运行状态：区间固定，已下载字节与速度采样实时更新
#[derive(Debug)]
struct SegmentTrack {
    index: u32,
    start: u64,
    /// 结束字节（含）
    end: u64,
    done: u64,
    samples: VecDeque<(Instant, u64)>,
}

/// 面板最多展示的步骤数量，避免加载器日志刷屏
const MAX_STEPS: usize = 8;
/// 速度窗口保留的样本数：30 × 180ms ≈ 5.4 秒
const SPEED_SAMPLES: usize = 30;

#[derive(Clone, Debug, Serialize)]
pub struct ProgressStep {
    pub label: String,
    pub done: bool,
    /// 该步骤的完成度（0-100）。历史步骤固定 100，当前步骤取整体进度，
    /// 供下载面板像 PCL 那样逐行显示百分比。
    pub percent: f64,
}

#[derive(Clone, Serialize)]
pub struct ProgressSnapshot {
    pub job: String,
    pub stage: String,
    pub message: String,
    pub steps: Vec<ProgressStep>,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub elapsed_ms: u64,
    /// 由后端窗口采样算出的瞬时速度（字节/秒），比前端的累计平均更跟手
    pub bytes_per_sec: f64,
    /// 整个任务的总进度（0-100）：跨阶段累加，不会每进入一步就归零
    pub overall: f64,
    pub active: bool,
    pub paused: bool,
    /// 分段下载的各连接明细；单连接或非分段任务为空
    pub segments: Vec<SegmentProgress>,
    /// 目标磁盘可用空间（字节），0 表示未知
    pub disk_free: u64,
    /// 当前全局下载限速（字节/秒），0 表示不限速
    pub speed_limit: u64,
}

/// 单个分段的进度快照，供「连接详情」逐行展示区间与实时速度
#[derive(Clone, Debug, Serialize)]
pub struct SegmentProgress {
    pub index: u32,
    pub start: u64,
    /// 结束字节（含）
    pub end: u64,
    /// 该分段已写入的字节数（含续传前已有的部分）
    pub done: u64,
    /// 该分段窗口采样算出的瞬时速度（字节/秒）
    pub speed: f64,
}

impl ProgressState {
    pub fn new(stage: &str) -> Arc<Self> {
        Self::with_job(stage, "")
    }

    pub fn with_job(stage: &str, job: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            stage: stage.to_string(),
            job: job.into(),
            message: Mutex::new(String::new()),
            steps: Mutex::new(Vec::new()),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            active: AtomicBool::new(true),
            ticking: AtomicBool::new(false),
            overall_high: AtomicU64::new(0),
            started: Mutex::new(Instant::now()),
            samples: Mutex::new(VecDeque::new()),
            segments: Mutex::new(Vec::new()),
            disk_free: AtomicU64::new(0),
        })
    }

    /// 进入新的下载阶段：重置本阶段计数与计时基准。
    /// 不能只覆盖 total 而不清 done，否则第二阶段会出现「已下载 885MB / 总量 9MB」，
    /// 百分比直接算成 100%、剩余文件变 0，看起来像卡死。
    pub fn begin_phase(&self, files_total: u64, bytes_total: u64) {
        self.files_done.store(0, Ordering::Relaxed);
        self.bytes_done.store(0, Ordering::Relaxed);
        self.files_total.store(files_total, Ordering::Relaxed);
        self.bytes_total.store(bytes_total, Ordering::Relaxed);
        if let Ok(mut started) = self.started.lock() {
            *started = Instant::now();
        }
        // 换阶段后旧的字节计数不再可比，速度窗口必须一起清空
        if let Ok(mut samples) = self.samples.lock() {
            samples.clear();
        }
        // 新阶段不再沿用上一阶段的分段明细（例如分块失败回退单连接）
        self.clear_segments();
    }

    /// 记录目标磁盘可用空间，供「连接详情」展示；拿不到时传 0
    pub fn set_disk_free(&self, bytes: u64) {
        self.disk_free.store(bytes, Ordering::Relaxed);
    }

    /// 初始化分段下载的连接明细：(序号, 起始字节, 结束字节（含）, 已完成字节)
    pub fn begin_segments(&self, list: &[(u32, u64, u64, u64)]) {
        if let Ok(mut segments) = self.segments.lock() {
            segments.clear();
            segments.extend(list.iter().map(|&(index, start, end, done)| SegmentTrack {
                index,
                start,
                end,
                done,
                samples: VecDeque::new(),
            }));
        }
    }

    /// 更新某个分段已下载的字节数；该分段不存在时忽略
    pub fn set_segment_done(&self, index: u32, done: u64) {
        if let Ok(mut segments) = self.segments.lock() {
            if let Some(segment) = segments.iter_mut().find(|item| item.index == index) {
                segment.done = done;
            }
        }
    }

    /// 清空分段明细：回退单连接或任务结束时调用
    pub fn clear_segments(&self) {
        if let Ok(mut segments) = self.segments.lock() {
            segments.clear();
        }
    }

    /// 记录一次速度采样；暂停时不推，恢复后窗口会自然用新样本重建
    fn push_sample(&self) {
        if self.is_paused() {
            return;
        }
        let bytes = self.bytes_done.load(Ordering::Relaxed);
        if let Ok(mut samples) = self.samples.lock() {
            samples.push_back((Instant::now(), bytes));
            while samples.len() > SPEED_SAMPLES {
                samples.pop_front();
            }
        }
    }

    pub fn set_message(&self, msg: impl Into<String>) {
        let msg = msg.into();
        if msg.trim().is_empty() {
            return;
        }
        if let Ok(mut steps) = self.steps.lock() {
            let repeated = steps
                .last()
                .map(|step| step.label == msg)
                .unwrap_or(false);
            if !repeated {
                if let Some(last) = steps.last_mut() {
                    last.done = true;
                    last.percent = 100.0;
                }
                steps.push(ProgressStep {
                    label: msg.clone(),
                    done: false,
                    percent: 0.0,
                });
                if steps.len() > MAX_STEPS {
                    steps.remove(0);
                }
            }
        }
        if let Ok(mut guard) = self.message.lock() {
            *guard = msg;
        }
    }

    /// 只更新当前阶段的细节（安装器实时输出），不新增步骤。
    pub fn set_detail(&self, msg: impl Into<String>) {
        let msg = msg.into();
        if msg.trim().is_empty() {
            return;
        }
        if let Ok(mut steps) = self.steps.lock() {
            if let Some(last) = steps.last_mut() {
                if !last.done {
                    last.label = msg.clone();
                }
            }
        }
        if let Ok(mut guard) = self.message.lock() {
            *guard = msg;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
        // 暂停期间不采样：不清窗口的话，恢复后第一个区间横跨整段暂停，
        // 速度会被算成「停了很久只走了几字节」，读数要好几轮才回正
        if let Ok(mut samples) = self.samples.lock() {
            samples.clear();
        }
        if let Ok(mut segments) = self.segments.lock() {
            for segment in segments.iter_mut() {
                segment.samples.clear();
            }
        }
    }

    /// 暂停期间原地等待；取消优先，避免暂停中的任务无法再取消
    pub async fn wait_if_paused(&self) {
        while self.is_paused() {
            if self.is_cancelled() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let active = self.active.load(Ordering::Relaxed);
        let files_done = self.files_done.load(Ordering::Relaxed);
        let files_total = self.files_total.load(Ordering::Relaxed);
        let bytes_done = self.bytes_done.load(Ordering::Relaxed);
        let bytes_total = self.bytes_total.load(Ordering::Relaxed);
        let percent = if bytes_total > 0 {
            (bytes_done as f64 / bytes_total as f64 * 100.0).min(100.0)
        } else if files_total > 0 {
            (files_done as f64 / files_total as f64 * 100.0).min(100.0)
        } else {
            0.0
        };
        let mut steps = self
            .steps
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default();
        // 当前步骤带上整体进度，面板就能逐行显示「49% 下载整合包文件」
        if active {
            if let Some(current) = steps.iter_mut().rev().find(|step| !step.done) {
                current.percent = percent;
            }
        }
        // 任务结束后最后一步也视为完成
        if !active {
            if let Some(last) = steps.last_mut() {
                last.done = true;
                last.percent = 100.0;
            }
        }
        // 总进度：每完成一步走掉剩余距离的 20%，所以跨阶段连续、单调，
        // 不会出现「加载器装完显示 100%，接着下载整合包又回到 0%」。
        // 系数不能太大：原来每步吃 45%，而「准备安装 / 获取版本信息」这类步骤
        // 都是秒完成的，几步之后读数就冲到 90% 以上，和真实工作量完全脱钩。
        // 步骤最多 MAX_STEPS 条，所以运行中读数最多推到 80% 出头，
        // 剩下那截由前端按「任务已完成」补到 100%。
        let overall = if steps.is_empty() {
            0.0
        } else {
            let done = steps.iter().filter(|step| step.done).count() as f64;
            let current = steps
                .iter()
                .rev()
                .find(|step| !step.done)
                .map(|step| (step.percent / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let value = 100.0 * (1.0 - 0.8_f64.powf(done + current));
            // 步骤列表会裁剪旧条目，用高水位兜住，避免读数倒退
            let key = (value * 100.0) as u64;
            let high = self.overall_high.fetch_max(key, Ordering::Relaxed).max(key);
            high as f64 / 100.0
        };
        let paused = self.is_paused();
        // 分段速度与总速度共用同一套采样窗口：每轮快照推一个样本，
        // 暂停期间不采样，恢复时已在 resume() 里清空窗口
        let segments = self
            .segments
            .lock()
            .map(|mut list| {
                let now = Instant::now();
                list.iter_mut()
                    .map(|segment| {
                        if !paused {
                            segment.samples.push_back((now, segment.done));
                            while segment.samples.len() > SPEED_SAMPLES {
                                segment.samples.pop_front();
                            }
                        }
                        SegmentProgress {
                            index: segment.index,
                            start: segment.start,
                            end: segment.end,
                            done: segment.done,
                            speed: if paused {
                                0.0
                            } else {
                                windowed_speed(&segment.samples)
                            },
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        ProgressSnapshot {
            job: self.job.clone(),
            stage: self.stage.clone(),
            message: self
                .message
                .lock()
                .map(|m| m.clone())
                .unwrap_or_default(),
            steps,
            files_done,
            files_total,
            bytes_done,
            bytes_total,
            elapsed_ms: self
                .started
                .lock()
                .map(|started| started.elapsed().as_millis() as u64)
                .unwrap_or(0),
            bytes_per_sec: if paused {
                0.0
            } else {
                self.samples
                    .lock()
                    .map(|samples| windowed_speed(&samples))
                    .unwrap_or(0.0)
            },
            overall,
            active,
            paused,
            segments,
            disk_free: self.disk_free.load(Ordering::Relaxed),
            speed_limit: SPEED_LIMIT.load(Ordering::Relaxed),
        }
    }
}

/// 由采样窗口算瞬时速度（字节/秒）：相邻样本求速度，越新的间隔权重越大。
/// 用加权而不是「累计字节 / 累计耗时」，长任务的读数不会越跑越迟钝。
fn windowed_speed(samples: &VecDeque<(Instant, u64)>) -> f64 {
    if samples.len() < 2 {
        return 0.0;
    }
    let mut weighted = 0.0;
    let mut weights = 0.0;
    let mut prev = samples.front().copied().unwrap();
    for (index, entry) in samples.iter().enumerate().skip(1) {
        let dt = entry.0.saturating_duration_since(prev.0).as_secs_f64();
        if dt > 0.0 {
            let weight = index as f64;
            weighted += entry.1.saturating_sub(prev.1) as f64 / dt * weight;
            weights += weight;
        }
        prev = *entry;
    }
    if weights > 0.0 {
        weighted / weights
    } else {
        0.0
    }
}

/// 汇总一个文件的所有候选地址：先放清单自带的多个下载地址（主地址 + 备用），
/// 再补每个地址对应的镜像，去重并保持顺序。这样某个 CDN 失效（如 forgecdn 403）
/// 时还能自动落到同一清单里的其他源，而不是只认主地址和镜像。
fn task_candidates(task: &FileTask, use_mirror: bool) -> Vec<String> {
    let raw: Vec<&str> = std::iter::once(task.url.as_str())
        .chain(task.alternates.iter().map(String::as_str))
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .collect();
    let mut out: Vec<String> = Vec::new();
    let push = |url: &str, out: &mut Vec<String>| {
        if !out.iter().any(|item| item == url) {
            out.push(url.to_string());
        }
    };
    // 主地址若是镜像优先（如 Modrinth CDN），保留它自己的候选顺序
    let primary = crate::sources::candidates(task.url.as_str(), use_mirror);
    let mirror_first = primary
        .first()
        .map(|first| first != &task.url)
        .unwrap_or(false);
    if mirror_first {
        for url in &raw {
            for candidate in crate::sources::candidates(url, use_mirror) {
                push(&candidate, &mut out);
            }
        }
        return out;
    }
    for url in &raw {
        push(url, &mut out);
    }
    for url in &raw {
        for candidate in crate::sources::candidates(url, use_mirror) {
            push(&candidate, &mut out);
        }
    }
    out
}

/// 是否命中镜像地址（不在清单原始地址里）。只用于统计镜像失败次数。
fn is_mirror_candidate(task: &FileTask, url: &str) -> bool {
    url != task.url && !task.alternates.iter().any(|alt| alt == url)
}

pub fn emit_now(app: &AppHandle, progress: &Arc<ProgressState>) {
    let _ = app.emit("install-progress", progress.snapshot());
}

fn start_ticker(app: AppHandle, progress: Arc<ProgressState>) {
    // 已经在刷新就不重复起任务；任务结束后由本轮循环复位
    if progress.ticking.swap(true, Ordering::Relaxed) {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(180)).await;
            // 采样与派发同频：每 180ms 记一次累计字节，速度窗口才有连续的样本
            progress.push_sample();
            let _ = app.emit("install-progress", progress.snapshot());
            if !progress.active.load(Ordering::Relaxed) {
                break;
            }
        }
        progress.ticking.store(false, Ordering::Relaxed);
    });
}

/// 进入一个没有逐文件进度的阶段：更新文案、保持界面刷新。
pub fn begin_stage(app: &AppHandle, progress: &Arc<ProgressState>, message: impl Into<String>) {
    progress.set_message(message);
    progress.active.store(true, Ordering::Relaxed);
    start_ticker(app.clone(), progress.clone());
    emit_now(app, progress);
}

/// BBSMC 文件 CDN 当前不可达时的友好提示：官网 / API 正常，只是文件节点故障或维护。
pub(crate) fn bbsmc_cdn_hint(url: &str) -> &'static str {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase));
    match host.as_deref() {
        Some("cdn.bbsmc.net") => {
            "BBSMC 文件 CDN 当前无法连接，可能正在维护或节点故障，请稍后重试，或打开 BBSMC 项目页查看是否有网盘备用链接"
        }
        _ => "",
    }
}

pub async fn get_bytes(
    client: &reqwest::Client,
    url: &str,
    use_mirror: bool,
) -> Result<Vec<u8>> {
    let mut last_err: Option<anyhow::Error> = None;
    // 候选顺序由分来源偏好决定：元数据/文件/Modrinth/CurseForge 各自可选官方或镜像优先
    let candidates = crate::sources::candidates(url, use_mirror);
    // 单文件请求必须有总超时：connect_timeout 只管握手，
    // 响应体挂起（官方源被墙断流）会无限等待，表现为「卡在某一步」
    for (idx, candidate) in candidates.iter().enumerate() {
        for attempt in 0..2 {
            let request = client
                .get(candidate)
                .timeout(Duration::from_secs(45));
            match request.send().await {
                Ok(resp) if resp.status().is_success() => {
                    match resp.bytes().await {
                        Ok(bytes) => return Ok(bytes.to_vec()),
                        Err(err) => last_err = Some(err.into()),
                    }
                }
                Ok(resp) => last_err = Some(anyhow!("HTTP {}：{candidate}", resp.status())),
                Err(err) => last_err = Some(err.into()),
            }
            // 首次失败稍等再重试
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }
        // 还有下一个候选时才等待，避免末尾白等
        if idx + 1 < candidates.len() {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("网络请求失败：{url}")))
}

pub async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    use_mirror: bool,
) -> Result<T> {
    let bytes = get_bytes(client, url, use_mirror).await?;
    serde_json::from_slice(&bytes).context("解析 JSON 失败")
}

/// 等待取消标志被置位，供 select 分支使用
async fn wait_cancel(progress: &Arc<ProgressState>) {
    while !progress.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

/// 取消标志存在时才等待，否则永不返回（select 分支保持静默）。
async fn wait_cancel_opt(progress: Option<&Arc<ProgressState>>) {
    match progress {
        Some(progress) => wait_cancel(progress).await,
        None => std::future::pending::<()>().await,
    }
}

/// 竞速用的单次请求：不重试、不走候选列表，避免与竞速层叠加放大请求量。
async fn get_bytes_once(client: &reqwest::Client, url: String) -> Result<Vec<u8>> {
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .with_context(|| format!("请求失败：{url}"))?;
    if !resp.status().is_success() {
        bail!("HTTP {}：{url}", resp.status());
    }
    Ok(resp
        .bytes()
        .await
        .with_context(|| format!("读取响应失败：{url}"))?
        .to_vec())
}

/// 竞速请求：先发一路，超过 `spawn_delay_ms` 没回再补下一路（轮流走镜像/官方），
/// 谁先成功用谁。只用于版本清单、资源索引这类关键小请求；大文件竞速会成倍浪费带宽。
/// 补位间隔要按体积给：小 JSON 250ms，几 MB 的索引应放宽，否则正常网络也会补位。
pub async fn get_bytes_race(
    client: &reqwest::Client,
    url: &str,
    use_mirror: bool,
    progress: Option<&Arc<ProgressState>>,
    lanes: usize,
    spawn_delay_ms: u64,
) -> Result<Vec<u8>> {
    let targets = crate::sources::candidates(url, use_mirror);
    race_targets(client, targets, url, progress, lanes, spawn_delay_ms).await
}

/// 竞速请求的具体实现：依次补位直到全部候选都失败或有一个成功。
async fn race_targets(
    client: &reqwest::Client,
    targets: Vec<String>,
    original: &str,
    progress: Option<&Arc<ProgressState>>,
    lanes: usize,
    spawn_delay_ms: u64,
) -> Result<Vec<u8>> {
    let lanes = lanes.clamp(1, 4);
    if targets.is_empty() {
        bail!("没有可用的下载源：{original}");
    }
    let mut pending = FuturesUnordered::new();
    let mut next = 1usize;
    let mut errors: Vec<String> = Vec::new();

    // 先发一路，其余通道等补位间隔或上一路失败后自动补上
    pending.push(get_bytes_once(client, targets[0].clone()));

    loop {
        let can_spawn = next < targets.len() && pending.len() < lanes;
        tokio::select! {
            biased;
            _ = wait_cancel_opt(progress) => bail!("下载已取消"),
            result = pending.next() => {
                match result {
                    Some(Ok(bytes)) => return Ok(bytes),
                    Some(Err(err)) => {
                        // 同一个地址可能被多个竞速通道重复请求，错误文本去重后再展示
                        let text = format!("{err:#}");
                        if !errors.contains(&text) {
                            errors.push(text);
                        }
                    }
                    None => {}
                }
                // 有通道空出来立即补下一个源，不能只试前 lanes 个
                if next < targets.len() && pending.len() < lanes {
                    pending.push(get_bytes_once(client, targets[next].clone()));
                    next += 1;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(spawn_delay_ms)), if can_spawn => {
                pending.push(get_bytes_once(client, targets[next].clone()));
                next += 1;
            }
        }
        if pending.is_empty() && next >= targets.len() {
            break;
        }
    }
    if errors.is_empty() {
        Err(anyhow!("网络请求失败：{original}"))
    } else {
        // 错误会原样显示在提示条里，最多列三条，其余只报数量
        let shown: Vec<&str> = errors.iter().take(3).map(String::as_str).collect();
        let mut text = shown.join("；");
        if errors.len() > shown.len() {
            text.push_str(&format!("；等 {} 个源", errors.len()));
        }
        Err(anyhow!("所有下载源均失败（{} 个）：{text}", errors.len()))
    }
}

/* ---------- 全局限速 ---------- */

/// 全局下载限速（字节/秒），0 表示不限速；由设置页通过 set_speed_limit 更新
static SPEED_LIMIT: AtomicU64 = AtomicU64::new(0);
static WINDOW_BYTES: AtomicU64 = AtomicU64::new(0);
static WINDOW_START: Mutex<Option<Instant>> = Mutex::new(None);

pub fn set_speed_limit(bytes_per_sec: u64) {
    SPEED_LIMIT.store(bytes_per_sec, Ordering::Relaxed);
}

/// 用户是否开了全局限速。限速状态下不能按速度判「慢源」，
/// 否则每个分块都会被自己的限速判成慢源。
pub fn speed_limited() -> bool {
    SPEED_LIMIT.load(Ordering::Relaxed) > 0
}

/* ---------- 全局并发闸门 ---------- */

/// 参考 PCL 的做法：所有任务共享一个全局并发额度，而不是每个任务各自占满。
/// 否则「并行 2 个任务 × 每个 128 并发」会瞬间打出 256 条连接，把源站和本机端口都打爆。
struct GlobalGate {
    limit: AtomicU64,
    in_flight: AtomicU64,
    notify: tokio::sync::Notify,
}

static GLOBAL_GATE: OnceLock<GlobalGate> = OnceLock::new();
static SEGMENT_GATE: OnceLock<GlobalGate> = OnceLock::new();

/// 分块额度与单链接的段数上限（`linkdl::MAX_SEGMENTS`）对齐，
/// 保证一个链接任务在自己的额度内能跑满，不必和文件级并发抢名额。
const MAX_SEGMENT_SLOTS: u64 = crate::linkdl::MAX_SEGMENTS as u64;

fn global_gate() -> &'static GlobalGate {
    GLOBAL_GATE.get_or_init(|| GlobalGate {
        limit: AtomicU64::new(16),
        in_flight: AtomicU64::new(0),
        notify: tokio::sync::Notify::new(),
    })
}

fn segment_gate() -> &'static GlobalGate {
    SEGMENT_GATE.get_or_init(|| GlobalGate {
        limit: AtomicU64::new(MAX_SEGMENT_SLOTS),
        in_flight: AtomicU64::new(0),
        notify: tokio::sync::Notify::new(),
    })
}

/// 由设置页的「并发下载数」驱动，立即影响后续派发的文件。
/// 分块额度固定为单链接段数上限：分块不算「一个文件」，
/// 也不跟随「并发下载数」变化，否则用户调高段数会被并发设置卡住。
pub fn set_concurrency_limit(limit: usize) {
    let limit = limit.clamp(1, MAX_CONCURRENCY) as u64;
    let gate = global_gate();
    gate.limit.store(limit, Ordering::Relaxed);
    gate.notify.notify_waiters();
}

/// 单文件分段下载的连接数，与设置里的「最大分块连接」同步。
static SEGMENT_LIMIT: AtomicU64 = AtomicU64::new(8);

pub fn set_segment_limit(limit: usize) {
    let limit = (limit as u64).clamp(1, crate::linkdl::MAX_SEGMENTS as u64);
    SEGMENT_LIMIT.store(limit, Ordering::Relaxed);
}

fn segment_limit() -> u32 {
    SEGMENT_LIMIT
        .load(Ordering::Relaxed)
        .clamp(1, crate::linkdl::MAX_SEGMENTS as u64) as u32
}

/// 占住一个并发名额；取消时直接返回，交给上层报错
pub(crate) struct GatePermit {
    gate: &'static GlobalGate,
}

impl GatePermit {
    /// 文件级名额：一次下载尝试占一个
    pub(crate) async fn acquire(progress: &ProgressState) -> Option<Self> {
        Self::acquire_from(global_gate(), progress).await
    }

    /// 分块级名额：与文件级额度分开计数
    pub(crate) async fn acquire_segment(progress: &ProgressState) -> Option<Self> {
        Self::acquire_from(segment_gate(), progress).await
    }

    async fn acquire_from(
        gate: &'static GlobalGate,
        progress: &ProgressState,
    ) -> Option<Self> {
        loop {
            if progress.is_cancelled() {
                return None;
            }
            let limit = gate.limit.load(Ordering::Relaxed).max(1);
            let current = gate.in_flight.load(Ordering::Relaxed);
            if current < limit
                && gate
                    .in_flight
                    .compare_exchange(current, current + 1, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                return Some(Self { gate });
            }
            // 等一个名额空出来；同时保持取消可打断
            tokio::select! {
                _ = gate.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(60)) => {}
            }
        }
    }
}

impl Drop for GatePermit {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::Relaxed);
        self.gate.notify.notify_waiters();
    }
}

/// 滑动 1 秒窗口的简单限速：所有并发任务共享同一个配额。
/// 超出配额时挂起等待到下一窗口，保证平均速率不超过限制。
async fn throttle(bytes: u64) {
    let limit = SPEED_LIMIT.load(Ordering::Relaxed);
    // 未设限，或单块就超过整秒配额时直接放行，否则永远等不到够用的窗口
    if limit == 0 || bytes > limit {
        return;
    }
    loop {
        let now = Instant::now();
        let window_start = {
            let mut guard = WINDOW_START.lock().unwrap();
            match *guard {
                Some(start) if now.duration_since(start).as_millis() < 1000 => start,
                _ => {
                    *guard = Some(now);
                    WINDOW_BYTES.store(0, Ordering::Relaxed);
                    now
                }
            }
        };
        let elapsed = now.duration_since(window_start).as_millis() as u64;
        let used = WINDOW_BYTES.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if used <= limit {
            return;
        }
        // 配额不足：退回记账，睡到本窗口结束再试。
        // 窗口可能已被其他任务重置，用饱和减法避免 u64 下溢成巨大值
        let _ = WINDOW_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            Some(value.saturating_sub(bytes))
        });
        let remain_ms = 1000u64.saturating_sub(elapsed).max(10);
        tokio::time::sleep(Duration::from_millis(remain_ms)).await;
    }
}

/// 供链接下载等旁路模块复用同一份全局限速配额。
pub(crate) async fn throttle_bytes(bytes: u64) {
    throttle(bytes).await;
}

/// 镜像速度下限（字节/秒）：低于它在探测窗口后判定源不合格并换源，PCL 同样用 256 KB/s
const SLOW_SOURCE_BYTES_PER_SEC: u64 = 256 * 1024;
/// 速度探测窗口，太短容易被网络抖动误判
const SLOW_PROBE_WINDOW: Duration = Duration::from_secs(6);

/// 写盘缓冲。网络分块通常只有几 KB，直接逐块 await 写文件会让
/// 几十个并发下载各自排队进阻塞线程池，磁盘越忙后面越慢。
const WRITE_BUFFER: usize = 256 * 1024;

/// 临时性失败（5xx / 超时）：换源并等待后仍有较大概率成功，
/// 退避时间比 4xx 长，避免服务端短暂不可用时三次连撞。
#[derive(Debug)]
struct TransientError {
    message: String,
    /// 服务端 Retry-After（秒），没有则为 None
    retry_after: Option<Duration>,
}

impl std::fmt::Display for TransientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransientError {}

/// 统计本次尝试已经计入进度的字节数。
/// 失败时（未 commit）自动扣回，避免重试把同一份数据重复累加导致进度虚高。
struct ByteTracker<'a> {
    progress: &'a ProgressState,
    written: u64,
    committed: bool,
}

impl<'a> ByteTracker<'a> {
    fn new(progress: &'a ProgressState) -> Self {
        Self {
            progress,
            written: 0,
            committed: false,
        }
    }

    fn add(&mut self, bytes: u64) {
        self.written += bytes;
        self.progress
            .bytes_done
            .fetch_add(bytes, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn written(&self) -> u64 {
        self.written
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for ByteTracker<'_> {
    fn drop(&mut self) {
        if !self.committed && self.written > 0 {
            self.progress
                .bytes_done
                .fetch_sub(self.written, Ordering::Relaxed);
        }
    }
}

/// 分段下载的进度记账：记录本次尝试已计入 progress 的字节，失败时自动扣回。
/// 批量下载里 `bytes_done` 是跨文件累计值，不能像单任务那样直接 `store` 覆盖。
pub(crate) struct ByteLedger {
    progress: Arc<ProgressState>,
    added: AtomicU64,
    committed: AtomicBool,
}

impl ByteLedger {
    pub(crate) fn new(progress: Arc<ProgressState>) -> Arc<Self> {
        Arc::new(Self {
            progress,
            added: AtomicU64::new(0),
            committed: AtomicBool::new(false),
        })
    }

    pub(crate) fn add(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.added.fetch_add(bytes, Ordering::Relaxed);
        self.progress
            .bytes_done
            .fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn progress(&self) -> &ProgressState {
        self.progress.as_ref()
    }

    pub(crate) fn commit(&self) {
        self.committed.store(true, Ordering::Relaxed);
    }
}

impl Drop for ByteLedger {
    fn drop(&mut self) {
        if !self.committed.load(Ordering::Relaxed) {
            let added = self.added.swap(0, Ordering::Relaxed);
            if added > 0 {
                // 用饱和扣减：进度被别处重置过时也不能回绕成超大值
                let _ = self.progress.bytes_done.try_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |done| Some(done.saturating_sub(added)),
                );
            }
        }
    }
}

/// 可被取消打断的等待：长退避期间用户点停止不必干等到超时。
async fn sleep_cancellable(progress: &ProgressState, total: Duration) -> bool {
    let step = Duration::from_millis(200);
    let mut left = total;
    while left > Duration::ZERO {
        if progress.is_cancelled() {
            return true;
        }
        let chunk = left.min(step);
        tokio::time::sleep(chunk).await;
        left -= chunk;
    }
    progress.is_cancelled()
}


/// 发起一次下载请求（只看连接与响应头），供单源与双源竞速共用。
async fn open_stream(
    client: &reqwest::Client,
    url: &str,
    label: &str,
    resume_from: u64,
) -> Result<reqwest::Response> {
    let mut request = client
        .get(url)
        // 统一拿原始字节：否则 gzip 自动解压会去掉 Content-Length / 改变 ETag，
        // 导致分段下载算错总长度或续传校验失败
        .header(reqwest::header::ACCEPT_ENCODING, "identity");
    if resume_from > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
    }
    // 连接阶段必须有超时：CDN 握手挂起时 send() 会一直等，取消也无法打断
    let resp = match tokio::time::timeout(Duration::from_secs(10), request.send()).await {
        Ok(result) => result.with_context(|| format!("连接失败：{label}"))?,
        Err(_) => {
            return Err(anyhow::Error::new(TransientError {
                message: format!("连接超时：{label}"),
                retry_after: None,
            }))
        }
    };
    if !resp.status().is_success() {
        let status = resp.status();
        // 5xx 与 429 是临时不可用，等一会儿换源还有机会；4xx 直接判定失败
        if status.is_server_error() || status.as_u16() == 429 {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_secs)
                // 服务端偶有给出很大的值，超过 20 秒就不等了，直接按退避表走
                .filter(|wait| *wait <= Duration::from_secs(20));
            return Err(anyhow::Error::new(TransientError {
                message: format!("服务器返回 {status}"),
                retry_after,
            }));
        }
        bail!("服务器返回 {}", status);
    }
    Ok(resp)
}

/// 首选源 4 秒没拿到响应时，并发试另一个源，先连上的算赢。
/// 竞速只发生在连接/响应头阶段：输的一方还没开始写文件，丢弃即可。
/// 2 秒太激进：源站繁忙时每个文件都会多打一条重复请求，反而把源站拖得更慢。
const HEDGE_DELAY: Duration = Duration::from_secs(4);

async fn open_hedged(
    client: &reqwest::Client,
    primary: &str,
    alternate: Option<&str>,
    label: &str,
    resume_from: u64,
) -> Result<(reqwest::Response, String)> {
    let mut primary_fut = Box::pin(open_stream(client, primary, label, resume_from));
    match tokio::time::timeout(HEDGE_DELAY, &mut primary_fut).await {
        Ok(result) => result.map(|resp| (resp, primary.to_string())),
        Err(_) => {
            let Some(alternate) = alternate else {
                return primary_fut
                    .await
                    .map(|resp| (resp, primary.to_string()));
            };
            let mut alternate_fut = Box::pin(open_stream(client, alternate, label, resume_from));
            tokio::select! {
                result = &mut primary_fut => result.map(|resp| (resp, primary.to_string())),
                result = &mut alternate_fut => result.map(|resp| (resp, alternate.to_string())),
            }
        }
    }
}

/// 断点续传时先把已有字节喂给 SHA1，保证最终校验覆盖整份文件
pub(crate) async fn hash_existing(path: &Path, hasher: &mut Sha1) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(())
}

/// 校验磁盘上的文件是否与期望 SHA1 一致；空值视为无需校验。
pub(crate) async fn sha1_matches(path: &Path, expected: &str) -> bool {
    if expected.is_empty() {
        return true;
    }
    let mut hasher = Sha1::new();
    hash_existing(path, &mut hasher).await.is_ok()
        && format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected)
}

/// 分段下载的总长度：优先用响应头，缺失时用清单声明的体积。
fn segment_total(resp: &reqwest::Response, task: &FileTask) -> u64 {
    resp.content_length()
        .filter(|len| *len > 0)
        .unwrap_or(task.size)
}

/// 响应是否声明支持 Range（分段下载的前提）。
fn response_accepts_range(resp: &reqwest::Response) -> bool {
    resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        || resp
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase().contains("bytes"))
            .unwrap_or(false)
}

/// 分片续传的校验标识：强 ETag 优先，弱 ETag 不能用于 If-Range，退回 Last-Modified。
fn response_validator(resp: &reqwest::Response) -> String {
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.starts_with("W/"));
    etag.or_else(|| {
        resp.headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
    .unwrap_or("")
    .to_string()
}

/// 分段下载合并阶段分片与合并文件会同时存在，峰值约 2 倍体积；
/// 剩余空间不够时跳过分段，让单连接路径（约 1 倍）继续。
fn segment_space_ok(dest: &Path, total: u64) -> bool {
    let Some(parent) = dest.parent() else {
        return true;
    };
    let Some(free) = crate::preflight::free_space_bytes(parent) else {
        return true;
    };
    free >= total.saturating_mul(2)
}

/// 分段下载直接落到目标文件后的校验：有 SHA1 以哈希为准，否则用清单体积兜底。
async fn validate_segmented_file(task: &FileTask, total: u64) -> Result<()> {
    if let Some(expected) = task.sha1.as_deref().filter(|value| !value.is_empty()) {
        if !sha1_matches(&task.dest, expected).await {
            bail!("文件校验失败（SHA1 不匹配）：{}", task.label);
        }
    } else if task.size > 0 && total != task.size {
        bail!(
            "文件大小不符（预期 {} 字节，实际 {}）：{}",
            task.size,
            total,
            task.label
        );
    }
    Ok(())
}

async fn fetch_to_file(
    client: &reqwest::Client,
    primary: &str,
    alternate: Option<&str>,
    task: &FileTask,
    progress: &Arc<ProgressState>,
    allow_slow_bail: bool,
    total_counted: &AtomicBool,
) -> Result<()> {
    if let Some(parent) = task.dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // 与 download_stream 保持一致：用 `文件名.part` 而不是替换扩展名，
    // 否则同目录下 `a.jar` 与 `a.zip` 会共用同一个断点文件
    let tmp = PathBuf::from(format!("{}.part", task.dest.display()));
    // 断点续传：保留上次中断的 .part，网络恢复后从已有字节继续
    let mut resume_from = tokio::fs::metadata(&tmp)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    if task.size > 0 && resume_from >= task.size {
        // 上次可能已经下完、只是没来得及改名：校验通过就直接落盘，避免整份重下
        let complete = resume_from == task.size
            && match task.sha1.as_deref().filter(|value| !value.is_empty()) {
                Some(expected) => {
                    let mut hasher = Sha1::new();
                    hash_existing(&tmp, &mut hasher).await.is_ok()
                        && format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected)
                }
                None => true,
            };
        if complete {
            if task.dest.exists() {
                let _ = tokio::fs::remove_file(&task.dest).await;
            }
            tokio::fs::rename(&tmp, &task.dest).await?;
            // 字节数在这里补记（正常下载由 ByteTracker 记）；文件数由 download_one 统一累加
            progress
                .bytes_done
                .fetch_add(resume_from, Ordering::Relaxed);
            return Ok(());
        }
        let _ = tokio::fs::remove_file(&tmp).await;
        resume_from = 0;
    }

    let (mut resp, used_url) =
        match open_hedged(client, primary, alternate, &task.label, resume_from).await {
            Ok(value) => value,
            Err(err) if resume_from > 0 => {
                // 服务端可能不认这个 Range（416 等），清掉已有的 part 重头来
                let _ = tokio::fs::remove_file(&tmp).await;
                resume_from = 0;
                match open_hedged(client, primary, alternate, &task.label, 0).await {
                    Ok(value) => value,
                    Err(_) => return Err(err),
                }
            }
            Err(err) => return Err(err),
        };
    #[cfg(debug_assertions)]
    if used_url != primary {
        eprintln!("[download] {} 竞速改用 {}", task.label, used_url);
    }
    #[cfg(not(debug_assertions))]
    let _ = &used_url;

    // 清单没给体积的任务（整合包、启动器更新等）用响应头补上总字节数，
    // 否则进度条和下载面板一直停在 0%。每个任务只记一次，重试不重复累加。
    // 断点续传返回 206 时 Content-Length 只是剩余长度，还要加上已下载的部分。
    if task.size == 0 {
        let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let total = resp
            .content_length()
            .filter(|len| *len > 0)
            .map(|len| len + if partial { resume_from } else { 0 });
        if let Some(total) = total {
            if !total_counted.swap(true, Ordering::Relaxed) {
                progress.bytes_total.fetch_add(total, Ordering::Relaxed);
            }
        }
    }

    // 大文件先走多连接分段：复用 linkdl 的分段引擎（镜像候选轮换、断点续传都在里面）。
    // 体积未知的整合包也能用响应头里的 Content-Length 判断。
    if resume_from == 0 && segment_limit() > 1 {
        let total = segment_total(&resp, task);
        if total >= crate::linkdl::SEGMENT_THRESHOLD
            && response_accepts_range(&resp)
            && segment_space_ok(&task.dest, total)
        {
            let validator = response_validator(&resp);
            let segments = segment_limit();
            let url = used_url.clone();
            drop(resp);
            match crate::linkdl::download_segmented(
                client,
                &url,
                &task.dest,
                total,
                &validator,
                segments,
                progress,
            )
            .await
            {
                Ok(()) => {
                    // 分段已完成，清理连接明细，避免批量下载里残留到下一个文件
                    progress.clear_segments();
                    if let Err(err) = validate_segmented_file(task, total).await {
                        let _ = tokio::fs::remove_file(&task.dest).await;
                        // 分块引擎在合并完成时已提交进度，校验失败要把这份字节扣回，
                        // 否则重试时同一文件会重复累加，进度虚高
                        let _ = progress.bytes_done.try_update(
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                            |done| Some(done.saturating_sub(total)),
                        );
                        return Err(err);
                    }
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return Ok(());
                }
                Err(err) if progress.is_cancelled() => return Err(err),
                Err(err) => {
                    // 分段失败（源不支持 / 速度过慢 / 分片出错）回退单连接
                    crate::linkdl::clear_segment_cache(&task.dest, &url).await;
                    #[cfg(debug_assertions)]
                    eprintln!("[download] {} 分段下载失败，回退单连接：{err}", task.label);
                    let (fresh, _) =
                        open_hedged(client, primary, alternate, &task.label, 0).await?;
                    resp = fresh;
                }
            }
        }
    }

    let append = resume_from > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !append {
        resume_from = 0;
    }
    let mut file = if append {
        tokio::fs::OpenOptions::new().append(true).open(&tmp).await?
    } else {
        tokio::fs::File::create(&tmp).await?
    };
    let mut hasher = Sha1::new();
    let mut tracker = ByteTracker::new(progress.as_ref());
    if append {
        hash_existing(&tmp, &mut hasher).await?;
        tracker.add(resume_from);
    }
    let mut stream = resp.bytes_stream();
    // 连接已完成，从这里开始算有效速度
    let probe_start = Instant::now();
    let mut probe_bytes = 0u64;
    let mut probed = false;
    let mut write_buffer: Vec<u8> = Vec::with_capacity(WRITE_BUFFER);
    loop {
        if progress.is_cancelled() {
            // 保留 .part，下次重试可以续传
            drop(file);
            bail!("下载已取消");
        }
        // 暂停只发生在分块之间：已写入的部分保留，继续后断点续传
        progress.wait_if_paused().await;
        // 单块读取加超时，避免数据流卡住时永远等不到下一个 chunk
        let next = match tokio::time::timeout(Duration::from_secs(15), stream.next()).await {
            Ok(value) => value,
            Err(_) => {
                drop(file);
                return Err(anyhow::Error::new(TransientError {
                    message: format!("下载超时（15 秒无数据）：{}", task.label),
                    retry_after: None,
                }));
            }
        };
        let Some(chunk) = next else { break };
        // 流中途断开（连接重置等）也属于临时性失败，值得换源重试
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(err) => {
                drop(file);
                return Err(anyhow::Error::new(TransientError {
                    message: format!("读取下载数据失败：{err}"),
                    retry_after: None,
                }));
            }
        };
        hasher.update(&chunk);
        write_buffer.extend_from_slice(&chunk);
        if write_buffer.len() >= WRITE_BUFFER {
            file.write_all(&write_buffer).await?;
            write_buffer.clear();
        }
        tracker.add(chunk.len() as u64);
        throttle(chunk.len() as u64).await;

        // 下载源慢到不可用时提前放弃，交给上层换源（用户主动限速时不判定，否则必然误切）
        if allow_slow_bail && !probed {
            probe_bytes += chunk.len() as u64;
            let elapsed = probe_start.elapsed();
            if elapsed >= SLOW_PROBE_WINDOW {
                probed = true;
                let speed = probe_bytes as f64 / elapsed.as_secs_f64();
                if SPEED_LIMIT.load(Ordering::Relaxed) == 0
                    && speed < SLOW_SOURCE_BYTES_PER_SEC as f64
                {
                    // 保留已下载的 .part，换源后从断点继续
                    drop(file);
                    // 丢弃的数据由 ByteTracker 在返回时统一扣回
                    bail!(
                        "下载源速度过慢（{} KB/s）：{}，换源重试",
                        (speed / 1024.0) as u64,
                        task.label
                    );
                }
            }
        }
    }
    if !write_buffer.is_empty() {
        file.write_all(&write_buffer).await?;
        write_buffer.clear();
    }
    file.flush().await?;
    drop(file);

    let actual = format!("{:x}", hasher.finalize());
    // 续传时以磁盘上的真实长度为准（tracker 也包含续传的字节，但磁盘更可靠）
    let written_total = tokio::fs::metadata(&tmp)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    // SHA1 是权威校验；没有哈希时才用清单长度兜底，
    // 避免个别清单里的 size 写错导致正确文件被误判失败
    match task.sha1.as_deref().filter(|value| !value.is_empty()) {
        Some(expected) => {
            if !expected.eq_ignore_ascii_case(&actual) {
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!("文件校验失败（SHA1 不匹配）：{}", task.label);
            }
        }
        None => {
            if task.size > 0 && written_total != task.size {
                let _ = tokio::fs::remove_file(&tmp).await;
                bail!(
                    "文件大小不符（预期 {} 字节，实际 {}）：{}",
                    task.size,
                    written_total,
                    task.label
                );
            }
        }
    }
    if task.dest.exists() {
        let _ = tokio::fs::remove_file(&task.dest).await;
    }
    tokio::fs::rename(&tmp, &task.dest).await?;
    tracker.commit();
    Ok(())
}

/// 单文件流式下载：支持 Range 续传、连接/停滞超时，并在候选地址间换源重试。
/// 用于启动器更新、单个 Mod 更新这类不走批量下载面板的场景，
/// 避免它们各自实现一套「无超时、无续传」的循环而卡死。
pub async fn download_stream(
    client: &reqwest::Client,
    urls: &[String],
    dest: &Path,
    on_progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<()> {
    if urls.is_empty() {
        bail!("缺少下载地址");
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let mut last_err: Option<anyhow::Error> = None;

    for attempt in 0..2 {
        for url in urls {
            let resume_from = tokio::fs::metadata(&part)
                .await
                .map(|meta| meta.len())
                .unwrap_or(0);
            let mut request = client.get(url);
            if resume_from > 0 {
                request = request.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
            }
            let resp = match tokio::time::timeout(Duration::from_secs(10), request.send()).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => {
                    last_err = Some(err.into());
                    continue;
                }
                Err(_) => {
                    last_err = Some(anyhow!("连接超时：{url}"));
                    continue;
                }
            };
            // 416 说明 .part 已经到文件末尾或旧分片失效。保留它只会每轮都 416，
            // 清掉后下一轮会从头下载
            if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                let _ = tokio::fs::remove_file(&part).await;
                last_err = Some(anyhow!("断点分片已失效，已清除并重新下载"));
                continue;
            }
            if !resp.status().is_success() {
                last_err = Some(anyhow!("服务器返回 {}", resp.status()));
                continue;
            }
            // 服务端不认 Range 时退回整份重下
            let append = resume_from > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            let start = if append { resume_from } else { 0 };
            let total = resp
                .content_length()
                .map(|len| len + start)
                .unwrap_or(0);
            let mut file = if append {
                tokio::fs::OpenOptions::new().append(true).open(&part).await?
            } else {
                tokio::fs::File::create(&part).await?
            };
            let mut written = start;
            let mut stream_failed: Option<anyhow::Error> = None;
            let mut stream = resp.bytes_stream();
            loop {
                let next = match tokio::time::timeout(Duration::from_secs(15), stream.next()).await
                {
                    Ok(value) => value,
                    Err(_) => {
                        stream_failed = Some(anyhow!("下载超时（15 秒无数据）"));
                        break;
                    }
                };
                let Some(chunk) = next else { break };
                match chunk {
                    Ok(chunk) => {
                        file.write_all(&chunk).await?;
                        written += chunk.len() as u64;
                        // 与批量下载共用全局限速配额
                        throttle(chunk.len() as u64).await;
                        on_progress(written, total);
                    }
                    Err(err) => {
                        stream_failed = Some(err.into());
                        break;
                    }
                }
            }
            let _ = file.flush().await;
            drop(file);
            if let Some(err) = stream_failed {
                // 保留 .part，下一轮从断点继续
                last_err = Some(err);
                continue;
            }
            if total > 0 && written != total {
                // 长度对不上说明 `.part` 可能是旧版本或旧文件的残留，留着会一直续错，清掉重来
                let _ = tokio::fs::remove_file(&part).await;
                last_err = Some(anyhow!(
                    "文件大小不符（预期 {} 字节，实际 {written}）",
                    total
                ));
                continue;
            }
            if dest.exists() {
                let _ = tokio::fs::remove_file(dest).await;
            }
            tokio::fs::rename(&part, dest).await?;
            return Ok(());
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    let hint = urls
        .first()
        .map(|url| bbsmc_cdn_hint(url))
        .unwrap_or("");
    let suffix = if hint.is_empty() {
        String::new()
    } else {
        format!("。{hint}")
    };
    Err(last_err
        .map(|err| anyhow!("{err}{suffix}"))
        .unwrap_or_else(|| anyhow!("下载失败：{}{suffix}", dest.display())))
}

/* ---------- 按 SHA1 的下载缓存 ---------- */

/// 上限 2 GB，超出后按修改时间淘汰最旧的文件
const CACHE_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

fn cache_path(sha1: &str) -> PathBuf {
    crate::config::data_dir().join("download-cache").join(sha1)
}

/// 同一个文件在别的实例下过一次就不必重下：优先硬链接，跨盘时退回复制
async fn reuse_from_cache(task: &FileTask, progress: &ProgressState) -> bool {
    let Some(sha1) = task.sha1.as_deref().filter(|value| !value.is_empty()) else {
        return false;
    };
    if progress.is_cancelled() {
        return false;
    }
    let cached = cache_path(sha1);
    let Ok(meta) = tokio::fs::metadata(&cached).await else {
        return false;
    };
    if task.size > 0 && meta.len() != task.size {
        // 缓存可能被原地截断（例如解压覆盖写到了硬链接上），删掉让它重新沉淀
        let _ = tokio::fs::remove_file(&cached).await;
        return false;
    }
    // 缓存文件名就是 SHA1，但硬链接可能被目标文件原地改写；命中后仍校验内容
    let mut hasher = Sha1::new();
    if hash_existing(&cached, &mut hasher).await.is_err()
        || !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(sha1)
    {
        let _ = tokio::fs::remove_file(&cached).await;
        return false;
    }
    if let Some(parent) = task.dest.parent() {
        if tokio::fs::create_dir_all(parent).await.is_err() {
            return false;
        }
    }
    let _ = tokio::fs::remove_file(&task.dest).await;
    let reused = tokio::fs::hard_link(&cached, &task.dest)
        .await
        .is_ok()
        || tokio::fs::copy(&cached, &task.dest).await.is_ok();
    if !reused {
        return false;
    }
    progress.files_done.fetch_add(1, Ordering::Relaxed);
    progress
        .bytes_done
        .fetch_add(meta.len(), Ordering::Relaxed);
    true
}

async fn store_in_cache(task: &FileTask) {
    let Some(sha1) = task.sha1.as_deref().filter(|value| !value.is_empty()) else {
        return;
    };
    let cached = cache_path(sha1);
    if let Ok(meta) = tokio::fs::metadata(&cached).await {
        // 同 sha1 但长度不对，说明缓存条目已经损坏，替换掉
        if task.size == 0 || meta.len() == task.size {
            return;
        }
        let _ = tokio::fs::remove_file(&cached).await;
    }
    if let Some(parent) = cached.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    // 只做同盘硬链接。跨盘 copy 会把每个文件再完整写一遍，
    // 文件越多越和下载抢磁盘，反而让后面越来越慢；缓存拿不到同盘硬链接就放弃。
    let _ = tokio::fs::hard_link(&task.dest, &cached).await;
}

/// 缓存清理节流：单文件下载（例如逐个安装 Mod）也会走到这里，
/// 每下完一个文件就扫一遍缓存目录，缓存条目越多越慢，表现为越下越慢。
const PRUNE_INTERVAL: Duration = Duration::from_secs(120);
static LAST_PRUNE: Mutex<Option<Instant>> = Mutex::new(None);

fn prune_due(now: Instant, last: Option<Instant>) -> bool {
    last.map(|time| now.duration_since(time) >= PRUNE_INTERVAL)
        .unwrap_or(true)
}

/// 每批任务结束后清理一次缓存，避免无限增长
pub async fn prune_download_cache() {
    let now = Instant::now();
    {
        let Ok(mut last) = LAST_PRUNE.lock() else {
            return;
        };
        if !prune_due(now, *last) {
            return;
        }
        *last = Some(now);
    }
    let dir = crate::config::data_dir().join("download-cache");
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    let mut files: Vec<(u64, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        total += meta.len();
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        files.push((modified, meta.len(), entry.path()));
    }
    if total <= CACHE_LIMIT_BYTES {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    let mut left = total;
    for (_, size, path) in files {
        if left <= CACHE_LIMIT_BYTES * 3 / 4 {
            break;
        }
        left = left.saturating_sub(size);
        let _ = tokio::fs::remove_file(&path).await;
    }
}

async fn download_one(
    client: &reqwest::Client,
    task: &FileTask,
    use_mirror: bool,
    mirror_failures: &AtomicU64,
    progress: &Arc<ProgressState>,
) -> Result<()> {
    if progress.is_cancelled() {
        bail!("下载已取消");
    }
    if task.dest.exists() {
        let meta = tokio::fs::metadata(&task.dest).await.ok();
        let size_ok = meta
            .as_ref()
            .map(|meta| task.size == 0 || meta.len() == task.size)
            .unwrap_or(false);
        // 清单给了 SHA1 就以内容为准：长度对得上也要再校验一次，
        // 避免上次下载被截断/改写后一直被当成已完成跳过
        let hash_ok = match task.sha1.as_deref().filter(|value| !value.is_empty()) {
            Some(expected) if size_ok => {
                let mut hasher = Sha1::new();
                hash_existing(&task.dest, &mut hasher).await.is_ok()
                    && format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected)
            }
            Some(_) => false,
            None => true,
        };
        if size_ok && hash_ok {
            if let Some(meta) = meta {
                progress.files_done.fetch_add(1, Ordering::Relaxed);
                progress
                    .bytes_done
                    .fetch_add(meta.len(), Ordering::Relaxed);
            }
            return Ok(());
        }
        if size_ok && !hash_ok {
            let _ = tokio::fs::remove_file(&task.dest).await;
        }
    }

    // 本地缓存命中就不必再连网
    if reuse_from_cache(task, progress.as_ref()).await {
        return Ok(());
    }

    // 候选顺序由分来源偏好决定；清单自带的备用地址与镜像都会依次尝试
    let candidates = task_candidates(task, use_mirror);
    let hedge = candidates.len() > 1;

    let mut last_err: Option<anyhow::Error> = None;
    // 清单体积未知时，只把第一次从响应头拿到的总长度计入 bytes_total
    let total_counted = AtomicBool::new(false);
    // 5xx / 超时给服务端留出恢复时间：2s → 6s → 15s，共 4 次尝试
    const ATTEMPTS: usize = 4;
    const BACKOFF_SECS: [u64; 3] = [2, 6, 15];
    for attempt in 0..ATTEMPTS {
        if progress.is_cancelled() {
            bail!("下载已取消");
        }
        let index = attempt % candidates.len();
        let url = &candidates[index];
        let uses_mirror = is_mirror_candidate(task, url);
        // 交替用下一个候选做竞速，镜像慢时能及时切走
        let alternate = if hedge {
            Some(candidates[(index + 1) % candidates.len()].as_str())
        } else {
            None
        };
        // 前几次都允许因过慢切源，最后一次只求下完，避免两个源都慢时直接失败
        let allow_slow_bail = attempt + 1 < ATTEMPTS;
        // 全局并发名额每次尝试单独申请：失败退避期间把名额让给其它文件，
        // 否则一批失败文件会在 15 秒退避里把额度全占住
        let Some(permit) = GatePermit::acquire(progress.as_ref()).await else {
            bail!("下载已取消");
        };
        let result = fetch_to_file(
            client,
            url,
            alternate,
            task,
            progress,
            allow_slow_bail,
            &total_counted,
        )
        .await;
        drop(permit);
        match result {
            Ok(()) => {
                // 镜像侧成功一次就说明源是健康的：清零连续失败计数，
                // 否则几次偶发失败会把整批文件都切成官方优先，反而更慢
                if use_mirror && uses_mirror {
                    mirror_failures.store(0, Ordering::Relaxed);
                }
                // 成功的文件放进缓存，别的实例再装同一个文件就能秒完成
                store_in_cache(task).await;
                progress.files_done.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            Err(err) => {
                if use_mirror && uses_mirror {
                    mirror_failures.fetch_add(1, Ordering::Relaxed);
                }
                // 临时性失败等久一点，4xx 之类仍按原来的短间隔快速换源
                let wait = match err.downcast_ref::<TransientError>() {
                    Some(transient) => transient.retry_after.unwrap_or_else(|| {
                        Duration::from_secs(BACKOFF_SECS[attempt.min(BACKOFF_SECS.len() - 1)])
                    }),
                    None => Duration::from_millis(400 * (attempt as u64 + 1)),
                };
                last_err = Some(err);
                if attempt + 1 < ATTEMPTS && sleep_cancellable(progress, wait).await {
                    bail!("下载已取消");
                }
            }
        }
    }
    // 所有候选都失败后，再用「不带断点 + 不竞速」的单连接干净地试一次：
    // 有的源在 Range 请求下会返回错误内容或把共享分片写脏，从头下往往能过。
    // 只给这一次机会，避免把偶发失败变成无限重试。
    if let Some(clean) = clean_retry(client, task, candidates.last(), progress, &total_counted).await {
        match clean {
            Ok(()) => {
                store_in_cache(task).await;
                progress.files_done.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            Err(err) => last_err = Some(err),
        }
    }
    let hint = bbsmc_cdn_hint(&task.url);
    let suffix = if hint.is_empty() {
        String::new()
    } else {
        format!("。{hint}")
    };
    Err(last_err
        .map(|err| anyhow!("{err}{suffix}"))
        .unwrap_or_else(|| anyhow!("下载失败：{}{suffix}", task.label)))
}

/// 兜底重试：丢弃半成品（并把它已计入的字节数回退），用单连接从头下一次。
/// 返回 None 表示被取消，调用方直接结束。
async fn clean_retry(
    client: &reqwest::Client,
    task: &FileTask,
    url: Option<&String>,
    progress: &Arc<ProgressState>,
    total_counted: &AtomicBool,
) -> Option<Result<()>> {
    if progress.is_cancelled() {
        return None;
    }
    let Some(permit) = GatePermit::acquire(progress.as_ref()).await else {
        return None;
    };
    let tmp = PathBuf::from(format!("{}.part", task.dest.display()));
    let discarded = tokio::fs::metadata(&tmp)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    let _ = tokio::fs::remove_file(&tmp).await;
    let _ = tokio::fs::remove_file(&task.dest).await;
    if discarded > 0 {
        // 这批字节已经从磁盘上删掉了，不扣回去会让百分比提前爆表
        let _ = progress.bytes_done.try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |done| Some(done.saturating_sub(discarded)),
        );
    }
    let target = match url {
        Some(url) => url.clone(),
        None => task.url.clone(),
    };
    let result = fetch_to_file(client, &target, None, task, progress, false, total_counted).await;
    drop(permit);
    Some(result)
}

/// 补下单个文件：复用换源与重试逻辑（内部最多 3 次），
/// 但用独立的进度对象，不干扰主下载面板。
pub async fn refetch(client: &reqwest::Client, task: &FileTask, use_mirror: bool) -> Result<()> {
    // 损坏文件必须删掉：download_one 对已存在且未给长度的文件会直接跳过
    let _ = tokio::fs::remove_file(&task.dest).await;
    // 缓存条目也可能同样损坏，命中后只会把坏文件重新硬链接回来
    if let Some(sha1) = task.sha1.as_deref().filter(|value| !value.is_empty()) {
        let _ = tokio::fs::remove_file(cache_path(sha1)).await;
    }
    let progress = ProgressState::new("repair");
    let failures = AtomicU64::new(0);
    download_one(client, task, use_mirror, &failures, &progress).await
}

/// 下载任务并发上限。设置页滑条、各调用点都必须引用它，
/// 避免像整合包那样各自硬编码成 32 导致上限不一致。
/// 上限 128 是给「装大整合包」留的余地：源站限速时自适应逻辑会主动降并发，
/// 默认值仍建议留在 8-32。
pub const MAX_CONCURRENCY: usize = 128;

/// 一批下载的结果。个别文件失败不再让整批任务直接报错，
/// 由调用方决定是提示还是中断。
#[derive(Debug, Default)]
pub struct DownloadOutcome {
    /// 失败文件的标签与原因
    pub failed: Vec<(String, String)>,
}

/// 最近一批失败任务，用于「重试失败文件」
#[derive(Clone)]
pub struct FailedBatch {
    /// 这批失败项属于哪个任务：多任务并行时按任务分开存，
    /// 否则新任务启动会把别的任务的失败清单清掉
    pub job: String,
    pub tasks: Vec<FileTask>,
    pub concurrency: usize,
    pub use_mirror: bool,
}

static FAILED_BATCHES: OnceLock<Mutex<Vec<FailedBatch>>> = OnceLock::new();

fn failed_batch_slot() -> &'static Mutex<Vec<FailedBatch>> {
    FAILED_BATCHES.get_or_init(|| Mutex::new(Vec::new()))
}

fn store_failed_batch(batch: FailedBatch) {
    let Ok(mut list) = failed_batch_slot().lock() else {
        return;
    };
    // 同一次作业会分多个批次下载，失败项要合并而不是覆盖；
    // 重试时也可能只剩最后一次的小批次，导致前面的失败文件丢失
    if let Some(existing) = list.iter_mut().find(|item| item.job == batch.job) {
        let mut dests: std::collections::HashSet<String> = existing
            .tasks
            .iter()
            .map(|task| task.dest.to_string_lossy().to_lowercase())
            .collect();
        existing
            .tasks
            .extend(batch.tasks.into_iter().filter(|task| {
                dests.insert(task.dest.to_string_lossy().to_lowercase())
            }));
        existing.concurrency = batch.concurrency;
        existing.use_mirror = batch.use_mirror;
    } else {
        list.push(batch);
    }
}

/// 只有跟踪失败且确实存在失败任务时才登记批次。
/// 修复临时文件等 `track_failures=false` 的下载失败后不能污染全局「重试失败文件」列表。
fn record_failed_batch(
    track_failures: bool,
    job: &str,
    failed_tasks: Vec<FileTask>,
    concurrency: usize,
    use_mirror: bool,
) {
    if !track_failures || failed_tasks.is_empty() {
        return;
    }
    store_failed_batch(FailedBatch {
        job: job.to_string(),
        tasks: failed_tasks,
        concurrency,
        use_mirror,
    });
}

/// 取出并清空某个任务的失败批次；不传任务时取最近的一批。
/// 重试后再次失败会重新写回。
pub fn take_failed_batch(job: Option<&str>) -> Option<FailedBatch> {
    let Ok(mut list) = failed_batch_slot().lock() else {
        return None;
    };
    if let Some(job) = job {
        let index = list.iter().position(|item| item.job == job)?;
        return Some(list.remove(index));
    }
    list.pop()
}

/// 只查看不取出：判断某个任务（不传则任意任务）是否还有失败批次。
/// 整合包补下要区分「解析失败」与「下载失败」两个池子，
/// 探测用，避免为了一次判断就把批次取走弄丢。
pub fn has_failed_batch(job: Option<&str>) -> bool {
    let Ok(list) = failed_batch_slot().lock() else {
        return false;
    };
    match job {
        Some(job) => list.iter().any(|item| item.job == job),
        None => !list.is_empty(),
    }
}

/// 新任务开始前只清空它自己上一轮的失败批次，
/// 同一次作业内的多个批次由 store_failed_batch 合并。
pub fn reset_failed_batch(job: &str) {
    let Ok(mut list) = failed_batch_slot().lock() else {
        return;
    };
    list.retain(|item| item.job != job);
}

/// 自适应并发：连续失败才降速，连续成功就逐步恢复。
/// 旧的「每 16 个结果看一次失败率」有两个问题：
/// 1. 少量偶发失败会把并发直接砍半；
/// 2. 批次末尾不足 16 个文件时永远等不到恢复，表现为「后面越下越慢」。
struct AdaptiveLimit {
    limit: usize,
    max: usize,
    ok_streak: u32,
    fail_streak: u32,
}

impl AdaptiveLimit {
    /// 再降也不低于这个值，避免一次网络抖动把大整合包拖成单线程
    const MIN: usize = 4;
    /// 连续失败达到这个数才降速
    const FAIL_DROP: u32 = 4;
    /// 连续成功达到这个数就恢复一档
    const OK_RECOVER: u32 = 8;
    const STEP: usize = 4;

    fn new(max: usize) -> Self {
        Self {
            limit: max,
            max,
            ok_streak: 0,
            fail_streak: 0,
        }
    }

    fn on_success(&mut self) {
        self.fail_streak = 0;
        self.ok_streak += 1;
        if self.limit < self.max && self.ok_streak >= Self::OK_RECOVER {
            self.limit = (self.limit + Self::STEP).min(self.max);
            self.ok_streak = 0;
        }
    }

    fn on_failure(&mut self) {
        self.ok_streak = 0;
        self.fail_streak += 1;
        if self.fail_streak >= Self::FAIL_DROP {
            self.limit = (self.limit / 2).max(Self::MIN).min(self.max);
            self.fail_streak = 0;
        }
    }
}

pub async fn run_tasks(
    app: &AppHandle,
    client: &reqwest::Client,
    tasks: Vec<FileTask>,
    concurrency: usize,
    use_mirror: bool,
    progress: Arc<ProgressState>,
) -> Result<()> {
    let outcome =
        run_tasks_reporting(app, client, tasks, concurrency, use_mirror, progress).await?;
    if let Some((_, message)) = outcome.failed.into_iter().next() {
        return Err(anyhow!("{message}"));
    }
    Ok(())
}

/// 与 run_tasks 相同，但把失败文件收集起来返回，便于分批容错。
pub async fn run_tasks_reporting(
    app: &AppHandle,
    client: &reqwest::Client,
    tasks: Vec<FileTask>,
    concurrency: usize,
    use_mirror: bool,
    progress: Arc<ProgressState>,
) -> Result<DownloadOutcome> {
    run_tasks_inner(app, client, tasks, concurrency, use_mirror, progress, true).await
}

/// 修复专用下载：失败任务不登记到全局「重试失败文件」批次，
/// 否则临时 `.docl-repair.part` 会被当成普通下载失败项反复重试。
pub async fn run_tasks_untracked(
    app: &AppHandle,
    client: &reqwest::Client,
    tasks: Vec<FileTask>,
    concurrency: usize,
    use_mirror: bool,
    progress: Arc<ProgressState>,
) -> Result<()> {
    let outcome =
        run_tasks_inner(app, client, tasks, concurrency, use_mirror, progress, false).await?;
    if let Some((_, message)) = outcome.failed.into_iter().next() {
        return Err(anyhow!("{message}"));
    }
    Ok(())
}

async fn run_tasks_inner(
    app: &AppHandle,
    client: &reqwest::Client,
    tasks: Vec<FileTask>,
    concurrency: usize,
    use_mirror: bool,
    progress: Arc<ProgressState>,
    track_failures: bool,
) -> Result<DownloadOutcome> {
    // 同一个目标路径只保留一个任务：整合包清单偶尔会把同一文件列两遍，
    // 两个任务同时写同一个 .part 会互相截断，最后内容必然对不上
    let mut seen_dest: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut tasks: Vec<FileTask> = tasks
        .into_iter()
        .filter(|task| seen_dest.insert(task.dest.to_string_lossy().to_lowercase()))
        .collect();
    // 大文件优先（LPT 调度）：先派发最大的文件，把长尾压到最后，
    // 否则一个几百 MB 的文件排在队尾会让整批任务多等很久。
    tasks.sort_by(|a, b| b.size.cmp(&a.size));

    let total_files = tasks.len() as u64;
    let total_bytes: u64 = tasks.iter().map(|t| t.size).sum();
    progress.begin_phase(total_files, total_bytes);
    progress.active.store(true, Ordering::Relaxed);

    if tasks.is_empty() {
        progress.active.store(false, Ordering::Relaxed);
        emit_now(app, &progress);
        return Ok(DownloadOutcome::default());
    }

    start_ticker(app.clone(), progress.clone());
    emit_now(app, &progress);

    let conc = concurrency.clamp(1, MAX_CONCURRENCY);
    let mirror_failures = Arc::new(AtomicU64::new(0));
    let pending = tasks;
    let mut index = 0usize;
    let mut in_flight: FuturesUnordered<_> = FuturesUnordered::new();
    let mut adaptive = AdaptiveLimit::new(conc);
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut failed_tasks: Vec<FileTask> = Vec::new();
    let mut cancel_err: Option<anyhow::Error> = None;

    loop {
        // 暂停时不再派发新文件，等在途任务自然停下
        progress.wait_if_paused().await;
        // 按当前并发上限补满在途任务
        while in_flight.len() < adaptive.limit && index < pending.len() {
            let task = pending[index].clone();
            index += 1;
            let client = client.clone();
            let progress = progress.clone();
            let mirror_failures = mirror_failures.clone();
            in_flight.push(async move {
                let result =
                    download_one(&client, &task, use_mirror, &mirror_failures, &progress).await;
                (task, result)
            });
        }
        if in_flight.is_empty() {
            if index >= pending.len() {
                break;
            }
            continue;
        }
        // 取消不能只靠任务自己返回错误：所有并发请求都卡在网络上时，
        // 主循环永远等不到结果。这里用 select 监听取消标志，一旦取消就
        // 跳出并丢弃在途任务，正在进行的请求随之被打断。
        tokio::select! {
            biased;
            _ = wait_cancel(&progress) => {
                cancel_err = Some(anyhow!("下载已取消"));
                break;
            }
            next = in_flight.next() => {
                match next {
                    Some((_, Ok(()))) => adaptive.on_success(),
                    Some((task, Err(err))) => {
                        if progress.is_cancelled() {
                            cancel_err = Some(err);
                            break;
                        }
                        failed.push((task.label.clone(), err.to_string()));
                        failed_tasks.push(task);
                        adaptive.on_failure();
                    }
                    None => {}
                }
            }
        }
    }
    drop(in_flight);

    // 失败项按任务留在槽里，供前端的「重试失败文件」只重跑这些任务。
    // 只在确实有失败时写入：空批次不清空已有记录，避免同一作业里
    // 后面的小批次把前一批的失败项覆盖掉
    record_failed_batch(
        track_failures,
        &progress.job,
        failed_tasks,
        conc,
        use_mirror,
    );

    progress.active.store(false, Ordering::Relaxed);
    emit_now(app, &progress);
    prune_download_cache().await;

    if let Some(err) = cancel_err {
        return Err(err);
    }
    Ok(DownloadOutcome { failed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn failed_task(name: &str) -> FileTask {
        FileTask {
            alternates: Vec::new(),
            url: format!("https://example.invalid/{name}"),
            dest: PathBuf::from(name),
            sha1: None,
            size: 0,
            label: name.to_string(),
        }
    }

    /// 总进度要跨阶段累加：进入下一阶段时接着走，不能回到 0
    #[test]
    fn overall_progress_accumulates_across_steps() {
        let progress = ProgressState::new("install");
        progress.set_message("下载游戏文件…");
        progress.begin_phase(1, 100);
        progress.bytes_done.store(50, Ordering::Relaxed);
        let half = progress.snapshot().overall;
        assert!(half > 0.0 && half < 100.0);

        progress.bytes_done.store(100, Ordering::Relaxed);
        let first_done = progress.snapshot().overall;

        // 进入下一阶段：本阶段计数清零，总进度仍要 ≥ 上一步结束时的读数
        progress.set_message("安装加载器…");
        progress.begin_phase(1, 0);
        let next = progress.snapshot().overall;
        assert!(next >= first_done - 0.01, "{next} < {first_done}");
        assert!(next > 0.0 && next < 100.0);
    }

    /// 进度曲线不能因为几个秒完成的步骤就冲到 90% 以上
    #[test]
    fn overall_progress_stays_gentle_while_running() {
        let progress = ProgressState::new("install");
        for index in 0..5 {
            // 模拟「准备安装 → 获取版本信息 → 获取资源索引 → 下载文件」这类步骤，
            // 每步都很快跑完
            progress.set_message(format!("步骤 {index}"));
            progress.begin_phase(1, 100);
            progress.bytes_done.store(100, Ordering::Relaxed);
            let value = progress.snapshot().overall;
            assert!(value < 90.0, "第 {} 步就到 {value}%，曲线太陡", index + 1);
            assert!(
                value < 100.0,
                "运行中不应顶到 100%（收尾交给任务状态）"
            );
        }
    }

    /// 清单自带多个备用地址时，候选列表要全部保留并去重，
    /// 主地址失效（例如 forgecdn 403）时还能落到清单里的其他源
    #[test]
    fn task_candidates_keeps_manifest_alternates() {
        let task = FileTask {
            url: "https://mediafilez.forgecdn.net/files/1/2/a.jar".into(),
            alternates: vec![
                "https://edge.forgecdn.net/files/1/2/a.jar".into(),
                "https://cdn.modrinth.com/data/x/versions/y/a.jar".into(),
            ],
            dest: PathBuf::from("a.jar"),
            sha1: None,
            size: 0,
            label: "a.jar".into(),
        };
        let list = task_candidates(&task, true);
        assert_eq!(list[0], task.url);
        assert!(list.iter().any(|u| u == "https://edge.forgecdn.net/files/1/2/a.jar"));
        assert!(list
            .iter()
            .any(|u| u == "https://cdn.modrinth.com/data/x/versions/y/a.jar"));
        assert!(list.iter().any(|u| u.contains("mod.mcimirror.top")));
        // mediafilez 与 edge 的镜像路径相同，去重后只应出现一次
        assert_eq!(
            list.iter()
                .filter(|u| u.contains("mod.mcimirror.top/files/1/2/"))
                .count(),
            1
        );
        assert!(is_mirror_candidate(&task, list.last().unwrap()));
        assert!(!is_mirror_candidate(&task, &task.url));
        assert!(!is_mirror_candidate(&task, &task.alternates[0]));
    }

    /// 速度读数取最近窗口的加权值：长任务不会因为历史平均而变迟钝
    #[test]
    fn speed_uses_recent_window() {
        let base = Instant::now();
        let mut samples = VecDeque::new();
        // 前 5 个样本每 100ms 涨 1MB（10MB/s）
        for index in 0..5u32 {
            samples.push_back((
                base + Duration::from_millis(index as u64 * 100),
                index as u64 * 1024 * 1024,
            ));
        }
        // 最后一段突然变慢：100ms 只涨 100KB
        samples.push_back((
            base + Duration::from_millis(500),
            4 * 1024 * 1024 + 100 * 1024,
        ));
        let speed = windowed_speed(&samples);
        assert!(speed > 1024.0 * 1024.0, "最新一段应把读数拉低，实际 {speed}");
        assert!(
            speed < 10.0 * 1024.0 * 1024.0,
            "不能仍停在早期的 10MB/s，实际 {speed}"
        );

        // 单样本没有可比区间
        let mut single = VecDeque::new();
        single.push_back((base, 0));
        assert_eq!(windowed_speed(&single), 0.0);
    }

    /// 失败批次按任务分开存：清空一个任务的失败项不能影响并行中的另一个任务
    #[test]
    fn failed_batches_are_scoped_per_job() {
        reset_failed_batch("job-a");
        reset_failed_batch("job-b");
        store_failed_batch(FailedBatch {
            job: "job-a".into(),
            tasks: vec![failed_task("a.jar")],
            concurrency: 4,
            use_mirror: false,
        });
        store_failed_batch(FailedBatch {
            job: "job-b".into(),
            tasks: vec![failed_task("b.jar"), failed_task("c.jar")],
            concurrency: 8,
            use_mirror: true,
        });

        // 新任务只清自己的那批
        reset_failed_batch("job-a");
        assert!(take_failed_batch(Some("job-a")).is_none());

        let batch = take_failed_batch(Some("job-b")).expect("job-b 的失败项应保留");
        assert_eq!(batch.tasks.len(), 2);
        assert_eq!(batch.concurrency, 8);
        assert!(batch.use_mirror);
        // 取走后再取为空
        assert!(take_failed_batch(Some("job-b")).is_none());
    }

    /// 「连接详情」的分段快照：区间、已下载字节、速度与磁盘空间都要带到前端，
    /// 换阶段（回退单连接）或显式清空后不能残留旧分段
    #[test]
    fn segment_snapshot_tracks_ranges_speed_and_clears() {
        let progress = ProgressState::new("link");
        progress.set_disk_free(42 * 1024 * 1024 * 1024);
        progress.begin_segments(&[(0, 0, 999, 100), (1, 1000, 1999, 0)]);
        let snapshot = progress.snapshot();
        assert_eq!(snapshot.segments.len(), 2);
        assert_eq!(snapshot.segments[0].index, 0);
        assert_eq!(snapshot.segments[0].start, 0);
        assert_eq!(snapshot.segments[0].end, 999);
        assert_eq!(snapshot.segments[0].done, 100);
        assert_eq!(snapshot.segments[1].done, 0);
        assert_eq!(snapshot.disk_free, 42 * 1024 * 1024 * 1024);

        progress.set_segment_done(1, 500);
        assert_eq!(progress.snapshot().segments[1].done, 500);

        // 分段速度走和总速度相同的窗口采样
        {
            let mut segments = progress.segments.lock().unwrap();
            let base = Instant::now() - Duration::from_millis(300);
            segments[0].samples.clear();
            segments[0].samples.push_back((base, 0));
            segments[0]
                .samples
                .push_back((base + Duration::from_millis(200), 200 * 1024));
        }
        assert!(progress.snapshot().segments[0].speed > 0.0);

        // 进入新阶段（例如分块失败回退单连接）不再保留旧分段
        progress.begin_phase(1, 2000);
        assert!(progress.snapshot().segments.is_empty());
        progress.begin_segments(&[(0, 0, 1999, 0)]);
        progress.clear_segments();
        assert!(progress.snapshot().segments.is_empty());
    }

    /// 同一任务分多批下载时，失败项合并而不是互相覆盖
    #[test]
    fn failed_batches_merge_within_one_job() {
        reset_failed_batch("job-merge");
        store_failed_batch(FailedBatch {
            job: "job-merge".into(),
            tasks: vec![failed_task("x.jar")],
            concurrency: 4,
            use_mirror: false,
        });
        store_failed_batch(FailedBatch {
            job: "job-merge".into(),
            tasks: vec![failed_task("x.jar"), failed_task("y.jar")],
            concurrency: 6,
            use_mirror: false,
        });
        let batch = take_failed_batch(Some("job-merge")).unwrap();
        assert_eq!(batch.tasks.len(), 2);
        assert_eq!(batch.concurrency, 6);
    }

    /// 修复临时文件的下载失败不能污染全局「重试失败文件」批次
    #[test]
    fn untracked_download_failures_do_not_pollute_failed_batch() {
        let job = format!("repair-{}", std::process::id());
        reset_failed_batch(&job);
        // 先记录一批用户原有的失败下载，模拟已有重试列表
        store_failed_batch(FailedBatch {
            job: job.clone(),
            tasks: vec![failed_task("user.jar")],
            concurrency: 4,
            use_mirror: false,
        });

        // 修复通道（track=false）失败后不得改写已有批次
        record_failed_batch(
            false,
            &job,
            vec![failed_task("broken.jar.docl-repair.part")],
            1,
            false,
        );
        let batch = take_failed_batch(Some(&job)).expect("原有失败批次应保留");
        assert_eq!(batch.tasks.len(), 1);
        assert_eq!(batch.tasks[0].label, "user.jar");

        // 对照：普通下载（track=true）会登记失败任务
        record_failed_batch(true, &job, vec![failed_task("broken.jar")], 1, false);
        let batch = take_failed_batch(Some(&job)).expect("普通下载应登记失败任务");
        assert_eq!(batch.tasks.len(), 1);
        assert_eq!(batch.tasks[0].label, "broken.jar");

        // 空失败列表不应新建或清空批次
        record_failed_batch(true, &job, Vec::new(), 4, false);
        assert!(!has_failed_batch(Some(&job)));
        reset_failed_batch(&job);
    }

    /// 零星失败不应该把并发砍半，连续失败才降速
    #[test]
    fn adaptive_limit_only_drops_after_consecutive_failures() {
        let mut adaptive = AdaptiveLimit::new(16);
        adaptive.on_failure();
        adaptive.on_failure();
        adaptive.on_failure();
        assert_eq!(adaptive.limit, 16, "零星失败不应降并发");

        adaptive.on_success();
        adaptive.on_failure();
        adaptive.on_failure();
        adaptive.on_failure();
        assert_eq!(adaptive.limit, 16, "成功会重置连续失败计数");

        adaptive.on_failure();
        assert_eq!(adaptive.limit, 8);
    }

    /// 批次末尾不足 16 个文件时也要能恢复并发，不能一直卡在低并发
    #[test]
    fn adaptive_limit_recovers_at_the_tail() {
        let mut adaptive = AdaptiveLimit::new(16);
        for _ in 0..AdaptiveLimit::FAIL_DROP {
            adaptive.on_failure();
        }
        assert_eq!(adaptive.limit, 8);

        for _ in 0..AdaptiveLimit::OK_RECOVER {
            adaptive.on_success();
        }
        assert_eq!(adaptive.limit, 12, "连续成功后应恢复一档");

        for _ in 0..AdaptiveLimit::OK_RECOVER {
            adaptive.on_success();
        }
        assert_eq!(adaptive.limit, 16);
    }

    /// 逐个下载资源时不能每完成一个文件就扫一遍缓存目录
    #[test]
    fn prune_is_throttled_between_small_batches() {
        let now = Instant::now();
        assert!(prune_due(now, None));
        assert!(!prune_due(now, Some(now)));
        assert!(prune_due(
            now,
            now.checked_sub(PRUNE_INTERVAL + Duration::from_secs(1))
        ));
    }

    /// 降速有下限、恢复有上限
    #[test]
    fn adaptive_limit_stays_within_bounds() {
        let mut narrow = AdaptiveLimit::new(2);
        for _ in 0..20 {
            narrow.on_failure();
        }
        assert_eq!(narrow.limit, 2);

        let mut wide = AdaptiveLimit::new(64);
        for _ in 0..AdaptiveLimit::FAIL_DROP {
            wide.on_failure();
        }
        assert_eq!(wide.limit, 32);
        for _ in 0..100 {
            wide.on_success();
        }
        assert_eq!(wide.limit, 64);
    }

    /// 极简 HTTP/1.1 测试服务：按请求文本返回固定响应，用完即断
    async fn spawn_server(
        handler: Arc<dyn Fn(&str) -> Vec<u8> + Send + Sync>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 8192];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let response = handler(&request);
                    let _ = socket.write_all(&response).await;
                    let _ = socket.flush().await;
                });
            }
        });
        format!("http://{addr}/file")
    }

    fn response(status: &str, length: usize, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut text = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n{extra}\r\n"
        )
        .into_bytes();
        text.extend_from_slice(body);
        text
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("docl-download-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(PathBuf::from(format!("{}.part", path.display())));
        path
    }

    /// 服务端支持 Range：已有 .part 时从断点续传，拼出完整文件
    #[tokio::test]
    async fn resumes_from_existing_part() {
        let body = b"0123456789abcdef".to_vec();
        let full = body.clone();
        let url = spawn_server(Arc::new(move |request: &str| {
            if request.contains("Range: bytes=8-") {
                response(
                    "206 Partial Content",
                    full.len() - 8,
                    "Content-Range: bytes 8-15/16\r\n",
                    &full[8..],
                )
            } else {
                response("200 OK", full.len(), "", &full)
            }
        }))
        .await;

        let dest = temp_path("resume.bin");
        let part = PathBuf::from(format!("{}.part", dest.display()));
        std::fs::write(&part, b"01234567").unwrap();

        let mut progress = |_: u64, _: u64| {};
        download_stream(&reqwest::Client::new(), &[url], &dest, &mut progress)
            .await
            .expect("续传失败");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!part.exists(), "完成后应清理 .part");
    }

    /// 服务端不认 Range（回 200 整份）：必须丢弃旧 .part 重写，不能拼出脏数据
    #[tokio::test]
    async fn restarts_when_server_ignores_range() {
        let body = b"payload".to_vec();
        let full = body.clone();
        let url =
            spawn_server(Arc::new(move |_| response("200 OK", full.len(), "", &full))).await;
        let dest = temp_path("no-range.bin");
        let part = PathBuf::from(format!("{}.part", dest.display()));
        std::fs::write(&part, b"garbage").unwrap();

        let mut progress = |_: u64, _: u64| {};
        download_stream(&reqwest::Client::new(), &[url], &dest, &mut progress)
            .await
            .expect("整份重下失败");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
    }

    /// 第一个地址 500，应自动换到第二个候选地址
    #[tokio::test]
    async fn falls_back_to_second_url() {
        let body = b"second".to_vec();
        let full = body.clone();
        let bad = spawn_server(Arc::new(|_| response("500 Internal Server Error", 0, "", &[]))).await;
        let good =
            spawn_server(Arc::new(move |_| response("200 OK", full.len(), "", &full))).await;
        let dest = temp_path("fallback.bin");

        let mut progress = |_: u64, _: u64| {};
        download_stream(&reqwest::Client::new(), &[bad, good], &dest, &mut progress)
            .await
            .expect("换源失败");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
    }

    /// 竞速请求不能只试前 lanes 个候选：前两个都失败时还要补位尝试第三个
    #[tokio::test]
    async fn race_tries_candidates_beyond_lanes() {
        let body = b"third".to_vec();
        let full = body.clone();
        let bad1 =
            spawn_server(Arc::new(|_| response("500 Internal Server Error", 0, "", &[]))).await;
        let bad2 =
            spawn_server(Arc::new(|_| response("404 Not Found", 0, "", &[]))).await;
        let good =
            spawn_server(Arc::new(move |_| response("200 OK", full.len(), "", &full))).await;
        let result = race_targets(
            &reqwest::Client::new(),
            vec![bad1, bad2, good],
            "test",
            None,
            2,
            10,
        )
        .await
        .expect("竞速未继续尝试后续候选");
        assert_eq!(result, body);
    }

    /// 服务端声明 16 字节却提前断开：应报错且不落盘；
    /// 已收到的字节保留在 .part 里，供下次续传
    #[tokio::test]
    async fn rejects_short_body_and_keeps_part() {
        let url = spawn_server(Arc::new(|_| {
            // 声明 16 字节，实际只给 8 字节，然后正常结束
            response("200 OK", 16, "", b"12345678")
        }))
        .await;
        let dest = temp_path("short.bin");
        let part = PathBuf::from(format!("{}.part", dest.display()));

        let mut progress = |_: u64, _: u64| {};
        let result = download_stream(&reqwest::Client::new(), &[url], &dest, &mut progress).await;
        assert!(result.is_err(), "长度不符不应被当成成功");
        assert!(!dest.exists());
        assert_eq!(std::fs::read(&part).map(|data| data.len()).unwrap_or(0), 8);
    }

    /// `.part` 已经完整（上次下完但没改名）：不再发请求，直接校验后落盘
    #[tokio::test]
    async fn finalizes_complete_part_without_network() {
        let body = b"already-complete".to_vec();
        let sha1 = format!("{:x}", Sha1::digest(&body));
        let dest = temp_path("complete.bin");
        let part = PathBuf::from(format!("{}.part", dest.display()));
        std::fs::write(&part, &body).unwrap();

        let task = FileTask {
            alternates: Vec::new(),
            // 故意给一个连不上的地址，验证走的是本地完成分支
            url: "http://127.0.0.1:1/nope".into(),
            dest: dest.clone(),
            sha1: Some(sha1),
            size: body.len() as u64,
            label: "complete.bin".into(),
        };
        let progress = ProgressState::new("test");
        fetch_to_file(
            &reqwest::Client::new(),
            &task.url,
            None,
            &task,
            &progress,
            false,
            &AtomicBool::new(false),
        )
        .await
        .expect("已完成的 part 应直接落盘");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), body.len() as u64);
    }


    /// 失败重试时要把本次已计入的字节扣回，否则进度会虚高到 100%
    #[test]
    fn rollback_bytes_when_not_committed() {
        let progress = ProgressState::new("test");
        progress.bytes_done.store(1000, Ordering::Relaxed);
        {
            let mut tracker = ByteTracker::new(progress.as_ref());
            tracker.add(200);
            tracker.add(300);
            assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 1500);
            assert_eq!(tracker.written(), 500);
        }
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 1000);
    }

    #[test]
    fn keeps_bytes_when_committed() {
        let progress = ProgressState::new("test");
        {
            let mut tracker = ByteTracker::new(progress.as_ref());
            tracker.add(700);
            tracker.commit();
        }
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 700);
    }

    /// 旧清单没有文件长度，只能靠 SHA1 识别残缺缓存
    #[tokio::test]
    async fn sha1_matches_detects_corrupt_file() {
        let path = std::env::temp_dir().join(format!(
            "docl-sha1-{}.bin",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, b"hello").unwrap();
        let expected = format!("{:x}", Sha1::digest(b"hello"));
        assert!(sha1_matches(&path, &expected).await);
        assert!(!sha1_matches(
            &path,
            "0000000000000000000000000000000000000000"
        )
        .await);
        assert!(sha1_matches(&path, "").await);
        let _ = std::fs::remove_file(&path);
    }

    /// 分段下载的进度记账：未提交时扣回本次新增字节，已提交则保留
    #[test]
    fn byte_ledger_rolls_back_uncommitted_progress() {
        let progress = ProgressState::new("test");
        progress.begin_phase(1, 1000);
        progress.bytes_done.store(200, Ordering::Relaxed);
        {
            let ledger = ByteLedger::new(progress.clone());
            ledger.add(300);
            assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 500);
        }
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 200);

        let ledger = ByteLedger::new(progress.clone());
        ledger.add(400);
        ledger.commit();
        drop(ledger);
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 600);
    }

    /// 4MB 以上的文件在 download.rs 里也要走多连接分段：
    /// 服务端应收到多个 Range 请求，合并后文件完整、进度不重复计数、临时文件清干净
    #[tokio::test]
    async fn large_file_uses_segmented_download() {
        let body: Vec<u8> = (0..(4 * 1024 * 1024 + 123))
            .map(|value| (value % 251) as u8)
            .collect();
        let server_body = Arc::new(body.clone());
        let range_hits = Arc::new(AtomicU64::new(0));
        let hits = range_hits.clone();
        let full = server_body.clone();
        let url = spawn_server(Arc::new(move |request: &str| {
            let lower = request.to_ascii_lowercase();
            let range = lower.lines().find_map(|line| {
                line.strip_prefix("range: bytes=").and_then(|spec| {
                    let (start, end) = spec.trim().split_once('-')?;
                    Some((
                        start.trim().parse::<usize>().ok()?,
                        end.trim().parse::<usize>().ok()?,
                    ))
                })
            });
            match range {
                Some((start, end)) => {
                    hits.fetch_add(1, Ordering::Relaxed);
                    let end = end.min(full.len() - 1);
                    let slice = &full[start..=end];
                    let mut out = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nETag: \"seg-test\"\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len(),
                        slice.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(slice);
                    out
                }
                None => {
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nETag: \"seg-test\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(&full);
                    out
                }
            }
        }))
        .await;

        let dir = std::env::temp_dir().join(format!("docl-seg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("big.bin");
        let task = FileTask {
            url,
            alternates: Vec::new(),
            dest: dest.clone(),
            sha1: None,
            size: body.len() as u64,
            label: "big.bin".into(),
        };
        let progress = ProgressState::new("test");
        progress.begin_phase(1, body.len() as u64);
        set_segment_limit(4);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        fetch_to_file(
            &client,
            &task.url,
            None,
            &task,
            &progress,
            true,
            &AtomicBool::new(false),
        )
        .await
        .expect("分段下载失败");

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(
            range_hits.load(Ordering::Relaxed) >= 4,
            "应至少发出 4 个 Range 请求，实际 {}",
            range_hits.load(Ordering::Relaxed)
        );
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), body.len() as u64);
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["big.bin".to_string()], "不应残留分片文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 分段下载完成但哈希不匹配：要删除成品并把本次计入的进度扣回，不能虚高
    #[tokio::test]
    async fn segmented_hash_mismatch_rolls_back_progress() {
        let body: Vec<u8> = (0..(4 * 1024 * 1024 + 9))
            .map(|value| (value % 251) as u8)
            .collect();
        let full = Arc::new(body.clone());
        let url = spawn_server(Arc::new(move |request: &str| {
            let lower = request.to_ascii_lowercase();
            let range = lower.lines().find_map(|line| {
                line.strip_prefix("range: bytes=").and_then(|spec| {
                    let (start, end) = spec.trim().split_once('-')?;
                    Some((
                        start.trim().parse::<usize>().ok()?,
                        end.trim().parse::<usize>().ok()?,
                    ))
                })
            });
            match range {
                Some((start, end)) => {
                    let end = end.min(full.len() - 1);
                    let slice = &full[start..=end];
                    let mut out = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nETag: \"seg-hash\"\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len(),
                        slice.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(slice);
                    out
                }
                None => {
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nETag: \"seg-hash\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        full.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(&full);
                    out
                }
            }
        }))
        .await;

        let dir = std::env::temp_dir().join(format!("docl-seghash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("bad.bin");
        let task = FileTask {
            url,
            alternates: Vec::new(),
            dest: dest.clone(),
            sha1: Some("0000000000000000000000000000000000000000".into()),
            size: body.len() as u64,
            label: "bad.bin".into(),
        };
        let progress = ProgressState::new("test");
        progress.begin_phase(1, body.len() as u64);
        set_segment_limit(4);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let result = fetch_to_file(
            &client,
            &task.url,
            None,
            &task,
            &progress,
            true,
            &AtomicBool::new(false),
        )
        .await;
        assert!(result.is_err(), "哈希不匹配必须判失败");
        assert!(!dest.exists(), "校验失败的文件应删除");
        assert_eq!(
            progress.bytes_done.load(Ordering::Relaxed),
            0,
            "校验失败后进度应扣回"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 源站声称支持 Range 却始终回 200：分段失败后要回退单连接并完整落地
    #[tokio::test]
    async fn segmented_falls_back_to_single_when_range_ignored() {
        let body: Vec<u8> = (0..(4 * 1024 * 1024 + 7))
            .map(|value| (value % 251) as u8)
            .collect();
        let full = Arc::new(body.clone());
        let url = spawn_server(Arc::new(move |_| {
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                full.len()
            )
            .into_bytes();
            out.extend_from_slice(&full);
            out
        }))
        .await;

        let dir = std::env::temp_dir().join(format!("docl-segfb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("fallback.bin");
        let task = FileTask {
            url,
            alternates: Vec::new(),
            dest: dest.clone(),
            sha1: None,
            size: body.len() as u64,
            label: "fallback.bin".into(),
        };
        let progress = ProgressState::new("test");
        progress.begin_phase(1, body.len() as u64);
        set_segment_limit(4);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        fetch_to_file(
            &client,
            &task.url,
            None,
            &task,
            &progress,
            true,
            &AtomicBool::new(false),
        )
        .await
        .expect("回退单连接后应能下完");

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), body.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 清单没给体积且走断点续传时，bytes_total 要把已下载部分算上（206 的 Content-Length 只是剩余长度）
    #[tokio::test]
    async fn unknown_size_resume_adds_existing_part_to_total() {
        let body = b"0123456789abcdef".to_vec();
        let full = body.clone();
        let url = spawn_server(Arc::new(move |request: &str| {
            if request.contains("Range: bytes=8-") {
                response(
                    "206 Partial Content",
                    full.len() - 8,
                    "Content-Range: bytes 8-15/16\r\n",
                    &full[8..],
                )
            } else {
                response("200 OK", full.len(), "", &full)
            }
        }))
        .await;
        let dir = std::env::temp_dir().join(format!("docl-unknown-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("resume.bin");
        let part = PathBuf::from(format!("{}.part", dest.display()));
        std::fs::write(&part, &body[..8]).unwrap();
        let task = FileTask {
            url,
            alternates: Vec::new(),
            dest: dest.clone(),
            sha1: None,
            size: 0,
            label: "resume.bin".into(),
        };
        let progress = ProgressState::new("test");
        progress.begin_phase(1, 0);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        fetch_to_file(
            &client,
            &task.url,
            None,
            &task,
            &progress,
            true,
            &AtomicBool::new(false),
        )
        .await
        .expect("续传下载失败");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(
            progress.bytes_total.load(Ordering::Relaxed),
            body.len() as u64
        );
        assert_eq!(
            progress.bytes_done.load(Ordering::Relaxed),
            body.len() as u64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 清单没给体积时要用响应头补上 bytes_total，否则进度条一直是 0%
    #[tokio::test]
    async fn unknown_size_fills_bytes_total_from_headers() {
        let body = b"small-payload-without-manifest-size".to_vec();
        let full = body.clone();
        let url =
            spawn_server(Arc::new(move |_| response("200 OK", full.len(), "", &full))).await;
        let dir = std::env::temp_dir().join(format!("docl-unknown-size-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("unknown.bin");
        let task = FileTask {
            url,
            alternates: Vec::new(),
            dest: dest.clone(),
            sha1: None,
            size: 0,
            label: "unknown.bin".into(),
        };
        let progress = ProgressState::new("test");
        progress.begin_phase(1, 0);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        fetch_to_file(
            &client,
            &task.url,
            None,
            &task,
            &progress,
            true,
            &AtomicBool::new(false),
        )
        .await
        .expect("下载失败");
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(
            progress.bytes_total.load(Ordering::Relaxed),
            body.len() as u64
        );
        assert_eq!(
            progress.bytes_done.load(Ordering::Relaxed),
            body.len() as u64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
