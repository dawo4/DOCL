<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { confirm } from "@tauri-apps/plugin-dialog";
import {
  api,
  openExternal,
  type SakuraAccount,
  type SakuraNode,
  type SakuraStatus,
  type SakuraTunnel,
} from "../api";
import AppIcon from "./AppIcon.vue";
import IconButton from "./IconButton.vue";
import WoodButton from "./WoodButton.vue";
import WoodInput from "./WoodInput.vue";
import WoodModal from "./WoodModal.vue";
import WoodSelect from "./WoodSelect.vue";
import WoodToggle from "./WoodToggle.vue";
import {
  notify,
  openFeedback,
  refreshConfig,
  saveConfig,
  store,
} from "../store";
import { formatBytes, parseLanPortFromLog, skipWhenHidden } from "../utils";

const emit = defineEmits<{ (e: "join", address: string): void }>();

const mode = ref<"create" | "join">("create");
const joinAddress = ref("");

/* ---------- 凭证与账号 ---------- */
const tokenInput = ref("");
const tokenBusy = ref(false);
const tokenError = ref("");
const account = ref<SakuraAccount | null>(null);
const accountBusy = ref(false);
const accountError = ref("");
const savedToken = computed(() => store.config?.sakurafrp_token?.trim() ?? "");

async function verifyToken() {
  const candidate = tokenInput.value.trim();
  if (!candidate) {
    tokenError.value = "请先粘贴 SakuraFrp 访问密钥";
    return;
  }
  tokenBusy.value = true;
  tokenError.value = "";
  try {
    const info = await api.sakurafrpTestToken(candidate);
    const saved = await saveConfig({ sakurafrp_token: candidate }, false);
    if (!saved) {
      tokenError.value = "保存访问密钥失败，请稍后重试";
      return;
    }
    tokenInput.value = "";
    account.value = info;
    notify(`已验证 SakuraFrp 账号：${info.name}`);
  } catch (err) {
    tokenError.value = String(err);
  } finally {
    tokenBusy.value = false;
  }
}

async function loadAccount() {
  if (!savedToken.value) {
    account.value = null;
    return;
  }
  accountBusy.value = true;
  accountError.value = "";
  try {
    account.value = await api.sakurafrpAccount();
  } catch (err) {
    account.value = null;
    accountError.value = String(err);
  } finally {
    accountBusy.value = false;
  }
}

async function clearToken() {
  if (busy.value) {
    notify("请先停止樱花联机，再清除访问密钥", "err");
    return;
  }
  const ok = await confirm("将清除本机保存的 SakuraFrp 访问密钥，联机中的隧道不会自动删除。", {
    title: "清除访问密钥",
    kind: "warning",
  });
  if (!ok) return;
  const saved = await saveConfig({ sakurafrp_token: "", sakurafrp_tunnel_id: null }, false);
  if (!saved) {
    notify("清除访问密钥失败，请稍后重试", "err");
    return;
  }
  account.value = null;
  nodes.value = [];
  tunnels.value = [];
  selectedTunnelIds.value = [];
  selectedNodeId.value = "";
  status.value = null;
  tokenError.value = "";
  accountError.value = "";
  notify("已清除 SakuraFrp 访问密钥");
}

/* ---------- 节点、隧道与端口 ---------- */
const nodes = ref<SakuraNode[]>([]);
const nodesBusy = ref(false);
const nodesError = ref("");
const selectedNodeId = ref("");
const publicServer = ref(false);

const nodeOptions = computed(() =>
  nodes.value.map((node) => ({
    value: String(node.id),
    label: `${node.name} · 负载 ${node.load}%${node.is_cn ? " · 内地" : ""}${
      node.allow_public_game ? " · 多线" : ""
    }`,
  }))
);

const selectedNode = computed(
  () => nodes.value.find((node) => String(node.id) === selectedNodeId.value) ?? null
);

async function loadNodes() {
  if (!savedToken.value) return;
  nodesBusy.value = true;
  nodesError.value = "";
  try {
    const list = await api.sakurafrpNodes(publicServer.value);
    nodes.value = list;
    if (!list.some((node) => String(node.id) === selectedNodeId.value)) {
      selectedNodeId.value = list.length ? String(list[0].id) : "";
    }
  } catch (err) {
    nodes.value = [];
    selectedNodeId.value = "";
    nodesError.value = String(err);
  } finally {
    nodesBusy.value = false;
  }
}

async function setPublicServer(next: boolean) {
  if (busy.value) return;
  if (next) {
    const ok = await confirm(
      "公开游戏服务器只能使用 SakuraFrp 的专用节点（带公开游戏标记或名称含「多线」），「三线」节点不符合要求；违反可能导致封号且不退款。\n\n确认房间会公开发布，并只选择公开专用节点？",
      { title: "公开服务器限制", kind: "warning" }
    );
    if (!ok) return;
  }
  publicServer.value = next;
  await loadNodes();
}

const tunnels = ref<SakuraTunnel[]>([]);
const tunnelsBusy = ref(false);
const tunnelsError = ref("");
const deleting = ref(false);
const binding = ref(false);
const tunnelQuery = ref("");
const selectedTunnelIds = ref<number[]>([]);

const managedTunnel = computed(
  () => tunnels.value.find((tunnel) => tunnel.managed) ?? null
);

const tunnelQuotaFull = computed(() => {
  const quota = account.value?.tunnels ?? 0;
  return quota > 0 && !managedTunnel.value && tunnels.value.length >= quota;
});

const selectedSet = computed(() => new Set(selectedTunnelIds.value));

const filteredTunnels = computed(() => {
  const query = tunnelQuery.value.trim().toLowerCase();
  if (!query) return tunnels.value;
  return tunnels.value.filter((tunnel) =>
    [
      tunnel.name,
      String(tunnel.id),
      tunnel.node_name,
      String(tunnel.node),
      String(tunnel.local_port),
      tunnel.remote,
      tunnel.type,
      tunnel.note,
    ].some((value) => (value ?? "").toLowerCase().includes(query))
  );
});

const tunnelGroups = computed(() => {
  const groups = new Map<string, { key: string; label: string; items: SakuraTunnel[] }>();
  for (const tunnel of filteredTunnels.value) {
    const key = tunnel.node_name || `node-${tunnel.node}`;
    const label = tunnel.node_name || `节点 ${tunnel.node}`;
    if (!groups.has(key)) groups.set(key, { key, label, items: [] });
    groups.get(key)!.items.push(tunnel);
  }
  return [...groups.values()];
});

async function loadTunnels(silent = false) {
  if (!savedToken.value) return;
  if (!silent) {
    tunnelsBusy.value = true;
    tunnelsError.value = "";
  }
  try {
    tunnels.value = await api.sakurafrpTunnels();
    if (!silent) tunnelsError.value = "";
  } catch (err) {
    if (!silent) tunnelsError.value = String(err);
  } finally {
    if (!silent) tunnelsBusy.value = false;
  }
}

