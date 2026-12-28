<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { api, type PlayStats } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { selectedVersion, selectVersion, store } from "../../store";
import { kindLabel } from "../../utils";
import AppIcon from "../AppIcon.vue";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "tall" });

const stats = ref<PlayStats | null>(null);
const switching = ref("");

async function loadStats() {
  try {
    stats.value = await api.playStats();
  } catch {
    stats.value = null;
  }
}

onMounted(() => void loadStats());
watch(
  () => store.gameRunning,
  (running) => {
    if (!running) void loadStats();
  }
);
watch(() => store.installed.length, () => void loadStats());

function displayName(id: string) {
  const name = store.metas[id]?.display_name;
  return name && name.trim() ? name : id;
}

function lastPlayedLabel(id: string) {
  const ts = stats.value?.versions[id]?.last_played;
  if (!ts) return "未游玩";
  const date = new Date(ts * 1000);
  const mm = String(date.getMonth() + 1).padStart(2, "0");
  const dd = String(date.getDate()).padStart(2, "0");
  const hh = String(date.getHours()).padStart(2, "0");
  const mi = String(date.getMinutes()).padStart(2, "0");
  return `最近 ${mm}-${dd} ${hh}:${mi}`;
}

const versions = computed(() => {
  const limit = props.size === "square" ? 1 : 4;
  const base = store.installed.filter((item) => !item.dependency);
  const list = base.length ? base : store.installed;
  return [...list]
    .sort((a, b) => {
      const pa = stats.value?.versions[a.id]?.last_played ?? 0;
      const pb = stats.value?.versions[b.id]?.last_played ?? 0;
      if (pa !== pb) return pb - pa;
      return b.last_modified - a.last_modified;
    })
    .slice(0, limit);
});

async function choose(id: string) {
  if (switching.value || selectedVersion.value?.id === id) return;
  switching.value = id;
  try {
    await selectVersion(id);
  } finally {
    switching.value = "";
  }
}
</script>

<template>
  <WidgetCard title="最近实例" :size="size">
    <div v-if="versions.length" class="inst">
      <button
        v-for="version in versions"
        :key="version.id"
        type="button"
        class="inst__item"
        :class="{ 'inst__item--active': version.id === selectedVersion?.id }"
        :disabled="!!switching"
        @click="choose(version.id)"
      >
        <span class="inst__text">
          <strong>{{ displayName(version.id) }}</strong>
          <span>{{ kindLabel(version.kind) }} · {{ version.game_version }} · {{ lastPlayedLabel(version.id) }}</span>
        </span>
        <AppIcon
          v-if="version.id === selectedVersion?.id"
          name="check"
          :size="14"
          class="inst__check"
        />
      </button>
    </div>
    <div v-else class="inst__empty">还没有安装版本，可在版本页安装后这里会显示最近实例</div>
  </WidgetCard>
</template>

<style scoped>
.inst {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.inst__item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.42));
  text-align: left;
  cursor: pointer;
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease;
}

.inst__item:hover:not(:disabled) {
  border-color: var(--line-strong);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.62));
}

.inst__item--active {
  border-color: color-mix(in srgb, var(--moss) 36%, var(--line));
}

.inst__item:disabled {
  opacity: 0.6;
  cursor: default;
}

.inst__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.inst__text strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.inst__text span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: var(--text-xs);
}

.inst__check {
  flex-shrink: 0;
  color: var(--moss-bright);
}

.inst__empty {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.5;
}
</style>
