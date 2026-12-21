<script setup lang="ts">
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import { pageItems } from "../utils";

const props = defineProps<{
  page: number;
  totalPages: number;
  loading?: boolean;
}>();

const emit = defineEmits<{ (e: "change", page: number): void }>();

const items = computed(() => pageItems(props.page, props.totalPages));

function go(page: number) {
  if (props.loading) return;
  const next = Math.min(Math.max(1, page), Math.max(1, props.totalPages));
  if (next !== props.page) emit("change", next);
}
</script>

<template>
  <nav v-if="totalPages > 1" class="pager" aria-label="分页跳转">
    <button
      class="pager__btn"
      type="button"
      :disabled="loading || page <= 1"
      aria-label="上一页"
      @click="go(page - 1)"
    >
      <AppIcon name="chevron-left" :size="13" />
    </button>
    <template v-for="(item, index) in items" :key="`${item}-${index}`">
      <span v-if="item === '…'" class="pager__ellipsis">…</span>
      <button
        v-else
        class="pager__btn pager__btn--num"
        :class="{ 'pager__btn--on': item === page }"
        type="button"
        :disabled="loading"
        :aria-current="item === page ? 'page' : undefined"
        @click="go(item)"
      >
        {{ item }}
      </button>
    </template>
    <button
      class="pager__btn"
      type="button"
      :disabled="loading || page >= totalPages"
      aria-label="下一页"
      @click="go(page + 1)"
    >
      <AppIcon name="chevron-right" :size="13" />
    </button>
  </nav>
</template>

<style scoped>
.pager {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}

/* 方角纸木按键：与来源分段 / WoodButton 保持一致，不用圆角胶囊 */
.pager__btn {
  display: grid;
  place-items: center;
  min-width: 30px;
  height: 30px;
  padding: 0 8px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  cursor: pointer;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease, transform var(--dur-0) ease,
    box-shadow var(--dur-0) ease;
}

.pager__btn--num {
  min-width: 32px;
}

.pager__btn:hover:not(:disabled) {
  background: var(--hover);
  color: var(--walnut-deep);
  transform: translateY(-1px);
}

.pager__btn:active:not(:disabled) {
  transform: translateY(1px);
  box-shadow: var(--shadow-inset-soft);
}

.pager__btn:disabled {
  opacity: 0.35;
  cursor: default;
}

.pager__btn--on,
.pager__btn--on:hover:not(:disabled),
.pager__btn--on:active:not(:disabled) {
  border-color: var(--moss);
  background: var(--moss-soft);
  color: var(--walnut-deep);
  transform: translateY(1px);
  box-shadow: var(--shadow-inset-soft);
}

.pager__ellipsis {
  min-width: 18px;
  text-align: center;
  color: var(--muted);
  font-size: var(--text-sm);
}
</style>