function toggleSelect(tunnel: SakuraTunnel) {
  if (tunnel.locks?.delete) return;
  const index = selectedTunnelIds.value.indexOf(tunnel.id);
  if (index >= 0) {
    selectedTunnelIds.value = selectedTunnelIds.value.filter((id) => id !== tunnel.id);
  } else {
    selectedTunnelIds.value = [...selectedTunnelIds.value, tunnel.id];
  }
}

function selectAllFiltered() {
  const ids = filteredTunnels.value
    .filter((tunnel) => !tunnel.locks?.delete)
    .map((tunnel) => tunnel.id);
  selectedTunnelIds.value = Array.from(new Set([...selectedTunnelIds.value, ...ids]));
}

function clearSelection() {
  selectedTunnelIds.value = [];
}

function tunnelLabel(tunnel: SakuraTunnel) {
  return tunnel.name ? `${tunnel.name}（#${tunnel.id}）` : `#${tunnel.id}`;
}

async function deleteTunnelsByIds(ids: number[], successText: string) {
  if (!ids.length || busy.value || deleting.value) return;
  deleting.value = true;
  error.value = "";
  try {
    tunnels.value = await api.sakurafrpDeleteTunnels(ids);
    selectedTunnelIds.value = selectedTunnelIds.value.filter((id) => !ids.includes(id));
    await refreshConfig().catch(() => {});
    notify(successText);
  } catch (err) {
    error.value = String(err);
  } finally {
    deleting.value = false;
  }
}

async function deleteTunnel(tunnel: SakuraTunnel) {
  if (busy.value || deleting.value) return;
  const label = tunnelLabel(tunnel);
  const extra = tunnel.managed
    ? "\n这是 DOCL 创建的隧道，下次开始联机会重新创建，远程端口可能变化。"
    : "\n这是账号下已有的隧道，删除后无法恢复；如果它正在别处使用，请先关闭那边的 frpc。";
  const ok = await confirm(`确定删除隧道 ${label}？${extra}`, {
    title: "删除隧道",
    kind: "warning",
  });
  if (!ok) return;
  await deleteTunnelsByIds([tunnel.id], `已删除隧道 ${label}`);
}

async function deleteSelectedTunnels() {
  const ids = [...selectedTunnelIds.value];
  if (!ids.length || busy.value || deleting.value) return;
  const ok = await confirm(
    `确定删除选中的 ${ids.length} 条隧道？删除后无法恢复；正在其他设备或官方启动器使用的隧道会断开。`,
    { title: "批量删除隧道", kind: "warning" }
  );
  if (!ok) return;
  await deleteTunnelsByIds(ids, `已删除 ${ids.length} 条隧道`);
}

async function bindTunnel(tunnel: SakuraTunnel) {
  if (busy.value || binding.value) return;
  const label = tunnelLabel(tunnel);
  const onlineNote = tunnel.online
    ? "\n该隧道当前显示在线，请先关闭正在运行它的设备或官方启动器。"
    : "";
  const ok = await confirm(
    `将把 ${label} 设为 DOCL 联机隧道。\n\n开始联机时 DOCL 会修改它的本地端口（默认 25565）并按需迁移节点，且不能与其他启动器 / 设备同时运行。${onlineNote}`,
    { title: "设为联机隧道", kind: "warning" }
  );
  if (!ok) return;
  binding.value = true;
  error.value = "";
  try {
    tunnels.value = await api.sakurafrpBindTunnel(tunnel.id);
    // 绑定后默认沿用该隧道的节点，避免开始联机时被当前下拉框里的节点意外迁走
    if (!nodes.value.some((node) => node.id === tunnel.node)) {
      await loadNodes();
    }
    if (nodes.value.some((node) => node.id === tunnel.node)) {
      selectedNodeId.value = String(tunnel.node);
    }
    await refreshConfig().catch(() => {});
    notify(`已将 ${label} 设为联机隧道`);
  } catch (err) {
    error.value = String(err);
  } finally {
    binding.value = false;
  }
}

async function unbindTunnel() {
  if (busy.value || binding.value) return;
  const ok = await confirm(
    "取消绑定后，DOCL 不会自动使用当前联机隧道；隧道本身仍保留在账号下。\n\n下次开始联机会新建一条 DOCL 隧道（可能占用配额），或你可以先重新选择其他已有隧道。",
    { title: "取消绑定", kind: "warning" }
  );
  if (!ok) return;
  binding.value = true;
  error.value = "";
  try {
    tunnels.value = await api.sakurafrpBindTunnel(null);
    await refreshConfig().catch(() => {});
    notify("已取消绑定联机隧道");
  } catch (err) {
    error.value = String(err);
  } finally {
    binding.value = false;
  }
}

/* ---------- 编辑已有隧道 ---------- */
const editOpen = ref(false);
const editBusy = ref(false);
const editError = ref("");
const editTarget = ref<SakuraTunnel | null>(null);
const editPort = ref("25565");
const editNote = ref("");
const editNodeId = ref("");
const editNodes = ref<SakuraNode[]>([]);

const editNodeOptions = computed(() => {
  const options = editNodes.value.map((node) => ({
    value: String(node.id),
    label: `${node.name} · 负载 ${node.load}%${node.is_cn ? " · 内地" : ""}${
      node.allow_public_game ? " · 多线" : ""
    }`,
  }));
  const target = editTarget.value;
  if (target && !editNodes.value.some((node) => node.id === target.node)) {
    options.unshift({
      value: String(target.node),
      label: `${target.node_name || `节点 ${target.node}`}（当前）`,
    });
  }
  return options;
});

async function openEdit(tunnel: SakuraTunnel) {
  if (busy.value) return;
  if (tunnel.locks?.edit) {
    notify("该隧道已锁定编辑，请先在 SakuraFrp 管理面板解除锁定", "err");
    return;
  }
  editTarget.value = tunnel;
  editPort.value = String(tunnel.local_port || 25565);
  editNote.value = tunnel.note ?? "";
  editNodeId.value = String(tunnel.node);
  editError.value = "";
  editOpen.value = true;
  try {
    editNodes.value = await api.sakurafrpNodes(false);
  } catch {
    editNodes.value = [...nodes.value];
  }
  if (editNodes.value.some((node) => node.id === tunnel.node)) {
    editNodeId.value = String(tunnel.node);
  }
}

