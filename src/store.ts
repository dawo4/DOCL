import { computed, reactive, ref } from "vue";
import { confirm } from "@tauri-apps/plugin-dialog";
import {
  api,
  onGameExit,
  onGameLog,
  onInstallProgress,
  onMsLogin,
  onMsLoginAccount,
  type AccountView,
  type AccountSkin,
  type Config,
  type CustomTheme,
  type DeviceCode,
  type Favorite,
  type CfProject,
  type ImportFailure,
  type InstalledVersion,
  type InstanceMeta,
  type JavaInfo,
  type LogLine,
  type LinkResult,
  type PreflightIssue,
  type ProgressSnapshot,
  type SystemMemory,
  type SponsorItem,
  type TorrentResult,
  type UpdateInfo,
  type VersionSummary,
} from "./api";
import { formatBytes } from "./utils";
import { isUpdateJobKey, resolveUpdateTarget, updateJobKey } from "./update";

export type Page =
  | "home"
  | "versions"
  | "download"
  | "multiplayer"
  | "accounts"
  | "skins"
  | "instance"
  | "settings";

export type MultiplayerTab =
  | "hall"
  | "lan"
  | "room"
  | "sakura"
  | "direct"
  | "recent"
  | "server";

export type JobStatus =
  | "queued"
  | "running"
  | "paused"
  | "done"
  | "partial"
  | "failed"
  | "cancelled";

export interface DownloadJob {
  id: string;
  title: string;
  stage: string;
  status: JobStatus;
  progress: ProgressSnapshot | null;
  error: string | null;
  partial: boolean;
  createdAt: number;
  finishedAt: number | null;
  /// 去重键：同一版本/同一目标文件同时只允许一个任务
  key?: string;
  /// 部分完成时的重试方式：downloads=补下失败文件，deps=重新补前置
  retryKind?: "downloads" | "deps";
  /// 缺前置任务重试所需的信息
  retryContext?: { instanceId: string; path: string };
  /// 整合包导入没装上的文件（带项目信息）：任务卡片上可逐个补下或去项目页手动下载
  failures?: ImportFailure[];
  /// 任务结束后的说明，例如加载器暂不支持、内存建议
  notes?: string[];
}

/// 反馈类型：决定 Markdown 文案与打开哪个 Issue 表单
export type FeedbackKind =
  | "bug-crash"
  | "bug-download"
  | "bug-other"
  | "feature"
  | "optimization"
  | "question"
  | "discussion";

export interface FeedbackPrompt {
  kind: FeedbackKind;
  /// 崩溃 / 实例相关反馈带上版本，弹窗会附崩溃摘要
  versionId?: string | null;
  /// 崩溃页分享日志后带进来的链接
  logUrl?: string | null;
  /// 预填标题（GitHub 表单只支持 title，不支持 body）
  title?: string;
}

export const store = reactive({
  page: "home" as Page,
  /// 从启动台组件跳转到联机页时指定默认页签，联机页挂载后清空
  pendingMultiplayerTab: "" as "" | MultiplayerTab,
  /// 从局域网发现「用樱花分享」带入的本地端口，樱花联机面板挂载后清空
  pendingSakuraPort: null as number | null,
  /// 系统是否开启「减少动态效果」，由 App.vue 监听媒体查询同步
  reduceMotion: false,
  instanceId: null as string | null,
  /// 实例内容被外部改动（例如拖入导入）后自增，用于通知已打开的实例页刷新
  contentRevision: 0,

  metas: {} as Record<string, InstanceMeta>,
  communityContext: null as {
    kind: string;
    instanceId: string;
    gameVersion: string;
    loader: string;
    query?: string;
    projectId?: string;
    /// 从收藏页跳进来时直接打开的项目
    project?: CfProject;
    /// 与 kind 不同的实际安装分类，例如数据包需要带上目标世界
    installKind?: string;
  } | null,
  /// 社区资源收藏（本地 JSON），按收藏时间倒序
  favorites: [] as Favorite[],
  /// 从启动台组件跳到下载页时指定分类（例如 favorites）
  pendingDownloadCategory: "",
  /// 从启动台收藏组件跳转时直接打开的项目
  pendingFavorite: null as Favorite | null,
  config: null as Config | null,
  versions: [] as VersionSummary[],
  installed: [] as InstalledVersion[],
  /// 各游戏目录的版本数量，键为目录绝对路径
  dirCounts: {} as Record<string, number>,
  accounts: [] as AccountView[],
  javaList: [] as JavaInfo[],
  systemMemory: { total_mb: 0, available_mb: 0, recommended_mb: 0 } as SystemMemory,
  loadingVersions: false,
  progress: null as ProgressSnapshot | null,
  installingId: null as string | null,
  /// 下载中心的任务队列（运行 / 排队 / 暂停 / 完成 / 失败）
  jobs: [] as DownloadJob[],
  log: [] as LogLine[],
  /// 运行日志弹窗是否打开
  logPanel: false,
  /// 截图/录屏时遮挡账号 UUID 等标识（仅开发模式生效）
  maskIds: false,
  gameRunning: false,
  runningVersionId: null as string | null,
  /// 当前游戏根进程 PID，用于忽略旧会话迟到的 game-exit 事件
  runningPid: null as number | null,
  stoppedByUser: false,
  crashOpen: false,
  crashVersionId: null as string | null,
  crashExitCode: null as number | null,
  /// 统一反馈弹窗；null 表示关闭
  feedbackPrompt: null as FeedbackPrompt | null,
  backgroundUrl: "",
  backgroundPreset: "",
  downloadPanel: "hidden" as "hidden" | "open" | "ball",
  lastProgress: null as ProgressSnapshot | null,
  lastJobTitle: "",
  lastJobError: null as string | null,
  /// 任务完成但有文件没下载成功：界面显示「部分完成」而不是「安装失败」
  lastJobPartial: false,
  accountSkin: null as AccountSkin | null,
  /// 当前账号生效披风的 data URL，给账号页 3D 预览用
  accountCape: "",
  defaultSkin: "",
  skinLoading: false,
  skinEditorOpen: false,
  toast: null as { text: string; kind: "ok" | "err" } | null,
  msLogin: null as {
    code: DeviceCode | null;
    status: "loading" | "waiting" | "ok" | "err";
    message?: string;
  } | null,
  /// Java 检查弹窗：missing = 没有可用运行时；mismatch = 手动指定的 Java 与版本需求不符
  javaPrompt: null as null | {
    kind: "missing" | "mismatch";
    message: string;
    required?: number;
    current?: number;
    /// 触发这次启动的版本：弹窗里一键装完 Java 后重启它
    versionId?: string;
    /// 「仍然启动」时重跑这次启动（跳过预检）
    retry?: () => void;
  },
  /// 启动前自检弹窗
  preflightPrompt: null as null | {
    versionId: string;
    issues: PreflightIssue[];
    blocking: boolean;
    /// 「仍然启动」时重跑这次启动（跳过自检）
    retry: () => void;
  },
  /// 打开设置页时要定位的分类（打开后被设置页消费并清空）
  settingsFocus: null as string | null,
  /// PCL 式安装向导：选择 MC 版本 + 加载器后一次装好
  installWizardOpen: false,
  /// 启动次数达到节点时出现的支持提示；点「下次一定」后顺延到下一个节点
  supportPrompt: null as null | { launches: number; nextAt: number },
});

export const selectedVersion = computed<InstalledVersion | null>(() => {
  const id = store.config?.selected_version;
  return store.installed.find((v) => v.id === id) ?? store.installed[0] ?? null;
});

export const selectedAccount = computed<AccountView | null>(() => {
  const id = store.config?.selected_account;
  return store.accounts.find((a) => a.id === id) ?? store.accounts[0] ?? null;
});

export interface StartupUpdate {
  info: UpdateInfo;
  /// 已下载好的更新包路径；null 表示还没下载
  path: string | null;
  /// 按当前版本形态选出的更新包地址（安装版用安装包，便携版优先便携包）
  targetUrl: string;
  /// 目标包是否为便携压缩包（决定原地替换还是跑安装器）
  portable: boolean;
  /// 对应更新包的 SHA256，空字符串表示清单未提供
  sha256: string;
}

/// 启动时检查到 / 设置页手动检查到的可用更新，主界面提示条与设置页共用
export const startupUpdate = ref<StartupUpdate | null>(null);

/// 按版本形态登记一次可用更新，返回同一条记录供调用方继续使用
export function beginUpdateCheck(info: UpdateInfo, portable: boolean): StartupUpdate {
  const target = resolveUpdateTarget(info, portable);
  const entry: StartupUpdate = {
    info,
    path: null,
    targetUrl: target.url,
    portable: target.portable,
    sha256: target.sha256,
  };
  startupUpdate.value = entry;
  return entry;
}

/// 当前最近一次启动器更新下载任务（用于主界面提示条与设置页展示进度）
export function updateJob() {
  const latest = startupUpdate.value?.info.latest ?? "";
  return (
    [...store.jobs]
      .reverse()
      .find(
        (job) =>
          isUpdateJobKey(job.key) &&
          (!latest || !!job.key?.startsWith(`launcher-update:${latest}:`))
      ) ?? null
  );
}

