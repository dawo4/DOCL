<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { confirm, open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import {
  api,
  openExternal,
  openFolder,
  type HallRoom,
  type LanView,
  type ServerEntry,
  type ServerPingResult,
  type ServerBackup,
  type ServerModCheck,
  type ServerPlugin,
  type ServerPluginUpdate,
  type ServerPluginUpdateReport,
  type ServerSnapshot,
  type ServerVersionOption,
  type TcState,
  type TcStatus,
} from "../api";
import AppIcon from "../components/AppIcon.vue";
import IconButton from "../components/IconButton.vue";
import WoodButton from "../components/WoodButton.vue";
import WoodInput from "../components/WoodInput.vue";
import WoodModal from "../components/WoodModal.vue";
import WoodSelect from "../components/WoodSelect.vue";
import WoodToggle from "../components/WoodToggle.vue";
import SakuraPanel from "../components/SakuraPanel.vue";
import {
  forgetServer,
  launchServer,
  notify,
  openFeedback,
  rememberServer,
  selectedAccount,
  selectedVersion,
  store,
  type MultiplayerTab,
} from "../store";
import { kindLabel, skipWhenHidden } from "../utils";

type Tab = MultiplayerTab;

const tab = ref<Tab>(store.pendingMultiplayerTab || "lan");
if (store.pendingMultiplayerTab) store.pendingMultiplayerTab = "";
const lan = ref<LanView>({ rooms: [], error: null });
/// 只有用户主动进入局域网页或点重新扫描时才展示组播错误，
/// 避免启动时后台扫描失败弹出与当前操作无关的红条
const lanErrorArmed = ref(false);
const hall = ref<HallRoom[]>([]);
const hallLoading = ref(false);
const hallError = ref("");
const scanning = ref(true);
const joining = ref("");
const directAddress = ref("");
const versionId = ref(selectedVersion.value?.id ?? "");
const now = ref(Math.floor(Date.now() / 1000));
let timer: number | undefined;
let serverTimer: number | undefined;
let pingTimer: number | undefined;

type PingState =
  | { status: "loading" }
  | { status: "ok"; result: ServerPingResult }
  | { status: "err"; message: string };

const pings = reactive<Record<string, PingState>>({});
const pinging = ref(false);
const favoriteAddress = ref("");

const serverVersions = ref<ServerVersionOption[]>([]);
const serverVersionId = ref("");
const serverStatus = ref<ServerSnapshot | null>(null);
const serverBusy = ref(false);
const publicIp = ref<string | null>(null);
const publicIpLoading = ref(false);
const publicIpFailed = ref(false);
function addressHost(addr: string) {
  const value = addr.trim();
  if (value.startsWith("[")) {
    const end = value.indexOf("]");
    return end > 0 ? value.slice(1, end) : value;
  }
  return value.split(":")[0] ?? value;
}
function isLoopbackAddress(addr: string) {
  const host = addressHost(addr).toLowerCase();
  return !host || host === "localhost" || host === "::1" || host.startsWith("127.");
}
const lanAddressList = computed(() => {
  const status = serverStatus.value;
  if (!status) return [];
  const list = [...(status.lan_addresses ?? [])];
  if (status.lan_address && !list.includes(status.lan_address)) {
    list.unshift(status.lan_address);
  }
  return list.filter(
    (addr, index, all) =>
      Boolean(addr) && !isLoopbackAddress(addr) && all.indexOf(addr) === index
  );
});
const primaryLanAddress = computed(() => lanAddressList.value[0] ?? "");
const publicIpAddress = computed(() => {
  const status = serverStatus.value;
  if (!publicIp.value || !status) return "";
  return `${publicIp.value}:${status.port}`;
});

async function lookupPublicIp() {
  if (publicIpLoading.value) return;
  publicIpLoading.value = true;
  publicIpFailed.value = false;
  try {
    const ip = await api.publicIpLookup();
    if (ip) {
      publicIp.value = ip;
    } else {
      publicIp.value = null;
      publicIpFailed.value = true;
    }
  } catch {
    publicIp.value = null;
    publicIpFailed.value = true;
  } finally {
    publicIpLoading.value = false;
  }
}
const consoleInput = ref("");
const consoleEl = ref<HTMLElement | null>(null);
const serverForm = reactive({
  port: 25565,
  motd: "DOCL 本地服务器",
  maxPlayers: 10,
  viewDistance: 8,
  // 离线账号无法通过正版验证，默认关闭；界面会同时给出公网风险提示
  onlineMode: selectedAccount.value?.kind !== "offline",
  whiteList: false,
  eula: false,
  playerName: selectedAccount.value?.name ?? "",
  memory: 0,
  backupInterval: 0,
  backupKeep: 5,
  backupKeepDays: 0,
  backupBeforeStart: true,
  autoRestart: true,
});
const serverBackups = ref<ServerBackup[]>([]);
const backupBusy = ref(false);
const restoreBusy = ref(false);
let serverBackupToken = 0;
const modCheck = ref<ServerModCheck | null>(null);
const modCheckBusy = ref(false);
const modCheckOpen = ref(false);
/// 当前弹层里的差异属于哪个服务端版本，同步时不能换成其它版本
const modCheckTargetId = ref("");
const modSyncDirection = ref<"to_client" | "to_server">("to_client");
const modSyncSelected = ref<string[]>([]);
const modSyncBusy = ref(false);
const modSyncFailures = ref<string[]>([]);
const modSyncBackupDir = ref<string | null>(null);
const pluginsOpen = ref(false);
const plugins = ref<ServerPlugin[]>([]);
const pluginsBusy = ref(false);
const pluginTargetId = ref("");
const pluginUpdates = ref<ServerPluginUpdateReport | null>(null);
const pluginUpdateNote = ref("");
const exportBusy = ref(false);
/// 控制台输入的本地预检结果：jvm / cjk / unknown，只在输入有问题时显示提示
const consoleHint = ref<"" | "jvm" | "cjk" | "unknown">("");

/// 控制台常用快捷指令：只放安全、可重复执行的指令，stop 不放进快捷按钮
const quickConsoleCommands = [
  { label: "玩家列表", command: "list" },
  { label: "保存世界", command: "save-all" },
  { label: "白名单", command: "whitelist list" },
  { label: "重载", command: "reload" },
];

const CONSOLE_HISTORY_KEY = "docl.serverConsoleHistory";
const CONSOLE_HISTORY_LIMIT = 30;

function loadConsoleHistory(): string[] {
  try {
    const raw = JSON.parse(localStorage.getItem(CONSOLE_HISTORY_KEY) || "[]");
    return Array.isArray(raw)
      ? raw.filter((item): item is string => typeof item === "string" && item.trim() !== "")
      : [];
  } catch {
    return [];
  }
}

const consoleHistory = ref<string[]>(loadConsoleHistory());
let consoleHistoryIndex = -1;
let consoleDraft = "";
let historyBrowsing = false;

function rememberConsoleCommand(line: string) {
  const next = [...consoleHistory.value.filter((item) => item !== line), line].slice(
    -CONSOLE_HISTORY_LIMIT
  );
  consoleHistory.value = next;
  try {
    localStorage.setItem(CONSOLE_HISTORY_KEY, JSON.stringify(next));
  } catch {
    // 本地存储不可用时只保留本次会话的历史
  }
}

/// 上下方向键翻阅历史指令；翻过最新一条回到发命令前输入的内容
function browseConsoleHistory(direction: -1 | 1) {
  const list = consoleHistory.value;
  if (!list.length) return;
  if (direction < 0) {
    if (consoleHistoryIndex === -1) {
      consoleDraft = consoleInput.value;
      consoleHistoryIndex = list.length - 1;
    } else if (consoleHistoryIndex > 0) {
      consoleHistoryIndex -= 1;
    }
  } else {
    if (consoleHistoryIndex === -1) return;
    if (consoleHistoryIndex < list.length - 1) {
      consoleHistoryIndex += 1;
    } else {
      consoleHistoryIndex = -1;
      historyBrowsing = true;
      consoleInput.value = consoleDraft;
      return;
    }
  }
  historyBrowsing = true;
  consoleInput.value = list[consoleHistoryIndex] ?? "";
}

// 改动输入后收起上一次提示，避免旧提示一直挂着；手动输入时退出历史浏览
watch(consoleInput, () => {
  if (consoleHint.value) consoleHint.value = "";
  if (historyBrowsing) {
    historyBrowsing = false;
    return;
  }
  consoleHistoryIndex = -1;
});
const reportOpen = ref(false);
const reportText = ref("");
const reportBusy = ref(false);
/// 当前登录的是离线账号：开正版验证会被服务端拒绝
const accountIsOffline = computed(() => selectedAccount.value?.kind === "offline");

watch(
  selectedAccount,
  (account) => {
    if (account && !serverForm.playerName) serverForm.playerName = account.name;
  },
  { immediate: true }
);

/// 会接收中文参数的聊天类指令；其它指令带中文基本是误把说明一起粘进来
const CHAT_COMMANDS = new Set([
  "say",
  "tell",
  "msg",
  "w",
  "me",
  "title",
  "tellraw",
  "teammsg",
  "broadcast",
]);

function consoleIssue(line: string): "" | "jvm" | "cjk" | "unknown" {
  if (/^-(?:[xX]|XX:|D)/.test(line)) return "jvm";
  if (/[^\x00-\x7F]/.test(line)) {
    const first = line.replace(/^\//, "").split(/\s+/)[0]?.toLowerCase() ?? "";
    if (!CHAT_COMMANDS.has(first)) return "cjk";
  }
  if (serverStatus.value?.loader === "vanilla" && /^spark\b/i.test(line)) return "unknown";
  return "";
}


const tc = ref<TcStatus | null>(null);
const tcPreparing = ref(false);
const tcError = ref("");
const tcBusy = ref(false);
const tcPlayer = ref(selectedAccount.value?.name ?? "");
const tcRoomInput = ref("");
let tcTimer: number | undefined;
/// 轮询开关：采用「上次请求结束再排下一次」，避免组件卡住时请求堆叠
let tcPolling = false;
/// 连续读取失败次数，达到阈值才把界面切成错误页，避免瞬时抖动打断房间
let tcFailures = 0;
/// 正在进行中的准备任务，重复调用直接复用
let tcPrepareTask: Promise<void> | null = null;

const versionOptions = computed(() => [
  ...store.installed.map((item) => {
    const meta = store.metas[item.id];
    const name = meta?.display_name?.trim() || item.id;
    return { value: item.id, label: `${name} · ${kindLabel(item.kind)}` };
  }),
]);

const recentServers = computed(() => store.config?.recent_servers ?? []);

const currentVersionLabel = computed(() => {
  const item = store.installed.find((v) => v.id === versionId.value);
  if (!item) return "未选择版本";
  const meta = store.metas[item.id];
  return meta?.display_name?.trim() || item.id;
});

const loaderLabels: Record<string, string> = {
  vanilla: "原版",
  fabric: "Fabric",
  forge: "Forge",
  neoforge: "NeoForge",
  quilt: "Quilt",
  paper: "Paper",
};

const serverVersionOptions = computed(() =>
  serverVersions.value.map((item) => ({
    value: item.id,
    label: `${item.name ? `${item.name} · ` : ""}${item.game_version || "未知版本"} · ${
      loaderLabels[item.loader] ?? item.loader
    } · Java ${item.java_major}`,
  }))
);

const selectedServerLoader = computed(
  () => serverVersions.value.find((item) => item.id === serverVersionId.value)?.loader ?? "vanilla"
);

/// 未开服时按下拉里选中的版本判断是否支持插件
const formPluginPlatform = computed(() =>
  ["paper", "spigot", "purpur", "folia", "fabric"].includes(selectedServerLoader.value)
);

/// 服务端整合包显示导入时记录的名称，普通版本直接显示版本 ID
function serverVersionLabel(id: string) {
  return serverVersions.value.find((item) => item.id === id)?.name || id;
}

/// 下拉里选中的是导入的服务端整合包（而不是已安装的游戏版本）
const selectedServerIsPack = computed(() => serverVersionId.value.startsWith("pack:"));

/// 删除导入的服务端包：解压目录和导入记录一起清掉
async function removeServerPack() {
  if (!selectedServerIsPack.value) return;
  if (serverBusy.value) {
    notify("服务端正在准备中，请稍后再删除", "err");
    return;
  }
  if (serverStatus.value?.version_id === serverVersionId.value) {
    notify("服务端正在运行，请先停止再删除", "err");
    return;
  }
  const label = serverVersionLabel(serverVersionId.value);
  const ok = await confirm(
    `将删除服务端包「${label}」的解压目录和导入记录。\n服务端存档、配置也会一并删除，无法恢复。`,
    { title: "删除服务端包", kind: "warning" }
  );
  if (!ok) return;
  try {
    await api.serverPackRemove(serverVersionId.value);
    notify("已删除服务端包");
    await loadServerVersions();
  } catch (err) {
    notify(`删除失败：${String(err)}`, "err");
  }
}

const serverUptime = computed(() => {
  if (!serverStatus.value) return "";
  const seconds = Math.max(0, now.value - serverStatus.value.started_at);
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(minutes / 60);
  if (hours > 0) return `${hours} 小时 ${minutes % 60} 分`;
  if (minutes > 0) return `${minutes} 分 ${seconds % 60} 秒`;
  return `${seconds} 秒`;
});

/// 组件下载进度：只有后端真的在下载（有总字节数）时才展示百分比
const tcDownload = computed(() => {
  const p = store.progress;
  if (!p || p.stage !== "terracotta" || !p.bytes_total) return null;
  return {
    percent: Math.min(100, Math.round((p.bytes_done / p.bytes_total) * 100)),
    done: (p.bytes_done / 1024 / 1024).toFixed(1),
    total: (p.bytes_total / 1024 / 1024).toFixed(1),
  };
});

const tcStateName = computed(() => tc.value?.state?.state ?? "");
const tcWaiting = computed(
  () => !tc.value?.state || tcStateName.value === "waiting"
);
const tcRoom = computed(() => tc.value?.state?.room ?? "");
const tcUrl = computed(() => tc.value?.state?.url ?? "");

/// 陶瓦会一直扫描直到发现局域网世界，这里给它加个上限，避免界面无限等待
const SCAN_TIMEOUT = 45;
const scanSeconds = ref(0);
let scanTimer: number | undefined;

function startScanClock() {
  if (scanTimer) return;
  scanSeconds.value = 0;
  scanTimer = window.setInterval(() => {
    scanSeconds.value += 1;
    if (scanSeconds.value >= SCAN_TIMEOUT) void cancelScan(true);
  }, 1000);
}

function stopScanClock() {
  if (scanTimer) {
    window.clearInterval(scanTimer);
    scanTimer = undefined;
  }
  scanSeconds.value = 0;
}

async function cancelScan(timedOut: boolean) {
  stopScanClock();
  try {
    await api.terracottaReset();
  } catch {
    // 重置失败也让界面回到可操作状态
  }
  await refreshTc();
  if (timedOut) {
    tcError.value =
      "超过 45 秒没有发现局域网世界。请先在游戏里进入存档，按 Esc 点「对局域网开放」，再重新创建房间。";
  }
}

watch(tcStateName, (state) => {
  // 倒计时只跟房间页绑定，离开页面时不继续在后台取消扫描
  if (tab.value !== "room") return;
  if (state === "host-scanning") startScanClock();
  else stopScanClock();
});

const tcProfiles = computed(() => tc.value?.state?.profiles ?? []);
const tcExceptionText = computed(() => {
  switch (tc.value?.state?.type ?? 0) {
    case 1:
      return "与房主的连接中断";
    case 2:
      return "加入方 EasyTier 崩溃";
    case 3:
      return "房主 EasyTier 崩溃";
    case 4:
      return "房主的 Minecraft 服务器已失联（可能退出了存档）";
    case 5:
      return "联机协议异常，请稍后重试";
    default:
      return "无法连接房主，房间可能已关闭或网络不稳定";
  }
});
const tcDifficulty = computed(() => {
  switch (tc.value?.state?.difficulty) {
    case "EASIEST":
      return "连接难度：极低";
    case "SIMPLE":
      return "连接难度：简单";
    case "TOUGH":
      return "连接难度：较高";
    case "MEDIUM":
      return "连接难度：中等";
    default:
      return "正在评估连接难度…";
  }
});

const tcTough = computed(() => tc.value?.state?.difficulty === "TOUGH");
/// 断线重试用的房间码：异常状态里可能还留着，页面输入框兜底
const tcRetryRoom = computed(() => (tc.value?.state?.room || tcRoomInput.value).trim());

/* ---------- 联机信息：延迟与成员 ---------- */

const tcPing = ref<ServerPingResult | null>(null);
const tcPingError = ref("");
let tcPingTimer: number | undefined;
let tcPingBusy = false;

/// guest-ok 的 tcUrl 是本地转发地址；不带端口时按默认 25565 查状态
const tcPingAddress = computed(() => {
  const url = tcUrl.value.trim();
  if (!url) return "";
  return url.includes(":") ? url : `${url}:25565`;
});

const tcLatencyText = computed(() => {
  if (tcPingError.value) return "通道无响应";
  if (tcPing.value === null) return "检测中…";
  return `${tcPing.value.latency_ms} ms`;
});

const tcLatencyClass = computed(() => {
  const latency = tcPing.value?.latency_ms;
  if (latency === undefined) return "";
  if (latency < 80) return "tc-stat--good";
  if (latency < 160) return "tc-stat--ok";
  return "tc-stat--bad";
});

async function refreshTcPing() {
  const address = tcPingAddress.value;
  if (!address || tcPingBusy) return;
  tcPingBusy = true;
  try {
    tcPing.value = await api.serverPing(address);
    tcPingError.value = "";
  } catch (err) {
    tcPing.value = null;
    tcPingError.value = String(err);
  } finally {
    tcPingBusy = false;
  }
}

function startTcPing() {
  stopTcPing();
  void refreshTcPing();
  tcPingTimer = window.setInterval(skipWhenHidden(() => void refreshTcPing()), 10000);
}

function stopTcPing() {
  if (tcPingTimer) {
    window.clearInterval(tcPingTimer);
    tcPingTimer = undefined;
  }
  tcPing.value = null;
  tcPingError.value = "";
}

watch([tcStateName, tab], ([state, current]) => {
  if (state === "guest-ok" && current === "room") startTcPing();
  else stopTcPing();
});

const tcMemberCount = computed(() => tcProfiles.value.length);

function tcMemberRole(kind: string) {
  if (kind === "HOST") return "房主";
  if (kind === "LOCAL") return "你";
  return "成员";
}

/// 本地「最近一起玩的人」：陶瓦没有好友接口，只能自己记
interface TcRecent {
  machine_id: string;
  name: string;
  room: string;
  ts: number;
}

const RECENTS_KEY = "docl.tc.recents";
const recents = ref<TcRecent[]>([]);
/// 上一次看到的房间成员，用来提示有人进入/离开
let knownMembers: { id: string; name: string }[] = [];

function loadRecents() {
  try {
    const raw = localStorage.getItem(RECENTS_KEY);
    const parsed = raw ? JSON.parse(raw) : [];
    recents.value = Array.isArray(parsed) ? parsed : [];
  } catch {
    recents.value = [];
  }
}

function saveRecents() {
  try {
    localStorage.setItem(RECENTS_KEY, JSON.stringify(recents.value));
  } catch {
    // 隐私模式写不进去就算了，不影响联机
  }
}

function clearRecents() {
  recents.value = [];
  saveRecents();
}

/// 房主视角自己是 HOST，房客视角自己是 LOCAL，其余才是「一起玩过的人」
function rememberPlayers(state: TcState) {
  const room = (state.room ?? "").trim();
  if (!room) return;
  const selfKind = state.state === "guest-ok" ? "LOCAL" : "HOST";
  const ts = Date.now();
  let changed = false;
  for (const profile of state.profiles ?? []) {
    if (!profile.machine_id) continue;
    if (profile.kind === selfKind || profile.kind === "LOCAL") continue;
    const entry: TcRecent = {
      machine_id: profile.machine_id,
      name: profile.name || "未知玩家",
      room,
      ts,
    };
    const index = recents.value.findIndex((item) => item.machine_id === profile.machine_id);
    if (index >= 0) {
      // 状态会持续轮询，只有名字或房间变化时才写 localStorage
      const prev = recents.value[index];
      if (prev.name !== entry.name || prev.room !== entry.room) {
        recents.value[index] = entry;
        changed = true;
      }
    } else {
      recents.value.unshift(entry);
      changed = true;
    }
  }
  if (changed) {
    recents.value = recents.value.slice(0, 12);
    saveRecents();
  }
}

/// 写入新状态，顺带处理成员变动提示与本地记录
function applyTcState(next: TcStatus) {
  const state = next.state;
  tc.value = next;
  if (!state) return;
  const active = state.state === "host-ok" || state.state === "guest-ok";
  if (!active) {
    knownMembers = [];
    return;
  }
  const now = (state.profiles ?? [])
    .filter((profile) => profile.kind !== "LOCAL")
    .map((profile) => ({
      id: profile.machine_id,
      name: profile.name || "有人",
    }));
  // 第一次拿到成员列表时只记录不提示，避免刚进房就刷一堆通知
  if (knownMembers.length) {
    for (const member of now) {
      if (!knownMembers.some((item) => item.id === member.id)) {
        notify(`${member.name} 加入了房间`);
      }
    }
    for (const member of knownMembers) {
      if (!now.some((item) => item.id === member.id)) {
        notify(`${member.name} 离开了房间`);
      }
    }
  }
  knownMembers = now;
  rememberPlayers(state);
}

watch(
  () => store.installed,
  (list) => {
    if (!versionId.value || !list.some((item) => item.id === versionId.value)) {
      versionId.value = selectedVersion.value?.id ?? list[0]?.id ?? "";
    }
  },
  { immediate: true }
);

function secondsLabel(lastSeen: number) {
  const diff = Math.max(0, now.value - lastSeen);
  if (diff < 3) return "刚刚";
  if (diff < 60) return `${diff} 秒前`;
  return `${Math.floor(diff / 60)} 分钟前`;
}

function usedLabel(lastUsed: number) {
  if (!lastUsed) return "";
  const date = new Date(lastUsed * 1000);
  return `${String(date.getMonth() + 1).padStart(2, "0")}-${String(
    date.getDate()
  ).padStart(2, "0")} ${String(date.getHours()).padStart(2, "0")}:${String(
    date.getMinutes()
  ).padStart(2, "0")}`;
}

async function refreshLan(armError = false) {
  if (armError) lanErrorArmed.value = true;
  try {
    lan.value = await api.lanRooms();
  } catch (err) {
    lan.value = { rooms: [], error: String(err) };
  } finally {
    scanning.value = false;
    now.value = Math.floor(Date.now() / 1000);
  }
}

function shareLanWithSakura(room: { port: number }) {
  if (!room.port) {
    notify("这个局域网世界没有可用的端口", "err");
    return;
  }
  store.pendingSakuraPort = room.port;
  tab.value = "sakura";
  notify(`已带入局域网端口 ${room.port}，确认节点后点击开始联机`);
}

function openLanTab() {
  tab.value = "lan";
  lanErrorArmed.value = true;
}

watch(tab, (value) => {
  if (value !== "lan") lanErrorArmed.value = false;
});

async function refreshHall() {
  if (hallLoading.value) return;
  hallLoading.value = true;
  hallError.value = "";
  try {
    hall.value = await api.hallRooms();
  } catch (err) {
    hall.value = [];
    hallError.value = String(err);
  } finally {
    hallLoading.value = false;
  }
}

async function joinHallRoom(room: HallRoom) {
  // 进房前校验版本 / 加载器 / Mod 列表；大厅源没广播这些字段时会自动跳过
  if (versionId.value) {
    try {
      const check = await api.roomModCheck(
        versionId.value,
        room.version ?? "",
        room.loader ?? "",
        room.mods ?? []
      );
      const lines = [...check.problems];
      if (check.missing.length) {
        lines.push(`缺少房间需要的 Mod：${check.missing.slice(0, 8).join("、")}`);
      }
      if (lines.length) {
        const proceed = await confirm(`${lines.join("\n")}\n\n仍要加入这个房间吗？`, {
          title: "房间内容与当前实例不一致",
          kind: "warning",
        });
        if (!proceed) {
          tab.value = "room";
          return;
        }
      }
    } catch {
      // 校验失败不阻塞进房，交给陶瓦的报错提示
    }
  }
  tcRoomInput.value = room.room;
  tab.value = "room";
  // 首次使用需要下载组件，这里等准备流程真正结束再判断
  if (!tc.value?.running && !tcError.value) await prepareTc();
  if (!tc.value?.running) return;
  await joinTc();
}

/// 局域网房间加入前先探一次端口：连不上就给中文原因，不把玩家直接丢进
/// Minecraft 的「无法快速进入游戏」英文报错页。
async function preflightLan(address: string) {
  try {
    await api.lanProbe(address);
    return true;
  } catch (err) {
    const reason = String(err);
    let hint = "两台电脑可能不在同一网段，或任一方的 VPN / 加速器占用了路由。";
    if (reason.includes("超时")) {
      hint = "常见原因是房主的 Windows 防火墙拦了这个端口，或热点开了客户端隔离。";
    } else if (reason.includes("拒绝")) {
      hint = "房主的世界可能已关闭或换了端口，让房主重新「对局域网开放」后再试。";
    } else if (reason.includes("不可达") || reason.toLowerCase().includes("unreachable")) {
      hint = "房主可能拿到的是 169.254.x.x 这类无效地址，或你们被分到了不同网段。";
    }
    return await confirm(
      `连不上 ${address}\n\n${reason}\n\n${hint}\n\n可以先用游戏内「直接连接」输入这个地址排查。仍要启动游戏尝试吗？`,
      { title: "局域网连接自检", kind: "warning" }
    );
  }
}

async function join(address: string, opts?: { lan?: boolean }) {
  if (joining.value) return;
  if (!versionId.value) {
    notify("请先安装并选择一个游戏版本", "err");
    store.page = "download";
    return;
  }
  joining.value = address;
  try {
    if (opts?.lan && !(await preflightLan(address))) return;
    await rememberServer(address);
    await launchServer(address, versionId.value);
  } finally {
    joining.value = "";
  }
}

function joinDirect() {
  const value = directAddress.value.trim();
  if (!value) {
    notify("请输入服务器地址", "err");
    return;
  }
  void join(value);
}

function removeRecent(address: string) {
  void forgetServer(address);
  delete pings[address];
}

async function pingAll() {
  if (pinging.value) return;
  const targets = recentServers.value.map((item) => item.address);
  if (!targets.length) return;
  pinging.value = true;
  for (const address of targets) pings[address] = { status: "loading" };
  await Promise.all(
    targets.map(async (address) => {
      try {
        const result = await api.serverPing(address);
        pings[address] = { status: "ok", result };
      } catch (err) {
        pings[address] = { status: "err", message: String(err) };
      }
    })
  );
  pinging.value = false;
}

async function addFavorite() {
  const value = favoriteAddress.value.trim();
  if (!value) {
    notify("请输入服务器地址", "err");
    return;
  }
  await rememberServer(value);
  favoriteAddress.value = "";
  void pingAll();
}

function faviconOf(address: string): string {
  const state = pings[address];
  return state?.status === "ok" ? state.result.favicon ?? "" : "";
}

function titleOf(server: ServerEntry): string {
  const state = pings[server.address];
  if (state?.status === "ok" && state.result.motd) return state.result.motd;
  return server.address;
}

function stateLine(server: ServerEntry): string {
  const state = pings[server.address];
  if (!state || state.status === "loading") return `${server.address} · 查询中…`;
  if (state.status === "err") return `${server.address} · 离线或无法连接`;
  const info = state.result;
  const parts = [
    server.address,
    `${info.players_online}/${info.players_max} 人`,
    `${info.latency_ms}ms`,
  ];
  if (info.version_name) parts.push(info.version_name);
  return parts.join(" · ");
}

function iconClass(address: string): string {
  const state = pings[address];
  if (!state || state.status === "loading") return "";
  return state.status === "ok" ? "mp-room__icon--on" : "mp-room__icon--off";
}

function tipOf(address: string): string {
  const state = pings[address];
  if (!state) return "";
  if (state.status === "loading") return "正在查询服务器状态…";
  if (state.status === "err") return state.message;
  return state.result.players_sample.length
    ? `在线玩家：${state.result.players_sample.join("、")}`
    : "服务器在线";
}

function startPingPolling() {
  stopPingPolling();
  pingTimer = window.setInterval(skipWhenHidden(() => void pingAll()), 30000);
}

function stopPingPolling() {
  if (pingTimer) {
    window.clearInterval(pingTimer);
    pingTimer = undefined;
  }
}

async function loadServerVersions() {
  try {
    serverVersions.value = await api.serverVersions();
    if (
      !serverVersionId.value ||
      !serverVersions.value.some((item) => item.id === serverVersionId.value)
    ) {
      serverVersionId.value = serverVersions.value[0]?.id ?? "";
    }
  } catch {
    serverVersions.value = [];
  }
}

async function refreshServer() {
  try {
    serverStatus.value = await api.serverStatus();
    now.value = Math.floor(Date.now() / 1000);
  } catch {
    serverStatus.value = null;
  }
}

async function startServer() {
  if (serverBusy.value) return;
  if (!serverForm.eula) {
    notify("请先勾选同意 Minecraft EULA", "err");
    return;
  }
  if (!serverVersionId.value) {
    notify("没有可用于开服的版本", "err");
    return;
  }
  if (serverForm.whiteList && !serverForm.playerName.trim()) {
    // 不硬拦：允许先开服再在控制台 whitelist add，但必须让用户知道现在谁都进不来
    const ok = await confirm(
      "已开启白名单但没填「你的游戏 ID」，开服后暂时没有人能进入。\n" +
        "可以开服后在控制台执行 whitelist add <名字>，或现在回去填上。是否继续开服？",
      { title: "白名单为空", kind: "warning" }
    );
    if (!ok) return;
  }
  serverBusy.value = true;
  let started = false;
  try {
    serverStatus.value = await api.serverStart(serverVersionId.value, {
      port: Number(serverForm.port) || 25565,
      motd: serverForm.motd,
      max_players: Number(serverForm.maxPlayers) || 10,
      view_distance: Number(serverForm.viewDistance) || 8,
      online_mode: serverForm.onlineMode,
      white_list: serverForm.whiteList,
      accept_eula: true,
      player_name: serverForm.playerName.trim(),
      memory_mb: serverForm.memory > 0 ? serverForm.memory : undefined,
      backup_interval_min: Number(serverForm.backupInterval) || 0,
      backup_keep: Number(serverForm.backupKeep) || 5,
      backup_keep_days: Number(serverForm.backupKeepDays) || 0,
      backup_before_start: serverForm.backupBeforeStart,
      auto_restart: serverForm.autoRestart,
    });
    notify("服务端已启动，正在等待就绪");
    started = true;
  } catch (err) {
    notify(`启动服务端失败：${String(err)}`, "err");
  } finally {
    serverBusy.value = false;
    await refreshServer();
  }
  // 开服成功才比对：省得用户进游戏才发现少装，只提示不拦进服
  if (started) void promptModDifference();
}

/// 开服后的静默比对：有差异才提示一句，明细仍交给「校验客户端 Mod」按钮
async function promptModDifference() {
  const id = backupTargetId.value;
  if (!id) return;
  // 服务端包没有对应的客户端实例可比，和「校验客户端 Mod」按钮的隐藏条件保持一致
  if (id.startsWith("pack:")) return;
  try {
    const report = await api.serverModCheck(id);
    const parts: string[] = [];
    if (report.missing.length) parts.push(`缺少 ${report.missing.length} 个`);
    if (report.extra.length) parts.push(`多出 ${report.extra.length} 个`);
    if (report.changed.length) parts.push(`同名不同版本 ${report.changed.length} 个`);
    if (!parts.length) return;
    notify(
      `客户端 Mod 与服务端不一致：${parts.join("，")}。可点「校验客户端 Mod」查看明细`,
      "err"
    );
  } catch {
    // 自动比对失败不打扰用户，手动校验入口仍然保留
  }
}

async function stopServer() {
  try {
    await api.serverStop();
    notify("已发送停止命令");
  } catch (err) {
    notify(`停止失败：${String(err)}`, "err");
  }
}

async function runConsoleCommand(line: string) {
  const text = line.trim();
  if (!text) return;
  const issue = consoleIssue(text);
  consoleHint.value = issue;
  // JVM 参数和中文指令 100% 是误操作，直接拦截；其它只提示，用户装了插件仍可发送
  if (issue === "jvm") {
    notify("这是 Java 虚拟机参数，需要在设置里填写", "err");
    return;
  }
  if (issue === "cjk") {
    notify("控制台只接受英文服务端指令，含中文会被服务端拒绝", "err");
    return;
  }
  try {
    await api.serverCommand(text);
    if (consoleInput.value.trim() === text) consoleInput.value = "";
    consoleHistoryIndex = -1;
    consoleDraft = "";
    rememberConsoleCommand(text);
  } catch (err) {
    notify(`发送失败：${String(err)}`, "err");
  }
}

function sendConsole() {
  void runConsoleCommand(consoleInput.value);
}

function openPerformanceSettings() {
  store.page = "settings";
  store.settingsFocus = "performance";
}

interface ConsoleNote {
  level: "info" | "warn" | "error";
  text: string;
  action?: { label: string; kind: "whitelist" | "settings"; name?: string };
}

/// 已知日志的注解：把 “警告原文” 翻译成 “发生了什么 + 该点哪里”
function consoleNote(line: string): ConsoleNote | null {
  if (/Can't keep up!.*Running \d+ms or \d+ ticks behind/i.test(line)) {
    return {
      level: "info",
      text: "启动或保存区块瞬间的阻塞，原版服务端正常现象，无需处理；若正好此刻登录，稍等重进即可。",
    };
  }
  if (/SERVER IS RUNNING IN OFFLINE\/INSECURE MODE/i.test(line)) {
    return {
      level: "info",
      text: "离线模式已生效。自己或局域网游玩没问题，开公网请改回正版验证。",
    };
  }
  if (/handleDisconnection\(\) called twice/i.test(line)) {
    return { level: "info", text: "无害提示，可忽略。" };
  }
  if (/lost connection: Disconnected/i.test(line)) {
    return {
      level: "warn",
      text: "客户端主动断开。若本机或朋友反复被踢，先检查：离线账号遇上正版验证（需停服后关闭），或客户端与服务端版本不一致。",
    };
  }
  if (/not white-listed on this server/i.test(line)) {
    const name =
      /Disconnecting\s+(\w+)/i.exec(line)?.[1] ??
      /^\[[^\]]+\]\s+(\w+)\s+\/\d/i.exec(line)?.[1];
    return {
      level: "error",
      text: "该账号不在白名单，服务器把连接拒绝了。",
      action: name
        ? { label: `加入白名单：${name}`, kind: "whitelist", name }
        : undefined,
    };
  }
  if (/Address already in use|Failed to bind to port|BindException/i.test(line)) {
    return {
      level: "error",
      text: "端口被占用：可能已有一个服务端在运行，换一个端口后重启即可。",
    };
  }
  if (/UnsupportedClassVersionError|class file version/i.test(line)) {
    return {
      level: "error",
      text: "Java 版本过低，加载器或游戏需要更高版本。",
      action: { label: "打开设置", kind: "settings" },
    };
  }
  if (/OutOfMemoryError|Java heap space/i.test(line)) {
    return {
      level: "error",
      text: "内存不足。原版服务端主要吃单线程 CPU，调内存收益有限，但过小会直接崩溃。",
      action: { label: "打开设置", kind: "settings" },
    };
  }
  if (/Unknown or incomplete command/i.test(line)) {
    return {
      level: "warn",
      text: "控制台只接受服务端指令；Java 参数请在「设置 → 性能与参数」里填写。",
    };
  }
  return null;
}

/// 日志行内容不变时注解也不会变；后端每 1.5 秒回传全量日志，
/// 逐行跑正则太浪费，这里按行缓存，只有新行才重新匹配。
const consoleNoteCache = new Map<string, ConsoleNote | null>();

function cachedNote(line: string): ConsoleNote | null {
  const key = `${serverStatus.value?.loader ?? ""}\u0000${line}`;
  const hit = consoleNoteCache.get(key);
  if (hit !== undefined) return hit;
  const note = consoleNote(line);
  // 日志最多 400 行，超出后整体清空，避免长时间运行时无限增长
  if (consoleNoteCache.size > 1200) consoleNoteCache.clear();
  consoleNoteCache.set(key, note);
  return note;
}

/// 按常见服务端日志级别给原始行着色；没有专门注解的行也能一眼看出警告与错误
function lineSeverity(line: string): "" | "warn" | "error" {
  if (/\b(?:ERROR|FATAL|SEVERE)\b|Exception|Error:/i.test(line)) return "error";
  if (/\bWARN(?:ING)?\b/i.test(line)) return "warn";
  return "";
}

const consoleQuery = ref("");
const consoleOnlyWarn = ref(false);
const allConsoleLines = computed(() =>
  (serverStatus.value?.log ?? []).map((line) => ({
    line,
    note: cachedNote(line),
    severity: lineSeverity(line),
  }))
);
const consoleFiltered = computed(
  () => Boolean(consoleQuery.value.trim()) || consoleOnlyWarn.value
);
const consoleLines = computed(() => {
  const keyword = consoleQuery.value.trim().toLowerCase();
  return allConsoleLines.value.filter((item) => {
    if (consoleOnlyWarn.value) {
      const noteLevel = item.note?.level ?? "";
      if (!item.severity && noteLevel !== "warn" && noteLevel !== "error") return false;
    }
    if (!keyword) return true;
    return (
      item.line.toLowerCase().includes(keyword) ||
      (item.note?.text.toLowerCase().includes(keyword) ?? false)
    );
  });
});

async function copyConsoleLog() {
  const source = consoleFiltered.value ? consoleLines.value : allConsoleLines.value;
  const lines = source.map((item) => item.line);
  if (!lines.length) {
    notify("没有可复制的日志", "err");
    return;
  }
  try {
    await navigator.clipboard.writeText(lines.join("\n"));
    notify(
      consoleFiltered.value
        ? `已复制筛选结果（${lines.length} 行）`
        : `已复制全部日志（${lines.length} 行）`
    );
  } catch (err) {
    notify(`复制日志失败：${String(err)}`, "err");
  }
}

function runNoteAction(action: NonNullable<ConsoleNote["action"]>) {
  if (action.kind === "whitelist" && action.name) {
    void addWhitelist(action.name);
    return;
  }
  openPerformanceSettings();
}

async function addWhitelist(name: string) {
  try {
    await api.serverCommand(`whitelist add ${name}`);
    notify(`已发送：whitelist add ${name}`);
    setTimeout(() => void refreshServer(), 800);
  } catch (err) {
    notify(`加入白名单失败：${String(err)}`, "err");
  }
}

async function makeReport() {
  reportBusy.value = true;
  try {
    reportText.value = await api.serverDiagnostic();
    reportOpen.value = true;
  } catch (err) {
    notify(`生成诊断报告失败：${String(err)}`, "err");
  } finally {
    reportBusy.value = false;
  }
}

async function copyReport() {
  try {
    await navigator.clipboard.writeText(reportText.value);
    notify("诊断报告已复制，可直接发给客服或其它 AI");
  } catch (err) {
    notify(`复制失败，请手动全选复制：${String(err)}`, "err");
  }
}

function openServerDir() {
  if (serverStatus.value?.dir) openFolder(serverStatus.value.dir);
}

/// 备份与校验都针对当前服务端；停止后也能查看该服务端的备份
const backupTargetId = computed(
  () => serverStatus.value?.version_id ?? serverVersionId.value
);

function formatBackupTime(seconds: number) {
  if (!seconds) return "";
  return new Date(seconds * 1000).toLocaleString();
}

function formatSize(bytes: number) {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024 / 1024).toFixed(1)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

async function loadServerBackups() {
  const id = backupTargetId.value;
  const token = ++serverBackupToken;
  if (!id) {
    serverBackups.value = [];
    return;
  }
  try {
    const list = await api.serverBackups(id);
    // 快速切换版本 / 停服状态变化时只认最后一次请求
    if (token !== serverBackupToken || backupTargetId.value !== id) return;
    serverBackups.value = list;
  } catch {
    if (token === serverBackupToken && backupTargetId.value === id) {
      serverBackups.value = [];
    }
  }
}

async function backupNow() {
  if (backupBusy.value) return;
  const id = backupTargetId.value;
  if (!id) return;
  backupBusy.value = true;
  try {
    const backup = await api.serverBackupNow(id);
    notify(
      backup.consistent
        ? "已备份服务端世界"
        : "已备份服务端世界（运行中，世界可能处于写入中间状态）"
    );
    await loadServerBackups();
  } catch (err) {
    notify(`备份失败：${String(err)}`, "err");
  } finally {
    backupBusy.value = false;
  }
}

async function removeBackup(item: ServerBackup) {
  const id = backupTargetId.value;
  if (!id) return;
  const ok = await confirm(
    `将删除备份「${formatBackupTime(item.created)}」，无法恢复。是否继续？`,
    { title: "删除备份", kind: "warning" }
  );
  if (!ok || backupTargetId.value !== id) return;
  try {
    await api.serverBackupDelete(id, item.path);
    await loadServerBackups();
  } catch (err) {
    notify(`删除备份失败：${String(err)}`, "err");
  }
}

/// 还原备份：要求服务端已停止，后端覆盖前会把当前世界另存一份
async function restoreBackup(item: ServerBackup) {
  if (restoreBusy.value) return;
  const id = backupTargetId.value;
  if (!id) return;
  const ok = await confirm(
    `将用「${formatBackupTime(item.created)}」的备份覆盖当前世界，` +
      "覆盖前会自动把现在的世界再备份一份。还原后需要重新开服。是否继续？",
    { title: "还原世界", kind: "warning" }
  );
  if (!ok || backupTargetId.value !== id) return;
  restoreBusy.value = true;
  try {
    const result = await api.serverRestoreBackup(id, item.path);
    notify(`已还原 ${result.files} 个世界文件，重新开服后生效`);
    await loadServerBackups();
  } catch (err) {
    notify(`还原失败：${String(err)}`, "err");
  } finally {
    restoreBusy.value = false;
  }
}

/// 对比客户端实例与服务端 mods；只提示差异，不阻止进入游戏
const modSyncOptions = [
  { value: "to_client", label: "以服务端为准，同步到客户端" },
  { value: "to_server", label: "以客户端为准，同步到服务端" },
];

watch(modSyncDirection, () => {
  if (modSyncBusy.value) return;
  modSyncSelected.value = [];
  modSyncFailures.value = [];
});

function modSyncDisabled(_file: string, kind: "missing" | "extra" | "changed") {
  if (modSyncDirection.value === "to_server") return kind === "missing";
  return kind === "extra";
}

function toggleModSyncFile(file: string, kind: "missing" | "extra" | "changed") {
  if (modSyncBusy.value || modSyncDisabled(file, kind)) return;
  if (modSyncSelected.value.includes(file)) {
    modSyncSelected.value = modSyncSelected.value.filter((item) => item !== file);
  } else {
    modSyncSelected.value = [...modSyncSelected.value, file];
  }
}

async function syncServerMods() {
  const id = modCheckTargetId.value;
  if (!id || !modCheck.value || !modSyncSelected.value.length || modSyncBusy.value) return;
  if (backupTargetId.value !== id) {
    notify("当前服务端已切换，请重新校验 Mod 后再同步", "err");
    return;
  }
  if (serverStatus.value) {
    notify("服务端运行中，请先停止服务端再同步 Mod", "err");
    return;
  }
  const directionLabel =
    modSyncDirection.value === "to_client" ? "服务端 → 客户端" : "客户端 → 服务端";
  const ok = await confirm(
    `将把 ${modSyncSelected.value.length} 个 Mod 按「${directionLabel}」同步：\n\n${modSyncSelected.value.join("\n")}\n\n目标目录中的同名文件会先备份到服务端 backups/mods-sync/，复制后校验 SHA-1。继续吗？`,
    { title: "同步 Mod", kind: "warning" }
  );
  if (!ok) return;
  modSyncBusy.value = true;
  try {
    const result = await api.serverModSync(
      id,
      modSyncDirection.value,
      modSyncSelected.value
    );
    modSyncFailures.value = [...result.failed];
    modSyncBackupDir.value = result.backup_dir;
    const parts = [`已同步 ${result.copied} 个 Mod`];
    if (result.failed.length) {
      parts.push(
        `${result.failed.length} 个失败：${result.failed.slice(0, 3).join("；")}${
          result.failed.length > 3 ? " 等" : ""
        }`
      );
    }
    if (result.backup_dir) parts.push("旧文件已备份");
    notify(parts.join("，"), result.failed.length ? "err" : undefined);
    if (result.failed.length) {
      // 只保留失败文件的勾选，方便修正后直接重试；
      // 不按「：」切分，避免文件名本身含全角冒号时被截断
      const failedNames = new Set(
        modSyncSelected.value.filter((file) =>
          result.failed.some((item) => item === file || item.startsWith(`${file}：`))
        )
      );
      modSyncSelected.value = modSyncSelected.value.filter((file) => failedNames.has(file));
    } else {
      modSyncSelected.value = [];
    }
    try {
      modCheck.value = await api.serverModCheck(id);
    } catch {
      // 同步已经完成，刷新差异失败不覆盖同步结果
    }
  } catch (err) {
    modSyncFailures.value = [String(err)];
    notify(`同步失败：${String(err)}`, "err");
  } finally {
    modSyncBusy.value = false;
  }
}

async function checkServerMods() {
  if (modCheckBusy.value) return;
  const id = backupTargetId.value;
  if (!id) return;
  modCheckBusy.value = true;
  try {
    const result = await api.serverModCheck(id);
    // 校验期间切换了服务端：丢弃旧结果，避免把 A 的差异同步到 B
    if (backupTargetId.value !== id) return;
    modCheck.value = result;
    modCheckTargetId.value = id;
    modSyncDirection.value = "to_client";
    modSyncSelected.value = [];
    modSyncFailures.value = [];
    modSyncBackupDir.value = null;
    modCheckOpen.value = true;
  } catch (err) {
    notify(`校验 Mod 失败：${String(err)}`, "err");
  } finally {
    modCheckBusy.value = false;
  }
}

/// 只有 Bukkit 系与 Fabric 服务端会加载 plugins 目录
const pluginPlatform = computed(() =>
  ["paper", "spigot", "purpur", "folia", "fabric"].includes(serverStatus.value?.loader ?? "")
);

const pluginUpdateMap = computed(() => {
  const map: Record<string, ServerPluginUpdate> = {};
  for (const item of pluginUpdates.value?.updates ?? []) map[item.file] = item;
  return map;
});
const pluginUpdatingFile = ref("");

/// 运行中的服务端可能独占 jar，重命名 / 删除容易失败，先要求停止
const pluginLocked = computed(() => Boolean(serverStatus.value));

async function loadPlugins() {
  const id = pluginTargetId.value;
  if (!id) return;
  pluginsBusy.value = true;
  try {
    plugins.value = await api.serverPlugins(id);
  } catch (err) {
    plugins.value = [];
    notify(`读取插件列表失败：${String(err)}`, "err");
  } finally {
    pluginsBusy.value = false;
  }
}

async function openPlugins() {
  // 记住打开时的服务端，避免弹层打开后下拉又切到别的版本
  pluginTargetId.value = backupTargetId.value;
  pluginsOpen.value = true;
  pluginUpdates.value = null;
  pluginUpdateNote.value = "";
  await loadPlugins();
}

async function togglePlugin(plugin: ServerPlugin, enabled: boolean) {
  const id = pluginTargetId.value;
  if (!id) return;
  try {
    await api.serverPluginToggle(id, plugin.file, enabled);
    pluginUpdates.value = null;
    await loadPlugins();
  } catch (err) {
    notify(`切换插件状态失败：${String(err)}`, "err");
  }
}

async function removePlugin(plugin: ServerPlugin) {
  const id = pluginTargetId.value;
  if (!id) return;
  const ok = await confirm(`将删除插件「${plugin.name}」，无法恢复。是否继续？`, {
    title: "删除插件",
    kind: "warning",
  });
  if (!ok) return;
  try {
    await api.serverPluginRemove(id, plugin.file);
    pluginUpdates.value = null;
    await loadPlugins();
  } catch (err) {
    notify(`删除插件失败：${String(err)}`, "err");
  }
}

async function importPlugins() {
  const id = pluginTargetId.value;
  if (!id) return;
  const picked = await openDialog({
    title: "选择插件 jar",
    multiple: true,
    filters: [{ name: "服务端插件", extensions: ["jar"] }],
  });
  const paths = (Array.isArray(picked) ? picked : picked ? [picked] : []).filter(
    (item): item is string => typeof item === "string"
  );
  if (!paths.length) return;
  pluginsBusy.value = true;
  try {
    const count = await api.serverPluginImport(id, paths);
    notify(`已导入 ${count} 个插件，重启服务端后生效`);
    pluginUpdates.value = null;
    await loadPlugins();
  } catch (err) {
    notify(`导入插件失败：${String(err)}`, "err");
  } finally {
    pluginsBusy.value = false;
  }
}

async function checkPluginUpdates() {
  const id = pluginTargetId.value;
  if (!id || pluginsBusy.value) return;
  pluginsBusy.value = true;
  pluginUpdateNote.value = "";
  try {
    const report = await api.serverPluginsUpdates(id);
    pluginUpdates.value = report;
    const parts = [`已检查 ${report.checked} 个`];
    if (report.updates.length) parts.push(`${report.updates.length} 个可更新`);
    if (report.unmatched.length) parts.push(`${report.unmatched.length} 个未收录`);
    if (report.truncated) parts.push(`另有 ${report.truncated} 个本轮未检查`);
    pluginUpdateNote.value = parts.join(" · ");
  } catch (err) {
    notify(`检查插件更新失败：${String(err)}`, "err");
  } finally {
    pluginsBusy.value = false;
  }
}

/// 下载并替换单个插件：旧文件会先备份到服务端 backups/plugins，更新后需重启服务端生效
async function updatePlugin(plugin: ServerPlugin, update: ServerPluginUpdate) {
  const id = pluginTargetId.value;
  if (!id || pluginUpdatingFile.value) return;
  if (pluginLocked.value) {
    notify("服务端运行中，请先停止服务端再更新插件", "err");
    return;
  }
  pluginUpdatingFile.value = plugin.file;
  try {
    await api.serverPluginUpdate(
      id,
      plugin.file,
      update.download_url,
      update.file_name,
      update.sha1
    );
    if (pluginUpdates.value) {
      pluginUpdates.value.updates = pluginUpdates.value.updates.filter(
        (item) => item.file !== plugin.file
      );
    }
    notify(`已更新 ${plugin.name} 到 ${update.latest}，旧版本已备份，重启服务端后生效`);
    await loadPlugins();
  } catch (err) {
    notify(`更新插件失败：${String(err)}`, "err");
  } finally {
    pluginUpdatingFile.value = "";
  }
}

async function exportServerPack() {
  if (exportBusy.value) return;
  const id = backupTargetId.value;
  if (!id) return;
  const label = serverVersionLabel(id).replace(/[<>:"/\\|?*]/g, "-");
  const target = await saveDialog({
    title: "导出服务端包",
    defaultPath: `${label}-server.zip`,
    filters: [{ name: "服务端包 ZIP", extensions: ["zip"] }],
  });
  if (!target) return;
  exportBusy.value = true;
  try {
    const result = await api.serverPackExport(id, target);
    notify(`已导出 ${result.files} 个文件（${formatSize(result.bytes)}）`);
  } catch (err) {
    notify(`导出服务端包失败：${String(err)}`, "err");
  } finally {
    exportBusy.value = false;
  }
}

watch(
  // 停服后要按当前选中的版本展示备份，切换版本时也要重新读。
  // 拼成字符串：服务端状态每 1.5 秒刷新一次，直接返回数组会每次都判为变化而反复重读
  () => `${serverStatus.value?.version_id ?? ""}|${serverVersionId.value}`,
  () => void loadServerBackups()
);

async function copyAddress(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    notify("地址已复制");
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

function prepareTc(): Promise<void> {
  if (tcPrepareTask) return tcPrepareTask;
  tcPreparing.value = true;
  tcError.value = "";
  tcFailures = 0;
  tcPrepareTask = (async () => {
    try {
      tc.value = await api.terracottaPrepare();
      if (tc.value.running) {
        startTcPolling();
        if (tab.value === "room" && tcStateName.value === "host-scanning") startScanClock();
      }
    } catch (err) {
      tcError.value = String(err);
    } finally {
      tcPreparing.value = false;
      tcPrepareTask = null;
    }
  })();
  return tcPrepareTask;
}

/// 进入房间页时同步一次状态：已有实例（含其他启动器启动的）直接展示，
/// 不触发组件下载和进程启动；真正的启动要等用户点「启动陶瓦联机」。
async function syncTc() {
  // 正在准备组件时不要用旧状态覆盖进度
  if (tcPrepareTask) return;
  try {
    const next = await api.terracottaStatus();
    applyTcState(next);
    if (next.running) {
      startTcPolling();
      if (tab.value === "room" && tcStateName.value === "host-scanning") startScanClock();
    }
  } catch {
    // 读不到状态不打扰用户，点「启动陶瓦联机」时会再走一次准备流程
  }
}

async function refreshTc() {
  if (!tc.value?.running) return;
  try {
    const next = await api.terracottaStatus();
    if (next.error) {
      tcFailures += 1;
      if (tcFailures >= 3) applyTcState(next);
      return;
    }
    tcFailures = 0;
    applyTcState(next);
  } catch {
    tcFailures += 1;
    if (tcFailures >= 3 && tc.value) {
      tc.value = { ...tc.value, error: "无法读取陶瓦联机状态" };
    }
  }
}

function startTcPolling() {
  if (tcPolling) return;
  tcPolling = true;
  if (!tcTimer) tcTimer = window.setTimeout(() => void pollTc(), 0);
}

function stopTcPolling() {
  tcPolling = false;
  if (tcTimer) {
    window.clearTimeout(tcTimer);
    tcTimer = undefined;
  }
}

/// 连接 / 扫描阶段要快速反馈，稳定状态放慢，减少本地状态请求
function tcPollDelay() {
  switch (tcStateName.value) {
    case "guest-connecting":
    case "guest-starting":
    case "host-starting":
    case "host-scanning":
    case "exception":
      return 700;
    default:
      return 1800;
  }
}

/// 上一次请求结束后再排下一次：组件卡住时不会越堆越多
async function pollTc() {
  tcTimer = undefined;
  if (!tcPolling) return;
  if (!document.hidden) await refreshTc();
  if (tcPolling) tcTimer = window.setTimeout(() => void pollTc(), tcPollDelay());
}

async function hostTc() {
  if (tcBusy.value) return;
  tcBusy.value = true;
  tcError.value = "";
  try {
    await api.terracottaHost(null, tcPlayer.value.trim() || null);
    await refreshTc();
  } catch (err) {
    notify(`创建房间失败：${String(err)}`, "err");
  } finally {
    tcBusy.value = false;
  }
}

async function joinTc() {
  if (tcBusy.value) return;
  const room = tcRoomInput.value.trim();
  if (!room) {
    notify("请输入房间邀请码", "err");
    return;
  }
  tcBusy.value = true;
  try {
    await api.terracottaJoin(room, tcPlayer.value.trim() || null);
    await refreshTc();
  } catch (err) {
    notify(`加入房间失败：${String(err)}`, "err");
  } finally {
    tcBusy.value = false;
  }
}

async function leaveTc() {
  try {
    await api.terracottaReset();
    await refreshTc();
    tcRoomInput.value = "";
  } catch (err) {
    notify(`退出房间失败：${String(err)}`, "err");
  }
}

/// 断线后一键重试：先回到空闲状态，再用同一房间码重新加入
async function retryTc() {
  if (tcBusy.value) return;
  const room = tcRetryRoom.value;
  if (!room) return;
  tcBusy.value = true;
  tcError.value = "";
  try {
    await api.terracottaReset().catch(() => {});
    tcRoomInput.value = room;
    await api.terracottaJoin(room, tcPlayer.value.trim() || null);
  } catch (err) {
    notify(`重新加入失败：${String(err)}`, "err");
  } finally {
    tcBusy.value = false;
    await refreshTc();
  }
}

watch(
  () => [serverStatus.value?.log.length, consoleQuery.value, consoleOnlyWarn.value],
  async () => {
    await nextTick();
    const el = consoleEl.value;
    if (el) el.scrollTop = el.scrollHeight;
  }
);

watch(tab, (value) => {
  if (value === "hall") {
    void refreshHall();
  }
  if (value === "server") {
    void loadServerVersions();
    void refreshServer();
    void loadServerBackups();
  }
  if (value === "room") {
    void syncTc();
    // 回到房间页时如果还在扫描，重新开始倒计时（离开期间暂停）
    if (tcStateName.value === "host-scanning") startScanClock();
  } else {
    stopTcPolling();
    stopScanClock();
  }
  if (value === "recent") {
    void pingAll();
    startPingPolling();
  } else {
    stopPingPolling();
  }
});

/// 截图脚本用：开发模式下可直接切到陶瓦房间
function onDevMpTab(event: Event) {
  tab.value = (event as CustomEvent<string>).detail as typeof tab.value;
}

onMounted(() => {
  if (import.meta.env.DEV) window.addEventListener("docl-dev-mp-tab", onDevMpTab);
  loadRecents();
  // 默认就停在局域网页：首次扫描失败也要显示错误和「反馈」入口
  if (tab.value === "lan") lanErrorArmed.value = true;
  if (tab.value === "recent") void pingAll();
  if (tab.value === "room") void syncTc();
  void refreshLan();
  void loadServerVersions();
  void refreshServer();
  void loadServerBackups();
  timer = window.setInterval(skipWhenHidden(() => void refreshLan()), 2500);
  serverTimer = window.setInterval(skipWhenHidden(() => void refreshServer()), 1500);
});

onBeforeUnmount(() => {
  window.removeEventListener("docl-dev-mp-tab", onDevMpTab);
  if (timer) window.clearInterval(timer);
  if (serverTimer) window.clearInterval(serverTimer);
  stopScanClock();
  stopTcPolling();
  stopPingPolling();
  stopTcPing();
});
</script>

<template>
  <div class="page multi">
    <header class="page-head">
      <div class="page-head__actions">
        <span class="tag" :class="{ 'tag--grass': !!selectedAccount }">
          {{ selectedAccount ? `账号 ${selectedAccount.name}` : "未登录（离线）" }}
        </span>
        <span class="tag" :class="{ 'tag--grass': store.gameRunning }">
          {{ store.gameRunning ? "游戏运行中" : "空闲" }}
        </span>
      </div>
    </header>

    <div class="mp-layout">
      <aside class="mp-side card">
        <div class="mp-side__group">
          <span class="side-label">加入游戏</span>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'hall' }"
            @click="tab = 'hall'"
          >
            <AppIcon name="news" :size="16" />
            <span>房间大厅</span>
            <span v-if="hall.length" class="mp-nav__count mono">
              {{ hall.length }}
            </span>
          </button>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'lan' }"
            @click="openLanTab"
          >
            <AppIcon name="globe" :size="16" />
            <span>局域网发现</span>
            <span v-if="lan.rooms.length" class="mp-nav__count mono">
              {{ lan.rooms.length }}
            </span>
          </button>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'room' }"
            @click="tab = 'room'"
          >
            <AppIcon name="layers" :size="16" />
            <span>陶瓦房间</span>
          </button>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'sakura' }"
            @click="tab = 'sakura'"
          >
            <AppIcon name="globe" :size="16" />
            <span>樱花联机</span>
          </button>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'direct' }"
            @click="tab = 'direct'"
          >
            <AppIcon name="link" :size="16" />
            <span>直连地址</span>
          </button>
        </div>

        <div class="mp-side__group">
          <span class="side-label">记录</span>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'recent' }"
            @click="tab = 'recent'"
          >
            <AppIcon name="clock" :size="16" />
            <span>最近服务器</span>
            <span v-if="recentServers.length" class="mp-nav__count mono">
              {{ recentServers.length }}
            </span>
          </button>
        </div>

        <div class="mp-side__group">
          <span class="side-label">创建</span>
          <button
            class="mp-nav"
            :class="{ 'mp-nav--active': tab === 'server' }"
            @click="tab = 'server'"
          >
            <AppIcon name="database" :size="16" />
            <span>本地开服</span>
          </button>
        </div>
      </aside>

      <div class="mp-content">
        <section v-if="tab !== 'server'" class="mp-context card reveal">
          <div class="mp-context__text">
            <strong>加入时使用的版本</strong>
          </div>
          <div class="mp-bar__right">
            <WoodSelect
              v-if="versionOptions.length"
              v-model="versionId"
              :options="versionOptions"
            />
            <WoodButton
              v-else
              variant="primary"
              size="sm"
              @click="store.page = 'download'"
            >
              <AppIcon name="download" :size="14" />
              去下载版本
            </WoodButton>
          </div>
        </section>

    <section v-if="tab === 'hall'" class="card card-pad mp-panel reveal">
      <div class="mp-panel__head">
        <div>
          <div class="section-title">房间大厅</div>
        </div>
        <IconButton
          icon="refresh"
          label="刷新大厅"
          :size="32"
          :disabled="hallLoading"
          @click="refreshHall"
        />
      </div>

      <p class="muted small mp-hint">
        大厅列表来自设置里的目录地址；陶瓦本身只支持邀请码，需要自建或托管一个返回 JSON 的房间服务。
      </p>

      <div v-if="!store.config?.hall_url" class="mp-empty mp-empty--card">
        <span class="mp-empty__icon">
          <AppIcon name="news" :size="20" />
        </span>
        <div class="mp-empty__text">
          <strong>还没有配置房间大厅</strong>
          <span class="muted small">
            在「设置 → 联机」里填写大厅地址后，这里会列出公开房间。
          </span>
        </div>
        <WoodButton variant="soft" size="sm" @click="store.page = 'settings'">
          去设置
        </WoodButton>
      </div>

      <div v-else-if="hallLoading" class="mp-empty">
        <span class="mp-pulse" />
        正在读取大厅…
      </div>
      <div v-else-if="hallError" class="mp-alert">
        <AppIcon name="log" :size="14" />
        {{ hallError }}
        <WoodButton variant="ghost" size="sm" @click="refreshHall">重试</WoodButton>
      </div>
      <div v-else-if="!hall.length" class="state state--inline">
        <span class="state__icon"><AppIcon name="globe" :size="18" /></span>
        <div class="state__text">
          <p class="state__title">大厅暂时没有房间</p>
          <p class="state__hint">稍后再刷新，或自己开一个房间等朋友进来。</p>
        </div>
      </div>
      <div v-else class="mp-list">
        <div v-for="room in hall" :key="room.room" class="mp-room">
          <span class="mp-room__icon">
            <AppIcon name="globe" :size="18" />
          </span>
          <span class="mp-room__text">
            <strong>{{ room.name || room.room }}</strong>
            <span>
              {{ room.motd || `邀请码 ${room.room}` }}
              <template v-if="room.version"> · {{ room.version }}</template>
              <template v-if="room.mods?.length"> · {{ room.mods.length }} 个 Mod</template>
              <template v-if="room.players || room.max_players">
                · {{ room.players }}/{{ room.max_players || "?" }}
              </template>
            </span>
          </span>
          <span class="mp-room__time mono">
            {{ room.updated ? secondsLabel(room.updated) : "" }}
          </span>
          <WoodButton
            variant="primary"
            size="sm"
            :disabled="tcBusy"
            @click="joinHallRoom(room)"
          >
            <AppIcon name="play" :size="12" />
            加入
          </WoodButton>
        </div>
      </div>
    </section>

    <section v-else-if="tab === 'lan'" class="card card-pad mp-panel reveal">
      <div class="mp-panel__head">
        <div>
          <div class="section-title">局域网世界</div>
        </div>
        <IconButton
          icon="refresh"
          label="刷新房间"
          :size="32"
          @click="refreshLan(true)"
        />
      </div>

      <p class="muted small mp-hint">
        在游戏里对局域网开放后，同一网络下的世界会自动出现在这里；跨网络联机可用「樱花联机」或「陶瓦房间」。
      </p>

      <div v-if="lan.error && lanErrorArmed" class="mp-alert">
        <AppIcon name="log" :size="14" />
        <span class="mp-alert__text">{{ lan.error }}</span>
        <WoodButton
          variant="ghost"
          size="sm"
          @click="openFeedback({ kind: 'bug-other', title: '局域网发现失败' })"
        >
          反馈
        </WoodButton>
      </div>

      <div v-if="scanning" class="mp-empty">
        <span class="mp-pulse" />
        正在扫描局域网世界…
      </div>
      <div v-else-if="!lan.rooms.length" class="mp-empty mp-empty--card">
        <span class="mp-empty__icon">
          <AppIcon name="globe" :size="20" />
        </span>
        <div class="mp-empty__text">
          <strong>还没有发现局域网世界</strong>
          <span class="muted small">
            在游戏里进入存档 → 按 Esc → 点「对局域网开放」，同一网络下的世界会很快出现在这里。
          </span>
          <span class="muted small">
            一直扫不到时：确认和房主在同一局域网，关闭 VPN / 游戏加速器，并在 Windows
            防火墙里允许 DOCL 访问专用网络。
          </span>
        </div>
        <WoodButton variant="ghost" size="sm" @click="refreshLan(true)">重新扫描</WoodButton>
      </div>
      <div v-else class="mp-list">
        <div v-for="room in lan.rooms" :key="room.id" class="mp-room">
          <span class="mp-room__icon">
            <AppIcon name="globe" :size="18" />
          </span>
          <span class="mp-room__text">
            <strong>{{ room.motd }}</strong>
            <span class="mono">{{ room.address }}</span>
          </span>
          <span class="mp-room__time mono">{{ secondsLabel(room.last_seen) }}</span>
          <IconButton
            icon="copy"
            label="复制地址"
            :size="28"
            @click="copyAddress(room.address)"
          />
          <IconButton
            icon="globe"
            label="用樱花联机分享"
            :size="28"
            @click="shareLanWithSakura(room)"
          />
          <WoodButton
            variant="primary"
            size="sm"
            :disabled="!!joining"
            @click="join(room.address, { lan: true })"
          >
            <AppIcon name="play" :size="12" />
            {{ joining === room.address ? "连接中…" : "加入" }}
          </WoodButton>
        </div>
      </div>
    </section>

    <section v-else-if="tab === 'room'" class="tc-panel card reveal">
      <header class="tc-head">
        <span class="tc-head__title">陶瓦房间</span>
        <div class="tc-head__state">
          <span class="tc-dot" :class="{ 'tc-dot--on': tc?.running }" />
          <span class="mono">{{ tc?.running ? "RUNNING" : "IDLE" }}</span>
          <span v-if="tc?.running" class="tc-version mono">{{ tc.version || "联机" }}</span>
        </div>
      </header>

      <p class="tc-desc">
        基于 EasyTier 的 P2P 联机，与 HMCL / PCL-CE 等启动器互通。房主先在存档里「对局域网开放」，房客输入邀请码即可。
      </p>

      <div v-if="tcPreparing" class="tc-state">
        <span class="mp-pulse" />
        <template v-if="tcDownload">
          正在下载陶瓦联机组件 {{ tcDownload.percent }}%（{{ tcDownload.done }} /
          {{ tcDownload.total }} MB）
        </template>
        <template v-else>
          正在准备陶瓦联机组件，首次使用会下载约 10 MB…
        </template>
      </div>

      <div v-else-if="tcError" class="tc-alert">
        <span class="tc-alert__text">{{ tcError }}</span>
        <WoodButton variant="ghost" size="sm" @click="prepareTc">重试</WoodButton>
        <WoodButton
          variant="ghost"
          size="sm"
          @click="openFeedback({ kind: 'bug-other', title: '陶瓦联机组件准备失败' })"
        >
          反馈
        </WoodButton>
      </div>

      <div v-else-if="tc?.error" class="tc-alert">
        <span class="tc-alert__text">{{ tc.error }}</span>
        <WoodButton variant="ghost" size="sm" @click="prepareTc">重试</WoodButton>
        <WoodButton
          variant="ghost"
          size="sm"
          @click="openFeedback({ kind: 'bug-other', title: '陶瓦联机状态异常' })"
        >
          反馈
        </WoodButton>
      </div>

      <template v-else-if="tc?.running">
        <template v-if="tcWaiting">
          <div class="tc-form">
            <label class="tc-field">
              <span class="tc-field__label">玩家显示名</span>
              <WoodInput v-model="tcPlayer" />
            </label>
            <label class="tc-field">
              <span class="tc-field__label">房间邀请码（加入时填写）</span>
              <WoodInput v-model="tcRoomInput" mono placeholder="U/XXXX-XXXX-XXXX-XXXX" />
            </label>
          </div>
          <div class="tc-actions">
            <WoodButton variant="primary" size="md" :disabled="tcBusy" @click="hostTc">
              创建房间
            </WoodButton>
            <WoodButton variant="ghost" size="md" :disabled="tcBusy" @click="joinTc">
              加入房间
            </WoodButton>
          </div>
          <p class="tc-hint">创建房间前，请先在游戏里进入存档并点「对局域网开放」；加入房间只需邀请码。</p>
        </template>

        <div v-else-if="tcStateName === 'host-scanning'" class="tc-scan">
          <div class="tc-scan__main">
            <span class="tc-scan__num mono">{{ SCAN_TIMEOUT - scanSeconds }}</span>
            <div class="tc-scan__text">
              <strong>正在扫描局域网世界</strong>
              <span>请先在游戏里进入存档，按 Esc 点「对局域网开放」。</span>
            </div>
          </div>
          <WoodButton variant="ghost" size="sm" @click="cancelScan(false)">停止扫描</WoodButton>
        </div>

        <div v-else-if="tcStateName === 'host-starting'" class="tc-state">
          <span class="mp-pulse" />
          正在创建房间…
        </div>

        <div v-else-if="tcStateName === 'host-ok'" class="tc-room">
          <div class="tc-room__label mono">房间码</div>
          <button class="tc-code mono" title="点击复制邀请码" @click="copyAddress(tcRoom)">
            {{ tcRoom }}
          </button>
          <div v-if="tcProfiles.length" class="tc-members">
            <span class="tc-members__count mono">共 {{ tcMemberCount }} 人</span>
            <span v-for="profile in tcProfiles" :key="profile.machine_id" class="tc-member mono">
              {{ tcMemberRole(profile.kind) }} · {{ profile.name }}
              <em v-if="profile.vendor" class="tc-member__vendor">{{ profile.vendor }}</em>
            </span>
          </div>
          <p v-else class="tc-hint">还没有人加入，把房间码发给朋友即可。</p>
          <div class="tc-actions">
            <WoodButton variant="soft" size="sm" @click="copyAddress(tcRoom)">
              <AppIcon name="copy" :size="12" />
              复制邀请码
            </WoodButton>
            <WoodButton variant="ghost" size="sm" @click="leaveTc">关闭房间</WoodButton>
          </div>
        </div>

        <div
          v-else-if="tcStateName === 'guest-connecting' || tcStateName === 'guest-starting'"
          class="tc-state tc-state--col"
        >
          <div class="tc-state__line">
            <span class="mp-pulse" />
            {{ tcStateName === "guest-connecting" ? "正在连接房主…" : tcDifficulty }}
          </div>
          <span v-if="tcTough" class="tc-hint">
            网络较难直连，可在「设置 → 联机」里添加 EasyTier 公共节点后重新加入
          </span>
        </div>

        <div v-else-if="tcStateName === 'guest-ok'" class="tc-room">
          <div class="tc-room__label mono">直连地址</div>
          <button class="tc-code mono" title="点击复制直连地址" @click="copyAddress(tcUrl)">
            {{ tcUrl }}
          </button>
          <div class="tc-stats">
            <span class="tc-stat mono" :class="tcLatencyClass">延迟 {{ tcLatencyText }}</span>
            <span v-if="tcPing" class="tc-stat mono">
              {{ tcPing.version_name }} · {{ tcPing.players_online }}/{{ tcPing.players_max }}
            </span>
            <span v-if="tcPing?.players_sample.length" class="tc-stat">
              在线：{{ tcPing.players_sample.join("、") }}
            </span>
          </div>
          <p v-if="tcPing?.motd" class="tc-stat tc-stat--motd">{{ tcPing.motd }}</p>
          <p v-if="tcPingError" class="tc-hint">
            直连通道暂时没有响应，稍后会自动重试；游戏内仍可能可以进入。
          </p>
          <div v-if="tcProfiles.length" class="tc-members">
            <span class="tc-members__count mono">共 {{ tcMemberCount }} 人</span>
            <span v-for="profile in tcProfiles" :key="profile.machine_id" class="tc-member mono">
              {{ tcMemberRole(profile.kind) }} · {{ profile.name }}
              <em v-if="profile.vendor" class="tc-member__vendor">{{ profile.vendor }}</em>
            </span>
          </div>
          <div class="tc-actions">
            <WoodButton variant="primary" size="sm" @click="join(tcUrl)">
              <AppIcon name="play" :size="12" />
              启动游戏加入
            </WoodButton>
            <WoodButton variant="ghost" size="sm" @click="leaveTc">离开房间</WoodButton>
          </div>
        </div>

        <div v-else-if="tcStateName === 'exception'" class="tc-alert">
          <span class="tc-alert__text">{{ tcExceptionText }}</span>
          <WoodButton
            variant="primary"
            size="sm"
            :disabled="tcBusy || !tcRetryRoom"
            @click="retryTc"
          >
            重新加入
          </WoodButton>
          <WoodButton
            variant="ghost"
            size="sm"
            @click="openFeedback({ kind: 'bug-other', title: '陶瓦联机异常' })"
          >
            反馈
          </WoodButton>
          <WoodButton variant="ghost" size="sm" @click="leaveTc">返回</WoodButton>
        </div>

        <div v-else class="tc-state">
          <span class="mp-pulse" />
          正在同步房间状态…
        </div>
      </template>

      <div v-else class="tc-idle">
        <WoodButton variant="primary" size="md" @click="prepareTc">启动陶瓦联机</WoodButton>
      </div>

      <div class="tc-credit">
        Terracotta / 陶瓦联机 by burningtnt · AGPL-3.0
        <button @click="openExternal('https://github.com/burningtnt/Terracotta')">项目主页</button>
      </div>

      <div v-if="recents.length" class="tc-recents">
        <div class="tc-recents__head">
          <span class="tc-recents__title">最近一起玩的人</span>
          <WoodButton variant="ghost" size="sm" @click="clearRecents">清空</WoodButton>
        </div>
        <div v-for="person in recents" :key="person.machine_id" class="tc-recent">
          <span class="tc-recent__name">{{ person.name }}</span>
          <span class="tc-recent__room mono">{{ person.room }}</span>
          <WoodButton variant="soft" size="sm" @click="copyAddress(person.room)">
            复制邀请码
          </WoodButton>
        </div>
        <p class="tc-hint">邀请码只在房主重新开房前有效；陶瓦没有好友接口，这里只记录本机见过的玩家。</p>
      </div>
    </section>

    <SakuraPanel v-else-if="tab === 'sakura'" @join="(address) => join(address)" />

    <section v-else-if="tab === 'direct'" class="card card-pad mp-panel reveal">
      <div class="mp-panel__head">
        <div>
          <div class="section-title">直连服务器</div>
        </div>
      </div>

      <p class="muted small mp-hint">
        支持域名或 IP，端口默认 25565；1.20 及以上会使用快速加入参数，旧版本走 --server。
      </p>

      <div class="mp-direct">
        <WoodInput
          v-model="directAddress"
          mono
          placeholder="play.example.com:25565"
          @keyup.enter="joinDirect"
        />
        <WoodButton
          variant="primary"
          size="md"
          :disabled="!!joining"
          @click="joinDirect"
        >
          <AppIcon name="play" :size="14" />
          {{ joining ? "连接中…" : "加入" }}
        </WoodButton>
      </div>

      <p class="muted small mp-hint">当前版本：{{ currentVersionLabel }}</p>
    </section>

    <section v-else-if="tab === 'recent'" class="card card-pad mp-panel reveal">
      <div class="mp-panel__head">
        <div>
          <div class="section-title">最近服务器</div>
        </div>
        <IconButton
          icon="refresh"
          label="刷新服务器状态"
          :size="32"
          :disabled="pinging"
          @click="pingAll"
        />
      </div>

      <div class="mp-direct">
        <WoodInput
          v-model="favoriteAddress"
          mono
          placeholder="收藏服务器地址，例如 play.example.com"
          @keyup.enter="addFavorite"
        />
        <WoodButton variant="soft" size="md" @click="addFavorite">
          <AppIcon name="plus" :size="14" />
          收藏
        </WoodButton>
      </div>

      <div v-if="!recentServers.length" class="mp-empty mp-empty--card">
        <span class="mp-empty__icon">
          <AppIcon name="clock" :size="20" />
        </span>
        <div class="mp-empty__text">
          <strong>还没有服务器记录</strong>
          <span class="muted small">
            在上方收藏一个地址，或通过「直连地址」加入一次服务器后，这里会显示它的在线状态、人数和延迟。
          </span>
        </div>
        <WoodButton variant="soft" size="sm" @click="tab = 'direct'">去直连</WoodButton>
      </div>
      <div v-else class="mp-list">
        <div
          v-for="server in recentServers"
          :key="server.address"
          class="mp-room"
          :title="tipOf(server.address)"
        >
          <span class="mp-room__icon" :class="iconClass(server.address)">
            <img
              v-if="faviconOf(server.address)"
              :src="faviconOf(server.address)"
              class="mp-room__favicon"
              alt=""
            />
            <AppIcon v-else name="cube" :size="18" />
          </span>
          <span class="mp-room__text">
            <strong>{{ titleOf(server) }}</strong>
            <span class="mono">{{ stateLine(server) }}</span>
          </span>
          <span class="mp-room__time mono">{{ usedLabel(server.last_used) }}</span>
          <IconButton
            icon="trash"
            label="从最近服务器移除"
            variant="danger-quiet"
            :size="30"
            @click="removeRecent(server.address)"
          />
          <WoodButton
            variant="primary"
            size="sm"
            :disabled="!!joining"
            @click="join(server.address)"
          >
            <AppIcon name="play" :size="12" />
            加入
          </WoodButton>
        </div>
      </div>
    </section>

    <section v-else class="card card-pad mp-panel reveal">
      <template v-if="serverStatus">
        <div class="mp-panel__head">
          <div class="mp-server__state">
            <span class="mp-dot" :class="{ 'mp-dot--on': serverStatus.online }" />
            <div>
              <div class="section-title">
                {{
                  serverStatus.attached
                    ? "已接管上次运行的服务端"
                    : serverStatus.restarting
                      ? "服务端异常退出，等待自动重启…"
                      : serverStatus.online
                        ? "服务端已就绪"
                        : "服务端启动中…"
                }}
              </div>
            </div>
            <span class="muted small">
              {{ serverVersionLabel(serverStatus.version_id) }} ·
              {{ loaderLabels[serverStatus.loader] ?? serverStatus.loader }} ·
              {{ serverUptime }}
            </span>
            <span v-if="serverStatus.attached" class="tag">启动器已接管</span>
          </div>
          <div class="mp-bar__right">
            <IconButton icon="folder-open" label="打开服务端目录" :size="32" @click="openServerDir" />
            <WoodButton variant="danger" size="sm" @click="stopServer">
              <AppIcon name="stop" :size="12" />
              停止
            </WoodButton>
          </div>
        </div>

        <div class="mp-address">
          <div class="mp-address__group">
            <button
              v-for="addr in lanAddressList"
              :key="addr"
              class="mp-address__item"
              @click="copyAddress(addr)"
            >
              <span class="muted small">局域网</span>
              <strong class="mono">{{ addr }}</strong>
            </button>
            <button class="mp-address__item" @click="copyAddress(serverStatus.local_address)">
              <span class="muted small">本机</span>
              <strong class="mono">{{ serverStatus.local_address }}</strong>
            </button>
          </div>
          <span class="muted small">
            {{
              serverStatus.attached
                ? "启动器重启后接管，控制台输出不可用；仍可复制地址或停止"
                : "点地址复制；关闭启动器不会停止服务端"
            }}
          </span>
        </div>

        <div class="mp-public">
          <div class="mp-public__head">
            <div class="mp-public__title">
              <strong>公网联机</strong>
              <span class="muted small">
                同一局域网直接连上面的地址；朋友不在同一网络时需要公网地址与端口转发
              </span>
            </div>
            <WoodButton
              v-if="!publicIp"
              variant="soft"
              size="sm"
              :disabled="publicIpLoading"
              @click="lookupPublicIp"
            >
              {{ publicIpLoading ? "查询中…" : "获取公网地址" }}
            </WoodButton>
          </div>
          <template v-if="publicIp">
            <button
              class="mp-address__item mp-public__addr"
              @click="copyAddress(publicIpAddress)"
            >
              <span class="muted small">公网地址（点击复制）</span>
              <strong class="mono">{{ publicIpAddress }}</strong>
            </button>
            <p class="muted small mp-public__guide">
              1. 在路由器管理页把 TCP 端口
              <strong>{{ serverStatus.port }}</strong> 转发到本机局域网 IP
              <strong v-if="primaryLanAddress" class="mono">
                {{ addressHost(primaryLanAddress) }}
              </strong>
              <strong v-else>（未检测到局域网 IP）</strong>
              （外部端口与内部端口相同）。<br />
              2. 在 Windows 防火墙放行 Java 或 TCP 端口 {{ serverStatus.port }}。<br />
              3. 公网地址可能随宽带重拨变化；路由器开启 UPnP 时也可能需要手动确认转发规则。
              <template v-if="!serverStatus.online_mode">
                <br />当前为离线模式，公网开放前请确认正版验证与白名单风险。
              </template>
            </p>
          </template>
          <p v-else-if="publicIpFailed" class="muted small mp-public__fail">
            暂时获取不到公网地址，可搜索「IP 查询」查看本机公网 IP。
          </p>
          <p v-else class="muted small">
            点击「获取公网地址」查询出口 IP（短超时，不会影响服务端运行）。
          </p>
        </div>

        <div class="mp-ready">
          <span v-if="!serverStatus.online_mode" class="mp-badge mp-badge--warn">
            离线模式
          </span>
          <span v-else class="mp-badge">正版验证</span>
          <span v-if="serverStatus.white_list.length" class="mp-badge">
            白名单：{{ serverStatus.white_list.join("、") }}
          </span>
          <span v-else-if="serverStatus.attached" class="mp-badge mp-badge--warn">
            白名单为空
          </span>
          <span v-if="serverStatus.restarting" class="mp-badge mp-badge--warn">
            自动重启中
          </span>
        </div>

        <div class="mp-ops">
          <div class="mp-ops__head">
            <span class="muted small">世界备份与 Mod 一致性</span>
            <div class="mp-ops__actions">
              <WoodButton variant="ghost" size="sm" :disabled="backupBusy" @click="backupNow">
                {{ backupBusy ? "备份中…" : "立即备份" }}
              </WoodButton>
              <WoodButton
                v-if="!serverStatus.version_id.startsWith('pack:')"
                variant="ghost"
                size="sm"
                :disabled="modCheckBusy"
                @click="checkServerMods"
              >
                {{ modCheckBusy ? "校验中…" : "校验客户端 Mod" }}
              </WoodButton>
              <WoodButton
                v-if="pluginPlatform"
                variant="ghost"
                size="sm"
                :disabled="pluginsBusy"
                @click="openPlugins"
              >
                <AppIcon name="package" :size="13" />
                插件管理
              </WoodButton>
              <WoodButton
                variant="ghost"
                size="sm"
                :disabled="exportBusy"
                @click="exportServerPack"
              >
                {{ exportBusy ? "导出中…" : "导出服务端包" }}
              </WoodButton>
            </div>
          </div>
          <div v-if="serverBackups.length" class="mp-ops__list">
            <div v-for="item in serverBackups" :key="item.path" class="mp-ops__item">
              <span class="mono small">{{ formatBackupTime(item.created) }}</span>
              <span class="muted small">{{ formatSize(item.size) }}</span>
              <span v-if="!item.consistent" class="mp-badge mp-badge--warn">
                运行中，可能不一致
              </span>
              <button class="mp-console__act" @click="removeBackup(item)">删除</button>
            </div>
          </div>
          <p v-else class="muted small">
            还没有备份。开服前和正常关服时会自动各备份一次，也可以点「立即备份」。
          </p>
        </div>

        <div v-if="serverStatus.attached" class="mp-attached">
          <AppIcon name="info" :size="14" />
          这个服务端是上次退出启动器前启动的。控制台输出和命令输入无法恢复，但端口、地址和停止操作仍然有效。
        </div>

        <template v-else>
          <div class="mp-console__bar">
            <span class="muted small">控制台只接受服务端指令，Java 参数请到设置里填写</span>
            <div class="row mp-console__tools">
              <WoodInput v-model="consoleQuery" placeholder="筛选日志关键词" />
              <label class="mp-console__only">
                <input v-model="consoleOnlyWarn" type="checkbox" />
                <span>只看警告/错误</span>
              </label>
              <WoodButton variant="ghost" size="sm" @click="copyConsoleLog">
                {{
                  consoleFiltered
                    ? `复制筛选结果（${consoleLines.length}）`
                    : `复制全部日志（${allConsoleLines.length}）`
                }}
              </WoodButton>
              <WoodButton variant="ghost" size="sm" :disabled="reportBusy" @click="makeReport">
                {{ reportBusy ? "生成中…" : "生成诊断报告" }}
              </WoodButton>
            </div>
          </div>
          <div class="mp-console__quick">
            <span class="muted small">常用指令</span>
            <button
              v-for="item in quickConsoleCommands"
              :key="item.command"
              class="mp-console__quick-btn"
              :title="item.command"
              @click="runConsoleCommand(item.command)"
            >
              {{ item.label }}
            </button>
          </div>
          <div ref="consoleEl" class="mp-console">
            <p v-if="!consoleLines.length" class="muted small mp-console__empty">
              {{
                allConsoleLines.length
                  ? "没有匹配当前筛选条件的日志"
                  : "服务端还没有输出日志"
              }}
            </p>
            <template v-for="(item, index) in consoleLines" :key="index">
              <div
                class="mp-console__line"
                :class="
                  item.note
                    ? `mp-console__line--${item.note.level}`
                    : item.severity
                      ? `mp-console__line--${item.severity}`
                      : ''
                "
              >
                {{ item.line }}
              </div>
              <div
                v-if="item.note"
                class="mp-console__note"
                :class="`mp-console__note--${item.note.level}`"
              >
                <span>{{ item.note.text }}</span>
                <button
                  v-if="item.note.action"
                  class="mp-console__act"
                  @click="runNoteAction(item.note.action!)"
                >
                  {{ item.note.action.label }}
                </button>
              </div>
            </template>
          </div>

          <div class="mp-direct">
            <WoodInput
              v-model="consoleInput"
              mono
              placeholder="输入命令，例如 list / say hi / stop（↑↓ 翻历史）"
              @keyup.enter="sendConsole"
              @keydown.up.prevent="browseConsoleHistory(-1)"
              @keydown.down.prevent="browseConsoleHistory(1)"
            />
            <WoodButton variant="soft" size="md" @click="sendConsole">发送</WoodButton>
          </div>
          <p v-if="consoleHint" class="mp-hint mp-hint--warn mp-console__hint">
            <template v-if="consoleHint === 'jvm'">
              「{{ consoleInput }}」是 Java 虚拟机参数，需要写到「设置 → 性能与参数 → Java 虚拟机参数」，重启服务端后生效。
            </template>
            <template v-else-if="consoleHint === 'cjk'">
              控制台只能输入英文服务端指令；要发中文聊天内容请用 say / tell。
            </template>
            <template v-else>
              spark 不是原版服务端指令；如果确实装了 spark 插件，可以继续发送。
            </template>
            <button
              v-if="consoleHint === 'jvm'"
              class="mp-console__act"
              @click="openPerformanceSettings"
            >
              去设置
            </button>
          </p>
        </template>
      </template>

      <template v-else>
        <div class="mp-panel__head">
          <div>
            <div class="section-title">本地开服</div>
          </div>
        </div>

        <p class="muted small mp-hint">
          支持原版与 Fabric / Quilt / Forge / NeoForge；首次开服会下载服务端或运行加载器安装器，端口被占用会自动向后顺延。
        </p>

        <div v-if="!serverVersions.length" class="mp-empty">
          还没有可开服的版本，先去安装一个原版或带加载器的版本。
        </div>

        <template v-else>
          <div class="mp-form">
            <div class="mp-field">
              <span class="mp-field__label">使用版本</span>
              <div class="mp-field__row">
                <WoodSelect v-model="serverVersionId" :options="serverVersionOptions" />
                <IconButton
                  v-if="selectedServerIsPack"
                  icon="trash"
                  label="删除服务端包"
                  variant="danger-quiet"
                  :size="32"
                  @click="removeServerPack"
                />
              </div>
            </div>
            <div class="mp-field">
              <span class="mp-field__label">端口</span>
              <WoodInput
                :model-value="String(serverForm.port)"
                @update:model-value="serverForm.port = Number($event) || 25565"
              />
            </div>
            <div class="mp-field mp-field--wide">
              <span class="mp-field__label">MOTD</span>
              <WoodInput v-model="serverForm.motd" placeholder="显示在多人列表里的服务器名" />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">最大玩家</span>
              <WoodInput
                :model-value="String(serverForm.maxPlayers)"
                @update:model-value="serverForm.maxPlayers = Number($event) || 10"
              />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">视距</span>
              <WoodInput
                :model-value="String(serverForm.viewDistance)"
                @update:model-value="serverForm.viewDistance = Number($event) || 8"
              />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">内存 (MB)</span>
              <WoodInput
                :model-value="serverForm.memory ? String(serverForm.memory) : ''"
                placeholder="留空跟随整合包"
                @update:model-value="serverForm.memory = Number($event) || 0"
              />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">你的游戏 ID</span>
              <WoodInput v-model="serverForm.playerName" placeholder="开启白名单时自动加入" />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">备份间隔 (分钟)</span>
              <WoodInput
                :model-value="String(serverForm.backupInterval)"
                placeholder="0 关闭定时备份"
                @update:model-value="serverForm.backupInterval = Math.max(0, Number($event) || 0)"
              />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">保留备份份数</span>
              <WoodInput
                :model-value="String(serverForm.backupKeep)"
                @update:model-value="serverForm.backupKeep = Math.max(1, Number($event) || 5)"
              />
            </div>
            <div class="mp-field">
              <span class="mp-field__label">备份保留天数</span>
              <WoodInput
                :model-value="String(serverForm.backupKeepDays)"
                placeholder="0 不限天数"
                @update:model-value="serverForm.backupKeepDays = Math.max(0, Number($event) || 0)"
              />
            </div>
          </div>

          <div class="mp-toggles">
            <div class="mp-toggle">
              <span>正版验证</span>
              <WoodToggle v-model="serverForm.onlineMode" />
            </div>
            <div class="mp-toggle">
              <span>开服前备份</span>
              <WoodToggle v-model="serverForm.backupBeforeStart" />
            </div>
            <div class="mp-toggle">
              <span>崩溃自动重启</span>
              <WoodToggle v-model="serverForm.autoRestart" />
            </div>
            <div class="mp-toggle">
              <span>白名单</span>
              <WoodToggle v-model="serverForm.whiteList" />
            </div>
            <div class="mp-toggle mp-toggle--eula">
              <span>我已阅读并同意 Minecraft EULA</span>
              <WoodToggle v-model="serverForm.eula" />
            </div>
          </div>

          <p class="muted small mp-hint">
            备份间隔为 0 时只在开服前和正常关服时备份；运行中备份会标注「可能不一致」。崩溃自动重启最多 3 次，超过后停止并保留日志。
          </p>

          <p v-if="serverForm.onlineMode && accountIsOffline" class="muted small mp-hint mp-hint--warn">
            当前登录的是离线账号，开启正版验证后会被服务端拒绝。自己或朋友都离线玩时，请关闭「正版验证」。
          </p>
          <p v-if="!serverForm.onlineMode" class="muted small mp-hint mp-hint--warn">
            已关闭正版验证：任何知道地址的人都能用任意 ID 进入。只建议自己或同一局域网内使用，开公网请改回正版验证。
          </p>
          <p v-if="serverForm.whiteList && !serverForm.playerName.trim()" class="muted small mp-hint mp-hint--warn">
            已开启白名单但没填「你的游戏 ID」，空白的白名单会让所有人都进不来。填上后开服会自动加入，注意大小写要和游戏内登录名完全一致。
          </p>

          <p v-if="selectedServerLoader !== 'vanilla'" class="muted small mp-hint">
            当前选择的是 {{ loaderLabels[selectedServerLoader] ?? selectedServerLoader }} 版本，首次开服会运行加载器安装器，耗时取决于网络。
          </p>

          <!-- 还原要求服务端已停止，所以入口放在开服页：停服后也能看到并还原 -->
          <div v-if="serverBackups.length" class="mp-ops">
            <div class="mp-ops__head">
              <span class="muted small">世界备份（还原前会先把当前世界备份一份）</span>
            </div>
            <div class="mp-ops__list">
              <div v-for="item in serverBackups" :key="item.path" class="mp-ops__item">
                <span class="mono small">{{ formatBackupTime(item.created) }}</span>
                <span class="muted small">{{ formatSize(item.size) }}</span>
                <span v-if="!item.consistent" class="mp-badge mp-badge--warn">
                  运行中，可能不一致
                </span>
                <button
                  class="mp-console__act"
                  :disabled="restoreBusy"
                  @click="restoreBackup(item)"
                >
                  {{ restoreBusy ? "还原中…" : "还原" }}
                </button>
                <button class="mp-console__act" @click="removeBackup(item)">删除</button>
              </div>
            </div>
          </div>

          <div class="mp-bar__right">
            <WoodButton
              v-if="formPluginPlatform"
              variant="ghost"
              size="md"
              :disabled="pluginsBusy"
              @click="openPlugins"
            >
              插件管理
            </WoodButton>
            <WoodButton
              v-if="serverVersionId && !selectedServerIsPack"
              variant="ghost"
              size="md"
              :disabled="modCheckBusy"
              @click="checkServerMods"
            >
              {{ modCheckBusy ? "校验中…" : "校验客户端 Mod" }}
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="md"
              :disabled="exportBusy"
              @click="exportServerPack"
            >
              {{ exportBusy ? "导出中…" : "导出服务端包" }}
            </WoodButton>
            <WoodButton
              variant="primary"
              size="md"
              :disabled="serverBusy"
              @click="startServer"
            >
              <AppIcon name="play" :size="14" />
              {{ serverBusy ? "准备中…（首次下载 / 安装加载器）" : "启动服务端" }}
            </WoodButton>
          </div>
        </template>
      </template>
    </section>
      </div>
    </div>
  </div>

  <WoodModal
    v-if="modCheckOpen && modCheck"
    title="客户端 / 服务端 Mod 对比"
    :width="640"
    @close="modCheckOpen = false"
  >
    <p class="muted small mp-report__hint">
      服务端 {{ modCheck.server_count }} 个文件 · 客户端 {{ modCheck.client_count }} 个 · 完全一致
      {{ modCheck.same }} 个。差异只做提示，不会阻止进入游戏。
    </p>
    <div class="mp-modcheck">
      <div v-if="modCheck.missing.length" class="mp-modcheck__group">
        <strong>客户端缺少（{{ modCheck.missing.length }}）</strong>
        <label
          v-for="file in modCheck.missing"
          :key="file"
          class="mp-modcheck__item"
          :class="{ 'mp-modcheck__item--off': modSyncDisabled(file, 'missing') }"
        >
          <input
            type="checkbox"
            :checked="modSyncSelected.includes(file)"
            :disabled="modSyncBusy || modSyncDisabled(file, 'missing')"
            @change="toggleModSyncFile(file, 'missing')"
          />
          <span class="mono small">{{ file }}</span>
        </label>
      </div>
      <div v-if="modCheck.extra.length" class="mp-modcheck__group">
        <strong>客户端多出（{{ modCheck.extra.length }}）</strong>
        <label
          v-for="file in modCheck.extra"
          :key="file"
          class="mp-modcheck__item"
          :class="{ 'mp-modcheck__item--off': modSyncDisabled(file, 'extra') }"
        >
          <input
            type="checkbox"
            :checked="modSyncSelected.includes(file)"
            :disabled="modSyncBusy || modSyncDisabled(file, 'extra')"
            @change="toggleModSyncFile(file, 'extra')"
          />
          <span class="mono small">{{ file }}</span>
        </label>
      </div>
      <div v-if="modCheck.changed.length" class="mp-modcheck__group">
        <strong>同名但版本不同（{{ modCheck.changed.length }}）</strong>
        <label
          v-for="item in modCheck.changed"
          :key="item.file"
          class="mp-modcheck__item"
        >
          <input
            type="checkbox"
            :checked="modSyncSelected.includes(item.file)"
            :disabled="modSyncBusy"
            @change="toggleModSyncFile(item.file, 'changed')"
          />
          <span class="mono small">{{ item.file }}</span>
        </label>
      </div>
      <p
        v-if="!modCheck.missing.length && !modCheck.extra.length && !modCheck.changed.length"
        class="muted small"
      >
        两边 Mod 完全一致，可以放心进入。
      </p>
    </div>
    <div class="mp-modcheck__sync">
      <WoodSelect v-model="modSyncDirection" :options="modSyncOptions" :disabled="modSyncBusy" />
      <span class="muted small">
        勾选要同步的文件（默认不勾选）；覆盖前会备份旧文件并校验 SHA-1。失败的文件不会破坏旧文件，会继续留在上面的差异列表里，可修正后重试。
        <template v-if="serverStatus">服务端运行中，停止服务端后才能同步。</template>
      </span>
    </div>
    <div v-if="modSyncFailures.length" class="mp-modcheck__failed">
      <strong>上次同步有 {{ modSyncFailures.length }} 个文件未成功</strong>
      <ul>
        <li v-for="item in modSyncFailures" :key="item" class="mono small">{{ item }}</li>
      </ul>
      <span v-if="modSyncBackupDir" class="muted small">
        已覆盖的旧文件备份在：<span class="mono">{{ modSyncBackupDir }}</span>
      </span>
    </div>
    <template #footer>
      <WoodButton
        variant="primary"
        size="sm"
        :disabled="modSyncBusy || !modSyncSelected.length || !!serverStatus"
        @click="syncServerMods"
      >
        {{ modSyncBusy ? "同步中…" : `同步所选（${modSyncSelected.length}）` }}
      </WoodButton>
      <WoodButton variant="ghost" size="sm" @click="modCheckOpen = false">关闭</WoodButton>
    </template>
  </WoodModal>

  <WoodModal
    v-if="pluginsOpen"
    title="服务端插件"
    :width="620"
    @close="pluginsOpen = false"
  >
    <div class="mp-plugin__bar">
      <span class="muted small">
        {{ plugins.length }} 个插件 · 启用 / 禁用后重启服务端生效
      </span>
      <div class="mp-plugin__actions">
        <WoodButton variant="ghost" size="sm" :disabled="pluginsBusy" @click="importPlugins">
          <AppIcon name="plus" :size="13" />
          导入
        </WoodButton>
        <WoodButton
          variant="soft"
          size="sm"
          :disabled="pluginsBusy || !plugins.length"
          @click="checkPluginUpdates"
        >
          {{ pluginsBusy ? "处理中…" : "检查更新" }}
        </WoodButton>
      </div>
    </div>

    <p v-if="pluginUpdateNote" class="muted small">{{ pluginUpdateNote }}</p>
    <p v-if="pluginUpdates?.unmatched.length" class="muted small">
      未收录（Modrinth 查不到，无法自动判断版本）：
      <span class="mono">{{ pluginUpdates.unmatched.join("、") }}</span>
    </p>

    <div v-if="pluginsBusy && !plugins.length" class="file-state">
      <span class="skeleton" />
      <span class="muted small">正在读取…</span>
    </div>
    <div v-else-if="!plugins.length" class="mp-empty">
      还没有插件。把 .jar 放进服务端 plugins 目录，或点「导入」。
    </div>
    <div v-else class="mp-plugin__list">
      <div v-for="plugin in plugins" :key="plugin.file" class="mp-plugin__row">
        <div class="mp-plugin__main">
          <span class="mp-plugin__name">
            {{ plugin.name }}
            <span v-if="plugin.version" class="muted small mono">{{ plugin.version }}</span>
          </span>
          <span class="muted small mono">{{ plugin.file }} · {{ formatSize(plugin.size) }}</span>
          <span v-if="pluginUpdateMap[plugin.file]" class="mp-badge mp-badge--warn">
            可更新到 {{ pluginUpdateMap[plugin.file].latest }}
          </span>
          <span v-else-if="!plugin.enabled" class="mp-badge">已禁用</span>
        </div>
        <WoodButton
          v-if="pluginUpdateMap[plugin.file]"
          variant="primary"
          size="sm"
          :disabled="pluginLocked || !!pluginUpdatingFile"
          @click="updatePlugin(plugin, pluginUpdateMap[plugin.file])"
        >
          {{ pluginUpdatingFile === plugin.file ? "更新中…" : "更新" }}
        </WoodButton>
        <WoodToggle
          :model-value="plugin.enabled"
          :disabled="pluginLocked || !!pluginUpdatingFile"
          :title="pluginLocked ? '停止服务端后可启用 / 禁用' : pluginUpdatingFile ? '插件更新中，请稍候' : plugin.enabled ? '禁用' : '启用'"
          @update:model-value="togglePlugin(plugin, $event)"
        />
        <IconButton
          icon="trash"
          label="删除插件"
          variant="danger-quiet"
          :size="30"
          :disabled="pluginLocked || !!pluginUpdatingFile"
          @click="removePlugin(plugin)"
        />
      </div>
    </div>

    <p class="muted small mp-plugin__hint">
      <template v-if="pluginLocked">
        服务端运行中，启用 / 禁用 / 删除 / 更新请先停止服务端。
      </template>
      更新检查通过 Modrinth 文件哈希匹配，并按当前服务端加载器与游戏版本筛选；未收录或不匹配的插件会单独列出。已收录的插件可一键更新，旧版本会先备份到服务端的 backups/plugins。
    </p>
    <template #footer>
      <WoodButton variant="primary" size="sm" @click="pluginsOpen = false">关闭</WoodButton>
    </template>
  </WoodModal>

  <WoodModal
    v-if="reportOpen"
    title="服务端诊断报告"
    :width="640"
    @close="reportOpen = false"
  >
    <p class="muted small mp-report__hint">
      已包含版本、内存、关键配置、白名单和最近 40 行日志。复制后可直接发给客服或其它 AI，省去反复追问。
    </p>
    <textarea class="mp-report" readonly :value="reportText" />
    <template #footer>
      <WoodButton variant="ghost" size="sm" @click="reportOpen = false">关闭</WoodButton>
      <WoodButton variant="primary" size="sm" @click="copyReport">复制全部</WoodButton>
    </template>
  </WoodModal>
