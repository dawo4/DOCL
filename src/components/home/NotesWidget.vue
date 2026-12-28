<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from "vue";
import type { HomeWidgetSize } from "../../homeWidgets";
import { saveConfig, store } from "../../store";
import WidgetCard from "./WidgetCard.vue";

withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "square" });

const text = ref(store.config?.home_note ?? "");
const status = ref<"idle" | "saving" | "saved">("idle");
let timer: number | undefined;
let lastSaved = store.config?.home_note ?? "";
let inflight: string | null = null;
let saveSeq = 0;

watch(
  () => store.config?.home_note,
  (value) => {
    if (value === undefined || value === lastSaved) return;
    // 本地正在编辑或保存中时，不让 store.config 的回写覆盖输入框
    if (timer !== undefined || inflight !== null) return;
    lastSaved = value;
    if (value !== text.value) text.value = value;
  }
);

async function flush() {
  if (timer) {
    window.clearTimeout(timer);
    timer = undefined;
  }
  if (text.value === lastSaved && inflight === null) {
    saveSeq += 1;
    status.value = "saved";
    return;
  }
  const value = text.value;
  const seq = ++saveSeq;
  inflight = value;
  status.value = "saving";
  const ok = await saveConfig({ home_note: value }, false);
  if (seq !== saveSeq) return;
  inflight = null;
  // 只有落盘成功才推进 lastSaved；失败时保持待保存状态，下次失焦会重试
  if (ok && store.config?.home_note === value) {
    lastSaved = value;
    status.value = text.value === value ? "saved" : "saving";
  } else {
    status.value = "idle";
  }
}

function scheduleSave() {
  status.value = "saving";
  if (timer) window.clearTimeout(timer);
  timer = window.setTimeout(() => void flush(), 600);
}

onBeforeUnmount(() => {
  if (timer) void flush();
});
</script>

<template>
  <WidgetCard title="便签" :size="size">
    <template #actions>
      <span class="note__status">{{ status === "saving" ? "保存中…" : status === "saved" ? "已保存" : "" }}</span>
    </template>
    <textarea
      v-model="text"
      class="note__input"
      rows="4"
      placeholder="记下临时想法、待办或提醒…"
      @input="scheduleSave"
      @blur="flush"
    />
  </WidgetCard>
</template>

<style scoped>
.note__status {
  color: var(--muted);
  font-size: var(--text-xs);
}

.note__input {
  box-sizing: border-box;
  flex: 1;
  width: 100%;
  min-height: 64px;
  padding: 9px 10px;
  resize: none;
  border: 1px solid color-mix(in srgb, var(--line) 70%, rgba(var(--glass-rgb), 0.45));
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.55));
  color: var(--ink);
  font-family: inherit;
  font-size: var(--text-base);
  line-height: 1.55;
  outline: none;
  transition:
    border-color var(--dur-1) ease,
    background var(--dur-1) ease;
}

.note__input::placeholder {
  color: var(--muted);
}

.note__input:focus {
  border-color: var(--line-strong);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.7));
}
</style>
