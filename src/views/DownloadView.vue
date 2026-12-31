<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { api, type Favorite, type LoaderOption, type LoaderVersion } from "../api";
import AppIcon from "../components/AppIcon.vue";
import type { IconName } from "../icons";
import DownloadTasks from "../components/DownloadTasks.vue";
import LinkDownloadDialog from "../components/LinkDownloadDialog.vue";
import IconButton from "../components/IconButton.vue";
import LoaderIcon from "../components/LoaderIcon.vue";
import VersionIcon from "../components/VersionIcon.vue";
import WoodButton from "../components/WoodButton.vue";
import WoodInput from "../components/WoodInput.vue";
import CommunityView from "./CommunityView.vue";
import FavoritesView from "./FavoritesView.vue";
import {
  installLoader,
  installVersion,
  launchVersion,
  notify,
  refreshVersions,
  store,
} from "../store";
import {
  APRIL_FOOLS_IDS,
  formatDate,
  kindLabel,
  matchVersionFilter,
  type VersionFilter,
} from "../utils";

type Category =
  | "vanilla"
  | "mods"
  | "modpacks"
  | "datapacks"
  | "worlds"
  | "resourcepacks"
  | "shaders"
  | "languages"
  | "favorites";

const categories: { value: Category; label: string; icon: IconName }[] = [
  { value: "vanilla", label: "原版游戏", icon: "cube" },
  { value: "mods", label: "Mod", icon: "grid" },
  { value: "modpacks", label: "整合包", icon: "package" },
  { value: "datapacks", label: "数据包", icon: "database" },
  { value: "worlds", label: "地图", icon: "map" },
  { value: "resourcepacks", label: "资源包", icon: "resourcepack" },
  { value: "shaders", label: "光影包", icon: "shader" },
  { value: "languages", label: "汉化", icon: "globe" },
];

const category = ref<Category>("vanilla");
const detailId = ref<string | null>(null);
const linkOpen = ref(false);
const loaders = ref<LoaderOption[]>([]);
const loadersLoading = ref(false);
const expandedLoader = ref<string | null>(null);
const loaderVersionMap = ref<Record<string, LoaderVersion[]>>({});
const versionLoading = ref<string | null>(null);
const versionError = ref("");

const filter = ref<VersionFilter>("release");
const query = ref("");
const limit = ref(240);
/// 只看还没安装的版本，装过的版本在列表里仍然可见但可以过滤掉
const onlyMissing = ref(false);

const tabs = [
  { key: "release", label: "正式版" },
  { key: "snapshot", label: "快照版" },
  { key: "april", label: "愚人节版" },
  { key: "legacy", label: "远古版" },
] as const;

onMounted(() => {
  const context = store.communityContext;
  if (context && categories.some((item) => item.value === context.kind)) {
    category.value = context.kind as Category;
  }
  if (
    store.pendingDownloadCategory &&
    (store.pendingDownloadCategory === "favorites" ||
      categories.some((item) => item.value === store.pendingDownloadCategory))
  ) {
    category.value = store.pendingDownloadCategory as Category;
    store.pendingDownloadCategory = "";
  }
  const pending = store.pendingFavorite;
  if (pending) {
    store.pendingFavorite = null;
    openFavorite(pending);
  }
  if (!store.versions.length) refreshVersions();
  if (import.meta.env.DEV) window.addEventListener("docl-dev-dl-category", onDevCategory);
});

onBeforeUnmount(() => {
  window.removeEventListener("docl-dev-dl-category", onDevCategory);
});

/// 截图脚本用：直接切到指定分类
function onDevCategory(event: Event) {
  switchCategory((event as CustomEvent<Category>).detail);
}

watch(detailId, async (id) => {
  loaders.value = [];
  expandedLoader.value = null;
  loaderVersionMap.value = {};
  versionError.value = "";
  if (!id) return;
  loadersLoading.value = true;
  try {
    loaders.value = await api.loaderOptions(id);
  } catch (err) {
    notify(`获取加载器列表失败：${String(err)}`, "err");
  } finally {
    loadersLoading.value = false;
  }
});