async function saveEdit() {
  const target = editTarget.value;
  if (!target || editBusy.value) return;
  const port = Number(editPort.value);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    editError.value = "本地端口必须是 1-65535 之间的整数";
    return;
  }
  editBusy.value = true;
  editError.value = "";
  try {
    const nextNodeId = editNodeId.value ? Number(editNodeId.value) : null;
    tunnels.value = await api.sakurafrpEditTunnel(
      target.id,
      port,
      editNote.value.trim(),
      nextNodeId
    );
    await refreshConfig().catch(() => {});
    // 如果编辑的就是当前联机隧道，同步表单里的节点与端口，避免下次开始联机又被改回去
    if (target.managed || store.config?.sakurafrp_tunnel_id === target.id) {
      if (nextNodeId !== null) {
        if (!nodes.value.some((node) => node.id === nextNodeId)) {
          await loadNodes();
        }
        if (nodes.value.some((node) => node.id === nextNodeId)) {
          selectedNodeId.value = String(nextNodeId);
        }
      }
      if (port === 25565) {
        portMode.value = "auto";
      } else {
        portMode.value = "manual";
        manualPort.value = String(port);
      }
    }
    editOpen.value = false;
    notify(`已更新隧道 ${tunnelLabel(target)}`);
  } catch (err) {
    editError.value = String(err);
  } finally {
    editBusy.value = false;
  }
}

/* ---------- 本地端口 ---------- */
const portMode = ref<"auto" | "manual">("auto");
const manualPort = ref("25565");
const detectedLanPort = ref<number | null>(null);
let lastScannedLine: { stream: string; line: string } | null = null;

function scanGameLog() {
  const lines = store.log;
  if (!lines.length) return;
  const lastIndex = lastScannedLine ? lines.indexOf(lastScannedLine) : -1;
  // 日志超过上限后前端会从头部裁掉旧行，找不到上次标记时退回扫描最近 200 行
  const start = lastIndex >= 0 ? lastIndex + 1 : Math.max(0, lines.length - 200);
  for (let index = start; index < lines.length; index += 1) {
    const port = parseLanPortFromLog(lines[index].line);
    if (port) {
      detectedLanPort.value = port;
      break;
    }
  }
  lastScannedLine = lines[lines.length - 1];
}

function useDetectedPort() {
  if (!detectedLanPort.value) return;
  portMode.value = "manual";
  manualPort.value = String(detectedLanPort.value);
}

/* ---------- 启动、状态与日志 ---------- */
const status = ref<SakuraStatus | null>(null);
const starting = ref(false);
const stopping = ref(false);
const error = ref("");
const logsOpen = ref(false);
let statusTimer: number | undefined;

const running = computed(() => status.value?.running ?? false);
/// 运行中或启动 / 停止过程中都禁止改动隧道与密钥，避免和后端操作打架
const busy = computed(() => running.value || starting.value || stopping.value);
const sakuraDownload = computed(() => {
  const progress = store.progress;
  if (!progress || progress.stage !== "sakurafrp" || !progress.bytes_total) return null;
  return {
    percent: Math.min(
      100,
      Math.round((progress.bytes_done / progress.bytes_total) * 100)
    ),
    done: (progress.bytes_done / 1024 / 1024).toFixed(1),
    total: (progress.bytes_total / 1024 / 1024).toFixed(1),
  };
});

async function refreshStatus() {
  // 启动 / 停止请求进行中时不要让旧轮询结果覆盖界面状态
  if (starting.value || stopping.value) return;
  try {
    status.value = await api.sakurafrpStatus();
  } catch {
    // 状态轮询失败不打断界面，保留上一次状态
  }
}

async function startHosting() {
  if (starting.value) return;
  error.value = "";
  status.value = null;
  let localPort: number | null = null;
  if (portMode.value === "manual") {
    const port = Number(manualPort.value);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      error.value = "手动端口必须是 1-65535 之间的整数";
      return;
    }
    localPort = port;
  }
  starting.value = true;
  try {
    status.value = await api.sakurafrpStart(
      selectedNodeId.value ? Number(selectedNodeId.value) : null,
      localPort,
      publicServer.value
    );
    await refreshConfig().catch(() => {});
    await loadTunnels();
    logsOpen.value = false;
    notify("樱花联机已启动");
  } catch (err) {
    error.value = String(err);
  } finally {
    starting.value = false;
  }
}

async function dismissStatusError() {
  try {
    status.value = await api.sakurafrpStop();
  } catch {
    // 忽略关闭失败
  }
}

async function stopHosting() {
  if (stopping.value) return;
  stopping.value = true;
  error.value = "";
  try {
    status.value = await api.sakurafrpStop();
    await loadTunnels();
    notify("已停止樱花联机");
  } catch (err) {
    error.value = String(err);
  } finally {
    stopping.value = false;
  }
}

