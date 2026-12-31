<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { api, type SakuraStatus } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { notify, store } from "../../store";
import { skipWhenHidden } from "../../utils";
import WoodButton from "../WoodButton.vue";
import WidgetCard from "./WidgetCard.vue";

withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "tall" });

const status = ref<SakuraStatus | null>(null);
const busy = ref(false);
const localError = ref("");
let timer: number | undefined;
let polling = false;

const hasToken = computed(() => !!store.config?.sakurafrp_token?.trim());
const running = computed(() => status.value?.running ?? false);
const address = computed(() => status.value?.public_address?.trim() ?? "");
const errorText = computed(() => localError.value || status.value?.error || "");

const headline = computed(() => {
  if (busy.value) return "正在处理樱花联机…";
  if (!hasToken.value) return "未配置樱花联机";
  if (errorText.value && !running.value) return "樱花联机异常";
  if (!running.value) return "樱花联机未启动";
  return status.value?.connected ? "樱花联机运行中" : "正在等待连接…";
});

const detail = computed(() => {
  if (!hasToken.value) return "在 联机 → 樱花联机 填写 SakuraFrp 访问密钥";
  if (!running.value) {
    return errorText.value || "使用默认节点与 25565 自动探测快速开始";
  }
  const parts: string[] = [];
  if (status.value?.node_name) parts.push(`节点 ${status.value.node_name}`);
  if (status.value?.local_port) parts.push(`本地 ${status.value.local_port}`);
  if (status.value?.detected_lan_port) parts.push(`游戏 ${status.value.detected_lan_port}`);
  return parts.join(" · ") || "把公网地址发给朋友即可加入";
});

const dotClass = computed(() => {
  if (errorText.value) return "skw__dot--err";
  if (running.value && status.value?.connected) return "skw__dot--on";
  if (running.value || busy.value) return "skw__dot--busy";
  return "";
});

async function refresh() {
  if (busy.value || polling) return;
  polling = true;
  try {
    const next = await api.sakurafrpStatus();
    status.value = next;
    if (next.running) localError.value = "";
  } catch {
    // 状态轮询失败保留上一次状态
  } finally {
    polling = false;
  }
}

async function start() {
  if (busy.value) return;
  if (!hasToken.value) {
    openPanel();
    return;
  }
  busy.value = true;
  localError.value = "";
  try {
    status.value = await api.sakurafrpStart(null, null, false);
    notify("樱花联机已启动");
  } catch (err) {
    localError.value = String(err);
    notify(`启动樱花联机失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
}

async function stop() {
  if (busy.value) return;
  busy.value = true;
  localError.value = "";
  try {
    status.value = await api.sakurafrpStop();
    notify("已停止樱花联机");
  } catch (err) {
    localError.value = String(err);
    notify(`停止樱花联机失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
}

async function copy() {
  if (!address.value) return;
  try {
    await navigator.clipboard.writeText(address.value);
    notify("地址已复制");
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

function openPanel() {
  store.pendingMultiplayerTab = "sakura";
  store.page = "multiplayer";
}

onMounted(() => {
  void refresh();
  timer = window.setInterval(skipWhenHidden(() => void refresh()), 1500);
});

onBeforeUnmount(() => {
  if (timer) {
    window.clearInterval(timer);
    timer = undefined;
  }
});
</script>

<template>
  <WidgetCard title="樱花联机" :size="size">
    <div class="skw" :class="`skw--${size}`">
      <div class="skw__state">
        <span class="skw__dot" :class="dotClass" />
        <div class="skw__text">
          <strong>{{ headline }}</strong>
          <span>{{ detail }}</span>
        </div>
      </div>

      <template v-if="!hasToken">
        <div class="skw__actions">
          <WoodButton variant="primary" size="sm" @click="openPanel">去配置</WoodButton>
        </div>
      </template>

      <template v-else-if="running">
        <div v-if="address" class="skw__addr-row">
          <span class="skw__label">公网地址</span>
          <button class="skw__addr mono" title="点击复制地址" @click="copy">
            {{ address }}
          </button>
        </div>
        <div v-else class="skw__hint">正在等待 frpc 输出公网地址…</div>
        <div v-if="status?.warning" class="skw__warn">{{ status.warning }}</div>
        <div class="skw__actions">
          <WoodButton variant="primary" size="sm" :disabled="!address || busy" @click="copy">
            复制地址
          </WoodButton>
          <WoodButton variant="ghost" size="sm" :disabled="busy" @click="stop">
            停止联机
          </WoodButton>
          <WoodButton variant="ghost" size="sm" @click="openPanel">打开面板</WoodButton>
        </div>
      </template>

      <template v-else>
        <div v-if="errorText" class="skw__alert">{{ errorText }}</div>
        <div class="skw__actions">
          <WoodButton variant="primary" size="sm" :disabled="busy" @click="start">
            {{ errorText ? "重试" : "开始联机" }}
          </WoodButton>
          <WoodButton variant="ghost" size="sm" @click="openPanel">打开面板</WoodButton>
        </div>
      </template>
    </div>
  </WidgetCard>
</template>

<style scoped>
.skw {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.skw__state {
  display: flex;
  align-items: flex-start;
  gap: 9px;
}

.skw__dot {
  width: 8px;
  height: 8px;
  margin-top: 5px;
  flex-shrink: 0;
  border-radius: 50%;
  background: var(--muted);
}

.skw__dot--on {
  background: var(--moss-bright);
  box-shadow: 0 0 8px rgba(var(--accent-rgb), 0.55);
}

.skw__dot--busy {
  background: var(--amber);
  box-shadow: 0 0 8px rgba(201, 162, 106, 0.6);
}

.skw__dot--err {
  background: var(--danger);
}

.skw__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.skw__text strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.skw__text span {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
  word-break: break-word;
}

.skw__addr-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.45));
}

.skw__label {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.skw__addr {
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

.skw__addr:hover {
  color: var(--walnut-deep);
  text-decoration: underline;
}

.skw__alert,
.skw__warn {
  padding: 7px 9px;
  border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.45));
  color: var(--danger);
  font-size: var(--text-xs);
  line-height: 1.45;
  word-break: break-word;
}

.skw__warn {
  border-color: color-mix(in srgb, var(--amber) 50%, transparent);
  color: var(--walnut-deep);
}

.skw__hint {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.45;
}

.skw__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.skw--square .skw__text span {
  display: none;
}
</style>