watch(
  () => store.installed.length,
  async () => {
    if (!detailId.value || loadersLoading.value) return;
    try {
      loaders.value = await api.loaderOptions(detailId.value);
    } catch {
      // 忽略刷新失败，保留原有列表
    }
  }
);

const detailSummary = computed(() =>
  store.versions.find((v) => v.id === detailId.value)
);

const detailInstalled = computed(
  () => !!store.installed.find((v) => v.id === detailId.value)
);

/// 版本列表图标：愚人节版优先，其次是快照 / 正式 / 远古
function versionIconKind(item: { id: string; kind: string }) {
  if (APRIL_FOOLS_IDS.has(item.id)) return "april";
  if (item.kind === "snapshot") return "snapshot";
  if (item.kind === "release") return "release";
  return "legacy";
}

const detailIconKind = computed(() =>
  versionIconKind({
    id: detailId.value ?? "",
    kind: detailSummary.value?.kind ?? "release",
  })
);

const filtered = computed(() => {
  const keyword = query.value.trim().toLowerCase();
  return store.versions
    .filter((v) => matchVersionFilter(v.kind, v.id, filter.value))
    .filter((v) => (keyword ? v.id.toLowerCase().includes(keyword) : true))
    .filter((v) => (onlyMissing.value ? !v.installed : true))
    .slice(0, limit.value);
});

const totalMatched = computed(() => {
  const keyword = query.value.trim().toLowerCase();
  return store.versions
    .filter((v) => matchVersionFilter(v.kind, v.id, filter.value))
    .filter((v) => (keyword ? v.id.toLowerCase().includes(keyword) : true))
    .filter((v) => (onlyMissing.value ? !v.installed : true)).length;
});

const runningCount = computed(
  () =>
    store.jobs.filter((job) => job.status === "running" || job.status === "paused")
      .length
);
const queuedCount = computed(
  () => store.jobs.filter((job) => job.status === "queued").length
);

/// 顶部按钮展开的任务卡片
const taskOpen = ref(false);

function switchCategory(value: Category) {
  category.value = value;
  detailId.value = null;
  taskOpen.value = false;
}

function openDetail(id: string) {
  detailId.value = id;
  taskOpen.value = false;
}

/// 从收藏页打开项目：切到对应分类，并把项目交给资源页直接展开详情
function openFavorite(favorite: Favorite) {
  store.communityContext = {
    kind: favorite.kind,
    instanceId: "",
    gameVersion: "",
    loader: "",
    project: {
      source: favorite.source,
      id: favorite.id,
      name: favorite.name,
      slug: favorite.slug,
      website_url: favorite.website_url,
      summary: favorite.summary,
      download_count: favorite.download_count,
      class_id: favorite.class_id,
      logo_url: favorite.logo_url,
      author: favorite.author,
      updated: favorite.updated,
      categories: favorite.categories,
    },
  };
  switchCategory(favorite.kind as Category);
}

function backToList() {
  detailId.value = null;
}

function installVanilla() {
  if (detailId.value) installVersion(detailId.value);
}

function launchVanilla() {
  if (detailId.value) launchVersion(detailId.value);
}

function installLoaderFor(loader: string, loaderVersion?: string) {
  // 下载页安装加载器后直接合并掉原版底座，版本库里只留下加载器条目
  if (detailId.value) installLoader(detailId.value, loader, loaderVersion, true);
}

async function toggleLoader(loader: string) {
  if (expandedLoader.value === loader) {
    expandedLoader.value = null;
    return;
  }
  expandedLoader.value = loader;
  versionError.value = "";
  if (loaderVersionMap.value[loader]) return;
  if (!detailId.value) return;
  versionLoading.value = loader;
  try {
    const list = await api.loaderVersions(detailId.value, loader);
    loaderVersionMap.value = {
      ...loaderVersionMap.value,
      [loader]: list,
    };
  } catch (err) {
    versionError.value = String(err);
  } finally {
    versionLoading.value = null;
  }
}

/// 重试版本列表：清掉该加载器的缓存再重新拉取，不能复用已展开状态
function retryLoader(loader: string) {
  const map = { ...loaderVersionMap.value };
  delete map[loader];
  loaderVersionMap.value = map;
  expandedLoader.value = null;
  void toggleLoader(loader);
}

function launchLoader(id: string | null) {
  if (id) launchVersion(id);
}
</script>

