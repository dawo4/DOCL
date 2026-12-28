<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { api, type PlayStats } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { store } from "../../store";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "square" });
const stats = ref<PlayStats | null>(null);
const loading = ref(true);

async function load() {
  loading.value = true;
  try {
    stats.value = await api.playStats();
  } catch {
    stats.value = null;
  } finally {
    loading.value = false;
  }
}

onMounted(() => void load());
watch(
  () => store.gameRunning,
  (running) => {
    if (!running) void load();
  }
);

const rows = computed(() => {
  const versions = stats.value?.versions ?? {};
  return Object.entries(versions)
    .filter(([, item]) => item.total_seconds > 0)
    .sort((a, b) => b[1].total_seconds - a[1].total_seconds)
    .slice(0, 3)
    .map(([id, item]) => ({ id, seconds: item.total_seconds, launches: item.launches }));
});

const visibleRows = computed(() => (props.size === "square" ? [] : rows.value.slice(0, 2)));

const totalSeconds = computed(() =>
  Object.values(stats.value?.versions ?? {}).reduce((sum, item) => sum + item.total_seconds, 0)
);

const totalLaunches = computed(() =>
  Object.values(stats.value?.versions ?? {}).reduce((sum, item) => sum + item.launches, 0)
);

function duration(seconds: number) {
  const value = Math.max(0, Math.round(seconds));
  if (value < 60) return `${value} 秒`;
  const minutes = Math.floor(value / 60);
  if (minutes < 60) return `${minutes} 分钟`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest ? `${hours} 小时 ${rest} 分` : `${hours} 小时`;
}
</script>

<template>
  <WidgetCard title="游玩统计" :size="size">
    <div v-if="loading && !stats" class="pt__empty">正在读取游玩记录…</div>
    <div v-else-if="totalSeconds > 0" class="pt">
      <div class="pt__total">
        <strong>{{ duration(totalSeconds) }}</strong>
        <span>累计游玩 · {{ totalLaunches }} 次启动</span>
      </div>
      <div v-if="visibleRows.length" class="pt__list">
        <div v-for="row in visibleRows" :key="row.id" class="pt__row">
          <span class="pt__name">{{ row.id }}</span>
          <span class="pt__time mono">{{ duration(row.seconds) }}</span>
        </div>
      </div>
    </div>
    <div v-else class="pt__empty">还没有游玩记录，启动一次游戏后这里会显示时长</div>
  </WidgetCard>
</template>

<style scoped>
.pt {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.pt__total {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
}

.pt__total strong {
  color: var(--walnut-deep);
  font-size: var(--text-lg);
}

.pt__total span {
  color: var(--muted);
  font-size: var(--text-xs);
}

.pt__list {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.pt__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.42));
}

.pt__name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink-soft);
  font-size: var(--text-xs);
}

.pt__time {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.pt__empty {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.5;
}
</style>