</template>

<style scoped>
.multi {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
}

.mp-layout {
  display: grid;
  grid-template-columns: 208px minmax(0, 1fr);
  gap: var(--space-6);
  align-items: start;
}

.mp-side {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  padding: var(--space-4);
  /* 和实例页一致：整列当一只托盘，外框 2px，里面衬一圈受光细边 */
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--panel) 46%, #fff);
}

.mp-side__group {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.mp-side__group + .mp-side__group {
  padding-top: 12px;
  border-top: 1px dashed var(--line);
}

.mp-side .side-label {
  padding: 0 10px 6px;
}

.mp-nav {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border-radius: 0;
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 600;
  text-align: left;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.mp-nav > svg {
  color: var(--muted);
  flex-shrink: 0;
  transition: color var(--dur-1) ease;
}

.mp-nav > span:not(.mp-nav__count) {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mp-nav:hover {
  background: var(--hover);
  color: var(--walnut-deep);
}

.mp-nav:hover > svg {
  color: var(--walnut);
}

.mp-nav--active,
.mp-nav--active:hover {
  background: var(--moss-soft);
  color: var(--moss);
  /* 选中项左侧压一条 3px 实心竖条，和实例页一致 */
  box-shadow: inset 3px 0 0 var(--moss);
}

.mp-nav--active > svg,
.mp-nav--active:hover > svg {
  color: var(--moss);
}

.mp-nav__count {
  flex: none;
  min-width: 18px;
  padding: 1px 5px;
  border-radius: 0;
  background: var(--panel);
  border: 1px solid var(--line);
  color: var(--muted);
  font-size: 9.5px;
  text-align: center;
}

.mp-nav--active .mp-nav__count {
  background: color-mix(in srgb, var(--moss) 18%, var(--panel));
  border-color: color-mix(in srgb, var(--moss) 40%, transparent);
  color: var(--moss);
}

.mp-content {
  display: flex;
  flex-direction: column;
  gap: 14px;
  min-width: 0;
}

.mp-context {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 10px 16px;
}

.mp-context__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.mp-context__text strong {
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.mp-bar__right {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  flex-wrap: wrap;
}

.mp-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.mp-panel__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}

.mp-hint {
  margin: 0;
}

.mp-alert {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  padding: 9px 12px;
  border-radius: 0;
  border: 1px solid color-mix(in srgb, var(--danger) 34%, var(--line-strong));
  background: var(--danger-soft);
  /* 告警条做成浅凹槽：内容嵌在面板里，而不是浮在上面 */
  box-shadow: inset 0 1px 2px rgba(90, 40, 30, 0.12);
  color: var(--danger);
  font-size: var(--text-base);
}

.mp-alert__text {
  flex: 1;
  min-width: 0;
}

.mp-empty {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 22px 4px;
  color: var(--muted);
  font-size: var(--text-base);
}

.mp-empty--card {
  padding: 16px 16px;
  border-radius: 2px;
  border: 1px dashed var(--line-strong);
  background: var(--panel-2);
}

.mp-empty__icon {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: 0;
  background: var(--moss-soft);
  color: var(--moss);
  flex-shrink: 0;
}

.mp-empty__text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.mp-empty__text strong {
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--walnut-deep);
}

/* ---------- 陶瓦房间 ---------- */
.tc-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  padding: 0 16px 16px;
  border-radius: 0;
  overflow: hidden;
}

.tc-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
  flex-shrink: 0;
  height: 44px;
  margin: 0 -16px;
  padding: 0 16px;
  border-bottom: 1px solid var(--line);
}