/// 把启动器更新包放进统一下载队列：支持进度、暂停/取消与失败重试。
/// 不自动弹出下载面板，由主界面提示条和设置页内联展示进度。
export async function downloadLauncherUpdate(): Promise<string | null> {
  const current = startupUpdate.value;
  if (!current) return null;
  if (current.path) return current.path;
  const { info, targetUrl, sha256 } = current;
  const path = await enqueueJob<string>({
    title: `启动器更新 v${info.latest}`,
    stage: "update",
    message: `准备下载启动器更新 v${info.latest}…`,
    doneMessage: `启动器更新 v${info.latest} 已下载`,
    errorPrefix: "启动器更新下载失败",
    key: updateJobKey(info.latest, targetUrl),
    openPanel: false,
    run: async (jobId) => {
      const downloaded = await api.updateDownload(
        targetUrl,
        info.latest,
        sha256 || null,
        jobId
      );
      // 无论首次下载还是从下载面板重试，成功后都把路径回填到共享状态
      if (downloaded && startupUpdate.value?.info.latest === info.latest) {
        startupUpdate.value = { ...startupUpdate.value, path: downloaded };
      }
      return downloaded;
    },
  });
  return path ?? null;
}

/// 确认后安装已下载的启动器更新：便携版原地替换，安装版以被动模式自动安装并重启
export async function installLauncherUpdate(): Promise<void> {
  const current = startupUpdate.value;
  if (!current?.path) {
    throw new Error("更新包尚未下载完成");
  }
  const ok = await confirm(
    current.portable
      ? "将关闭启动器、替换程序文件后自动重启。\n配置、账号与游戏数据都在程序目录内，不受影响。"
      : "将关闭启动器，以被动模式完成安装并自动重启。\n配置、账号与游戏数据不受影响。",
    { title: "安装启动器更新", kind: "info" }
  );
  if (!ok) return;
  if (current.portable) {
    await api.portableUpdateInstall(current.path, current.sha256 || null);
  } else {
    await api.updateInstall(current.path, current.sha256 || null);
  }
}

let toastTimer: number | undefined;

export function notify(text: string, kind: "ok" | "err" = "ok") {
  store.toast = { text, kind };
  if (toastTimer) window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => {
    store.toast = null;
  }, 3200);
}

export async function refreshConfig() {
  store.config = await api.getConfig();
}

export async function refreshInstalled() {
  store.installed = await api.installedVersions();
}

export async function refreshInstanceMetas() {
  try {
    store.metas = await api.instanceMetas();
  } catch {
    store.metas = {};
  }
}

export async function refreshDirCounts() {
  try {
    store.dirCounts = await api.gameDirVersionCounts();
  } catch {
    store.dirCounts = {};
  }
}

function normalizeDir(path: string) {
  return path.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
}

export function sameDir(a: string, b: string) {
  return normalizeDir(a) === normalizeDir(b);
}

/// 切换活跃游戏目录；当前版本不在新目录时自动选中该目录第一个版本，
/// 避免首页和状态栏出现「无当前版本」。
export async function switchGameDir(path: string) {
  const dirs = store.config?.game_dirs ?? [];
  const target = dirs.find((entry) => sameDir(entry.path, path));
  const label = target?.name ?? path;
  if (store.config && sameDir(store.config.game_dir, path)) return;
  try {
    store.config = await api.switchGameDir(path);
    store.instanceId = null;
    await Promise.all([refreshInstalled(), refreshInstanceMetas(), refreshDirCounts()]);
    const current = store.config?.selected_version;
    if (!store.installed.some((item) => item.id === current)) {
      await saveConfig({ selected_version: store.installed[0]?.id ?? null });
    }
    notify(`已切换到 ${label}`);
  } catch (err) {
    notify(`切换目录失败：${String(err)}`, "err");
  }
}

export function openInstance(id: string) {
  store.instanceId = id;
  store.page = "instance";
}

/// 打开崩溃分析弹层；不传版本时优先用正在运行或当前选中的版本。
export function openCrashDialog(versionId?: string | null, exitCode: number | null = null) {
  const target = versionId ?? store.runningVersionId ?? selectedVersion.value?.id ?? null;
  if (!target) {
    notify("请先选择一个游戏版本", "err");
    return;
  }
  store.crashVersionId = target;
  store.crashExitCode = exitCode;
  store.crashOpen = true;
}

/// 打开统一反馈弹窗：环境信息自动整理，用户确认后再复制 / 打开表单。
export function openFeedback(input: FeedbackPrompt) {
  store.feedbackPrompt = input;
}

/// 从版本设置跳到下载页，并带上当前实例的版本与加载器。
export function openCommunity(  kind: string,
  instanceId: string,
  gameVersion: string,
  loader: string,
  installKind?: string,
  query?: string
) {
  store.communityContext = { kind, instanceId, gameVersion, loader, installKind, query };
  store.page = "download";
}

/// 支持提示：顺延到下一个启动次数节点
export async function dismissSupportPrompt() {
  store.supportPrompt = null;
  try {
    await api.supportDismiss();
  } catch {
    // 写失败只是下次还会提示，不影响使用
  }
}

/// 支持提示：用户点了「我这就去」，此后不再提示
export async function confirmSupportPrompt() {
  store.supportPrompt = null;
  try {
    await api.supportConfirm();
  } catch {
    // 同上：失败只影响下次是否再提示
  }
}

/// 远程赞助墙名单：一次会话只成功拉取一次；失败后 60 秒内不再重试，
/// 避免每次切到关于页都等 jsDelivr + raw 两轮 10 秒超时
let sponsorsCache: SponsorItem[] | null = null;
const SPONSORS_RETRY_MS = 60_000;
let sponsorsFailedAt = 0;

export async function fetchSponsors(): Promise<SponsorItem[]> {
  if (sponsorsCache !== null) return sponsorsCache;
  if (sponsorsFailedAt && Date.now() - sponsorsFailedAt < SPONSORS_RETRY_MS) return [];
  try {
    const view = await api.sponsorsList();
    if (view.items.length || view.source === "remote") {
      sponsorsCache = view.items;
      sponsorsFailedAt = 0;
      return sponsorsCache;
    }
    // 远端拿不到（退回本地缓存或空）时做一次短时间负缓存
    sponsorsFailedAt = Date.now();
  } catch {
    // 远端不可用时由调用方使用内置名单
    sponsorsFailedAt = Date.now();
  }
  return [];
}

export async function refreshAccounts() {
  store.accounts = await api.getAccounts();
  await loadSelectedSkin();
}

export async function loadSelectedSkin() {
  const account = selectedAccount.value;
  if (!account) {
    store.accountSkin = null;
    store.accountCape = "";
    return;
  }
  store.skinLoading = true;
  try {
    // 披风失败不影响皮肤预览，单独兜底
    const [skin, cape] = await Promise.all([
      api.getAccountSkin(account.id),
      api.accountCapePreview(account.id).catch(() => null),
    ]);
    // 请求期间切了账号：旧响应不能覆盖新账号的皮肤
    if (selectedAccount.value?.id !== account.id) return;
    store.accountSkin = skin;
    store.accountCape = cape ?? "";
  } catch {
    if (selectedAccount.value?.id !== account.id) return;
    store.accountSkin = null;
    store.accountCape = "";
  } finally {
    if (selectedAccount.value?.id === account.id) store.skinLoading = false;
  }
}

/// 账号列表头像用的完整皮肤：优先走启动器自己的皮肤获取（正版账号走 Mojang，
/// 网络差时后端还有本地缓存），不再依赖 mc-heads / crafatar 这类第三方站点。
const avatarSkins = new Map<string, Promise<string>>();

/// 换角色 / 换肤后清掉头像缓存，下次渲染重新取
export function invalidateAvatarSkin(accountId: string) {
  avatarSkins.delete(accountId);
}

/// 站外换肤（LittleSkin 等）后无法确定具体账号，直接清空整批缓存
export function clearAvatarSkinCache() {
  avatarSkins.clear();
}

export function accountAvatarSkin(accountId: string): Promise<string> {
  if (selectedAccount.value?.id === accountId && store.accountSkin?.data_url) {
    return Promise.resolve(store.accountSkin.data_url);
  }
  const cached = avatarSkins.get(accountId);
  if (cached) return cached;
  const task = api
    .getAccountSkin(accountId)
    .then((skin) => (skin.source === "default" ? "" : skin.data_url))
    .catch(() => "");
  avatarSkins.set(accountId, task);
  // 失败不长期缓存：下次渲染可以重试（成功时才保留整个会话）
  void task.then((url) => {
    if (!url) avatarSkins.delete(accountId);
  });
  return task;
}

export async function refreshJava() {
  store.javaList = await api.detectJava();
}export async function refreshVersions(force = false) {
  if (store.loadingVersions) return;
  store.loadingVersions = true;
  try {
    store.versions = await api.fetchVersions(force);
  } catch (err) {
    notify(`获取版本列表失败：${String(err)}`, "err");
  } finally {
    store.loadingVersions = false;
  }
}

