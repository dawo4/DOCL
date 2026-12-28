<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from "vue";
import { api } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { refreshJava, selectedVersion, store } from "../../store";
import { skipWhenHidden } from "../../utils";
import WidgetCard from "./WidgetCard.vue";

withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "square" });

let timer: number | undefined;

async function refreshMemory() {
  try {
    store.systemMemory = await api.systemMemory();
  } catch {
    // 读取失败时保留上次数值
  }
}

onMounted(() => {
  void refreshMemory();
  if (!store.javaList.length) void refreshJava().catch(() => {});
  timer = window.setInterval(skipWhenHidden(() => void refreshMemory()), 5000);
});

onBeforeUnmount(() => {
  if (timer) window.clearInterval(timer);
});

function formatMb(mb: number) {
  if (!mb) return "—";
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb)} MB`;
}

const allocLabel = computed(() => {
  if (!store.config) return "—";
  return store.config.memory_auto ? "自动" : formatMb(store.config.memory_mb);
});

const memoryDetail = computed(() => {
  const memory = store.systemMemory;
  if (!memory.total_mb) return "读取中…";
  return `可用 ${formatMb(memory.available_mb)} / ${formatMb(memory.total_mb)}`;
});

const currentJava = computed(() => {
  const path = store.config?.java_path?.trim();
  const major = selectedVersion.value?.java_major;
  return (
    store.javaList.find((item) => path && item.path === path) ??
    store.javaList.find((item) => item.major === major) ??
    store.javaList[0] ??
    null
  );
});

const javaLabel = computed(() => {
  const java = currentJava.value;
  if (!java) return "未检测到";
  const vendor = java.vendor ? ` · ${java.vendor}` : "";
  return `Java ${java.major}${vendor}`;
});

const gameLabel = computed(() => {
  if (store.gameRunning) return "游戏运行中";
  if (store.installingId) return `正在安装 ${store.installingId}`;
  return "空闲";
});
</script>

<template>
  <WidgetCard title="运行环境" :size="size">
    <div class="rt">
      <div class="rt__row">
        <span class="rt__label">内存</span>
        <span class="rt__value">
          <strong>{{ allocLabel }}</strong>
          <em>{{ memoryDetail }}</em>
        </span>
      </div>
      <div class="rt__row">
        <span class="rt__label">Java</span>
        <span class="rt__value">
          <strong>{{ javaLabel }}</strong>
        </span>
      </div>
      <div v-if="size !== 'square'" class="rt__row">
        <span class="rt__label">状态</span>
        <span class="rt__value">
          <strong>{{ gameLabel }}</strong>
        </span>
      </div>
    </div>
  </WidgetCard>
</template>

<style scoped>
.rt {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.rt__row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.42));
}

.rt__label {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.rt__value {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 1px;
  min-width: 0;
  text-align: right;
}

.rt__value strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.rt__value em {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: var(--text-xs);
  font-style: normal;
}
</style>
