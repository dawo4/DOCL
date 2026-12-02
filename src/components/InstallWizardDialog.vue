<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { api, type InstanceMeta, type LoaderOption, type LoaderVersion } from "../api";
import AppIcon from "./AppIcon.vue";
import WoodButton from "./WoodButton.vue";
import WoodInput from "./WoodInput.vue";
import WoodModal from "./WoodModal.vue";
import WoodSelect from "./WoodSelect.vue";
import {
  installLoader,
  installVersion,
  notify,
  refreshConfig,
  refreshInstanceMetas,
  refreshInstalled,
  refreshVersions,
  selectVersion,
  store,
} from "../store";

const query = ref("");
const mcVersion = ref("");
const loader = ref("vanilla");
const loaderVersion = ref("");
const name = ref("");
const nameEdited = ref(false);
const loaders = ref<LoaderOption[]>([]);
const loaderVersions = ref<LoaderVersion[]>([]);
const loadingLoaders = ref(false);
const loadingVersions = ref(false);
const busy = ref(false);
const error = ref("");

/// 默认只列正式版；输入搜索时连快照一起列出来
const versionChoices = computed(() => {
  const keyword = query.value.trim().toLowerCase();
  const list = store.versions.filter(
    (item) =>
      (!keyword && item.kind === "release") ||
      (keyword && item.id.toLowerCase().includes(keyword))
  );
  return list.slice(0, keyword ? 60 : 24);
});

const loaderOptions = computed(() => [
  { value: "vanilla", label: "原版" },
  ...loaders.value
    .filter((item) => item.supported)
    .map((item) => ({ value: item.loader, label: item.label })),
]);

const loaderVersionOptions = computed(() =>
  loaderVersions.value.map((item) => ({
    value: item.version,
    label: item.recommended ? `${item.version}（推荐）` : item.version,
  }))
);

const canInstall = computed(
  () => !!mcVersion.value && !busy.value && (loader.value === "vanilla" || !!loaderVersion.value)
);

function pickVersion(id: string) {
  mcVersion.value = id;
  query.value = id;
}

function defaultName() {
  if (!mcVersion.value) return "";
  if (loader.value === "vanilla") return mcVersion.value;
  const label = loaderOptions.value.find((item) => item.value === loader.value)?.label ?? loader.value;
  return `${mcVersion.value}-${label}${loaderVersion.value ? `-${loaderVersion.value}` : ""}`;
}

function syncName() {
  if (!nameEdited.value) name.value = defaultName();
}

let loaderQueryToken = 0;
let versionQueryToken = 0;

watch(mcVersion, async (id) => {
  const token = ++loaderQueryToken;
  loaders.value = [];
  loader.value = "vanilla";
  loaderVersions.value = [];
  loaderVersion.value = "";
  error.value = "";
  syncName();
  if (!id) return;
  loadingLoaders.value = true;
  try {
    const list = await api.loaderOptions(id);
    // 快速切换版本时旧响应晚到，不能覆盖当前版本的加载器列表
    if (token !== loaderQueryToken || mcVersion.value !== id) return;
    loaders.value = list;
  } catch {
    if (token === loaderQueryToken) loaders.value = [];
  } finally {
    if (token === loaderQueryToken) loadingLoaders.value = false;
  }
});

watch(loader, async (value) => {
  const version = mcVersion.value;
  const token = ++versionQueryToken;
  loaderVersions.value = [];
  loaderVersion.value = "";
  syncName();
  if (value === "vanilla" || !version) return;
  loadingVersions.value = true;
  error.value = "";
  try {
    const list = await api.loaderVersions(version, value);
    if (
      token !== versionQueryToken ||
      loader.value !== value ||
      mcVersion.value !== version
    ) {
      return;
    }
    loaderVersions.value = list;
    const preferred = list.find((item) => item.recommended) ?? list[0];
    loaderVersion.value = preferred?.version ?? "";
  } catch (err) {
    if (token !== versionQueryToken || loader.value !== value) return;
    error.value = `获取加载器版本失败：${String(err)}`;
  } finally {
    if (token === versionQueryToken) loadingVersions.value = false;
  }
});

watch(loaderVersion, syncName);

watch(
  () => store.versions,
  () => {
    if (!mcVersion.value && store.versions.length) {
      const latest = store.versions.find((item) => item.kind === "release");
      if (latest) pickVersion(latest.id);
    }
  },
  { immediate: true }
);

onMounted(() => {
  if (!store.versions.length) void refreshVersions();
});

function defaultMeta(): InstanceMeta {
  return {
    display_name: null,
    description: "",
    icon: "grass",
    category: loader.value === "vanilla" ? "vanilla" : "modded",
    favorite: false,
    memory_mb: null,
    memory_mode: null,
    java_path: null,
    java_args: null,
    game_args: null,
    pre_launch: null,
    disable_launch_wrapper: null,
    disable_lwjgl_unsafe: null,
    prefer_gpu: null,
    window_width: null,
    window_height: null,
    fullscreen: null,
    isolated: null,
    owned_deps: null,
  };
}