/// 配置保存串行队列：避免便签、简洁模式、布局编辑等并发保存用旧快照互相覆盖
let configSaveQueue: Promise<unknown> = Promise.resolve();

async function performSaveConfig(
  patch: Partial<Config>,
  refresh: boolean
): Promise<Config | null> {
  if (!store.config) return null;
  // 在任务真正执行时再合并最新 store.config，队列里排队的旧补丁不会覆盖后来写入的字段
  const next = { ...store.config, ...patch };
  try {
    store.config = await api.saveConfig(next);
    applyTheme(store.config.theme);
    if (refresh) {
      await refreshInstalled();
      await refreshJava();
    }
    return store.config;
  } catch (err) {
    notify(`保存设置失败：${String(err)}`, "err");
    return null;
  }
}

function enqueueSaveConfig(
  patch: Partial<Config>,
  refresh: boolean
): Promise<Config | null> {
  const task = configSaveQueue.then(() => performSaveConfig(patch, refresh));
  configSaveQueue = task.catch(() => null);
  return task;
}

export async function saveConfig(patch: Partial<Config>, refresh = true): Promise<boolean> {
  return (await enqueueSaveConfig(patch, refresh)) !== null;
}

/// 走同一串行队列保存并返回落盘后的配置；设置页自动保存用它提交局部字段
export function saveConfigResult(
  patch: Partial<Config>,
  refresh = false
): Promise<Config | null> {
  return enqueueSaveConfig(patch, refresh);
}

/// 收藏列表：读取失败时保留内存里的旧值，不打扰资源浏览
export async function refreshFavorites() {
  try {
    store.favorites = await api.favoritesList();
  } catch {
    // 收藏文件损坏或不可读时按空处理
  }
}

export function isFavorite(project: { id: string; source: string }) {
  return store.favorites.some(
    (item) => item.id === project.id && item.source === project.source
  );
}

/// 切换收藏状态：kind 为资源分类（mods / modpacks 等），返回切换后是否已收藏
export async function toggleFavorite(
  kind: string,
  project: Omit<Favorite, "kind" | "added_at">
) {
  try {
    const added = await api.favoritesToggle({ ...project, kind, added_at: 0 });
    await refreshFavorites();
    notify(added ? "已加入收藏" : "已取消收藏");
    return added;
  } catch (err) {
    notify(`收藏失败：${String(err)}`, "err");
    return false;
  }
}

/// 自定义主题会写这些内联变量；切回内置主题时要全部清掉
const CUSTOM_THEME_VARS = [
  "--paper",
  "--paper-2",
  "--panel",
  "--panel-2",
  "--walnut",
  "--walnut-deep",
  "--walnut-light",
  "--moss",
  "--moss-bright",
  "--moss-soft",
  "--amber",
  "--danger",
  "--danger-soft",
  "--ink",
  "--ink-soft",
  "--muted",
  "--line",
  "--line-strong",
  "--hover",
  "--glass-rgb",
  "--bar-a",
  "--bar-b",
  "--hero-a",
  "--hero-b",
  "--hero-c",
  "--btn-a",
  "--btn-b",
  "--btn-c",
  "--btn-border",
  "--btn-fg",
  "--accent-rgb",
  "--ambient-a",
  "--ambient-b",
];

function isHexColor(value: string) {
  return /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.test(value);
}

/// 解析 #rgb / #rrggbb，供派生 rgba 用
function hexToRgb(value: string): [number, number, number] | null {
  const clean = value.replace("#", "").trim();
  const full =
    clean.length === 3
      ? clean
          .split("")
          .map((ch) => ch + ch)
          .join("")
      : clean;
  if (full.length !== 6 || /[^0-9a-f]/i.test(full)) return null;
  const num = Number.parseInt(full, 16);
  return [(num >> 16) & 255, (num >> 8) & 255, num & 255];
}

function clearCustomTheme() {
  const root = document.documentElement;
  for (const name of CUSTOM_THEME_VARS) root.style.removeProperty(name);
  root.style.removeProperty("color-scheme");
}

/// 按一个自定义主题的关键色派生整套变量，写成内联样式盖住内置主题
export function applyCustomTheme(theme: CustomTheme) {
  const root = document.documentElement;
  const pick = (value: string, fallback: string) =>
    isHexColor(value) ? value : fallback;
  const paper = pick(theme.paper, "#f4ebdd");
  const panel = pick(theme.panel, "#fffdf6");
  const primary = pick(theme.primary, "#6f4224");
  const accent = pick(theme.accent, "#5e7b49");
  const title = pick(theme.title, "#462812");
  const text = pick(theme.text, "#2b2118");
  const muted = pick(theme.muted, "#96836d");
  const line = pick(theme.line, "#e4d5bb");

  const set = (name: string, value: string) => root.style.setProperty(name, value);
  set("--paper", paper);
  set("--paper-2", `color-mix(in srgb, ${paper} 93%, ${text})`);
  set("--panel", panel);
  set("--panel-2", `color-mix(in srgb, ${panel} 92%, ${text})`);
  set("--walnut", primary);
  set("--walnut-deep", title);
  set("--walnut-light", `color-mix(in srgb, ${primary} 55%, #fff)`);
  set("--moss", accent);
  set("--moss-bright", `color-mix(in srgb, ${accent} 62%, #fff)`);
  set("--moss-soft", `color-mix(in srgb, ${accent} 16%, ${paper})`);
  set("--amber", `color-mix(in srgb, ${accent} 30%, #d9a05b)`);
  set("--danger", `color-mix(in srgb, #a34e36 78%, ${text})`);
  set("--danger-soft", `color-mix(in srgb, #a34e36 18%, ${panel})`);
  set("--ink", text);
  set("--ink-soft", `color-mix(in srgb, ${text} 74%, ${paper})`);
  set("--muted", muted);
  set("--line", line);
  set("--line-strong", `color-mix(in srgb, ${line} 58%, ${text})`);
  set("--hover", `color-mix(in srgb, ${paper} 88%, ${accent})`);

  const panelRgb = hexToRgb(panel) ?? [255, 253, 246];
  const primaryRgb = hexToRgb(primary) ?? [111, 66, 36];
  const accentRgb = hexToRgb(accent) ?? [94, 123, 73];
  const amberRgb = hexToRgb("#d9a05b") ?? [217, 160, 91];
  const paperRgb = hexToRgb(paper) ?? [244, 235, 221];
  // 深色底的自定义主题让原生控件 / 滚动条也切到深色
  const paperLum =
    0.2126 * paperRgb[0] + 0.7152 * paperRgb[1] + 0.0722 * paperRgb[2];
  root.style.colorScheme = paperLum < 120 ? "dark" : "light";
  set("--glass-rgb", `${panelRgb[0]}, ${panelRgb[1]}, ${panelRgb[2]}`);
  set("--accent-rgb", `${accentRgb[0]}, ${accentRgb[1]}, ${accentRgb[2]}`);
  set("--ambient-a", `${amberRgb[0]}, ${amberRgb[1]}, ${amberRgb[2]}`);
  set("--ambient-b", `${accentRgb[0]}, ${accentRgb[1]}, ${accentRgb[2]}`);

  set("--bar-a", `color-mix(in srgb, ${panel} 96%, ${accent})`);
  set("--bar-b", `color-mix(in srgb, ${panel} 90%, ${accent})`);
  set("--hero-a", panel);
  set("--hero-b", `color-mix(in srgb, ${panel} 93%, ${accent})`);
  set("--hero-c", `color-mix(in srgb, ${panel} 86%, ${accent})`);

  set("--btn-a", `color-mix(in srgb, ${primary} 78%, #fff)`);
  set("--btn-b", primary);
  set("--btn-c", `color-mix(in srgb, ${primary} 74%, #000)`);
  set("--btn-border", `color-mix(in srgb, ${primary} 58%, #000)`);
  // 浅色主色上按钮要用深色字
  const light =
    0.2126 * primaryRgb[0] + 0.7152 * primaryRgb[1] + 0.0722 * primaryRgb[2] > 150;
  set("--btn-fg", light ? "#2b2118" : "#fff8ea");
}

/// 当前是否允许界面动效：主开关、低内存、系统「减少动态效果」
export function motionAllowed() {
  const cfg = store.config;
  if (!cfg) return true;
  if (!cfg.animations || cfg.low_memory) return false;
  return !(cfg.animations_follow_system && store.reduceMotion);
}

export function applyTheme(theme?: string | null, customThemes?: CustomTheme[]) {
  const root = document.documentElement;
  const value = theme || "paper";
  const list = customThemes ?? store.config?.custom_themes ?? [];
  const id = value.startsWith("custom:") ? value.slice(7) : "";
  const custom = id ? list.find((item) => item.id === id) : undefined;
  if (custom) {
    // 先用橡木主题兜底，自定义主题没覆盖到的变量也能拿到合理值
    root.dataset.theme = "paper";
    applyCustomTheme(custom);
    return;
  }
  root.dataset.theme = id ? "paper" : value;
  clearCustomTheme();
}

