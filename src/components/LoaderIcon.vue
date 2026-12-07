<script setup lang="ts">
import { computed } from "vue";
import minecraftImg from "../assets/icons/loaders/minecraft.png";
import forgeImg from "../assets/icons/loaders/forge.png";
import neoforgeImg from "../assets/icons/loaders/neoforge.png";
import optifineImg from "../assets/icons/loaders/optifine.png";
import fabricImg from "../assets/icons/loaders/fabric.png";
import quiltImg from "../assets/icons/loaders/quilt.png";
import cleanroomImg from "../assets/icons/loaders/cleanroom.png";
import liteloaderImg from "../assets/icons/loaders/liteloader.png";

const props = withDefaults(defineProps<{ loader: string; size?: number }>(), {
  size: 32,
});

/// 官方项目图标：Minecraft 原版草方块贴图 + 各加载器官网/官方仓库的 logo。
/// 来源：fabricmc.net、files.minecraftforge.net、neoforged.net、optifine.net、
/// quiltmc.org、cleanroommc.com、LiteLoader 官方 GitHub 组织头像。
const IMAGES: Record<string, string> = {
  minecraft: minecraftImg,
  forge: forgeImg,
  neoforge: neoforgeImg,
  optifine: optifineImg,
  fabric: fabricImg,
  quilt: quiltImg,
  cleanroom: cleanroomImg,
  liteloader: liteloaderImg,
};

/// 像素类 logo 用最近邻缩放，保持原汁原味的硬边。
const PIXEL_ART = new Set([
  "minecraft",
  "forge",
  "neoforge",
  "optifine",
  "fabric",
  "quilt",
]);

function artKey(raw: string): string {
  const value = raw.trim().toLowerCase();
  if (!value || value === "vanilla" || value === "minecraft" || value === "mc") {
    return "minecraft";
  }
  if (value.includes("neoforge")) return "neoforge";
  if (value.includes("cleanroom")) return "cleanroom";
  if (value.includes("optifine")) return "optifine";
  if (value.includes("liteloader")) return "liteloader";
  if (value.includes("fabric")) return "fabric";
  if (value.includes("quilt")) return "quilt";
  if (value.includes("forge")) return "forge";
  return "";
}

const key = computed(() => artKey(props.loader));
const src = computed(() => IMAGES[key.value]);
const pixel = computed(() => PIXEL_ART.has(key.value));
</script>

<template>
  <img
    v-if="src"
    :src="src"
    :width="size"
    :height="size"
    class="loader-icon"
    :class="{ 'loader-icon--pixel': pixel }"
    alt=""
    draggable="false"
  />
  <svg
    v-else
    :width="size"
    :height="size"
    viewBox="0 0 16 16"
    class="loader-icon"
    shape-rendering="crispEdges"
    aria-hidden="true"
    focusable="false"
  >
    <rect x="1" y="1" width="14" height="14" fill="#6f4224" />
    <rect x="2" y="3" width="12" height="10" fill="#c08a55" />
    <rect x="3" y="4" width="10" height="8" fill="#9c6b43" />
  </svg>
</template>

<style scoped>
.loader-icon {
  display: block;
  flex-shrink: 0;
  object-fit: contain;
}

.loader-icon--pixel {
  image-rendering: pixelated;
}
</style>
