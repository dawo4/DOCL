<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { api, type TcStatus } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { launchServer, notify, rememberServer, selectedAccount } from "../../store";
import { skipWhenHidden } from "../../utils";
import WoodButton from "../WoodButton.vue";
import WoodInput from "../WoodInput.vue";
import WidgetCard from "./WidgetCard.vue";

withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "large" });

const status = ref<TcStatus | null>(null);
const starting = ref(false);
const busy = ref(false);
const localError = ref("");
const playerName = ref(selectedAccount.value?.name ?? "");
const roomInput = ref("");
let timer: number | undefined;
let polling = false;
let refreshSeq = 0;
/// 连续读取失败次数：瞬时抖动不把房间操作区切成错误页
let failures = 0;

/// 扫描局域网世界的倒计时，超过上限自动重置，避免界面无限等待
const SCAN_TIMEOUT = 45;
const scanSeconds = ref(0);
let scanTimer: number | undefined;

const running = computed(() => !!status.value?.running);
const stateName = computed(() => status.value?.state?.state ?? "");
const room = computed(() => status.value?.state?.room ?? "");
const url = computed(() => status.value?.state?.url ?? "");
const profiles = computed(() => status.value?.state?.profiles ?? []);
const errorText = computed(() => status.value?.error || "");

const membersText = computed(() => {
  const names = profiles.value.slice(0, 4).map((item) => item.name || "未知玩家");
  if (profiles.value.length > names.length) names.push(`等 ${profiles.value.length} 人`);
  return names.join("、");
});

