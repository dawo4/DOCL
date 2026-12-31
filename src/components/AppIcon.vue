<script setup lang="ts">
import { computed } from "vue";
import { ICONS, type IconName } from "../icons";

const props = withDefaults(
  defineProps<{ name: IconName; size?: number; stroke?: number }>(),
  { size: 18, stroke: 1.6 }
);

const paths = computed(() => ICONS[props.name] ?? []);
</script>

<template>
  <svg
    class="icon"
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    fill="none"
    :stroke-width="stroke"
    stroke="currentColor"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    focusable="false"
  >
    <path v-for="(d, index) in paths" :key="index" :d="d" />
  </svg>
</template>

<style scoped>
.icon {
  display: block;
  flex-shrink: 0;
  overflow: visible;
}
</style>