async function copyAddress() {
  const address = status.value?.public_address?.trim() ?? "";
  if (!address) return;
  try {
    await navigator.clipboard.writeText(address);
    notify("地址已复制");
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

async function copyLogs() {
  const text = (status.value?.logs ?? []).join("\n");
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    notify("日志已复制");
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

function joinRoom() {
  const address = joinAddress.value.trim();
  if (!address) {
    notify("请输入房主分享的地址", "err");
    return;
  }
  if (/\s/.test(address)) {
    notify("地址不能包含空格", "err");
    return;
  }
  emit("join", address);
}

function openPanel() {
  void openExternal("https://www.natfrp.com/user/profile");
}

/// 签到在 SakuraFrp 用户中心首页完成；启动器只负责打开页面，不代签到
function openSignPage() {
  void openExternal("https://www.natfrp.com/user/");
}

function openDocs() {
  void openExternal("https://doc.natfrp.com/app/mc.html");
}

/* ---------- 生命周期 ---------- */
let initialized = false;
let disposed = false;
let tunnelsTimer: number | undefined;

async function init() {
  if (initialized) return;
  initialized = true;
  const presetPort = store.pendingSakuraPort;
  if (presetPort) {
    store.pendingSakuraPort = null;
    portMode.value = "manual";
    manualPort.value = String(presetPort);
  }
  scanGameLog();
  await refreshStatus();
  // 初始化包含多次 IPC，期间用户可能已切走页面：卸载后不能再创建定时器
  if (disposed) return;
  if (savedToken.value) {
    await loadAccount();
    if (disposed) return;
    await Promise.all([loadNodes(), loadTunnels()]);
    if (disposed) return;
  }
  statusTimer = window.setInterval(skipWhenHidden(() => void refreshStatus()), 1000);
  tunnelsTimer = window.setInterval(
    skipWhenHidden(() => {
      if (savedToken.value && !tunnelsBusy.value && !starting.value && !stopping.value) {
        void loadTunnels(true);
      }
    }),
    20000
  );
}

watch(
  () => store.log[store.log.length - 1],
  () => scanGameLog()
);

watch(tunnels, (list) => {
  const allowed = new Set(list.filter((tunnel) => !tunnel.locks?.delete).map((tunnel) => tunnel.id));
  selectedTunnelIds.value = selectedTunnelIds.value.filter((id) => allowed.has(id));
});

watch(running, (value) => {
  if (value) {
    selectedTunnelIds.value = [];
    editOpen.value = false;
  }
});

watch(savedToken, async (token, previous) => {
  if (!initialized || token === previous) return;
  if (!token) {
    account.value = null;
    nodes.value = [];
    tunnels.value = [];
    selectedTunnelIds.value = [];
    selectedNodeId.value = "";
    return;
  }
  await loadAccount();
  await Promise.all([loadNodes(), loadTunnels()]);
});

onMounted(() => {
  void init();
});

onBeforeUnmount(() => {
  disposed = true;
  if (statusTimer) {
    window.clearInterval(statusTimer);
    statusTimer = undefined;
  }
  if (tunnelsTimer) {
    window.clearInterval(tunnelsTimer);
    tunnelsTimer = undefined;
  }
});
</script>

<template>
  <section class="sk-panel card reveal">
    <header class="sk-head">
      <div class="sk-head__title">
        <AppIcon name="globe" :size="16" />
        <span>樱花联机</span>
      </div>
      <div class="sk-tabs">
        <button
          class="sk-tab"
          :class="{ 'sk-tab--active': mode === 'create' }"
          @click="mode = 'create'"
        >
          创建房间
        </button>
        <button
          class="sk-tab"
          :class="{ 'sk-tab--active': mode === 'join' }"
          @click="mode = 'join'"
        >
          加入房间
        </button>
      </div>
      <div class="sk-head__state">
        <span class="sk-dot" :class="{ 'sk-dot--on': running }" />
        <span class="mono">{{ running ? "RUNNING" : "IDLE" }}</span>
        <span v-if="status?.frpc_version" class="sk-version mono">
          frpc {{ status.frpc_version }}
        </span>
      </div>
    </header>

    <template v-if="mode === 'create'">
      <!-- 未配置访问密钥 -->
      <div v-if="!savedToken" class="sk-onboard">
        <div class="sk-onboard__text">
          <strong>先在 SakuraFrp 管理面板获取访问密钥</strong>
          <span class="sk-hint">
            樱花联机通过 SakuraFrp 官方接口创建 TCP 隧道；访问密钥只保存在本机并加密，
            不会写入日志或发给第三方。
          </span>
        </div>
        <ol class="sk-steps">
          <li>
            <span class="sk-step__num mono">1</span>
            <div>
              <strong>打开管理面板</strong>
              <button class="sk-link" @click="openPanel">
                前往 SakuraFrp 管理面板
                <AppIcon name="external" :size="12" />
              </button>
            </div>
          </li>
          <li>
            <span class="sk-step__num mono">2</span>
            <div>
              <strong>复制访问密钥</strong>
              <span class="sk-hint">在「账号信息」右上角点击「查看访问密钥」，复制显示的密钥。</span>
            </div>
          </li>
          <li>
            <span class="sk-step__num mono">3</span>
            <div>
              <strong>粘贴并验证</strong>
              <span class="sk-hint">将密钥粘贴到下方，点击「验证密钥」；核对账号后即可保存。</span>
            </div>
          </li>
        </ol>
        <div class="sk-token-row">
          <WoodInput
            v-model="tokenInput"
            type="password"
            mono
            placeholder="粘贴 SakuraFrp 访问密钥"
            @keydown.enter="verifyToken"
          />
          <WoodButton
            variant="primary"
            size="sm"
            :disabled="tokenBusy || !tokenInput.trim()"
            @click="verifyToken"
          >
            {{ tokenBusy ? "验证中…" : "验证密钥" }}
          </WoodButton>
        </div>
        <p v-if="tokenError" class="sk-alert sk-alert--text">{{ tokenError }}</p>
        <p class="sk-hint">
          还没有账号？请先在 SakuraFrp 官网注册并完成实名认证；启动器不代注册、不代签到。
          <button class="sk-link" @click="openPanel">打开官网</button>
          ·
          <button class="sk-link" @click="openSignPage">
            去每日签到领流量
            <AppIcon name="external" :size="12" />
          </button>
        </p>
      </div>

      <template v-else>
        <!-- 账号信息 -->
        <div class="sk-account">
          <div class="sk-account__main">
            <span class="sk-avatar">
              <img
                v-if="account?.avatar"
                :src="account.avatar"
                alt=""
                @error="($event.target as HTMLImageElement).style.display = 'none'"
              />
              <span v-else>{{ (account?.name || "S").slice(0, 1).toUpperCase() }}</span>
            </span>
            <div class="sk-account__text">
              <strong>{{ account?.name || (accountBusy ? "正在读取账号…" : "SakuraFrp 账号") }}</strong>
              <span v-if="account" class="sk-hint">
                剩余流量 {{ formatBytes(account.traffic_left) }} · 今日已用
                {{ formatBytes(account.traffic_today) }}
                <template v-if="account.group.name">
                  · {{ account.group.name }}
                </template>
                <template v-if="account.tunnels">
                  · 隧道 {{ tunnels.length }}/{{ account.tunnels }}
                </template>
                <template v-if="account.sign.signed">
                  · 今日已签到<template v-if="account.sign.days > 0">（连续 {{ account.sign.days }} 天）</template>
                </template>
                <template v-else> · 今日未签到</template>
              </span>
              <span v-else-if="accountError" class="sk-err-text">{{ accountError }}</span>
            </div>
          </div>
          <div class="sk-account__actions">
            <span v-if="account" class="sk-badge" :class="account.realname ? 'sk-badge--ok' : 'sk-badge--warn'">
              {{ account.realname ? "已实名" : "未实名" }}
            </span>
            <WoodButton
              v-if="account"
              :variant="account.sign.signed ? 'ghost' : 'primary'"
              size="sm"
              @click="openSignPage"
            >
              <AppIcon :name="account.sign.signed ? 'check' : 'sparkles'" :size="13" />
              {{ account.sign.signed ? "今日已签到" : "签到领流量" }}
            </WoodButton>
            <IconButton
              icon="refresh"
              label="刷新账号"
              :size="30"
              :disabled="accountBusy"
              @click="loadAccount"
            />
            <WoodButton variant="ghost" size="sm" :disabled="busy" @click="clearToken">
              清除密钥
            </WoodButton>
          </div>
        </div>

        <div v-if="account?.ban" class="sk-alert">
          <AppIcon name="error" :size="14" />
          <span class="sk-alert__text">
            {{ account.ban.title || "账号已被冻结" }}
            <template v-if="account.ban.reason">：{{ account.ban.reason }}</template>
            <template v-if="account.ban.expires_text">
              （{{ account.ban.expires_text }}）
            </template>
          </span>
        </div>
        <div v-else-if="account && !account.realname" class="sk-alert sk-alert--warn">
          <AppIcon name="warning" :size="14" />
          <span class="sk-alert__text">
            账号尚未实名认证，可能无法创建隧道；请前往管理面板完成实名。
          </span>
          <WoodButton variant="ghost" size="sm" @click="openPanel">去实名</WoodButton>
        </div>
        <div v-if="accountError" class="sk-alert">
          <AppIcon name="log" :size="14" />
          <span class="sk-alert__text">{{ accountError }}</span>
          <WoodButton variant="ghost" size="sm" @click="loadAccount">重试</WoodButton>
          <WoodButton variant="ghost" size="sm" @click="clearToken">重新填写密钥</WoodButton>
        </div>
        <div v-if="status?.error" class="sk-alert">
          <AppIcon name="log" :size="14" />
          <span class="sk-alert__text">{{ status.error }}</span>
          <WoodButton variant="ghost" size="sm" @click="dismissStatusError">关闭</WoodButton>
          <WoodButton
            variant="ghost"
            size="sm"
            @click="openFeedback({ kind: 'bug-other', title: '樱花联机异常' })"
          >
            反馈
          </WoodButton>
        </div>
        <div v-if="tunnelQuotaFull && !busy" class="sk-alert sk-alert--warn">
          <AppIcon name="warning" :size="14" />
          <span class="sk-alert__text">
            账号隧道数量已达上限（{{ tunnels.length }}/{{ account?.tunnels }}），无法再新建 DOCL 专用隧道。
            可直接把下方已有 TCP 隧道「设为联机隧道」，或删除不需要的隧道释放配额 / 到管理面板升级账号。
          </span>
          <WoodButton variant="ghost" size="sm" @click="openPanel">打开管理面板</WoodButton>
        </div>

        <!-- 运行中 -->
        <template v-if="running && status">
          <div class="sk-run">
            <div class="sk-run__label mono">公网地址（发给朋友）</div>
            <div class="sk-run__addr-row">
              <button
                class="sk-addr mono"
                title="点击复制地址"
                :disabled="!status.public_address"
                @click="copyAddress"
              >
                {{ status.public_address || "正在等待 frpc 输出地址…" }}
              </button>
              <WoodButton
                variant="primary"
                size="sm"
                :disabled="!status.public_address"
                @click="copyAddress"
              >
                <AppIcon name="copy" :size="12" />
                复制地址
              </WoodButton>
            </div>
            <div class="sk-run__meta">
              <span class="sk-badge" :class="status.connected ? 'sk-badge--ok' : 'sk-badge--warn'">
                {{ status.connected ? "已连接" : "等待连接" }}
              </span>
              <span v-if="status.node_name" class="sk-meta">节点：{{ status.node_name }}</span>
              <span v-if="status.tunnel_id" class="sk-meta mono">隧道 #{{ status.tunnel_id }}</span>
              <span v-if="status.local_port" class="sk-meta mono">本地端口 {{ status.local_port }}</span>
              <span v-if="status.detected_lan_port" class="sk-meta mono">
                游戏端口 {{ status.detected_lan_port }}
              </span>
            </div>
            <p class="sk-hint">
              朋友在「加入房间」粘贴这个地址，或在游戏里通过「多人游戏 → 添加服务器」连接。
              请保持游戏存档已「对局域网开放」。
            </p>
            <p v-if="status.notice" class="sk-alert sk-alert--warn">
              <AppIcon name="warning" :size="14" />
              <span class="sk-alert__text">{{ status.notice }}</span>
            </p>
            <p v-if="status.warning" class="sk-alert sk-alert--warn">
              <AppIcon name="warning" :size="14" />
              <span class="sk-alert__text">{{ status.warning }}</span>
            </p>
            <div class="sk-run__actions">
              <WoodButton variant="ghost" size="sm" :disabled="stopping" @click="stopHosting">
                <AppIcon name="stop" :size="12" />
                {{ stopping ? "停止中…" : "停止联机" }}
              </WoodButton>
              <WoodButton variant="ghost" size="sm" @click="logsOpen = !logsOpen">
                <AppIcon name="log" :size="12" />
                {{ logsOpen ? "收起日志" : "查看日志" }}
              </WoodButton>
            </div>
            <div v-if="error" class="sk-alert">
              <AppIcon name="log" :size="14" />
              <span class="sk-alert__text">{{ error }}</span>
              <WoodButton
                variant="ghost"
                size="sm"
                @click="openFeedback({ kind: 'bug-other', title: '樱花联机异常' })"
              >
                反馈
              </WoodButton>
            </div>
            <div v-if="logsOpen" class="sk-logs">
              <div class="sk-logs__bar">
                <span class="mono">frpc 日志（最近 {{ status.logs.length }} 行）</span>
                <WoodButton variant="ghost" size="sm" :disabled="!status.logs.length" @click="copyLogs">
                  复制日志
                </WoodButton>
              </div>
              <pre class="sk-logs__body mono">{{ status.logs.join("\n") || "暂无日志" }}</pre>
            </div>
          </div>
        </template>

        <!-- 启动表单 -->
        <template v-else>
          <div class="sk-form">
            <div class="sk-field">
              <span class="sk-field__label">本地端口</span>
              <div class="sk-port">
                <WoodButton
                  variant="soft"
                  size="sm"
                  :class="{ 'sk-seg--on': portMode === 'auto' }"
                  @click="portMode = 'auto'"
                >
                  自动探测（推荐）
                </WoodButton>
                <WoodButton
                  variant="soft"
                  size="sm"
                  :class="{ 'sk-seg--on': portMode === 'manual' }"
                  @click="portMode = 'manual'"
                >
                  手动指定端口
                </WoodButton>
              </div>
              <p v-if="portMode === 'auto'" class="sk-hint">
                隧道本地端口固定为 25565，由官方 frpc 自动探测 Minecraft 局域网端口。
              </p>
              <div v-else class="sk-manual-port">
                <WoodInput v-model="manualPort" mono placeholder="例如 61259" />
                <span class="sk-hint">填游戏聊天框里「本地游戏已在端口 xxxxx 上开启」的端口。</span>
              </div>
              <div v-if="detectedLanPort" class="sk-detected">
                <span class="sk-hint">检测到游戏局域网端口：<b class="mono">{{ detectedLanPort }}</b></span>
                <WoodButton variant="ghost" size="sm" @click="useDetectedPort">使用此端口</WoodButton>
              </div>
            </div>

            <div class="sk-field">
              <span class="sk-field__label">穿透节点</span>
              <div class="sk-node-row">
                <WoodSelect
                  v-model="selectedNodeId"
                  :options="nodeOptions"
                  :disabled="nodesBusy || !nodeOptions.length"
                />
                <IconButton
                  icon="refresh"
                  label="刷新节点"
                  :size="30"
                  :disabled="nodesBusy"
                  @click="loadNodes"
                />
              </div>
              <p v-if="nodesError" class="sk-err-text">{{ nodesError }}</p>
              <p v-else-if="!nodesBusy && !nodes.length" class="sk-hint">
                没有可用节点：请检查账号等级、实名状态，或关闭「公开服务器」后重试。
              </p>
              <p v-else-if="selectedNode" class="sk-hint">
                {{ selectedNode.description || selectedNode.host }} · 负载
                {{ selectedNode.load }}%
                <template v-if="selectedNode.allow_public_game"> · 公开游戏专用</template>
              </p>
            </div>

            <div class="sk-field">
              <span class="sk-field__label">房间公开范围</span>
              <div class="sk-public">
                <WoodToggle
                  :model-value="publicServer"
                  :disabled="starting || nodesBusy"
                  @update:model-value="setPublicServer"
                />
                <div class="sk-public__text">
                  <strong>{{ publicServer ? "公开游戏服务器" : "仅朋友 / 小群联机（不公开）" }}</strong>
                  <span class="sk-hint">
                    {{
                      publicServer
                        ? "只显示允许公开游戏的专用节点；发论坛、服务器列表、大群等公开场景必须选这类节点。"
                        : "局域网熟人联机可用普通节点；如果房间会公开发布，请切换为公开服务器。"
                    }}
                  </span>
                </div>
              </div>
            </div>
          </div>

          <p v-if="starting && sakuraDownload" class="sk-state">
            <span class="sk-pulse" />
            正在下载樱花联机组件 {{ sakuraDownload.percent }}%（{{ sakuraDownload.done }} /
            {{ sakuraDownload.total }} MB）
          </p>
          <p v-else-if="starting" class="sk-state">
            <span class="sk-pulse" />
            正在准备隧道并启动樱花联机…
          </p>

          <div v-if="error" class="sk-alert">
            <AppIcon name="log" :size="14" />
            <span class="sk-alert__text">{{ error }}</span>
            <WoodButton variant="ghost" size="sm" :disabled="starting" @click="startHosting">重试</WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              @click="openFeedback({ kind: 'bug-other', title: '樱花联机异常' })"
            >
              反馈
            </WoodButton>
          </div>

          <div class="sk-actions">
            <WoodButton
              variant="primary"
              size="md"
              :disabled="starting || nodesBusy || !nodes.length || !selectedNodeId || !account"
              @click="startHosting"
            >
              <AppIcon name="play" :size="12" />
              {{ starting ? "启动中…" : "开始联机" }}
            </WoodButton>
            <span class="sk-hint">
              需要先在游戏里进入存档 → Esc → 对局域网开放。
            </span>
          </div>
        </template>

        <!-- 账号下的隧道列表 -->
        <div class="sk-tunnels">
          <div class="sk-tunnels__head">
            <span class="sk-field__label">账号下的隧道</span>
            <div class="sk-tunnels__tools">
              <WoodInput
                v-model="tunnelQuery"
                mono
                placeholder="搜索名称 / ID / 节点 / 端口"
              />
              <WoodButton variant="ghost" size="sm" :disabled="tunnelsBusy" @click="loadTunnels()">
                {{ tunnelsBusy ? "刷新中…" : "刷新" }}
              </WoodButton>
            </div>
          </div>
          <div v-if="!busy && filteredTunnels.length" class="sk-tunnels__batch">
            <span class="sk-hint">
              已选 {{ selectedTunnelIds.length }} / {{ filteredTunnels.length }}
            </span>
            <WoodButton variant="ghost" size="sm" :disabled="deleting" @click="selectAllFiltered">
              全选
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="deleting || !selectedTunnelIds.length"
              @click="clearSelection"
            >
              取消选择
            </WoodButton>
            <WoodButton
              variant="danger"
              size="sm"
              :disabled="deleting || !selectedTunnelIds.length"
              @click="deleteSelectedTunnels"
            >
              <AppIcon name="trash" :size="12" />
              删除所选（{{ selectedTunnelIds.length }}）
            </WoodButton>
          </div>
          <p v-if="tunnelsError" class="sk-err-text">{{ tunnelsError }}</p>
          <p v-else-if="!tunnelsBusy && !tunnels.length" class="sk-hint">
            账号下还没有隧道；第一次开始联机会自动创建一条 DOCL 专用的 TCP 隧道，
            也可以先在 SakuraFrp 管理面板创建好再回来「设为联机隧道」。
          </p>
          <p v-else-if="!filteredTunnels.length" class="sk-hint">
            没有匹配「{{ tunnelQuery }}」的隧道。
          </p>
          <div v-else class="sk-tunnel-groups">
            <div v-for="group in tunnelGroups" :key="group.key" class="sk-tunnel-group">
              <div class="sk-tunnel-group__head">
                <span>{{ group.label }}</span>
                <span class="mono">{{ group.items.length }}</span>
              </div>
              <div class="sk-tunnel-list">
                <div v-for="tunnel in group.items" :key="tunnel.id" class="sk-tunnel">
                  <button
                    v-if="!busy"
                    class="sk-check"
                    :class="{
                      'sk-check--on': selectedSet.has(tunnel.id),
                      'sk-check--off': tunnel.locks?.delete,
                    }"
                    role="checkbox"
                    :aria-checked="selectedSet.has(tunnel.id)"
                    :disabled="deleting || tunnel.locks?.delete"
                    :title="tunnel.locks?.delete ? '该隧道已锁定删除' : '选择隧道'"
                    @click="toggleSelect(tunnel)"
                  >
                    <AppIcon v-if="selectedSet.has(tunnel.id)" name="check" :size="12" />
                  </button>
                  <span class="sk-tunnel__main">
                    <strong>
                      {{ tunnel.name || `隧道 #${tunnel.id}` }}
                      <span v-if="tunnel.managed" class="sk-badge sk-badge--ok">联机隧道</span>
                      <span v-if="tunnel.status === 2" class="sk-badge sk-badge--warn">封禁</span>
                      <span
                        v-if="tunnel.locks?.edit || tunnel.locks?.delete || tunnel.locks?.migrate"
                        class="sk-badge sk-badge--mute"
                      >
                        已锁定
                      </span>
                    </strong>
                    <span class="sk-hint mono">
                      #{{ tunnel.id }} · {{ tunnel.type }} · 节点 {{ tunnel.node_name || tunnel.node }}
                      · {{ tunnel.local_ip || "127.0.0.1" }}:{{ tunnel.local_port }} → {{ tunnel.remote || "自动" }}
                    </span>
                    <span v-if="tunnel.note" class="sk-hint">备注：{{ tunnel.note }}</span>
                  </span>
                  <span class="sk-badge" :class="tunnel.online ? 'sk-badge--ok' : 'sk-badge--mute'">
                    {{ tunnel.online ? "在线" : "离线" }}
                  </span>
                  <div v-if="!busy" class="sk-tunnel__actions">
                    <WoodButton
                      v-if="!tunnel.managed && tunnel.type === 'tcp' && tunnel.status !== 2"
                      variant="soft"
                      size="sm"
                      :disabled="binding || deleting"
                      @click="bindTunnel(tunnel)"
                    >
                      设为联机隧道
                    </WoodButton>
                    <WoodButton
                      v-if="tunnel.managed"
                      variant="ghost"
                      size="sm"
                      :disabled="binding"
                      @click="unbindTunnel"
                    >
                      取消绑定
                    </WoodButton>
                    <WoodButton
                      variant="ghost"
                      size="sm"
                      :disabled="deleting || tunnel.locks?.edit"
                      @click="openEdit(tunnel)"
                    >
                      编辑
                    </WoodButton>
                    <WoodButton
                      variant="ghost"
                      size="sm"
                      :disabled="deleting || tunnel.locks?.delete"
                      @click="deleteTunnel(tunnel)"
                    >
                      <AppIcon name="trash" :size="12" />
                      删除
                    </WoodButton>
                  </div>
                </div>
              </div>
            </div>
          </div>
          <p class="sk-hint">
            可以把账号下已有的 TCP 隧道「设为联机隧道」，开始联机时 DOCL 会修改它的本地端口并按需迁移节点；
            其他已有隧道不会自动改动。隧道名称与远程端口需在 SakuraFrp 管理面板修改。
          </p>
        </div>
      </template>
    </template>

    <!-- 加入房间 -->
    <template v-else>
      <div class="sk-join">
        <div class="sk-join__text">
          <strong>加入房主的樱花房间</strong>
          <span class="sk-hint">
            加入者不需要 SakuraFrp 账号，也不需要填写访问密钥；把房主分享的地址粘贴到下面即可。
          </span>
        </div>
        <div class="sk-token-row">
          <WoodInput
            v-model="joinAddress"
            mono
            placeholder="例如 frp-xxx.com:12345"
            @keydown.enter="joinRoom"
          />
          <WoodButton variant="primary" size="sm" :disabled="!joinAddress.trim()" @click="joinRoom">
            <AppIcon name="play" :size="12" />
            加入游戏
          </WoodButton>
        </div>
        <p class="sk-hint">
          地址由房主在「创建房间」启动后显示；如果连接失败，确认房主仍开着游戏和樱花联机，
          并检查地址是否包含完整端口。
        </p>
      </div>
    </template>

    <footer class="sk-credit">
      内网穿透服务由 SakuraFrp 提供 ·
      <button class="sk-link" @click="openDocs">Minecraft 联机文档</button>
      ·
      <button class="sk-link" @click="openPanel">管理面板</button>
      ·
      <button class="sk-link" @click="openSignPage">
        每日签到
        <AppIcon name="external" :size="12" />
      </button>
    </footer>

    <WoodModal
      v-if="editOpen"
      title="编辑隧道"
      :width="460"
      @close="editOpen = false"
    >
      <div class="sk-edit">
        <div class="sk-edit__meta">
          <strong>{{ editTarget?.name || `隧道 #${editTarget?.id}` }}</strong>
          <span class="sk-hint mono">
            #{{ editTarget?.id }} · {{ editTarget?.type }} · 远程
            {{ editTarget?.remote || "自动" }} · 当前节点
            {{ editTarget?.node_name || editTarget?.node }}
          </span>
        </div>
        <label class="sk-field">
          <span class="sk-field__label">本地端口</span>
          <WoodInput v-model="editPort" mono placeholder="25565" />
        </label>
        <label class="sk-field">
          <span class="sk-field__label">备注</span>
          <WoodInput v-model="editNote" placeholder="隧道备注（留空保持原备注）" />
        </label>
        <label class="sk-field">
          <span class="sk-field__label">节点</span>
          <WoodSelect
            v-model="editNodeId"
            :options="editNodeOptions"
            :disabled="editTarget?.locks?.migrate"
          />
          <span v-if="editTarget?.locks?.migrate" class="sk-hint">
            该隧道已锁定迁移节点，如需更换节点请先在 SakuraFrp 管理面板解除锁定。
          </span>
        </label>
        <p class="sk-hint">
          本地 IP 固定为 127.0.0.1；名称、远程端口与访问认证等高级参数需在 SakuraFrp
          管理面板修改。
        </p>
        <p v-if="editError" class="sk-alert sk-alert--text">{{ editError }}</p>
      </div>
      <template #footer>
        <WoodButton variant="ghost" size="sm" :disabled="editBusy" @click="editOpen = false">
          取消
        </WoodButton>
        <WoodButton variant="primary" size="sm" :disabled="editBusy" @click="saveEdit">
          {{ editBusy ? "保存中…" : "保存修改" }}
        </WoodButton>
      </template>
    </WoodModal>
  </section>
</template>

<style scoped>
.sk-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
  padding: 0 16px 16px;
  border-radius: 0;
  overflow: hidden;
}

.sk-head {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  flex-shrink: 0;
  height: 44px;
  margin: 0 -16px;
  padding: 0 16px;
  border-bottom: 1px solid var(--line);
}

.sk-head__title {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.sk-head__state {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-left: auto;
  font-size: var(--text-xs);
  letter-spacing: 0.08em;
  color: var(--muted);
}

.sk-dot {
  width: 6px;
  height: 6px;
  background: var(--line-strong);
}

.sk-dot--on {
  background: var(--moss);
  box-shadow: 0 0 6px rgba(var(--accent-rgb), 0.5);
}

.sk-version {
  color: var(--muted);
}

.sk-tabs {
  display: flex;
  gap: 4px;
  padding: 2px;
  border: 1px solid var(--line);
  background: var(--paper-2);
  border-radius: 2px;
}

.sk-tab {
  padding: 5px 12px;
  border-radius: 2px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 600;
  transition: background var(--dur-1) ease, color var(--dur-1) ease;
}

.sk-tab:hover {
  background: var(--panel-2);
  color: var(--walnut-deep);
}

.sk-tab--active {
  background: var(--panel);
  color: var(--moss);
  box-shadow: var(--shadow-inset-soft);
}

.sk-hint {
  color: var(--muted);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.sk-err-text {
  color: var(--danger);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.sk-link {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  color: var(--moss);
  font-size: inherit;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.sk-onboard {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
}

.sk-onboard__text {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.sk-steps {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  margin: 0;
  padding: 0;
  list-style: none;
}

.sk-steps li {
  display: flex;
  gap: var(--space-4);
  align-items: flex-start;
}

.sk-step__num {
  display: grid;
  place-items: center;
  flex: none;
  width: 24px;
  height: 24px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--walnut-deep);
  font-size: var(--text-xs);
  font-weight: 700;
}

.sk-steps li > div {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.sk-token-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.sk-token-row .input {
  flex: 1;
  min-width: 0;
}

.sk-token-row :deep(.btn) {
  flex: none;
}

.sk-account {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  padding: 10px 12px;
  border: 1px solid var(--line);
  background: rgba(var(--glass-rgb), 0.28);
}

.sk-account__main {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.sk-avatar {
  display: grid;
  place-items: center;
  flex: none;
  width: 36px;
  height: 36px;
  overflow: hidden;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--walnut-deep);
  font-weight: 700;
}

.sk-avatar img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.sk-account__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.sk-account__actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  justify-content: flex-end;
}

.sk-badge {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--ink-soft);
  white-space: nowrap;
}

.sk-badge--ok {
  border-color: color-mix(in srgb, var(--moss) 45%, var(--line));
  background: var(--moss-soft);
  color: var(--moss);
}

.sk-badge--warn {
  border-color: color-mix(in srgb, var(--amber) 55%, var(--line));
  background: color-mix(in srgb, var(--amber) 14%, transparent);
  color: var(--walnut-deep);
}

.sk-badge--mute {
  color: var(--muted);
}

.sk-alert {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-4);
  margin: 0;
  padding: 10px 12px;
  border: 1px solid color-mix(in srgb, var(--danger) 34%, var(--line-strong));
  background: var(--danger-soft);
  box-shadow: inset 0 1px 2px rgba(90, 40, 30, 0.12);
  color: var(--danger);
  font-size: var(--text-sm);
}

.sk-alert--warn {
  border-color: color-mix(in srgb, var(--amber) 45%, var(--line-strong));
  background: color-mix(in srgb, var(--amber) 12%, transparent);
  color: var(--walnut-deep);
}

.sk-alert--text {
  display: block;
}

.sk-alert__text {
  flex: 1;
  min-width: 0;
  word-break: break-word;
}

.sk-run {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.07);
}

.sk-run__label {
  font-size: 9.5px;
  letter-spacing: 0.14em;
  color: var(--muted);
}

.sk-run__addr-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-4);
}