export async function loadBackground() {
  // 文件夹模式优先：每次启动随机挑一张（PCL 式）
  const dir = store.config?.background_dir;
  if (dir) {
    store.backgroundPreset = "";
    try {
      const picked = await api.pickBackgroundRandom(dir);
      store.backgroundUrl = picked ? await api.backgroundDataUrl(picked) : "";
    } catch {
      store.backgroundUrl = "";
    }
    return;
  }
  const path = store.config?.background_image;
  if (!path) {
    store.backgroundUrl = "";
    store.backgroundPreset = "";
    return;
  }
  if (path.startsWith("builtin:")) {
    store.backgroundPreset = path.slice("builtin:".length);
    store.backgroundUrl = "";
    return;
  }
  store.backgroundPreset = "";
  try {
    store.backgroundUrl = await api.backgroundDataUrl(path);
  } catch {
    store.backgroundUrl = "";
  }
}

/// 背景文件夹模式下「换一张」：重新随机挑选一张
export async function shuffleBackground() {
  const dir = store.config?.background_dir;
  if (!dir) return;
  try {
    const picked = await api.pickBackgroundRandom(dir);
    store.backgroundUrl = picked ? await api.backgroundDataUrl(picked) : "";
    notify("已换一张背景");
  } catch (err) {
    notify(`换背景失败：${String(err)}`, "err");
  }
}

/// 同时运行的下载任务上限；其余任务在队列里等待
export const MAX_PARALLEL_JOBS = 2;

interface JobSpec {
  title: string;
  stage: string;
  message: string;
  doneMessage?: string;
  errorPrefix?: string;
  /// 去重键：同键的任务还在队列/运行时不重复入队
  key?: string;
  /// 是否在入队时自动打开下载面板（默认 true；启动器更新等内联进度任务可关掉）
  openPanel?: boolean;
  run: (jobId: string, job: DownloadJob) => Promise<unknown>;
}

const jobSpecs = new Map<string, JobSpec>();
const jobResolvers = new Map<string, (value: unknown) => void>();
const jobCancelFlags = new Map<string, boolean>();
let jobSeq = 0;

function primeSnapshot(stage: string, message: string, job: string): ProgressSnapshot {
  return {
    job,
    stage,
    message,
    steps: [{ label: message, done: false, percent: 0 }],
    files_done: 0,
    files_total: 0,
    bytes_done: 0,
    bytes_total: 0,
    elapsed_ms: 0,
    bytes_per_sec: 0,
    overall: 0,
    active: true,
    paused: false,
    segments: [],
    disk_free: 0,
    speed_limit: 0,
  };
}

/// 真正在下载的任务；暂停的任务不占并发槽位，让排队任务先跑
function runningJobs() {
  return store.jobs.filter((job) => job.status === "running");
}

function pausedJobs() {
  return store.jobs.filter((job) => job.status === "paused");
}

function syncInstalling() {
  // 链接下载 / BT 下载 / 启动器更新不占用「正在安装」状态，
  // 否则会把版本/整合包的安装按钮一起禁用
  const active = [...runningJobs(), ...pausedJobs()].find(
    (job) => job.stage !== "link" && job.stage !== "bt" && job.stage !== "update"
  );
  store.installingId = active?.title ?? null;
}

export function jobById(id: string) {
  return store.jobs.find((job) => job.id === id) ?? null;
}

/// 读取任务当前状态；包一层函数绕过 TS 对属性赋值的字面量收窄
function currentStatus(job: DownloadJob): JobStatus {
  return job.status;
}

/// 排空队列：有空位就启动下一个
export function scheduleJobs() {
  let free = MAX_PARALLEL_JOBS - runningJobs().length;
  for (const job of store.jobs) {
    if (free <= 0) break;
    if (job.status !== "queued") continue;
    free -= 1;
    void startJob(job);
  }
  syncInstalling();
}

async function startJob(job: DownloadJob) {
  const spec = jobSpecs.get(job.id);
  if (!spec || job.status !== "queued") return;
  job.status = "running";
  job.error = null;
  job.partial = false;
  job.finishedAt = null;
  job.progress = primeSnapshot(job.stage, spec.message, job.id);
  syncInstalling();
  try {
    const result = await spec.run(job.id, job);
    // 任务运行期间状态可能被取消按钮改写，这里用函数取一次最新值避免类型收窄
    const after = currentStatus(job);
    if (after !== "cancelled") {
      job.status = job.partial ? "partial" : "done";
    }
    if (spec.doneMessage && currentStatus(job) !== "cancelled") notify(spec.doneMessage);
    if (currentStatus(job) === "done") jobSpecs.delete(job.id);
    jobResolvers.get(job.id)?.(result);
  } catch (err) {
    const cancelled = jobCancelFlags.get(job.id) || currentStatus(job) === "cancelled";
    job.status = cancelled ? "cancelled" : "failed";
    job.error = cancelled ? "已取消" : String(err);
    if (!cancelled) notify(`${spec.errorPrefix ?? "任务失败"}：${job.error}`, "err");
    jobResolvers.get(job.id)?.(undefined);
  } finally {
    job.finishedAt = Date.now();
    jobResolvers.delete(job.id);
    jobCancelFlags.delete(job.id);
    syncInstalling();
    scheduleJobs();
  }
}

/// 把一次下载/安装登记成任务：有空位立即开始，否则排队
export function enqueueJob<T>(
  spec: Omit<JobSpec, "run"> & { run: (jobId: string, job: DownloadJob) => Promise<T> }
): Promise<T | undefined> {
  // 同一版本/同一文件重复入队会并发写同一个 .part，直接挡掉
  if (spec.key) {
    const existing = store.jobs.find(
      (job) =>
        job.key === spec.key &&
        (job.status === "queued" || job.status === "running" || job.status === "paused")
    );
    if (existing) {
      notify(`「${existing.title}」已在任务队列中`, "err");
      return Promise.resolve(undefined);
    }
  }
  const id = `job-${Date.now().toString(36)}-${++jobSeq}`;
  const job: DownloadJob = {
    id,
    title: spec.title,
    stage: spec.stage,
    status: "queued",
    progress: primeSnapshot(spec.stage, spec.message, id),
    error: null,
    partial: false,
    createdAt: Date.now(),
    finishedAt: null,
    key: spec.key,
  };
  store.jobs.push(job);
  jobSpecs.set(id, spec as JobSpec);
  jobCancelFlags.set(id, false);
  if (spec.openPanel !== false && store.downloadPanel === "hidden") {
    store.downloadPanel = "open";
  }
  return new Promise<T | undefined>((resolve) => {
    jobResolvers.set(id, resolve as (value: unknown) => void);
    scheduleJobs();
  });
}

export async function pauseJob(id: string) {
  const job = jobById(id);
  if (!job || job.status !== "running") return;
  try {
    await api.pauseJob(id);
    job.status = "paused";
    // 让出并发槽位，排队任务可以立刻开始
    scheduleJobs();
  } catch (err) {
    notify(`暂停失败：${String(err)}`, "err");
  }
}

/// 批量暂停/继续：下载页任务面板用
export async function pauseAllJobs() {
  for (const job of runningJobs()) {
    if (job.status === "running") await pauseJob(job.id);
  }
}

export async function resumeAllJobs() {
  for (const job of [...store.jobs]) {
    if (job.status === "paused") await resumeJob(job.id);
  }
}

export async function resumeJob(id: string) {
  const job = jobById(id);
  if (!job || job.status !== "paused") return;
  // 暂停不占槽位，恢复时若并行数已满，只能继续等待
  if (runningJobs().length >= MAX_PARALLEL_JOBS) {
    notify(`已有 ${MAX_PARALLEL_JOBS} 个任务在下载，请先暂停或取消一个`, "err");
    return;
  }
  try {
    await api.resumeJob(id);
    job.status = "running";
  } catch (err) {
    notify(`继续失败：${String(err)}`, "err");
  }
}

export async function cancelJob(id: string) {
  const job = jobById(id);
  if (!job) return;
  if (job.status === "queued") {
    job.status = "cancelled";
    job.error = "已取消";
    job.finishedAt = Date.now();
    jobResolvers.get(id)?.(undefined);
    jobResolvers.delete(id);
    scheduleJobs();
    return;
  }
  jobCancelFlags.set(id, true);
  job.status = "cancelled";
  try {
    await api.cancelInstall(id);
  } catch {
    // 任务可能已经结束，忽略
  }
}

export function retryJob(id: string) {
  const spec = jobSpecs.get(id);
  if (!spec) {
    notify("该任务无法重试", "err");
    return;
  }
  dismissJob(id);
  void enqueueJob(spec);
}

export function dismissJob(id: string) {
  const job = jobById(id);
  if (!job) return;
  if (job.status === "running" || job.status === "paused") {
    void cancelJob(id);
  }
  jobSpecs.delete(id);
  jobResolvers.delete(id);
  jobCancelFlags.delete(id);
  store.jobs = store.jobs.filter((item) => item.id !== id);
  syncInstalling();
}

