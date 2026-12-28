<script setup lang="ts">
import { computed, onMounted } from "vue";
import type { Favorite } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { refreshFavorites, store } from "../../store";
import WoodButton from "../WoodButton.vue";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "tall" });

const KIND_LABELS: Record<string, string> = {
  mods: "Mod",
  resourcepacks: "资源包",
  shaders: "光影包",
  modpacks: "整合包",
  datapacks: "数据包",
  worlds: "地图",
};

const limit = computed(() => (props.size === "square" ? 1 : 4));

const favorites = computed(() =>
  [...store.favorites].sort((a, b) => b.added_at - a.added_at).slice(0, limit.value)
);

onMounted(() => void refreshFavorites());

function openFavorite(favorite: Favorite) {
  store.pendingFavorite = favorite;
  store.pendingDownloadCategory = "";
  store.page = "download";
}

function openFavorites() {
  store.pendingFavorite = null;
  store.pendingDownloadCategory = "favorites";
  store.page = "download";
}
</script>

<template>
  <WidgetCard title="收藏夹" :size="size">
    <template #actions>
      <WoodButton variant="ghost" size="sm" @click="openFavorites">全部收藏</WoodButton>
    </template>

    <div v-if="favorites.length" class="fav">
      <button
        v-for="favorite in favorites"
        :key="`${favorite.source}-${favorite.id}`"
        type="button"
        class="fav__item"
        :title="favorite.summary || favorite.name"
        @click="openFavorite(favorite)"
      >
        <img v-if="favorite.logo_url" class="fav__logo" :src="favorite.logo_url" alt="" loading="lazy" />
        <span v-else class="fav__logo fav__logo--empty">{{ favorite.name.slice(0, 1) }}</span>
        <span class="fav__text">
          <strong>{{ favorite.name }}</strong>
          <span>{{ KIND_LABELS[favorite.kind] ?? favorite.kind }}{{ favorite.author ? ` · ${favorite.author}` : "" }}</span>
        </span>
      </button>
    </div>
    <div v-else class="fav__empty">还没有收藏，在资源页点星标就会出现在这里</div>
  </WidgetCard>
</template>

<style scoped>
.fav {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.fav__item {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 7px 8px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.42));
  text-align: left;
  cursor: pointer;
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease;
}

.fav__item:hover {
  border-color: var(--line-strong);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.62));
}

.fav__logo {
  width: 28px;
  height: 28px;
  flex-shrink: 0;
  border-radius: var(--radius-sm);
  object-fit: cover;
}

.fav__logo--empty {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.55));
  color: var(--walnut-deep);
  font-size: var(--text-base);
  font-weight: 700;
}

.fav__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.fav__text strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.fav__text span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: var(--text-xs);
}

.fav__empty {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.5;
}
</style>