.tc-head__title {
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.tc-head__state {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  font-size: var(--text-xs);
  letter-spacing: 0.08em;
  color: var(--muted);
}

.tc-dot {
  width: 6px;
  height: 6px;
  background: var(--line-strong);
}

.tc-dot--on {
  background: var(--moss);
  box-shadow: 0 0 6px rgba(var(--accent-rgb), 0.5);
}

.tc-version {
  color: var(--muted);
}

.tc-desc {
  padding-top: 12px;
  max-width: 72ch;
  color: var(--muted);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.tc-state {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.08);
  color: var(--ink-soft);
  font-size: var(--text-base);
}

.tc-alert {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-4);
  padding: 10px 12px;
  border: 1px solid color-mix(in srgb, var(--danger) 34%, var(--line-strong));
  background: var(--danger-soft);
  box-shadow: inset 0 1px 2px rgba(90, 40, 30, 0.12);
  color: var(--danger);
  font-size: var(--text-sm);
}

.tc-alert__text {
  flex: 1;
  min-width: 0;
  word-break: break-word;
}

.tc-form {
  display: grid;
  grid-template-columns: 220px minmax(0, 1fr);
  gap: var(--space-5);
}

.tc-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.tc-field__label {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 600;
}

.tc-actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.tc-hint {
  color: var(--muted);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.tc-state--col {
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-3);
}