export function clearFinishedJobs() {
  for (const job of [...store.jobs]) {
    if (job.status !== "running" && job.status !== "paused" && job.status !== "queued") {
      dismissJob(job.id);
    }
  }
}


export function installVersion(id: string) {
  return enqueueJob({
    title: id,
    stage: "install",
    message: `准备安装 ${id}…`,
    doneMessage: `${id} 安装完成`,
    errorPrefix: "安装失败",
    key: `version:${id}`,
    run: async (jobId) => {
      const installed = await api.installVersion(id, jobId);
      await refreshInstalled();
      await refreshConfig();
      return installed;
    },
  });
}

export function installLoader(
  versionId: string,
  loader: string,
  loaderVersion?: string,
  merge?: boolean
) {
  return enqueueJob({
    title: `${versionId} · ${loader}${loaderVersion ? ` ${loaderVersion}` : ""}`,
    stage: "install",
    message: `准备安装 ${loader}…`,
    doneMessage: `${loader} 安装完成`,
    errorPrefix: "安装失败",
    key: `loader:${versionId}:${loader}`,
    run: async (jobId) => {
      let installed: InstalledVersion;
      try {
        installed = await api.installLoader(versionId, loader, loaderVersion, jobId, merge);
      } catch (err) {
        // Cleanroom 等自包含加载器缺 Java 时后端返回 NEED_JAVA:<大版本>，
        // 交给统一的 Java 弹窗，不自动重试安装（避免连着两次大下载）
        const match = String(err).match(/NEED_JAVA:(\d+)/);
        if (match) {
          store.javaPrompt = {
            kind: "missing",
            message: `安装 ${loader} 需要 Java ${match[1]}，安装完成后请重新点击安装`,
            required: Number(match[1]),
          };
          // 任务照实标记为失败：什么都没装，不能显示成「安装完成」
          throw new Error(`需要 Java ${match[1]}，请先安装后重试`);
        }
        throw err;
      }
      if (installed.warning) notify(installed.warning, "err");
      await refreshInstalled();
      await refreshConfig();
      return installed;
    },
  });
}

/// 重装加载器：清理损坏的版本目录后按原加载器版本重装，实例文件不受影响
export async function reinstallLoader(versionId: string) {
  const result = await enqueueJob<boolean>({
    title: "重装加载器",
    stage: "install",
    message: "准备重装加载器…",
    doneMessage: "加载器已重装",
    errorPrefix: "重装加载器失败",
    key: `mutate:${versionId}`,
    run: async (jobId) => {
      await api.reinstallLoader(versionId, jobId);
      await refreshInstalled();
      await refreshConfig();
      return true;
    },
  });
  return result === true;
}

/// 升级 Minecraft 版本：新建目标版本实例并迁移内容，旧实例保留
export async function updateGameVersion(versionId: string, gameVersion: string) {
  let created = "";
  const result = await enqueueJob<boolean>({
    title: "更新 Minecraft 版本",
    stage: "install",
    message: `准备升级到 ${gameVersion}…`,
    doneMessage: "新版本实例已创建",
    errorPrefix: "更新 Minecraft 版本失败",
    key: `mutate:${versionId}`,
    run: async (jobId) => {
      const installed = await api.updateGameVersion(versionId, gameVersion, jobId);
      created = installed.id;
      await refreshInstalled();
      await refreshInstanceMetas();
      await selectVersion(installed.id);
      await refreshConfig();
      return true;
    },
  });
  return result ? created : "";
}

/// 移除加载器：转为原版实例，mods / 存档 / 配置保留
export async function removeLoader(versionId: string) {
  const result = await enqueueJob<boolean>({
    title: "移除加载器",
    stage: "install",
    message: "准备移除加载器…",
    doneMessage: "已转为原版实例",
    errorPrefix: "移除加载器失败",
    key: `mutate:${versionId}`,
    run: async (jobId) => {
      await api.removeLoader(versionId, jobId);
      await refreshInstalled();
      await refreshInstanceMetas();
      await refreshConfig();
      return true;
    },
  });
  return result;
}

/// 升级加载器版本：实例 id 与目录不变，mods / 存档 / 配置都不搬动
export async function updateLoader(versionId: string, loaderVersion?: string) {
  const result = await enqueueJob<boolean>({
    title: "更新加载器",
    stage: "install",
    message: "准备更新加载器…",
    doneMessage: "加载器已更新",
    errorPrefix: "更新加载器失败",
    key: `mutate:${versionId}`,
    run: async (jobId) => {
      await api.updateLoader(versionId, loaderVersion, jobId);
      await refreshInstalled();
      await refreshConfig();
      return true;
    },
  });
  return result === true;
}

export function installCfFile(
  versionId: string,
  kind: string,
  url: string,
  fileName: string,
  title: string
) {
  return enqueueJob({
    title,
    stage: "install",
    message: `准备下载 ${title}…`,
    errorPrefix: "下载失败",
    key: `content:${versionId}:${url}`,
    run: async (jobId, job) => {
      const result = await api.cfInstallFile(versionId, kind, url, fileName, jobId);
      const deps = result.dependencies;
      const notes: string[] = [];
      if (deps.installed.length) notes.push(`已自动补齐前置 ${deps.installed.join("、")}`);
      if (deps.failed.length) notes.push(`前置下载失败：${deps.failed.join("、")}`);
      notify(`${title} 下载完成${notes.length ? `，${notes.join("；")}` : ""}`);
      if (deps.unresolved.length || deps.failed.length) {
        job.partial = true;
        job.retryKind = "deps";
        job.retryContext = { instanceId: versionId, path: result.path };
        job.error = deps.unresolved.length
          ? `缺少前置：${deps.unresolved.join("、")}。当前实例的版本或加载器下没有找到对应文件，可以重试补前置或手动安装。`
          : `前置下载失败：${deps.failed.join("、")}。可以点「重试补前置」重新下载。`;
      }
    },
  });
}

export function installWorld(
  versionId: string,
  url: string,
  fileName: string,
  title: string
) {
  return enqueueJob({
    title: `地图 · ${title}`,
    stage: "install",
    message: `准备下载地图 ${title}…`,
    errorPrefix: "地图安装失败",
    key: `world:${versionId}:${url}`,
    run: async (jobId) => {
      const path = await api.cfInstallWorld(versionId, url, fileName, jobId);
      const folder = path.split(/[\\/]/).pop() || "saves";
      notify(`地图已安装到存档：${folder}`);
    },
  });
}

export async function downloadModpack(
  url: string,
  fileName: string,
  title: string
): Promise<string | null> {
  const result = await enqueueJob<string>({
    title: `整合包 · ${fileName}`,
    stage: "install",
    message: `准备下载 ${title}…`,
    doneMessage: `${title} 下载完成`,
    errorPrefix: "下载失败",
    key: `pack:${url}`,
    run: (jobId) => api.modpackDownload(url, fileName, jobId),
  });
  return result ?? null;
}

/// 通用链接下载：进入统一下载队列，可暂停/取消/重试
export function downloadLink(
  url: string,
  fileName: string,
  dir?: string,
  versionId?: string | null
) {
  return enqueueJob<LinkResult>({
    title: `链接下载 · ${fileName}`,
    stage: "link",
    message: `准备下载 ${fileName}…`,
    doneMessage: `${fileName} 下载完成`,
    errorPrefix: "下载失败",
    key: `link:${url}`,
    run: async (jobId, job) => {
      const result = await api.linkDownload(url, fileName, dir, undefined, jobId, versionId);
      if (result) {
        job.notes = [`已保存到：${result.path}`, `识别为：${result.label}`];
      }
      return result;
    },
  });
}

/// BT / 磁力下载：进入同一任务队列，可暂停 / 继续 / 取消；只落盘，不自动安装
export function downloadTorrent(url: string, name: string, dir?: string) {
  return enqueueJob<TorrentResult>({
    title: `BT 下载 · ${name}`,
    stage: "bt",
    message: "准备 BT 下载…",
    doneMessage: `${name} 下载完成`,
    errorPrefix: "BT 下载失败",
    key: `bt:${url}`,
    run: async (jobId, job) => {
      const result = await api.torrentDownload(url, dir, jobId);
      if (result) {
        job.notes = [
          `已保存到：${result.path}`,
          `共 ${result.files} 个文件，${formatBytes(result.size)}`,
          "BT 任务已从会话移除，不再继续做种",
        ];
      }
      return result;
    },
  });
}

