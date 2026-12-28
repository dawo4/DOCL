<script setup lang="ts">
import type { HomeWidgetSize } from "../../homeWidgets";

withDefaults(defineProps<{ title: string; size?: HomeWidgetSize }>(), {
  size: "wide",
});
</script>

<template>
  <section class="widget-card card" :class="`widget-card--${size}`">
    <header class="widget-card__head">
      <span class="section-title">{{ title }}</span>
      <div class="widget-card__actions">
        <slot name="actions" />
      </div>
    </header>
    <div class="widget-card__body">
      <slot />
    </div>
  </section>
</template>

<style scoped>
.widget-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  min-height: 0;
  height: 100%;
  padding: 14px 16px;
  border-width: 1px;
  border-radius: var(--radius);
  overflow: hidden;
}

.widget-card__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-shrink: 0;
}

.widget-card__actions {
  display: flex;
  align-items: center;
  gap: 4px;
}

.widget-card__body {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow-y: auto;
}
</style>