<template>
  <div class="page download-page">
    <header class="page-head">
      <div class="page-head__title">
        <h1 class="page-title">下载</h1>
      </div>
      <div class="page-head__actions">
        <div v-if="store.jobs.length" class="task-menu">
          <button
            class="task-pill"
            :class="{ 'task-pill--open': taskOpen }"
            :title="taskOpen ? '收起下载任务' : '展开下载任务'"
            @click="taskOpen = !taskOpen"
          >
            <AppIcon name="download" :size="14" />
            <span>{{ runningCount ? `${runningCount} 个任务进行中` : `${store.jobs.length} 个任务` }}</span>
            <span v-if="queuedCount" class="task-pill__badge">+{{ queuedCount }}</span>
          </button>

          <transition name="task-pop">
            <div v-if="taskOpen" class="task-menu__card">
              <DownloadTasks />
            </div>
          </transition>
        </div>
        <WoodButton variant="soft" size="sm" @click="linkOpen = true">
          <AppIcon name="link" :size="14" />
          链接下载
        </WoodButton>
        <IconButton
          v-if="category === 'vanilla' && !detailId"
          icon="refresh"
          label="刷新版本列表"
          variant="soft"
          :size="32"
          @click="refreshVersions(true)"
        />
      </div>
    </header>

    <div v-if="taskOpen" class="task-catcher" @click="taskOpen = false" />

    <div class="download-layout">
      <aside class="dl-side card">
        <button
          v-for="item in categories.slice(0, 1)"
          :key="item.value"
          class="dl-side__item"
          :class="{ 'dl-side__item--active': category === item.value }"
          @click="switchCategory(item.value)"
        >
          <AppIcon :name="item.icon" :size="17" />
          <span>{{ item.label }}</span>
        </button>

        <div class="dl-side__label">社区资源</div>
        <button
          v-for="item in categories.slice(1)"
          :key="item.value"
          class="dl-side__item"
          :class="{ 'dl-side__item--active': category === item.value }"
          @click="switchCategory(item.value)"
        >
          <AppIcon :name="item.icon" :size="17" />
          <span>{{ item.label }}</span>
        </button>

        <div class="dl-side__label">我的</div>
        <button
          class="dl-side__item"
          :class="{ 'dl-side__item--active': category === 'favorites' }"
          @click="switchCategory('favorites')"
        >
          <AppIcon name="star" :size="17" />
          <span>我的收藏</span>
        </button>
      </aside>

      <div class="dl-main">
        <template v-if="category === 'favorites'">
          <FavoritesView @open="openFavorite" />
        </template>

        <template v-else-if="category !== 'vanilla'">
          <CommunityView :key="category" :kind="category" />
        </template>

        <template v-else-if="detailId">
          <div class="detail-head">
            <IconButton
              icon="chevron-left"
              label="返回版本列表"
              :size="34"
              @click="backToList"
            />
            <div class="detail-head__text">
              <span class="section-title">原版版本</span>
              <h2 class="detail-title display">{{ detailId }}</h2>
            </div>
            <div class="row detail-head__tags">
              <span class="tag">{{ kindLabel(detailSummary?.kind ?? "release") }}</span>
              <span v-if="detailInstalled" class="tag tag--grass">已安装</span>
            </div>
          </div>

          <section class="card card-pad vanilla-row">
            <div class="vanilla-row__lead">
              <VersionIcon :kind="detailIconKind" :size="36" />
              <div>
                <div class="section-title">原版客户端</div>
                <p class="muted small">
                  安装基础版本后，才能在其上添加 Fabric、Quilt 等加载器。
                </p>
              </div>
            </div>
            <div class="row">
              <WoodButton
                v-if="!detailInstalled"
                variant="primary"
                sheen
                @click="installVanilla"
              >
                <AppIcon name="install" :size="15" />
                安装原版
              </WoodButton>
              <WoodButton
                v-else
                variant="primary"
                sheen
                :disabled="!!store.installingId"
                @click="launchVanilla"
              >
                <AppIcon name="play" :size="15" />
                启动原版
              </WoodButton>
            </div>
          </section>

          <section class="card card-pad loader-panel">
            <div class="row-between">
              <div>
                <div class="section-title">可添加的加载器</div>
                <p class="muted small">安装后会生成独立的版本条目，可单独启动。</p>
              </div>
            </div>

            <div v-if="loadersLoading" class="loader-list">
              <div v-for="n in 4" :key="n" class="loader-row loader-row--skeleton">
                <span class="skeleton loader-skeleton__badge" />
                <span class="skeleton loader-skeleton__text" />
                <span class="skeleton loader-skeleton__btn" />
              </div>
            </div>

            <div v-else class="loader-list">
              <template v-for="item in loaders" :key="item.loader">
                <div
                  class="loader-row"
                  :class="{
                    'loader-row--installed': item.installed,
                    'loader-row--open': expandedLoader === item.loader,
                  }"
                  @click="item.supported && toggleLoader(item.loader)"
                >
                  <span class="loader-row__badge">
                    <LoaderIcon :loader="item.loader" :size="32" />
                  </span>
                  <div class="loader-row__info">
                    <strong>{{ item.label }}</strong>
                    <span>
                      {{ item.note }}
                      <template v-if="item.installed_id"> · {{ item.installed_id }}</template>
                    </span>
                  </div>
                  <div class="loader-row__action">
                    <template v-if="item.installed">
                      <span class="tag tag--grass">已安装</span>
                      <IconButton
                        icon="play"
                        :label="`启动 ${item.installed_id}`"
                        variant="primary"
                        :size="32"
                        :disabled="!!store.installingId"
                        @click.stop="launchLoader(item.installed_id)"
                      />
                    </template>
                    <IconButton
                      v-if="item.supported"
                      icon="chevron-down"
                      :label="expandedLoader === item.loader ? '收起版本列表' : '选择版本'"
                      variant="soft"
                      :size="32"
                      :class="{ 'loader-chevron--open': expandedLoader === item.loader }"
                      @click.stop="toggleLoader(item.loader)"
                    />
                    <span v-else class="muted small loader-row__unsupported">暂未支持</span>
                  </div>
                </div>

                <div v-if="expandedLoader === item.loader" class="loader-versions">
                  <div v-if="versionLoading === item.loader" class="loader-versions__state">
                    <span class="skeleton" />
                    <span class="muted small">正在获取 {{ item.label }} 版本…</span>
                  </div>
                  <div
                    v-else-if="versionError"
                    class="state state--error state--inline"
                  >
                    <span class="state__icon"><AppIcon name="error" :size="16" /></span>
                    <div class="state__text">
                      <p class="state__title">版本列表读取失败</p>
                      <p class="state__hint">{{ versionError }}</p>
                      <div class="state__actions">
                        <WoodButton
                          variant="soft"
                          size="sm"
                          @click="retryLoader(item.loader)"
                        >
                          重试
                        </WoodButton>
                      </div>
                    </div>
                  </div>
                  <div
                    v-else-if="!(loaderVersionMap[item.loader] ?? []).length"
                    class="loader-versions__state muted small"
                  >
                    没有找到适配当前版本的 {{ item.label }}。
                  </div>
                  <div v-else class="loader-version-list">
                    <div
                      v-for="version in loaderVersionMap[item.loader]"
                      :key="version.version"
                      class="loader-version"
                    >
                      <span class="loader-version__name mono">{{ version.version }}</span>
                      <span v-if="version.recommended" class="tag tag--grass">推荐</span>
                      <span class="loader-version__install">
                        <IconButton
                          icon="install"
                          :label="`安装 ${item.label} ${version.version}`"
                          variant="soft"
                          :size="28"
                          @click.stop="installLoaderFor(item.loader, version.version)"
                        />
                      </span>
                    </div>
                  </div>
                </div>
              </template>
            </div>
          </section>
        </template>

        <template v-else>
          <section class="card catalog reveal" style="--i: 1">
            <div class="toolbar">
              <div class="tabs">
                <button
                  v-for="tab in tabs"
                  :key="tab.key"
                  class="tab"
                  :class="{ 'tab--active': filter === tab.key }"
                  @click="filter = tab.key; limit = 240"
                >
                  {{ tab.label }}
                </button>
              </div>
              <div class="toolbar__search">
                <WoodInput v-model="query" placeholder="搜索版本号，例如 1.20 / 26.3" />
              </div>
              <WoodButton
                variant="ghost"
                size="sm"
                :class="{ 'filter-toggle--on': onlyMissing }"
                class="filter-toggle"
                @click="onlyMissing = !onlyMissing; limit = 240"
              >
                {{ onlyMissing ? "显示全部版本" : "只看未安装" }}
              </WoodButton>
            </div>

            <div v-if="store.loadingVersions" class="skeleton-list">
              <div v-for="n in 9" :key="n" class="skeleton-row">
                <span class="skeleton skeleton-row__title" />
                <span class="skeleton skeleton-row__meta" />
                <span class="skeleton skeleton-row__btn" />
              </div>
            </div>
            <div v-else-if="!filtered.length" class="state state--center">
              <span class="state__icon"><AppIcon name="search" :size="18" /></span>
              <div class="state__text">
                <p class="state__title">没有匹配的版本</p>
                <p class="state__hint">换个筛选条件或关键词再试。</p>
              </div>
            </div>
            <div v-else class="version-list">
              <button
                v-for="(item, index) in filtered"
                :key="item.id"
                class="version-row"
                :style="{ '--i': index }"
                @click="openDetail(item.id)"
              >
                <span class="version-row__mark">
                  <VersionIcon :kind="versionIconKind(item)" :size="32" />
                </span>
                <span class="version-row__main">
                  <strong class="version-row__id">{{ item.id }}</strong>
                  <span
                    class="tag"
                    :class="{ 'tag--grass': item.kind === 'release' || APRIL_FOOLS_IDS.has(item.id) }"
                  >
                    {{ APRIL_FOOLS_IDS.has(item.id) ? "愚人节版" : kindLabel(item.kind) }}
                  </span>
                  <span v-if="item.installed" class="tag tag--grass">已安装</span>
                  <span class="version-row__date mono">{{ formatDate(item.release_time) }}</span>
                </span>
                <span class="version-row__action">
                  <span class="version-row__more">
                    详情
                    <AppIcon name="chevron-left" :size="14" class="version-row__chev" />
                  </span>
                </span>
              </button>
            </div>

            <div v-if="filtered.length < totalMatched" class="load-more">
              <WoodButton variant="ghost" size="sm" @click="limit += 200">
                <AppIcon name="chevron-down" :size="14" />
                加载更多（还有 {{ totalMatched - filtered.length }} 个）
              </WoodButton>
            </div>
          </section>
        </template>
      </div>
    </div>

    <LinkDownloadDialog v-if="linkOpen" @close="linkOpen = false" />
  </div>