/// 把下载好的文件安装到实例：按内容类型走对应入口
export function importDownloaded(
  versionId: string,
  path: string,
  kind: string,
  label: string
) {
  const supported = [
    "mods",
    "resourcepacks",
    "shaderpacks",
    "datapacks",
    "schematics",
    "saves",
  ];
  if (!supported.includes(kind)) {
    notify("这个文件需要到对应页面手动导入", "err");
    return Promise.resolve(undefined);
  }
  if (kind === "mods") {
    return enqueueJob({
      title: `安装${label} · ${path.split(/[\\/]/).pop() ?? ""}`,
      stage: "install",
      message: "正在导入模组…",
      errorPrefix: "安装失败",
      key: `link-import:${path}`,
      run: async (jobId, job) => {
        const result = await api.instanceImportMods(versionId, [path], jobId);
        store.contentRevision += 1;
        const notes: string[] = [];
        if (result.dependencies.installed.length) {
          notes.push(`已自动补齐前置 ${result.dependencies.installed.join("、")}`);
        }
        if (result.dependencies.failed.length) {
          notes.push(`前置下载失败：${result.dependencies.failed.join("、")}`);
        }
        if (result.dependencies.unresolved.length) {
          notes.push(`缺少前置：${result.dependencies.unresolved.join("、")}`);
        }
        if (notes.length) job.notes = notes;
        notify(`已安装 ${label}`);
      },
    });
  }
  if (kind === "saves") {
    return enqueueJob({
      title: `导入存档 · ${path.split(/[\\/]/).pop() ?? ""}`,
      stage: "install",
      message: "正在导入存档…",
      errorPrefix: "导入失败",
      key: `link-import:${path}`,
      run: async () => {
        const folder = await api.instanceImportWorld(versionId, path);
        store.contentRevision += 1;
        notify(`存档已导入：${folder}`);
      },
    });
  }
  return enqueueJob({
    title: `安装${label} · ${path.split(/[\\/]/).pop() ?? ""}`,
    stage: "install",
    message: `正在安装${label}…`,
    errorPrefix: "安装失败",
    key: `link-import:${path}`,
    run: async () => {
      const count = await api.instanceImportFiles(versionId, kind, [path]);
      store.contentRevision += 1;
      notify(`已安装 ${count} 个${label}`);
    },
  });
}

/// 按缺失 ID 补装前置，进入统一下载队列
export function installMissingDeps(versionId: string, ids: string[]) {
  return enqueueJob({
    title: "补装 Mod 前置",
    stage: "install",
    message: "正在补装前置…",
    errorPrefix: "补装前置失败",
    key: `mod-deps:${versionId}:${ids.join(",")}`,
    run: async (jobId, job) => {
      const report = await api.instanceInstallDeps(versionId, ids, jobId);
      const notes: string[] = [];
      if (report.installed.length) notes.push(`已补装 ${report.installed.length} 个`);
      if (report.failed.length) notes.push(`${report.failed.length} 个下载失败`);
      if (report.unresolved.length) notes.push(`${report.unresolved.length} 个未找到`);
      if (notes.length) job.notes = notes;
      if (report.failed.length || report.unresolved.length) job.partial = true;
      return report;
    },
  });
}

/// 失败项的一行摘要：只列名字，原因在任务卡片的失败清单里逐条显示
function failureNames(failures: ImportFailure[]): string {
  const names = Array.from(new Set(failures.map((item) => item.name)));
  const shown = names.slice(0, 4).join("、");
  return `${failures.length} 个文件未完成：${names.length > 4 ? `${shown} 等` : shown}`;
}

export async function importModpack(
  path: string,
  options: import("./api").ModpackImportOptions,
  title: string
) {
  return (
    (await enqueueJob({
      title: `导入整合包 · ${title}`,
      stage: "install",
      message: `准备导入 ${title}…`,
      errorPrefix: "导入失败",
      key: `pack-import:${path}`,
      run: async (jobId, job) => {
        const result = await api.modpackImport(path, options, jobId);
        await refreshInstalled();
        await refreshConfig();
        await refreshInstanceMetas();
        // 加载器暂不支持、内存建议不算「失败」，但对用户有用，留在任务卡片上
        job.notes = [...result.warnings, ...result.hints];
        notify(
          result.failures.length
            ? `已导入 ${result.display_name}，${result.failures.length} 个文件未完成`
            : `已导入 ${result.display_name}`
        );
        if (result.failures.length) {
          job.partial = true;
          job.error = failureNames(result.failures);
          // 带项目信息才有逐个补下与项目页入口（Modrinth 清单不带项目 ID，只能整批补下）
          if (result.failures.some((item) => item.project_id > 0)) {
            job.failures = result.failures;
          }
        }
        return result;
      },
    })) ?? null
  );
}

/// 从 FTB 公开接口导入整合包：后端会转成临时 mrpack 后复用统一导入流程
export async function importFtbModpack(
  packId: string,
  versionId: string,
  options: import("./api").ModpackImportOptions,
  title: string
) {
  return (
    (await enqueueJob({
      title: `导入 FTB 整合包 · ${title}`,
      stage: "install",
      message: `准备导入 ${title}…`,
      errorPrefix: "导入失败",
      key: `ftb-pack-import:${packId}:${versionId}`,
      run: async (jobId, job) => {
        const result = await api.ftbImport(packId, versionId, options, jobId);
        await refreshInstalled();
        await refreshConfig();
        await refreshInstanceMetas();
        job.notes = [...result.warnings, ...result.hints];
        notify(
          result.failures.length
            ? `已导入 ${result.display_name}，${result.failures.length} 个文件未完成`
            : `已导入 ${result.display_name}`
        );
        if (result.failures.length) {
          job.partial = true;
          job.error = failureNames(result.failures);
        }
        return result;
      },
    })) ?? null
  );
}

/// 整批补下某个任务上一批失败的文件，不必重新导入整个整合包
export function retryFailedDownloads(sourceJob?: string) {
  return enqueueJob({
    title: "补下失败文件",
    stage: "repair",
    message: "准备重试失败文件…",
    errorPrefix: "补下失败",
    key: `retry:${sourceJob ?? "latest"}`,
    run: async (jobId, job) => {
      const result = await api.retryFailedDownloads(sourceJob, jobId);
      const source = sourceJob ? jobById(sourceJob) : null;
      // 整合包的失败项已转到本次任务名下（后端也是这么记的），原卡片不再重复列出
      const moved = !!source?.failures?.length;
      if (moved && source) {
        source.failures = undefined;
        source.status = "done";
        source.partial = false;
        source.error = result.failed.length
          ? `还有 ${result.failed.length} 个文件未补齐，见下方的「补下失败文件」任务`
          : "之前未完成的文件已补齐";
        // 实例目录里多了文件，已打开的实例页要刷新
        store.contentRevision += 1;
      }
      if (result.failed.length) {
        job.partial = true;
        job.error = failureNames(result.failures);
        if (moved) job.failures = result.failures;
        notify(`仍有 ${result.failed.length} 个文件未能补齐`, "err");
      } else {
        notify("失败文件已全部补齐");
      }
    },
  });
}

/// 单个补下整合包清单里的一个文件：任务卡片失败清单上的「重试」。
/// 成功后把它从原卡片的清单里划掉，全部补齐时卡片恢复成已完成。
export function retryFailedFile(source: DownloadJob, failure: ImportFailure) {
  return enqueueJob({
    title: `补下 · ${failure.name}`,
    stage: "repair",
    message: "准备重新获取下载地址…",
    errorPrefix: "补下失败",
    key: `retry-file:${source.id}:${failure.project_id}-${failure.file_id}`,
    run: async (jobId, job) => {
      const result = await api.modpackRetryFile(
        source.id,
        failure.project_id,
        failure.file_id,
        jobId
      );
      if (!result.failures.length) {
        const rest = (source.failures ?? []).filter(
          (item) => item.project_id !== failure.project_id || item.file_id !== failure.file_id
        );
        source.failures = rest;
        if (!rest.length) {
          source.status = "done";
          source.partial = false;
          source.error = null;
        } else {
          source.error = failureNames(rest);
        }
        store.contentRevision += 1;
        notify(`已补上 ${failure.name}`);
      } else {
        job.partial = true;
        job.error = `${result.failures[0].name}：${result.failures[0].reason}`;
        notify(job.error, "err");
      }
      return result;
    },
  });
}

/// 重新检查并补齐某个已装模组的前置；缺前置任务的重试入口。
export function retryContentDeps(source: DownloadJob) {
  const ctx = source.retryContext;
  if (!ctx) {
    notify("缺少重试所需的模组信息，请重新安装该模组", "err");
    return;
  }
  return enqueueJob({
    title: `补前置 · ${source.title}`,
    stage: "install",
    message: "准备检查模组前置…",
    errorPrefix: "补前置失败",
    key: `deps:${ctx.instanceId}:${ctx.path}`,
    run: async (jobId, job) => {
      const report = await api.retryContentDeps(ctx.instanceId, ctx.path, jobId);
      await refreshInstalled();
      await refreshInstanceMetas();
      if (report.unresolved.length || report.failed.length) {
        job.partial = true;
        const parts: string[] = [];
        if (report.unresolved.length) parts.push(`仍缺少：${report.unresolved.join("、")}`);
        if (report.failed.length) parts.push(`下载失败：${report.failed.join("、")}`);
        job.error = `${parts.join("；")}。请手动安装或检查网络后重试。`;
        notify("仍有前置未能补齐，请查看任务详情", "err");
      } else {
        // 前置补齐后，原任务不再算「部分完成」，避免它一直挂着旧错误
        source.partial = false;
        source.error = null;
        source.retryKind = undefined;
        if (source.status === "partial") source.status = "done";
        notify(
          report.installed.length
            ? `已补齐前置 ${report.installed.join("、")}`
            : "前置已齐全"
        );
      }
    },
  });
}

