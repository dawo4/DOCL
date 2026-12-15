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
    // 以磁盘上的实际版本为准：store 缓存可能过期（外部启动器或手动拷贝装过原版），
    // 判断错了会把用户已有的原版实例当成「本次向导新建」而合并删掉
    await refreshInstalled();
    // Cleanroom 是自包含清单，装它不需要原版底座，别白下一整套原版
    const needsBase = loader.value !== "cleanroom";
    let createdBase = false;
    if (needsBase && !store.installed.some((item) => item.id === mcVersion.value)) {
      const base = await installVersion(mcVersion.value);
      if (!base) {
        error.value = "Minecraft 安装未完成，请查看下载任务里的原因";
        return;
      }
      createdBase = true;
    }
    let target = mcVersion.value;
    if (loader.value !== "vanilla") {
      // 本次向导现建的原版只是加载器的底座：合并成自包含版本并把它清掉，
      // 否则版本库里会多出一个永远用不到的原版条目。
      // 原版是用户早就装好的就保留，不能把人家已有的实例「转换」掉；
      // Cleanroom 这类本身就是自包含清单的加载器也无法合并。
      const mergeBase = createdBase && loader.value !== "cleanroom";
      const installed = await installLoader(
        mcVersion.value,
        loader.value,
        loaderVersion.value || undefined,
        mergeBase
      );
      if (!installed) {
        error.value = "加载器安装未完成，请查看下载任务里的原因";
        // 原版通常已经装好并被设为当前版本，刷新后用户能在版本页看到
        await refreshInstalled();
        await refreshConfig();
        if (createdBase) {
          notify(
            `加载器没装成，已保留刚下载的原版 ${mcVersion.value}；不需要的话可以在版本库删掉`,
            "err"
          );
        }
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
        <span class="wizard__label">
          <span class="wizard__step" aria-hidden="true">1</span>
          选择 Minecraft 版本
        </span>
        <WoodInput v-model="query" placeholder="搜索版本号，例如 1.21 / 26.2" />
        <div class="wizard__versions">
          <button
            v-for="item in versionChoices"
            :key="item.id"
            type="button"
            class="wizard__version"
            :class="{ 'wizard__version--active': item.id === mcVersion }"
            :aria-pressed="item.id === mcVersion"
            :aria-label="item.installed ? `${item.id}（已安装）` : item.id"
            :title="item.installed ? '已安装' : undefined"
            @click="pickVersion(item.id)"
          >
            <span class="wizard__version-id mono">{{ item.id }}</span>
            <AppIcon
              v-if="item.installed"
              name="check"
              :size="10"
              class="wizard__version-check"
            />
          </button>
        </div>
        <p v-if="!versionChoices.length" class="wizard__hint">没有匹配的版本。</p>
      </section>

      <section class="wizard__section">
        <span class="wizard__label">
          <span class="wizard__step" aria-hidden="true">2</span>
          选择加载器
        </span>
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
        <span class="wizard__label">
          <span class="wizard__step" aria-hidden="true">3</span>
          版本名称
        </span>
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
  gap: 6px;
}

.wizard__section {
  display: flex;
  flex-direction: column;
  gap: 9px;
  padding: 12px 0 6px;
}

.wizard__section:first-child {
  padding-top: 0;
}

.wizard__section + .wizard__section {
  border-top: 1px solid var(--line);
}

.wizard__label {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.wizard__step {
  display: inline-grid;
  place-items: center;
  width: 19px;
  height: 19px;
  flex-shrink: 0;
  border-radius: 2px;
  border: 1px solid color-mix(in srgb, var(--moss) 30%, transparent);
  background: var(--moss-soft);
  color: var(--moss);
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  font-weight: 800;
  line-height: 1;
}

.wizard__versions {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(84px, 1fr));
  gap: 6px;
  max-height: 164px;
  overflow-y: auto;
  padding: 2px;
  scrollbar-width: thin;
  scrollbar-color: var(--line-strong) transparent;
}

.wizard__versions::-webkit-scrollbar {
  width: 8px;
}

.wizard__versions::-webkit-scrollbar-thumb {
  background: var(--line-strong);
  border: 2px solid transparent;
  border-radius: 99px;
  background-clip: padding-box;
}

.wizard__versions::-webkit-scrollbar-track {
  background: transparent;
}

.wizard__version {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  height: 30px;
  padding: 0 8px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--ink-soft);
  font-size: var(--text-sm);
  transition: border-color var(--dur-1) ease, background var(--dur-1) ease,
    color var(--dur-1) ease, transform var(--dur-1) ease;
}

.wizard__version:hover {
  border-color: var(--line-strong);
  background: var(--hover);
  color: var(--walnut-deep);
  transform: translateY(-1px);
}

.wizard__version:active {
  transform: translateY(0);
}

.wizard__version:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--moss) 55%, transparent);
  outline-offset: 1px;
}

.wizard__version-id {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  line-height: 1;
}

.wizard__version-check {
  flex-shrink: 0;
  color: var(--moss);
}

.wizard__version--active {
  border-color: var(--moss);
  background: var(--moss-soft);
  color: var(--walnut-deep);
  box-shadow: inset 0 1px 2px rgba(94, 123, 73, 0.16);
}

.wizard__hint {
  margin: 0;
  font-size: var(--text-sm);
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