.tc-state__line {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.tc-recents {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin-top: 14px;
  padding-top: 12px;
  border-top: 1px solid var(--line);
}

.tc-recents__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
}

.tc-recents__title {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 600;
}

.tc-recent {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: 6px 8px;
  border: 1px solid var(--line);
  background: rgba(var(--glass-rgb), 0.22);
  font-size: var(--text-sm);
}

.tc-recent__name {
  flex-shrink: 0;
  color: var(--ink);
}

.tc-recent__room {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  color: var(--muted);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tc-scan {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 14px;
  border: 1px solid var(--line);
  background: rgba(var(--glass-rgb), 0.28);
}

.tc-scan__main {
  display: flex;
  align-items: center;
  gap: 14px;
  min-width: 0;
}

.tc-scan__num {
  min-width: 42px;
  font-size: 28px;
  font-weight: 700;
  line-height: 1;
  color: var(--walnut-deep);
}

.tc-scan__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.tc-scan__text strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.tc-scan__text span {
  font-size: var(--text-sm);
  color: var(--muted);
}

.tc-room {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.07);
}

.tc-room__label {
  font-size: 9.5px;
  letter-spacing: 0.14em;
  color: var(--muted);
}

.tc-code {
  align-self: flex-start;
  padding: 4px 0;
  border-bottom: 1px solid var(--line-strong);
  color: var(--walnut-deep);
  font-size: var(--text-2xl);
  font-weight: 700;
  letter-spacing: 0.08em;
  user-select: text;
  transition: color var(--dur-1) ease, border-color var(--dur-1) ease;
}