/// 一键自愈：修清单、补缺失文件、禁用重复模组
export async function repairInstance(
  versionId: string,
  options?: import("./api").RepairOptions
) {
  return (
    (await enqueueJob({
      title: "一键修复",
      stage: "repair",
      message: "准备检查版本文件…",
      errorPrefix: "修复失败",
      key: `repair:${versionId}`,
      run: (jobId) => api.repairInstance(versionId, options, jobId),
    })) ?? null
  );
}

/// 给实例装一个推荐的光影加载器（Iris / Oculus）
export async function installShaderLoader(versionId: string) {
  const result = await enqueueJob<string>({
    title: `光影加载器 · ${versionId}`,
    stage: "shader",
    message: "正在安装光影加载器…",
    errorPrefix: "安装光影加载器失败",
    key: `shader:${versionId}`,
    run: async (jobId) => {
      const name = await api.installShaderLoader(versionId, jobId);
      notify(`已安装 ${name}，进游戏就能加载光影了`);
      return name;
    },
  });
  return result ?? null;
}

/// 还原最近一次一键修复前的备份
export async function restoreRepairBackup(versionId: string) {
  try {
    const count = await api.repairRestore(versionId);
    notify(`已还原 ${count} 个文件`);
    return count;
  } catch (err) {
    notify(`还原失败：${String(err)}`, "err");
    return 0;
  }
}

export async function exportModpack(
  versionId: string,
  options: import("./api").ExportOptions,
  title: string
) {
  return (
    (await enqueueJob({
      title: `导出整合包 · ${title}`,
      stage: "install",
      message: "准备导出整合包…",
      errorPrefix: "导出失败",
      key: `export:${versionId}:${options.target}`,
      run: async (jobId) => {
        const result = await api.modpackExport(versionId, options, jobId);
        notify(`已导出到 ${result.paths[0] ?? options.target}`);
        return result;
      },
    })) ?? null
  );
}

/// 用新版整合包更新实例：走任务队列，才能显示进度、暂停与取消
export async function updateModpack(
  versionId: string,
  path: string,
  installOptional = false
) {
  return (
    (await enqueueJob({
      title: "更新整合包",
      stage: "modpack-update",
      message: "准备更新整合包…",
      errorPrefix: "更新整合包失败",
      key: `pack-update:${versionId}:${path}`,
      run: async (jobId) =>
        api.modpackUpdateApply(versionId, path, installOptional, jobId),
    })) ?? null
  );
}

export async function installJava(major: number, source = "mojang", setAsDefault = true) {
  const result = await enqueueJob<import("./api").JavaInfo>({
    title: `Java ${major}`,
    stage: "java",
    message: `准备安装 Java ${major}…`,
    doneMessage: `Java ${major} 已安装`,
    errorPrefix: "安装 Java 失败",
    key: `java:${major}:${source}`,
    run: async (jobId) => {
      const info = await api.installJava(major, source, setAsDefault, jobId);
      await refreshJava();
      await refreshConfig();
      return info;
    },
  });
  return result ?? null;
}

/// 启动弹窗 / 预检弹窗里的一键安装 Java：装好指定大版本后自动重新启动该实例。
/// 不把新装的 Java 设为全局默认——用户没有要求改其他实例的运行时。
export async function installJavaFromPreflight(required: number, versionId: string) {
  const info = await installJava(required, "mojang", false);
  if (!info) return null;
  notify(`Java ${required} 已安装，正在重新启动…`);
  // 弹窗关闭期间用户可能已经手动启动了别的实例，此时不再抢跑
  if (store.gameRunning) return info;
  await launchVersion(versionId, { skipJavaCheck: true, skipPreflight: false });
  return info;
}

export async function cancelInstall(jobId?: string) {
  if (jobId) {
    await cancelJob(jobId);
    return;
  }
  const running = runningJobs();
  if (!running.length) {
    await api.cancelInstall();
    return;
  }
  for (const job of running) await cancelJob(job.id);
}

export async function selectVersion(id: string) {
  await saveConfig({ selected_version: id });
}

export async function selectAccount(id: string) {
  await api.selectAccount(id);
  await refreshConfig();
  await loadSelectedSkin();
}

export async function createOffline(name: string) {
  try {
    await api.createOfflineAccount(name);
    await refreshAccounts();
    await refreshConfig();
    notify(`已添加离线账号 ${name}`);
    return true;
  } catch (err) {
    notify(String(err), "err");
    return false;
  }
}

export async function removeAccount(id: string) {
  try {
    await api.removeAccount(id);
    await refreshAccounts();
    await refreshConfig();
    notify("账号已移除");
  } catch (err) {
    notify(String(err), "err");
  }
}

export async function beginMsLogin() {
  store.msLogin = { code: null, status: "loading" };
  try {
    const code = await api.msLoginBegin();
    store.msLogin = { code, status: "waiting" };
  } catch (err) {
    store.msLogin = { code: null, status: "err", message: String(err) };
  }
}

/// 单独暴露停止入口，启动按钮不再承担结束动作。
export async function stopGame() {
  if (!store.gameRunning) return;
  store.stoppedByUser = true;
  try {
    await api.killGame();
    notify("正在停止游戏");
  } catch (err) {
    notify(String(err), "err");
  }
}

/// 启动前的 Java 预检：手动指定的 Java 与版本需求不符时返回详情。
/// 兼容规则与后端 find_java 保持一致：Java 8 时代的版本只认 8，更高版本允许向上兼容；
/// 不符时后端会跳过手动路径改用匹配的运行时。
async function javaMismatchFor(target: string) {
  const required = store.installed.find((v) => v.id === target)?.java_major;
  const javaPath = store.config?.java_path?.trim();
  if (!required || !javaPath) return null;
  if (!store.javaList.length) await refreshJava();
  const manual = store.javaList.find((j) => j.path === javaPath);
  if (!manual) return null;
  if (manual.major >= required && (required > 8 || manual.major === required)) return null;
  return { required, current: manual.major };
}

/// 版本不匹配时给用户看的说明：后端会自动换用匹配的运行时
function javaMismatchMessage(target: string, required: number, current: number) {
  return `「${target}」需要 Java ${required}，当前手动指定的是 Java ${current}，不适用。启动器会自动改用本机匹配的运行时；如果本机没有，启动会失败。`;
}

/// 本会话内已经确认过「只有警告」的实例，避免每次启动都弹同一个框
const preflightConfirmed = new Set<string>();

/// 启动前自检。返回 false 表示发现问题、已弹出提示，本次不应继续启动。
async function preflightGate(target: string, retry: () => void): Promise<boolean> {
  let issues: PreflightIssue[];
  try {
    issues = (await api.preflightCheck(target)).issues;
  } catch {
    // 自检本身出错时放行，不能因为它挡住正常启动
    return true;
  }
  if (!issues.length) return true;
  const blocking = issues.some((issue) => issue.blocking);
  if (!blocking && preflightConfirmed.has(target)) return true;
  store.preflightPrompt = {
    versionId: target,
    issues,
    blocking,
    retry: () => {
      if (!blocking) preflightConfirmed.add(target);
      retry();
    },
  };
  return false;
}

/// Java 预检是异步的，期间挡住重复点击，避免同时拉起两个进程
let launchGuard = false;

export async function launchVersion(
  id?: string,
  opts?: { skipJavaCheck?: boolean; skipPreflight?: boolean }
) {
  const target = id ?? selectedVersion.value?.id;
  if (!target) {
    notify("请先安装一个游戏版本", "err");
    store.page = "download";
    return;
  }
  if (store.gameRunning) {
    // 同一个按钮不能既启动又结束，避免误触把正在启动的游戏杀掉
    notify("游戏已在运行，停止请点「停止游戏」");
    return;
  }
  if (launchGuard) return;
  if (!opts?.skipJavaCheck) {
    let mismatch: Awaited<ReturnType<typeof javaMismatchFor>> = null;
    launchGuard = true;
    try {
      mismatch = await javaMismatchFor(target);
    } finally {
      launchGuard = false;
    }
    if (mismatch) {
      store.javaPrompt = {
        kind: "mismatch",
        message: javaMismatchMessage(target, mismatch.required, mismatch.current),
        ...mismatch,
        retry: () => void launchVersion(target, { skipJavaCheck: true }),
      };
      return;
    }
  }
  if (!opts?.skipPreflight) {
    launchGuard = true;
    let passed = true;
    try {
      passed = await preflightGate(
        target,
        () => void launchVersion(target, { skipJavaCheck: true, skipPreflight: true })
      );
    } finally {
      launchGuard = false;
    }
    if (!passed) return;
  }
  store.runningVersionId = target;
  store.runningPid = null;
  store.stoppedByUser = false;
  store.gameRunning = true;
  try {
    const pid = await api.launchVersion(target);
    // 进程可能在 IPC 返回前就退出了，此时不再写回已失效的 PID
    if (store.gameRunning) store.runningPid = pid;
    notify(`正在启动 ${target}`);
  } catch (err) {
    store.gameRunning = false;
    store.runningVersionId = null;
    store.runningPid = null;
    const message = String(err);
    if (message.includes("LAUNCH_NO_JAVA")) {
      store.javaPrompt = {
        kind: "missing",
        message: message.replace("LAUNCH_NO_JAVA:", ""),
        versionId: target,
      };
    } else {
      notify(`启动失败：${message}`, "err");
    }
  }
}