async function start() {
  if (!canInstall.value) return;
  busy.value = true;
  error.value = "";
  try {
    // 原版已经装过就直接复用，不重复下载
    if (!store.installed.some((item) => item.id === mcVersion.value)) {
      const base = await installVersion(mcVersion.value);
      if (!base) {
        error.value = "Minecraft 安装未完成，请查看下载任务里的原因";
        return;
      }
    }
    let target = mcVersion.value;
    if (loader.value !== "vanilla") {
      const installed = await installLoader(
        mcVersion.value,
        loader.value,
        loaderVersion.value || undefined
      );
      if (!installed) {
        error.value = "加载器安装未完成，请查看下载任务里的原因";
        // 原版通常已经装好并被设为当前版本，刷新后用户能在版本页看到
        await refreshInstalled();
        await refreshConfig();
        return;
      }
      target = installed.id;
    }
    const desired = name.value.trim();
    if (desired) {
      // 直接取一次最新元数据，不能依赖 store 缓存：刷新失败会被清空，
      // 用 defaultMeta 覆盖会丢掉后端刚写入的实例信息
      const metas = await api.instanceMetas();
      const meta = metas[target] ?? defaultMeta();
      await api.instanceSaveMeta(target, { ...meta, display_name: desired });
    }
    await refreshInstalled();
    await refreshInstanceMetas();
    await refreshConfig();
    await selectVersion(target);
    notify(`已创建版本 ${desired || target}`);
    close();
    store.page = "versions";
  } catch (err) {
    error.value = String(err);
  } finally {
    busy.value = false;
  }
}

function close() {
  store.installWizardOpen = false;
}
</script>

<template>
  <WoodModal title="安装新版本" :width="600" @close="close">
    <div class="wizard">
      <section class="wizard__section">
        <span class="wizard__label">1. 选择 Minecraft 版本</span>
        <WoodInput v-model="query" placeholder="搜索版本号，例如 1.21 / 26.2" />
        <div class="wizard__versions">
          <button
            v-for="item in versionChoices"
            :key="item.id"
            class="wizard__version"
            :class="{ 'wizard__version--active': item.id === mcVersion }"
            @click="pickVersion(item.id)"
          >
            <span class="mono">{{ item.id }}</span>
            <em v-if="item.installed">已安装</em>
          </button>
        </div>
        <p v-if="!versionChoices.length" class="wizard__hint">没有匹配的版本。</p>
      </section>

      <section class="wizard__section">
        <span class="wizard__label">2. 选择加载器</span>
        <WoodSelect v-model="loader" :options="loaderOptions" :disabled="busy || loadingLoaders" />
        <WoodSelect
          v-if="loader !== 'vanilla'"
          v-model="loaderVersion"
          :options="loaderVersionOptions"
          :disabled="busy || loadingVersions"
        />
        <p v-if="loadingVersions" class="wizard__hint">正在获取加载器版本…</p>
        <p v-else-if="loader !== 'vanilla' && !loaderVersionOptions.length" class="wizard__hint">
          没有找到适配 {{ mcVersion }} 的加载器版本。
        </p>
      </section>

      <section class="wizard__section">
        <span class="wizard__label">3. 版本名称</span>
        <WoodInput
          v-model="name"
          placeholder="显示在版本列表里的名称"
          @update:model-value="nameEdited = true"
        />
        <p class="wizard__hint">
          只影响显示名称，版本目录仍使用加载器的标准 ID；开启版本隔离后，各版本的 mods 互不影响。
        </p>
      </section>

      <p v-if="error" class="wizard__error">{{ error }}</p>
    </div>

    <template #footer>
      <div class="wizard__actions">
        <WoodButton variant="ghost" size="sm" :disabled="busy" @click="close">取消</WoodButton>
        <WoodButton variant="primary" size="sm" :disabled="!canInstall" @click="start">
          <AppIcon name="download" :size="13" />
          {{ busy ? "正在安装…" : "开始安装" }}
        </WoodButton>
      </div>
    </template>
  </WoodModal>
</template>

<style scoped>
.wizard {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.wizard__section {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.wizard__label {
  font-size: var(--text-sm);
  font-weight: 700;
  color: var(--ink-soft);
}

.wizard__versions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  max-height: 150px;
  overflow-y: auto;
}

.wizard__version {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 9px;
  border: 1px solid var(--line);
  background: var(--panel-2);
  color: var(--ink-soft);
  font-size: var(--text-sm);
}

.wizard__version em {
  font-style: normal;
  font-size: var(--text-xs);
  color: var(--moss);
}

.wizard__version--active {
  border-color: var(--moss);
  color: var(--walnut-deep);
  background: var(--moss-soft);
}

.wizard__hint {
  margin: 0;
  font-size: var(--text-xs);
  color: var(--muted);
  line-height: 1.6;
}

.wizard__error {
  margin: 0;
  padding: 7px 10px;
  border-left: 2px solid var(--danger);
  background: var(--danger-soft);
  color: var(--danger);
  font-size: var(--text-sm);
}

.wizard__actions {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-left: auto;
}
</style>
