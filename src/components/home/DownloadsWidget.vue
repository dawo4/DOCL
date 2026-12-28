<script setup lang="ts">
import { computed } from "vue";
import type { HomeWidgetSize } from "../../homeWidgets";
import { pauseJob, resumeJob, store, type DownloadJob } from "../../store";
import { formatBytes, formatSpeed } from "../../utils";
import WoodButton from "../WoodButton.vue";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "tall" });
const maxJobs = computed(() => (props.size === "square" ? 1 : props.size === "wide" ? 1 : 3));

const statusText: Record<DownloadJob["status"], string> = {
  queued: "排队中",
  running: "下载中",
  paused: "已暂停",
  done: "已完成",
  partial: "部分完成",
  failed: "失败",
  cancelled: "已取消",
};

function isSettled(job: DownloadJob) {
  return (
    job.status === "done" ||
    job.status === "partial" ||
    job.status === "failed" ||
    job.status === "cancelled"
  );
}

const activeJobs = computed(() =>
  [...store.jobs]
    .filter((job) => !isSettled(job))
    .sort((a, b) => a.createdAt - b.createdAt)
);

const recentJob = computed(() => {
  const settled = store.jobs.filter(isSettled);
  return settled.sort((a, b) => (b.finishedAt ?? b.createdAt) - (a.finishedAt ?? a.createdAt))[0] ?? null;
});

function percentOf(job: DownloadJob) {
  if (job.status === "done") return 100;
  const p = job.progress;
  if (!p) return 0;
  if (p.overall > 0) return Math.min(100, p.overall);
  if (p.bytes_total > 0) return Math.min(100, (p.bytes_done / p.bytes_total) * 100);
  if (p.files_total > 0) return Math.min(100, (p.files_done / p.files_total) * 100);
  return job.status === "partial" ? 100 : 0;
}

function speedOf(job: DownloadJob) {
  if (job.status !== "running" || !job.progress || job.progress.paused) return "";
  if (job.progress.bytes_per_sec > 0) return `${formatBytes(job.progress.bytes_per_sec)}/s`;
  return formatSpeed(job.progress.bytes_done, job.progress.elapsed_ms);
}

function toggle(job: DownloadJob) {
  if (job.status === "paused") void resumeJob(job.id);
  else if (job.status === "running") void pauseJob(job.id);
}
</script>

<template>
  <WidgetCard title="下载任务" :size="size">
    <div v-if="activeJobs.length" class="dl" :class="`dl--${size}`">
      <div v-for="job in activeJobs.slice(0, maxJobs)" :key="job.id" class="dl__item">
        <div class="dl__row">
          <strong class="dl__title">{{ job.title }}</strong>
          <span class="dl__status">{{ statusText[job.status] }}</span>
        </div>
        <div class="dl__bar">
          <i :style="{ width: `${percentOf(job)}%` }" />
        </div>
        <div class="dl__row dl__row--sub">
          <span class="dl__stage">{{ job.stage || "准备中…" }}</span>
          <span>{{ speedOf(job) }} {{ Math.round(percentOf(job)) }}%</span>
        </div>
        <div v-if="job.status === 'running' || job.status === 'paused'" class="dl__actions">
          <WoodButton variant="ghost" size="sm" @click="toggle(job)">
            {{ job.status === "paused" ? "继续" : "暂停" }}
          </WoodButton>
        </div>
      </div>
      <span v-if="activeJobs.length > maxJobs" class="dl__more">
        还有 {{ activeJobs.length - maxJobs }} 个进行中的任务
      </span>
    </div>

    <div v-else class="dl__empty">
      <span>当前没有进行中的下载任务</span>
      <span v-if="recentJob" class="dl__recent">
        最近：{{ recentJob.title }} · {{ statusText[recentJob.status] }}
      </span>
    </div>
  </WidgetCard>
</template>

<style scoped>
.dl {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.dl__item {
  display: flex;
  flex-direction: column;
  gap: 5px;
  padding: 9px 10px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.4));
}

.dl__row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
}

.dl__title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.dl__status {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.dl__row--sub {
  color: var(--muted);
  font-size: var(--text-xs);
}

.dl__stage {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dl__bar {
  height: 5px;
  overflow: hidden;
  border-radius: 2px;
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.35));
}

.dl__bar i {
  display: block;
  height: 100%;
  border-radius: 2px;
  background: var(--moss-bright);
  transition: width var(--dur-2) ease;
}

.dl__actions {
  display: flex;
  justify-content: flex-end;
}

.dl__more,
.dl__empty {
  color: var(--muted);
  font-size: var(--text-xs);
}

.dl__empty {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 4px 0;
}

.dl__recent {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dl--square .dl__row--sub {
  display: none;
}
</style>
