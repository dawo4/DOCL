<script setup lang="ts">
import { computed } from "vue";
import type { HomeWidgetSize } from "../../homeWidgets";
import { openCrashDialog, selectedVersion, store } from "../../store";
import WoodButton from "../WoodButton.vue";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "large" });

const limit = computed(() => (props.size === "large" ? 6 : props.size === "tall" ? 4 : 2));
const lines = computed(() => store.log.slice(-limit.value));
const stderrCount = computed(() => store.log.filter((item) => item.stream === "stderr").length);

function openCrash() {
  openCrashDialog();
}
</script>

<template>
  <WidgetCard title="启动日志" :size="size">
    <template #actions>
      <WoodButton variant="ghost" size="sm" :disabled="!selectedVersion" @click="openCrash">
        崩溃分析
      </WoodButton>
    </template>

    <div v-if="store.log.length" class="lg">
      <div class="lg__meta">
        <span class="lg__dot" :class="{ 'lg__dot--err': stderrCount > 0 }" />
        <span class="lg__status">
          {{ store.gameRunning ? "游戏运行中，日志实时刷新" : "最近一次运行日志" }}
        </span>
        <span class="lg__count mono">
          {{ store.log.length }} 行{{ stderrCount ? ` · ${stderrCount} 条错误` : "" }}
        </span>
      </div>
      <div class="lg__lines mono">
        <div
          v-for="(line, index) in lines"
          :key="index"
          class="lg__line"
          :class="`lg__line--${line.stream}`"
        >
          {{ line.line }}
        </div>
      </div>
    </div>
    <div v-else class="lg__empty">还没有运行日志，启动一次游戏后这里会显示最近输出</div>
  </WidgetCard>
</template>

<style scoped>
.lg {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.lg__meta {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.lg__dot {
  width: 7px;
  height: 7px;
  flex-shrink: 0;
  border-radius: 50%;
  background: var(--moss-bright);
}

.lg__dot--err {
  background: var(--danger);
}

.lg__status {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.lg__count {
  margin-left: auto;
  flex-shrink: 0;
}

.lg__lines {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 7px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.45));
  font-size: var(--text-xs);
  line-height: 1.45;
}

.lg__line {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink-soft);
}

.lg__line--stderr {
  color: var(--danger);
}

.lg__line--system {
  color: var(--muted);
}

.lg__empty {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.5;
}
</style>