.tc-code:hover {
  color: var(--moss);
  border-color: var(--moss);
}

.tc-members {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.tc-member {
  padding: 2px 7px;
  border: 1px solid var(--line);
  background: transparent;
  color: var(--ink-soft);
  font-size: var(--text-xs);
}

.tc-members__count {
  align-self: center;
  font-size: var(--text-xs);
  color: var(--muted);
}

.tc-member__vendor {
  margin-left: 4px;
  font-style: normal;
  color: var(--muted);
}

.tc-stats {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.tc-stat {
  padding: 2px 7px;
  border: 1px solid var(--line);
  color: var(--ink-soft);
  font-size: var(--text-xs);
}

.tc-stat--good {
  color: var(--moss);
  border-color: color-mix(in srgb, var(--moss) 45%, var(--line));
}

.tc-stat--ok {
  color: var(--amber);
  border-color: color-mix(in srgb, var(--amber) 45%, var(--line));
}

.tc-stat--bad {
  color: var(--danger);
  border-color: color-mix(in srgb, var(--danger) 45%, var(--line));
}

.tc-stat--motd {
  margin: 0;
  padding: 0;
  border: none;
  color: var(--muted);
  line-height: 1.5;
  white-space: pre-line;
  overflow-wrap: anywhere;
}

.tc-idle {
  display: flex;
  justify-content: flex-start;
  padding: 4px 0;
}

.tc-credit {
  margin-top: auto;
  padding-top: 10px;
  border-top: 1px solid var(--line);
  color: var(--muted);
  font-size: var(--text-xs);
}

.tc-credit button {
  margin-left: 6px;
  color: var(--moss);
  font-size: var(--text-xs);
}

.tc-credit button:hover {
  text-decoration: underline;
}

.mp-pulse {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--moss-bright);
  box-shadow: 0 0 0 3px rgba(136, 168, 103, 0.16);
  animation: mp-pulse 1.8s var(--ease-in-out) infinite;
}

@keyframes mp-pulse {
  0%,
  100% {
    opacity: 1;
    transform: scale(1);
  }
  50% {
    opacity: 0.45;
    transform: scale(0.8);
  }
}

.mp-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.mp-room {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  padding: 9px 12px;
  border-radius: 0;
  border-style: solid;
  border-width: 2px;
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  background: var(--panel);
  transition: transform var(--dur-2) var(--ease-out-expo), box-shadow var(--dur-2) ease;
}

.mp-room:hover {
  transform: translateY(-1px);
  box-shadow: var(--shadow-1);
}

.mp-room__icon {
  display: grid;
  place-items: center;
  width: 34px;
  height: 34px;
  border-radius: 0;
  background: var(--moss-soft);
  color: var(--moss);
  flex-shrink: 0;
  overflow: hidden;
  transition: background var(--dur-1) ease, color var(--dur-1) ease;
}

.mp-room__icon--on {
  background: var(--moss-soft);
  color: var(--moss);
  box-shadow: inset 0 0 0 1px rgba(136, 168, 103, 0.35);
}

.mp-room__icon--off {
  background: var(--danger-soft);
  color: var(--danger);
  box-shadow: inset 0 0 0 1px rgba(176, 96, 82, 0.28);
}

.mp-room__favicon {
  width: 100%;
  height: 100%;
  object-fit: contain;
  image-rendering: pixelated;
}

.mp-room__text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.mp-room__text strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mp-room__text span {
  font-size: var(--text-sm);
  color: var(--muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.mp-room__time {
  font-size: var(--text-xs);
  color: var(--muted);
  flex-shrink: 0;
}

.mp-direct {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.mp-direct .input {
  flex: 1;
  min-width: 0;
}

.mp-server__state {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  min-width: 0;
}

.mp-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--amber);
  box-shadow: 0 0 0 3px rgba(217, 160, 91, 0.18);
  animation: mp-pulse 1.8s var(--ease-in-out) infinite;
  flex-shrink: 0;
}

.mp-dot--on {
  background: var(--moss-bright);
  box-shadow: 0 0 0 3px rgba(136, 168, 103, 0.18);
  animation: none;
}

.mp-address {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  padding: 8px 10px;
  border-radius: 0;
  border: 1px dashed var(--line-strong);
  background: var(--panel-2);
}

.mp-address__group {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.mp-public {
  display: grid;
  gap: 8px;
  padding: 10px 12px;
  border: 1px dashed var(--line-strong);
  background: var(--panel-2);
}

.mp-public__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.mp-public__title {
  display: grid;
  gap: 2px;
  min-width: 0;
}

.mp-public__title strong {
  font-size: var(--text-base);
}

.mp-public__addr {
  justify-self: start;
  border: 1px solid var(--line);
  background: var(--paper-2);
}

.mp-public__guide,
.mp-public__fail {
  margin: 0;
  line-height: 1.65;
}

.mp-public__fail {
  color: var(--ink-soft);
}

.mp-address__item {
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 4px 8px;
  border-radius: 0;
  text-align: left;
  transition: background var(--dur-1) ease;
}

.mp-address__item:hover {
  background: rgba(var(--accent-rgb), 0.07);
}

.mp-address__item strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.mp-address > .muted {
  margin-left: auto;
}

.mp-attached {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: 10px 12px;
  border-radius: 0;
  border: 1px dashed var(--line-strong);
  background: var(--panel-2);
  color: var(--ink-soft);
  font-size: var(--text-base);
  line-height: 1.55;
}

.mp-console {
  height: 220px;
  overflow-y: auto;
  border-radius: 0;
  border-style: solid;
  border-width: 1px;
  border-top-color: color-mix(in srgb, var(--line-strong) 64%, #000);
  border-left-color: color-mix(in srgb, var(--line-strong) 64%, #000);
  border-right-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.1);
  padding: 9px 12px;
  font-family: var(--font-mono);
  font-size: var(--text-sm);
  line-height: 1.55;
  color: var(--ink-soft);
  user-select: text;
}

.mp-console__line {
  white-space: pre-wrap;
  word-break: break-word;
}

.mp-console__line--info {
  color: var(--muted);
}

.mp-console__line--warn {
  color: color-mix(in srgb, var(--amber) 55%, var(--walnut-deep));
}

.mp-console__line--error {
  color: var(--danger);
}

/* 已知日志的中文注解：紧贴在原行下面，像给日志加了一条脚注 */
.mp-console__note {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin: 2px 0 7px;
  padding: 5px 9px;
  border-left: 2px solid var(--line-strong);
  background: color-mix(in srgb, var(--panel-2) 72%, transparent);
  color: var(--ink-soft);
  font-family: var(--font-ui);
  font-size: var(--text-sm);
  line-height: 1.5;
}

.mp-console__note--warn {
  border-left-color: var(--amber);
  background: color-mix(in srgb, var(--amber) 14%, var(--panel-2));
}

.mp-console__note--error {
  border-left-color: var(--danger);
  background: var(--danger-soft);
  color: color-mix(in srgb, var(--danger) 82%, var(--ink));
}

.mp-console__act {
  padding: 1px 7px;
  border: 1px dashed currentColor;
  border-radius: 0;
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 600;
  transition: background var(--dur-1) ease;
}

.mp-console__act:hover {
  background: var(--moss-soft);
}

.mp-console__quick {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin: 0 0 8px;
}

.mp-console__quick-btn {
  padding: 2px 9px;
  border: 1px dashed var(--line-strong);
  border-radius: 0;
  background: var(--panel);
  color: var(--moss);
  font-size: var(--text-sm);
  cursor: pointer;
  transition: background var(--dur-1) ease;
}

.mp-console__quick-btn:hover {
  background: var(--moss-soft);
}

.mp-console__bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 12px;
  margin: 12px 0 6px;
}

.mp-console__tools {
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.mp-console__tools :deep(.input) {
  width: 170px;
}

.mp-console__only {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: var(--text-sm);
  color: var(--ink-soft);
  cursor: pointer;
  white-space: nowrap;
}

.mp-console__only input {
  accent-color: var(--moss);
}

.mp-console__empty {
  margin: 0;
  line-height: 1.6;
}

.mp-console__hint {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
}

/* 开服准备状态：离线模式 / 白名单是否已经把人装进去 */
.mp-ready {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

.mp-badge {
  display: inline-flex;
  align-items: center;
  height: 22px;
  padding: 0 9px;
  border-radius: 0;
  border: 1px solid color-mix(in srgb, var(--moss) 32%, var(--line-strong));
  background: var(--moss-soft);
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 600;
}

.mp-badge--warn {
  border-color: color-mix(in srgb, var(--amber) 46%, var(--line-strong));
  background: color-mix(in srgb, var(--amber) 18%, var(--panel-2));
  color: color-mix(in srgb, var(--amber) 48%, var(--walnut-deep));
}

.mp-hint--warn {
  padding: 7px 10px;
  border-left: 2px solid var(--amber);
  background: color-mix(in srgb, var(--amber) 12%, var(--panel-2));
  color: color-mix(in srgb, var(--amber) 48%, var(--walnut-deep));
  line-height: 1.55;
}

.mp-report__hint {
  margin: 0 0 10px;
}

.mp-ops {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border: 1px solid var(--line-strong);
  background: var(--paper-2);
}

.mp-ops__head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.mp-ops__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.mp-ops__list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 150px;
  overflow-y: auto;
}

.mp-ops__item {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  padding: 4px 0;
  border-top: 1px dashed color-mix(in srgb, var(--line-strong) 70%, transparent);
}

.mp-plugin__bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 8px;
}

.mp-plugin__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.mp-plugin__list {
  display: flex;
  flex-direction: column;
  max-height: 52vh;
  overflow-y: auto;
}

.mp-plugin__row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 2px;
  border-bottom: 1px dashed var(--line);
}

.mp-plugin__main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1;
  min-width: 0;
}

.mp-plugin__name {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
  color: var(--ink);
}

.mp-plugin__hint {
  margin: 10px 0 0;
}

.mp-modcheck {
  display: flex;
  flex-direction: column;
  gap: 12px;
  max-height: 50vh;
  overflow-y: auto;
  user-select: text;
}

.mp-modcheck__group {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.mp-modcheck__group p {
  margin: 0;
  line-height: 1.5;
  word-break: break-all;
}

.mp-modcheck__item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 6px;
  border: 1px dashed var(--line);
  background: var(--paper-2);
  cursor: pointer;
  overflow-wrap: anywhere;
}

.mp-modcheck__item input {
  accent-color: var(--moss);
  flex: none;
}

.mp-modcheck__item--off {
  opacity: 0.5;
  cursor: not-allowed;
}

.mp-modcheck__sync {
  display: grid;
  gap: 6px;
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px dashed var(--line);
}

.mp-modcheck__failed {
  display: grid;
  gap: 5px;
  margin-top: 8px;
  padding: 8px 10px;
  border: 1px solid color-mix(in srgb, var(--danger) 45%, var(--line));
  background: color-mix(in srgb, var(--danger) 7%, var(--paper-2));
  font-size: var(--text-sm);
}

.mp-modcheck__failed ul {
  margin: 0;
  padding-left: 18px;
  display: grid;
  gap: 2px;
  overflow-wrap: anywhere;
}

.mp-report {
  width: 100%;
  height: 46vh;
  min-height: 260px;
  resize: vertical;
  padding: 10px 12px;
  border-radius: 0;
  border: 1px solid var(--line-strong);
  background: var(--paper-2);
  color: var(--ink-soft);
  font-family: var(--font-mono);
  font-size: var(--text-sm);
  line-height: 1.55;
  user-select: text;
}

.mp-form {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px 12px;
}

.mp-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.mp-field--wide {
  grid-column: span 2;
}

.mp-field__label {
  font-size: var(--text-sm);
  color: var(--muted);
}

.mp-field__row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  min-width: 0;
}

