<script setup lang="ts">
import type { HomeWidgetSize } from "../../homeWidgets";
import NewsPanel from "../NewsPanel.vue";

defineProps<{ size?: HomeWidgetSize }>();
</script>

<template>
  <NewsPanel />
</template>
