<script setup lang="ts">
import { computed } from "vue";
import releaseImg from "../assets/icons/loaders/minecraft.png";
import snapshotImg from "../assets/icons/versions/snapshot.png";
import aprilImg from "../assets/icons/versions/april.png";
import legacyImg from "../assets/icons/versions/legacy.png";

const props = withDefaults(defineProps<{ kind: string; size?: number }>(), {
  size: 32,
});

/// 版本类型图标：
/// release 草方块、snapshot 命令方块、april 毒马铃薯、legacy 圆石。
const IMAGES: Record<string, string> = {
  release: releaseImg,
  snapshot: snapshotImg,
  april: aprilImg,
  legacy: legacyImg,
};

const src = computed(() => IMAGES[props.kind] ?? releaseImg);
</script>

<template>
  <img
    :src="src"
    :width="size"
    :height="size"
    class="version-icon"
    alt=""
    draggable="false"
  />
</template>

<style scoped>
.version-icon {
  display: block;
  flex-shrink: 0;
  object-fit: contain;
  image-rendering: pixelated;
}
</style>