</template>

<style scoped>
.download-page {
  max-width: 1360px;
}

.download-page :deep(.page-head) {
  justify-content: space-between;
}

.page-head__title {
  min-width: 0;
}

.filter-toggle {
  white-space: nowrap;
}

.filter-toggle--on {
  color: var(--moss);
  border-color: var(--moss);
}

.task-pill {
  position: relative;
  z-index: 81;
  display: flex;
  align-items: center;
  gap: 7px;
  height: 32px;
  padding: 0 12px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 600;
  box-shadow: 0 2px 6px rgba(40, 28, 16, 0.08);
}

.task-menu {
  position: relative;
}

.task-pill--open {
  color: var(--moss);
  border-color: var(--moss);
}

.task-menu__card {
  position: absolute;
  top: calc(100% + 8px);
  right: 0;
  z-index: 82;
  width: 300px;
  max-height: calc(100vh / var(--ui-scale, 1) - 160px);
  overflow-y: auto;
  filter: drop-shadow(0 18px 30px rgba(40, 28, 16, 0.28));
}

.task-catcher {
  position: fixed;
  inset: 0;
  z-index: 80;
  background: transparent;
}

.task-pop-enter-active,
.task-pop-leave-active {
  transition: opacity var(--dur-1) ease, transform var(--dur-1) var(--ease-out-expo);
}