const difficultyText = computed(() => {
  switch (status.value?.state?.difficulty) {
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

const exceptionText = computed(() => {
  switch (status.value?.state?.type ?? 0) {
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

/// 断线重试用的房间码：异常状态里可能还留着，输入框兜底
const retryRoom = computed(() => (room.value || roomInput.value).trim());

const headline = computed(() => {
  if (starting.value) return "正在准备陶瓦联机…";
  if (errorText.value) return "陶瓦联机状态异常";
  if (!running.value) return "陶瓦联机未启动";
  switch (stateName.value) {
    case "waiting":
      return "陶瓦联机已就绪";
    case "host-scanning":
      return "正在扫描局域网世界";
    case "host-starting":
      return "正在创建房间…";
    case "host-ok":
      return "房间已创建";
    case "guest-connecting":
      return "正在连接房主…";
    case "guest-starting":
      return "正在建立直连通道…";
    case "guest-ok":
      return "已加入房间";
    case "exception":
      return "连接异常";
    default:
      return "陶瓦联机已启动";
  }
});

const detail = computed(() => {
  if (starting.value) return "首次使用会下载约 10 MB 组件，请稍候";
  if (errorText.value) return errorText.value;
  if (!running.value) return "创建房间或输入邀请码，和朋友快速联机";
  switch (stateName.value) {
    case "waiting":
      return "创建房间或输入邀请码加入朋友";
    case "host-scanning":
      return "请在游戏里进入存档，按 Esc 点「对局域网开放」";
    case "host-starting":
      return "正在向陶瓦节点申请房间";
    case "host-ok":
      return "把房间码发给朋友即可加入";
    case "guest-connecting":
    case "guest-starting":
      return difficultyText.value;
    case "guest-ok":
      return "可以直接启动游戏加入房间";
    case "exception":
      return exceptionText.value;
    default:
      return "正在读取房间状态…";
  }
});

const dotClass = computed(() => {
  if (errorText.value || stateName.value === "exception") return "tc__dot--err";
  if (stateName.value === "host-ok" || stateName.value === "guest-ok") return "tc__dot--on";
  if (running.value || starting.value) return "tc__dot--busy";
  return "";
});

watch(selectedAccount, (account) => {
  if (!playerName.value.trim() && account?.name) playerName.value = account.name;
});

function stopScanClock() {
  if (scanTimer) {
    window.clearInterval(scanTimer);
    scanTimer = undefined;
  }
  scanSeconds.value = 0;
}

function startScanClock() {
  if (scanTimer) return;
  scanSeconds.value = 0;
  scanTimer = window.setInterval(() => {
    scanSeconds.value += 1;
    if (scanSeconds.value >= SCAN_TIMEOUT) void cancelScan(true);
  }, 1000);
}

watch(stateName, (state) => {
  if (state === "host-scanning") startScanClock();
  else stopScanClock();
});

async function refresh(force = false) {
  if (starting.value || busy.value) return;
  if (polling && !force) return;
  const seq = ++refreshSeq;
  polling = true;
  try {
    const next = await api.terracottaStatus();
    if (seq !== refreshSeq || starting.value || busy.value) return;
    if (next.error) {
      failures += 1;
      // 仿照联机页：连续 3 次失败才应用错误状态，避免单次状态读取抖动把房间码/成员操作区清掉
      if (failures >= 3) status.value = next;
      return;
    }
    failures = 0;
    status.value = next;
  } catch {
    failures += 1;
    if (failures >= 3 && status.value) {
      status.value = { ...status.value, error: "无法读取陶瓦联机状态" };
    }
  } finally {
    if (seq === refreshSeq) polling = false;
  }
}

onMounted(() => {
  void refresh();
  timer = window.setInterval(skipWhenHidden(() => void refresh()), 2500);
});

onBeforeUnmount(() => {
  if (timer) window.clearInterval(timer);
  stopScanClock();
});

async function startTc() {
  if (starting.value) return;
  refreshSeq += 1;
  polling = false;
  starting.value = true;
  failures = 0;
  localError.value = "";
  try {
    status.value = await api.terracottaPrepare();
  } catch (err) {
    localError.value = `启动陶瓦联机失败：${String(err)}`;
    notify(localError.value, "err");
  } finally {
    starting.value = false;
  }
}

async function hostTc() {
  if (busy.value) return;
  if (!running.value) {
    await startTc();
    if (!running.value) return;
  }
  busy.value = true;
  localError.value = "";
  try {
    await api.terracottaHost(null, playerName.value.trim() || null);
  } catch (err) {
    notify(`创建房间失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
  await refresh(true);
}

async function joinTc() {
  if (busy.value) return;
  const code = roomInput.value.trim();
  if (!code) {
    notify("请输入房间邀请码", "err");
    return;
  }
  if (!running.value) {
    await startTc();
    if (!running.value) return;
  }
  busy.value = true;
  localError.value = "";
  try {
    await api.terracottaJoin(code, playerName.value.trim() || null);
  } catch (err) {
    notify(`加入房间失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
  await refresh(true);
}

async function leaveTc() {
  if (busy.value) return;
  busy.value = true;
  localError.value = "";
  try {
    await api.terracottaReset();
    roomInput.value = "";
  } catch (err) {
    notify(`退出房间失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
  await refresh(true);
}

async function cancelScan(timedOut: boolean) {
  stopScanClock();
  // 用户正在手动停止 / 关闭房间时，超时回调不要抢着覆盖状态
  if (busy.value) return;
  await leaveTc();
  if (timedOut) {
    localError.value =
      "超过 45 秒没有发现局域网世界。请先在游戏里进入存档，按 Esc 点「对局域网开放」，再重新创建房间。";
  }
}

async function retryTc() {
  if (busy.value) return;
  const code = retryRoom.value;
  if (!code) {
    notify("没有可用的房间邀请码，请重新输入后加入", "err");
    return;
  }
  busy.value = true;
  localError.value = "";
  try {
    await api.terracottaReset().catch(() => {});
    roomInput.value = code;
    await api.terracottaJoin(code, playerName.value.trim() || null);
  } catch (err) {
    notify(`重新加入失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
  await refresh(true);
}

async function copy(text: string, label: string) {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    notify(`${label}已复制`);
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

async function joinGame() {
  if (!url.value || busy.value) return;
  busy.value = true;
  try {
    await rememberServer(url.value);
    await launchServer(url.value);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <WidgetCard title="陶瓦联机" :size="size">
    <div class="tc" :class="`tc--${size}`">
      <div class="tc__state">
        <span class="tc__dot" :class="dotClass" />
        <div class="tc__text">
          <strong>{{ headline }}</strong>
          <span>{{ detail }}</span>
        </div>
      </div>

      <template v-if="starting">
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" disabled>正在准备组件…</WoodButton>
        </div>
      </template>

      <template v-else-if="errorText">
        <div class="tc__alert">{{ errorText }}</div>
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" :disabled="busy" @click="startTc">重试</WoodButton>
          <WoodButton v-if="running" variant="ghost" size="sm" :disabled="busy" @click="leaveTc">
            重置
          </WoodButton>
        </div>
      </template>

      <template v-else-if="!running">
        <div v-if="localError" class="tc__alert">{{ localError }}</div>
        <div class="tc__actions">
          <WoodButton variant="primary" size="sm" @click="startTc">
            {{ localError ? "重试启动" : "启动陶瓦联机" }}
          </WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === '' || stateName === 'waiting'">
        <div v-if="localError" class="tc__alert">{{ localError }}</div>
        <div class="tc__form">
          <WoodInput v-model="playerName" placeholder="玩家显示名（可选）" />
          <WoodInput
            v-model="roomInput"
            mono
            placeholder="房间邀请码（加入时填写）"
            @keyup.enter="joinTc"
          />
        </div>
        <div class="tc__actions">
          <WoodButton variant="primary" size="sm" :disabled="busy" @click="hostTc">
            {{ busy ? "处理中…" : "创建房间" }}
          </WoodButton>
          <WoodButton variant="soft" size="sm" :disabled="busy" @click="joinTc">加入房间</WoodButton>
        </div>
        <p class="tc__hint">创建房间前，请先在游戏里进入存档并点「对局域网开放」；加入房间只需邀请码。</p>
      </template>

      <template v-else-if="stateName === 'host-scanning'">
        <div class="tc__scan">
          <span class="tc__scan-num mono">{{ SCAN_TIMEOUT - scanSeconds }}</span>
          <span>正在扫描局域网世界，请先在游戏里进入存档并「对局域网开放」</span>
        </div>
        <div class="tc__actions">
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="cancelScan(false)">
            停止扫描
          </WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === 'host-starting'">
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" disabled>正在创建房间…</WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === 'host-ok'">
        <div v-if="room" class="tc__value-row">
          <span class="tc__label">房间码</span>
          <button class="tc__value mono" title="点击复制邀请码" @click="copy(room, '邀请码')">
            {{ room }}
          </button>
        </div>
        <div v-if="profiles.length" class="tc__members">共 {{ profiles.length }} 人：{{ membersText }}</div>
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" :disabled="busy" @click="copy(room, '邀请码')">
            复制邀请码
          </WoodButton>
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="leaveTc">关闭房间</WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === 'guest-connecting' || stateName === 'guest-starting'">
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" disabled>
            {{ stateName === "guest-connecting" ? "正在连接房主…" : difficultyText }}
          </WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === 'guest-ok'">
        <div v-if="url" class="tc__value-row">
          <span class="tc__label">直连地址</span>
          <button class="tc__value mono" title="点击复制直连地址" @click="copy(url, '直连地址')">
            {{ url }}
          </button>
        </div>
        <div v-if="profiles.length" class="tc__members">共 {{ profiles.length }} 人：{{ membersText }}</div>
        <div class="tc__actions">
          <WoodButton variant="primary" size="sm" :disabled="busy" @click="joinGame">
            启动游戏加入
          </WoodButton>
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="copy(url, '直连地址')">
            复制地址
          </WoodButton>
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="leaveTc">离开房间</WoodButton>
        </div>
      </template>

      <template v-else-if="stateName === 'exception'">
        <div class="tc__actions">
          <WoodButton variant="primary" size="sm" :disabled="busy || !retryRoom" @click="retryTc">
            重新加入
          </WoodButton>
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="leaveTc">关闭</WoodButton>
        </div>
      </template>

      <template v-else>
        <div class="tc__actions">
          <WoodButton variant="soft" size="sm" :disabled="busy" @click="leaveTc">重置联机</WoodButton>
        </div>
      </template>
    </div>
  </WidgetCard>
</template>

<style scoped>
.tc {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.tc__state {
  display: flex;
  align-items: flex-start;
  gap: 9px;
}

.tc__dot {
  width: 8px;
  height: 8px;
  margin-top: 5px;
  flex-shrink: 0;
  border-radius: 50%;
  background: var(--muted);
}

.tc__dot--on {
  background: var(--moss-bright);
  box-shadow: 0 0 8px rgba(var(--accent-rgb), 0.55);
}

.tc__dot--busy {
  background: var(--amber);
  box-shadow: 0 0 8px rgba(201, 162, 106, 0.6);
}

.tc__dot--err {
  background: var(--danger);
}

.tc__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.tc__text strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.tc__text span {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
}

.tc__value-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.45));
}

.tc__label {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.tc__value {
  min-width: 0;
  padding: 0;
  border: none;
  background: transparent;
  color: var(--moss);
  font-size: var(--text-xs);
  text-align: left;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  cursor: pointer;
}

.tc__value:hover {
  color: var(--walnut-deep);
  text-decoration: underline;
}

.tc__members {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
}

.tc__form {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.tc__form :deep(.input) {
  height: 32px;
  padding: 0 10px;
  font-size: var(--text-xs);
}

.tc__alert {
  padding: 7px 9px;
  border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.45));
  color: var(--danger);
  font-size: var(--text-xs);
  line-height: 1.45;
  word-break: break-word;
}

.tc__scan {
  display: flex;
  align-items: center;
  gap: 9px;
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
}

.tc__scan-num {
  flex-shrink: 0;
  min-width: 30px;
  color: var(--moss);
  font-size: var(--text-lg, 18px);
  text-align: center;
}

.tc__hint {
  margin: 0;
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
}

.tc__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.tc--square .tc__text span,
.tc--wide .tc__text span {
  display: none;
}

.tc--square .tc__value-row {
  padding: 5px 8px;
}
</style>