.sk-addr {
  padding: 4px 0;
  border-bottom: 1px solid var(--line-strong);
  color: var(--walnut-deep);
  font-size: var(--text-2xl);
  font-weight: 700;
  letter-spacing: 0.04em;
  user-select: text;
  text-align: left;
  transition: color var(--dur-1) ease, border-color var(--dur-1) ease;
}

.sk-addr:hover:not(:disabled) {
  color: var(--moss);
  border-color: var(--moss);
}

.sk-addr:disabled {
  opacity: 0.7;
}

.sk-run__meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.sk-meta {
  color: var(--ink-soft);
  font-size: var(--text-sm);
}

.sk-run__actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.sk-logs {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  border: 1px solid var(--line);
  background: var(--paper-2);
}

.sk-logs__bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: 6px 8px;
  border-bottom: 1px solid var(--line);
  color: var(--muted);
  font-size: var(--text-xs);
}

.sk-logs__body {
  margin: 0;
  padding: 8px;
  max-height: 180px;
  overflow: auto;
  color: var(--ink-soft);
  font-size: var(--text-xs);
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
}

.sk-form {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.sk-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.sk-field__label {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 600;
}

.sk-port {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.sk-seg--on {
  border-color: var(--moss) !important;
  background: var(--moss-soft) !important;
  color: var(--moss) !important;
}

.sk-manual-port {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.sk-manual-port .input {
  width: 140px;
  flex: none;
}

.sk-detected {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  padding: 6px 8px;
  border: 1px dashed var(--line-strong);
  background: var(--panel-2);
}

.sk-node-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.sk-node-row :deep(.select) {
  flex: 1;
  min-width: 0;
  max-width: 420px;
}

.sk-public {
  display: flex;
  align-items: flex-start;
  gap: var(--space-4);
  padding: 10px 12px;
  border: 1px solid var(--line);
  background: rgba(var(--glass-rgb), 0.28);
}

.sk-public__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.sk-state {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  margin: 0;
  padding: 12px 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
  color: var(--ink-soft);
  font-size: var(--text-base);
}

.sk-pulse {
  width: 8px;
  height: 8px;
  background: var(--moss);
  animation: sk-pulse 1.2s ease-in-out infinite;
}

@keyframes sk-pulse {
  0%,
  100% {
    opacity: 0.35;
  }
  50% {
    opacity: 1;
  }
}

.sk-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-4);
}

.sk-tunnels {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin-top: 4px;
  padding-top: 12px;
  border-top: 1px solid var(--line);
}

.sk-tunnels__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.sk-tunnels__tools {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex: 1;
  justify-content: flex-end;
  min-width: 0;
}

.sk-tunnels__tools .input {
  width: 220px;
  max-width: 100%;
  height: 30px;
  flex: 0 1 220px;
}

.sk-tunnels__batch {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  padding: 6px 8px;
  border: 1px solid var(--line);
  background: var(--panel-2);
}

.sk-tunnels__batch .sk-hint {
  margin-right: auto;
}

.sk-tunnel-groups {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  max-height: 260px;
  overflow-y: auto;
}

.sk-tunnel-group {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.sk-tunnel-group__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: 2px 2px 0;
  color: var(--muted);
  font-size: var(--text-xs);
  font-weight: 600;
}

.sk-tunnel-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.sk-check {
  display: grid;
  place-items: center;
  flex: none;
  width: 18px;
  height: 18px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--moss);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.12);
}

.sk-check--on {
  border-color: var(--moss);
  background: var(--moss-soft);
}

.sk-check--off,
.sk-check:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.sk-tunnel {
  flex-wrap: wrap;
}

.sk-tunnel__actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-left: auto;
}

.sk-edit {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.sk-edit__meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  background: var(--panel-2);
}

.sk-edit__meta strong {
  color: var(--walnut-deep);
}

.sk-tunnel {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: 7px 9px;
  border: 1px solid var(--line);
  background: var(--panel-2);
}

.sk-tunnel__main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  flex: 1;
  min-width: 0;
}

.sk-tunnel__main strong {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  color: var(--walnut-deep);
  font-size: var(--text-sm);
}

.sk-tunnel__main .sk-hint {
  word-break: break-word;
}

.sk-join {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 14px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.28);
}

.sk-join__text {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.sk-credit {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  color: var(--muted);
  font-size: var(--text-xs);
}
</style>