.task-pop-enter-from,
.task-pop-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}

.task-pill:hover {
  color: var(--moss);
  border-color: var(--moss);
}

.task-pill__badge {
  min-width: 18px;
  height: 18px;
  padding: 0 4px;
  display: grid;
  place-items: center;
  border-radius: 9px;
  background: var(--moss-soft);
  color: var(--moss);
  font-size: var(--text-xs);
  font-weight: 700;
}

.download-layout {
  display: grid;
  grid-template-columns: 192px minmax(0, 1fr);
  gap: var(--space-6);
  align-items: start;
}

@media (max-width: 900px) {
  .download-layout {
    grid-template-columns: minmax(0, 1fr);
  }
}

/* 侧栏和联机页一致：整列当托盘，行距收紧、纯色块高亮，不做按键浮雕 */
.dl-side {
  padding: var(--space-4);
  display: flex;
  flex-direction: column;
  gap: 2px;
  position: sticky;
  top: 0;
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--panel) 46%, #fff);
}

.dl-side__item {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border-radius: 0;
  color: var(--ink-soft);
  font-size: var(--text-lg);
  font-weight: 600;
  text-align: left;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.dl-side__item .icon {
  color: var(--muted);
  transition: color var(--dur-1) ease;
}

.dl-side__item:hover {
  background: var(--hover);
  color: var(--walnut-deep);
}

.dl-side__item:hover .icon {
  color: var(--walnut);
}

.dl-side__item--active,
.dl-side__item--active:hover {
  background: var(--moss-soft);
  color: var(--moss);
  box-shadow: inset 3px 0 0 var(--moss);
}

.dl-side__item--active .icon,
.dl-side__item--active:hover .icon {
  color: var(--moss);
}

.dl-side__label {
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  letter-spacing: 0.18em;
  color: var(--muted);
  padding: 12px 10px 4px;
  text-transform: uppercase;
}

.dl-main {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  min-width: 0;
}

/* 详情 */
.detail-head {
  display: flex;
  align-items: center;
  gap: 14px;
}

.detail-head__text {
  flex: 1;
  min-width: 0;
}

.detail-title {
  font-size: 42px;
  line-height: 1.05;
  color: var(--walnut-deep);
}

.detail-head__tags {
  flex-shrink: 0;
}

.vanilla-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-7);
}