.mp-field__row > :first-child {
  flex: 1;
  min-width: 0;
}

.mp-field__row > :last-child {
  flex-shrink: 0;
}

.mp-toggles {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-6);
}

.mp-tc-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-4);
}

.mp-tc-room {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--space-3);
}

.mp-room-code {
  font-size: var(--text-2xl);
  letter-spacing: 0.08em;
  color: var(--walnut-deep);
  background: var(--panel-2);
  border: 1px dashed var(--line-strong);
  border-radius: 0;
  padding: 7px 14px;
  transition: border-color var(--dur-1) ease, background var(--dur-1) ease;
}

.mp-room-code:hover {
  border-color: var(--moss);
  background: var(--moss-soft);
}

.mp-members {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.mp-member {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 25px;
  padding: 0 10px;
  border-radius: 0;
  background: var(--moss-soft);
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 600;
}

.mp-credit {
  padding-top: 10px;
  border-top: 1px dashed var(--line);
  font-size: var(--text-xs);
  color: var(--muted);
}

.mp-credit button {
  color: var(--moss);
  font-size: inherit;
  text-decoration: underline;
  padding: 0;
}

.mp-toggle {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  font-size: var(--text-base);
  color: var(--ink-soft);
}

.mp-toggle--eula {
  padding-left: 16px;
  border-left: 1px dashed var(--line-strong);
}

@media (max-width: 980px) {
  .mp-layout {
    grid-template-columns: 1fr;
  }

  .mp-side {
    flex-direction: row;
    flex-wrap: wrap;
    gap: 8px 16px;
    padding: 10px 12px;
  }

  .mp-side__group {
    flex-direction: row;
    align-items: center;
    flex-wrap: wrap;
    gap: 2px;
  }

  .mp-side__group + .mp-side__group {
    padding-top: 0;
    border-top: none;
  }

  .mp-side__group .side-label {
    padding: 0 4px 0 0;
  }

  .mp-nav {
    width: auto;
    padding: 0 10px;
  }
}

@media (max-width: 900px) {
  .mp-form {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }

  .mp-field--wide {
    grid-column: span 2;
  }

  .mp-toggle--eula {
    width: 100%;
    padding-left: 0;
    border-left: none;
  }
}
</style>

