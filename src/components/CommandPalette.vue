<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { openInstance, store } from "../store";
import AppIcon from "./AppIcon.vue";
import type { IconName } from "../icons";
import WoodModal from "./WoodModal.vue";

const emit = defineEmits<{ (e: "close"): void }>();

interface Item {
  key: string;
  label: string;
  hint: string;
  icon: IconName;
  run: () => void;
}

const query = ref("");
const active = ref(0);
const inputEl = ref<HTMLInputElement | null>(null);

const pageItems: Item[] = [
  { key: "page:home", label: "首页", hint: "概览与快速启动", icon: "home", run: () => (store.page = "home") },
  { key: "page:versions", label: "版本管理", hint: "已安装版本与实例", icon: "cube", run: () => (store.page = "versions") },
  { key: "page:download", label: "下载", hint: "资源站与链接下载", icon: "download", run: () => (store.page = "download") },
  { key: "page:multiplayer", label: "联机", hint: "局域网、房间与本地开服", icon: "globe", run: () => (store.page = "multiplayer") },
  { key: "page:accounts", label: "账号", hint: "登录与账号管理", icon: "user", run: () => (store.page = "accounts") },
  { key: "page:skins", label: "皮肤", hint: "皮肤与披风", icon: "image", run: () => (store.page = "skins") },
  { key: "page:settings", label: "设置", hint: "启动器设置", icon: "settings", run: () => (store.page = "settings") },
];

const items = computed<Item[]>(() => {
  const list: Item[] = [...pageItems];
  for (const item of store.installed) {
    const meta = store.metas[item.id];
    const name = meta?.display_name?.trim() || item.id;
    list.push({
      key: `instance:${item.id}`,
      label: name,
      hint: `实例 · ${item.id}`,
      icon: "package",
      run: () => openInstance(item.id),
    });
  }
  const keyword = query.value.trim().toLowerCase();
  if (!keyword) return list.slice(0, 24);
  return list
    .filter(
      (item) =>
        item.label.toLowerCase().includes(keyword) ||
        item.hint.toLowerCase().includes(keyword)
    )
    .slice(0, 24);
});

watch(items, () => {
  active.value = 0;
});

function run(item: Item | undefined) {
  if (!item) return;
  item.run();
  emit("close");
}

function onKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") {
    event.preventDefault();
    emit("close");
    return;
  }
  if (event.key === "ArrowDown") {
    event.preventDefault();
    if (items.value.length) active.value = (active.value + 1) % items.value.length;
    return;
  }
  if (event.key === "ArrowUp") {
    event.preventDefault();
    if (items.value.length) {
      active.value = (active.value - 1 + items.value.length) % items.value.length;
    }
    return;
  }
  if (event.key === "Enter") {
    event.preventDefault();
    run(items.value[active.value]);
  }
}

onMounted(async () => {
  await nextTick();
  inputEl.value?.focus();
});
</script>

<template>
  <WoodModal title="命令面板" :width="560" :z-index="130" @close="emit('close')">
    <div class="cmd">
      <div class="cmd__search">
        <AppIcon name="search" :size="14" />
        <input
          ref="inputEl"
          v-model="query"
          class="cmd__input"
          placeholder="搜索页面或实例，回车打开"
          spellcheck="false"
          @keydown="onKeydown"
        />
        <span class="cmd__esc mono">Esc</span>
      </div>
      <div v-if="!items.length" class="cmd__empty muted small">没有匹配的页面或实例</div>
      <div v-else class="cmd__list">
        <button
          v-for="(item, index) in items"
          :key="item.key"
          class="cmd__item"
          :class="{ 'cmd__item--active': index === active }"
          @mouseenter="active = index"
          @click="run(item)"
        >
          <AppIcon :name="item.icon" :size="14" />
          <span class="cmd__label">{{ item.label }}</span>
          <span class="cmd__hint muted small">{{ item.hint }}</span>
        </button>
      </div>
      <p class="cmd__foot muted small">
        <span class="mono">↑ ↓</span> 选择 · <span class="mono">Enter</span> 打开 ·
        <span class="mono">Esc</span> 关闭
      </p>
    </div>
  </WoodModal>
</template>

<style scoped>
.cmd {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.cmd__search {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border: 1px solid var(--line-strong);
  background: var(--paper-2);
  color: var(--ink-soft);
}

.cmd__input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: transparent;
  color: var(--ink);
  font-size: var(--text-lg);
}

.cmd__esc {
  padding: 1px 5px;
  border: 1px solid var(--line-strong);
  color: var(--muted);
  font-size: var(--text-sm);
}

.cmd__list {
  display: flex;
  flex-direction: column;
  max-height: 46vh;
  overflow-y: auto;
}

.cmd__item {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  text-align: left;
  color: var(--ink);
  border-left: 2px solid transparent;
}

.cmd__item--active {
  background: var(--hover);
  border-left-color: var(--moss);
}

.cmd__label {
  font-weight: 600;
}

.cmd__hint {
  margin-left: auto;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cmd__empty {
  padding: 16px 10px;
}

.cmd__foot {
  margin: 0;
  padding-top: 4px;
  border-top: 1px dashed var(--line);
}
</style>