.vanilla-row__lead {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
}

.loader-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.loader-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin-top: 4px;
}

.loader-row {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  padding: 11px 13px;
  border-radius: 0;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--frame) 60%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 60%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 70%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 70%, #000);
  background: var(--panel);
  transition: border-color var(--dur-2) ease, transform var(--dur-2) var(--ease-out-expo),
    box-shadow var(--dur-2) ease;
  cursor: pointer;
}

.loader-row:hover {
  transform: translateY(-1px);
}

/* 展开时按进槽里，和下面的版本列表连成一块 */
.loader-row--open,
.loader-row--open:hover {
  background: var(--moss-soft);
  border-top-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-width: 1px;
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  transform: none;
  box-shadow: inset 0 2px 3px rgba(0, 0, 0, 0.1);
}

.loader-chevron--open {
  transform: rotate(180deg);
}

.loader-versions {
  margin-top: -3px;
  border: 1px solid var(--line-strong);
  border-top: 1px dashed var(--line);
  border-radius: 0;
  background: rgba(var(--glass-rgb), 0.32);
  padding: var(--space-3);
  max-height: 260px;
  overflow-y: auto;
}

.loader-versions__state {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: 9px 8px;
  color: var(--muted);
  font-size: var(--text-base);
}

.loader-versions__state .skeleton {
  width: 90px;
  height: 12px;
}

.loader-versions__state--error {
  color: var(--danger);
}

.loader-version-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.loader-version {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: 6px 9px;
  border-radius: 0;
  transition: background var(--dur-1) ease, box-shadow var(--dur-1) ease;
}

.loader-version:hover {
  background: var(--hover);
  box-shadow: inset 3px 0 0 var(--moss);
}

.loader-version__name {
  flex: 1;
  font-size: var(--text-base);
  color: var(--ink);
  font-family: var(--font-mono);
}

.loader-version__install {
  display: inline-flex;
}

.loader-row:hover {
  border-color: var(--walnut-light);
  transform: translateY(-1px);
}

.loader-row--open:hover {
  transform: none;
}

.loader-row--installed {
  border-color: var(--moss);
}