export async function launchServer(
  address: string,
  id?: string,
  opts?: { skipJavaCheck?: boolean; skipPreflight?: boolean }
) {
  const target = id ?? selectedVersion.value?.id;
  if (!target) {
    notify("请先安装一个游戏版本", "err");
    store.page = "download";
    return;
  }
  if (store.gameRunning) {
    notify("游戏已在运行，请先停止", "err");
    return;
  }
  if (launchGuard) return;
  if (!opts?.skipJavaCheck) {
    let mismatch: Awaited<ReturnType<typeof javaMismatchFor>> = null;
    launchGuard = true;
    try {
      mismatch = await javaMismatchFor(target);
    } finally {
      launchGuard = false;
    }
    if (mismatch) {
      store.javaPrompt = {
        kind: "mismatch",
        message: javaMismatchMessage(target, mismatch.required, mismatch.current),
        ...mismatch,
        retry: () => void launchServer(address, target, { skipJavaCheck: true }),
      };
      return;
    }
  }
  if (!opts?.skipPreflight) {
    launchGuard = true;
    let passed = true;
    try {
      passed = await preflightGate(
        target,
        () => void launchServer(address, target, { skipJavaCheck: true, skipPreflight: true })
      );
    } finally {
      launchGuard = false;
    }
    if (!passed) return;
  }
  store.runningVersionId = target;
  store.runningPid = null;
  store.stoppedByUser = false;
  store.gameRunning = true;
  try {
    const pid = await api.launchServer(target, address);
    if (store.gameRunning) store.runningPid = pid;
    notify(`正在加入 ${address}`);
  } catch (err) {
    store.gameRunning = false;
    store.runningVersionId = null;
    store.runningPid = null;
    const message = String(err);
    if (message.includes("LAUNCH_NO_JAVA")) {
      store.javaPrompt = {
        kind: "missing",
        message: message.replace("LAUNCH_NO_JAVA:", ""),
        versionId: target,
      };
    } else {
      notify(`连接失败：${message}`, "err");
    }
  }
}

export async function rememberServer(address: string) {
  try {
    // 与配置保存共用串行队列，避免并发 saveConfig 用旧快照把刚记录的服务器覆盖掉
    const task = configSaveQueue.then(async () => {
      store.config = await api.rememberServer(address);
      return store.config;
    });
    configSaveQueue = task.catch(() => null);
    await task;
  } catch (err) {
    notify(`保存服务器失败：${String(err)}`, "err");
  }
}

export async function forgetServer(address: string) {
  try {
    const task = configSaveQueue.then(async () => {
      store.config = await api.forgetServer(address);
      return store.config;
    });
    configSaveQueue = task.catch(() => null);
    await task;
    notify("已从最近服务器移除");
  } catch (err) {
    notify(`移除失败：${String(err)}`, "err");
  }
}

export async function uninstallVersion(id: string) {
  try {
    const removed = await api.deleteVersion(id);
    await refreshInstalled();
    if (store.config?.selected_version && removed.includes(store.config.selected_version)) {
      await saveConfig({ selected_version: store.installed[0]?.id ?? null });
    }
    await refreshInstanceMetas();
    notify(
      removed.length > 1
        ? `已删除 ${id} 及 ${removed.length - 1} 个依赖版本`
        : `已删除 ${id}`
    );
  } catch (err) {
    notify(`删除失败：${String(err)}`, "err");
  }
}

/// 重命名实例目录：后端完成目录 / 清单 / 图标 / 服务端目录迁移，这里同步前端状态
export async function renameInstance(oldId: string, newId: string) {
  let info;
  try {
    info = await api.instanceRename(oldId, newId);
  } catch (err) {
    notify(`重命名失败：${String(err)}`, "err");
    return null;
  }
  // 先更新本地状态，后续刷新失败也不至于停留在旧 ID
  if (store.instanceId === oldId) store.instanceId = info.id;
  if (store.runningVersionId === oldId) store.runningVersionId = info.id;
  try {
    store.config = await api.getConfig();
  } catch {
    // 配置读取失败不影响实例本身，下次刷新会重新同步
  }
  try {
    await Promise.all([refreshInstalled(), refreshInstanceMetas(), refreshDirCounts()]);
  } catch {
    notify("实例已重命名，但刷新列表失败，请重新进入页面", "err");
  }
  notify(`已重命名为 ${info.id}`);
  return info;
}

/// 复制实例到新 ID，可选是否连同 saves 一起复制
export async function cloneInstance(
  oldId: string,
  newId: string,
  includeSaves: boolean
) {
  let info;
  try {
    info = await api.instanceClone(oldId, newId, includeSaves);
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
    return null;
  }
  try {
    await Promise.all([refreshInstalled(), refreshInstanceMetas(), refreshDirCounts()]);
  } catch {
    notify("实例已复制，但刷新列表失败，请重新进入页面", "err");
  }
  notify(`已复制为 ${info.display_name || info.id}`);
  return info;
}

export async function setInstanceIcon(id: string, icon: string) {
  try {
    await api.instanceSetIcon(id, icon);
    await refreshInstanceMetas();
  } catch (err) {
    notify(`图标保存失败：${String(err)}`, "err");
  }
}

export async function setInstanceIconImage(id: string, source: string) {
  try {
    await api.instanceSetIconImage(id, source);
    await refreshInstanceMetas();
    notify("已更新版本图标");
  } catch (err) {
    notify(`图标保存失败：${String(err)}`, "err");
  }
}

export async function loadInstanceIconImage(id: string) {
  try {
    return await api.instanceIconImage(id);
  } catch {
    return null;
  }
}

let initialized = false;

export async function initApp() {
  if (initialized) return;
  initialized = true;

  try {
    store.config = await api.getConfig();
    applyTheme(store.config.theme);
    await loadBackground();
  } catch (err) {
    notify(`读取配置失败：${String(err)}`, "err");
  }

  await Promise.allSettled([
    refreshInstalled(),
    refreshAccounts(),
    refreshJava(),
    refreshInstanceMetas(),
    refreshDirCounts(),
    refreshFavorites(),
    api.systemMemory().then((value) => {
      store.systemMemory = value;
    }),
    api.defaultSkin().then((value) => {
      store.defaultSkin = value;
    }),
  ]);

  // 启动次数统计在 Rust 侧完成，这里只问一次「该不该提示」
  void api
    .supportState()
    .then((state) => {
      if (state.show) {
        store.supportPrompt = { launches: state.launches, nextAt: state.next_at };
      }
    })
    .catch(() => {
      // 读不到状态就不打扰
    });

  await onInstallProgress((p) => {
    store.lastProgress = p;
    const job = jobById(p.job);
    if (!job) {
      // 非队列任务（例如陶瓦联机）仍记录最近一次进度
      store.progress = p;
      return;
    }
    job.progress = p;
    if (p.active) {
      if (p.paused && job.status === "running") job.status = "paused";
      if (!p.paused && job.status === "paused") job.status = "running";
    }
  });

  await onGameLog((line) => {
    store.log.push(line);
    if (store.log.length > 3000) store.log.splice(0, store.log.length - 3000);
  });

  await onGameExit((exit) => {
    // 忽略旧会话迟到的退出事件，避免误清新启动的游戏状态
    if (store.runningPid !== null && exit.pid !== store.runningPid) return;
    store.gameRunning = false;
    store.runningPid = null;
    const stopped = store.stoppedByUser;
    const versionId = store.runningVersionId;
    store.stoppedByUser = false;
    store.runningVersionId = null;
    if (exit.code !== 0 && !stopped && versionId) {
      notify(`游戏异常退出（代码 ${exit.code ?? "未知"}），正在分析日志`, "err");
      store.crashVersionId = versionId;
      store.crashExitCode = exit.code;
      store.crashOpen = true;
      return;
    }
    notify(
      exit.code === 0 ? "游戏已退出" : `游戏已退出（代码 ${exit.code ?? "未知"}）`,
      exit.code === 0 ? "ok" : "err"
    );
  });

  await onMsLoginAccount(async (account) => {
    if (!store.accounts.some((a) => a.id === account.id)) {
      store.accounts.push(account);
    }
    await refreshAccounts();
    await api.selectAccount(account.id);
    await refreshConfig();
    if (store.msLogin) store.msLogin.status = "ok";
    notify(`已登录：${account.name}`);
  });

  await onMsLogin((payload) => {
    if (store.msLogin) {
      store.msLogin.status = "err";
      store.msLogin.message = payload.message ?? "登录失败";
    }
  });
}