.loader-row__badge {
  width: 34px;
  height: 34px;
  border-radius: 4px;
  display: grid;
  place-items: center;
  background: var(--panel);
  border: 1px solid var(--line);
  overflow: hidden;
  flex-shrink: 0;
}

.loader-row__info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.loader-row__info strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.loader-row__info span {
  font-size: var(--text-sm);
  color: var(--muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.loader-row__action {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-shrink: 0;
}

.loader-row__unsupported {
  font-size: var(--text-sm);
  color: var(--muted);
}

.loader-row--skeleton {
  pointer-events: none;
}

.loader-skeleton__badge {
  width: 34px;
  height: 34px;
  border-radius: 4px;
}

.loader-skeleton__text {
  flex: 1;
  height: 14px;
}

.loader-skeleton__btn {
  width: 32px;
  height: 32px;
  border-radius: 4px;
}

/* 列表（沿用原有样式） */
.catalog {
  overflow: hidden;
}

.toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 14px 18px;
  border-bottom: 1px solid var(--line);
  background: var(--panel);
}

.tabs {
  display: flex;
  gap: 3px;
  padding: 3px;
  background: var(--paper-2);
  border: 1px solid var(--line);
  border-radius: 2px;
}

/* 分段按键：未选中是平面，悬停浮起带浮雕边，选中则压进面板 */
.tab {
  --face: var(--panel-2);
  height: 29px;
  padding: 0 16px;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-color: transparent;
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 700;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease, transform var(--dur-0) ease, box-shadow var(--dur-0) ease;
}

.tab:not(.tab--active):hover {
  color: var(--walnut-deep);
  background: var(--hover);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 42%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 42%, #000);
}

.tab:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 42%, #000);
  border-left-color: color-mix(in srgb, var(--face) 42%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.tab--active {
  background: var(--panel-2);
  color: var(--walnut-deep);
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 42%, #000);
  border-left-color: color-mix(in srgb, var(--face) 42%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.toolbar__search {
  width: 300px;
}

.version-list {
  max-height: 560px;
  overflow-y: auto;
  padding: 7px 9px;
}

.version-row {
  position: relative;
  width: 100%;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 11px 14px 11px 52px;
  border-radius: 0;
  text-align: left;
  color: var(--ink);
  transition: background var(--dur-2) ease;
  animation: rise-in var(--dur-3) var(--ease-out-expo) both;
  animation-delay: calc(var(--i, 0) * 18ms);
}

.version-row:hover {
  background: var(--hover);
}

.version-row__mark {
  position: absolute;
  left: 10px;
  top: 50%;
  width: 32px;
  height: 32px;
  display: grid;
  place-items: center;
  transform: translateY(-50%);
  transition: transform var(--dur-2) var(--ease-out-expo);
}

.version-row:hover .version-row__mark {
  transform: translateY(-50%) scale(1.08);
}

.version-row__main {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  min-width: 0;
}

.version-row__id {
  font-family: var(--font-display);
  font-size: var(--text-xl);
  color: var(--ink);
  min-width: 128px;
  letter-spacing: 0.01em;
}

.version-row__date {
  font-size: var(--text-xs);
  color: var(--muted);
  letter-spacing: 0.06em;
}

.version-row__action {
  flex-shrink: 0;
}

.version-row__more {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1);
  font-size: var(--text-sm);
  color: var(--muted);
  transition: color var(--dur-2) ease;
}

.version-row:hover .version-row__more {
  color: var(--moss);
}

.version-row__chev {
  transform: rotate(180deg);
}

.skeleton-list {
  padding: 8px 12px;
}

.skeleton-row {
  display: flex;
  align-items: center;
  gap: 14px;
  padding: 12px 8px;
}

.skeleton-row__title {
  width: 140px;
  height: 16px;
}

.skeleton-row__meta {
  width: 220px;
  height: 12px;
}

.skeleton-row__btn {
  margin-left: auto;
  width: 70px;
  height: 30px;
}

.load-more {
  display: flex;
  justify-content: center;
  padding: 13px;
  border-top: 1px dashed var(--line);
}

.download-progress {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

@media (max-width: 1080px) {
  .download-layout {
    grid-template-columns: 156px minmax(0, 1fr);
  }

  .toolbar__search {
    width: 220px;
  }
}
</style>
