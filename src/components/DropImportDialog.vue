<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { api, type DroppedItem, type MmcPreview, type PackPreview } from "../api";
import { loaderLabel } from "../utils";
import AppIcon from "./AppIcon.vue";
import type { IconName } from "../icons";
import WoodButton from "./WoodButton.vue";
import WoodModal from "./WoodModal.vue";
import WoodInput from "./WoodInput.vue";
import WoodSelect from "./WoodSelect.vue";
import WoodToggle from "./WoodToggle.vue";
import {
  enqueueJob,
  importModpack,
  notify,
  refreshConfig,
  refreshInstalled,
  refreshInstanceMetas,
  selectedVersion,
  store,
} from "../store";

const props = defineProps<{ items: DroppedItem[] }>();
const emit = defineEmits<{ (e: "close"): void; (e: "done"): void }>();

const ICONS: Record<string, IconName> = {
  mods: "grid",
  resourcepacks: "resourcepack",
  shaderpacks: "shader",
  datapacks: "database",
  saves: "world",
  schematics: "layers",
  modpack: "package",
  mmcinstance: "package",
};

const kindOptions = [
  { value: "mods", label: "模组" },
  { value: "resourcepacks", label: "资源包" },
  { value: "shaderpacks", label: "光影包" },
  { value: "datapacks", label: "数据包" },
  { value: "saves", label: "存档" },
  { value: "schematics", label: "投影文件" },
];

const versions = computed(() =>
  store.installed
    .filter((item) => !item.dependency)
    .map((item) => {
      const meta = store.metas[item.id];
      const name = meta?.display_name?.trim();
      return {
        value: item.id,
        label: name && name !== item.id ? `${name}（${item.id}）` : item.id,
      };
    })
);

const target = ref(
  store.instanceId ?? selectedVersion.value?.id ?? versions.value[0]?.value ?? ""
);
const overrides = ref<Record<string, string>>({});
const busy = ref(false);

const content = computed(() =>
  props.items.filter((item) => item.kind !== "modpack" && item.kind !== "mmcinstance")
);
const packs = computed(() => props.items.filter((item) => item.kind === "modpack"));
const mmcInstances = computed(() =>
  props.items.filter((item) => item.kind === "mmcinstance")
);
const unknown = computed(() => content.value.filter((item) => item.kind === "unknown"));

/// 拖入的整合包要判断是客户端包还是服务端包，服务端包直接解压到服务端目录
const packMeta = ref<Record<string, PackPreview | null>>({});

watch(
  packs,
  async (list) => {
    for (const pack of list) {
      if (packMeta.value[pack.path] !== undefined) continue;
      try {
        const preview = await api.modpackInspect(pack.path);
        packMeta.value = { ...packMeta.value, [pack.path]: preview };
      } catch {
        packMeta.value = { ...packMeta.value, [pack.path]: null };
      }
    }
  },
  { immediate: true }
);

function isServerPack(item: DroppedItem) {
  return packMeta.value[item.path]?.server_like === true;
}

/// 整合包条目上显示加载器；装不了的带「（暂不支持）」
function loaderOf(item: DroppedItem): string | null {
  const preview = packMeta.value[item.path];
  return preview && !isServerPack(item) ? loaderLabel(preview.loader) : null;
}

const clientPacks = computed(() => packs.value.filter((item) => !isServerPack(item)));
const serverPacks = computed(() => packs.value.filter((item) => isServerPack(item)));

/// 清单里标记为可选的文件总数。默认不装：可选项常是互斥的备选，全装可能冲突
const installOptional = ref(false);
/// 版本文件夹（实例目录）是否保留中文名；默认只保留 ASCII
const chineseId = ref(false);
const optionalTotal = computed(() =>
  clientPacks.value.reduce(
    (sum, item) => sum + (packMeta.value[item.path]?.optional_count ?? 0),
    0
  )
);

/// 用了启动器装不了的加载器的包：按原版导入并保留文件，先在这里说清楚
const unsupportedLoaders = computed(() =>
  Array.from(
    new Set(
      clientPacks.value
        .map((item) => packMeta.value[item.path])
        .filter((preview): preview is PackPreview => !!preview && !preview.loader_supported)
        .map((preview) => loaderLabel(preview.loader))
    )
  )
);

/// 整合包实例名称，默认取清单解析出的名字，用户可以改
const packNames = ref<Record<string, string>>({});

watch(
  packMeta,
  (map) => {
    for (const pack of clientPacks.value) {
      if (packNames.value[pack.path] !== undefined) continue;
      const preview = map[pack.path];
      if (!preview) continue;
      packNames.value = { ...packNames.value, [pack.path]: preview.name };
    }
  },
  { immediate: true }
);

/// Prism / MultiMC 实例：组件表与文件数来自后端预览
const mmcMeta = ref<Record<string, MmcPreview | null>>({});

watch(
  mmcInstances,
  async (list) => {
    for (const instance of list) {
      if (mmcMeta.value[instance.path] !== undefined) continue;
      try {
        const preview = await api.mmcInspect(instance.path);
        mmcMeta.value = { ...mmcMeta.value, [instance.path]: preview };
      } catch {
        mmcMeta.value = { ...mmcMeta.value, [instance.path]: null };
      }
    }
  },
  { immediate: true }
);

const mmcNames = ref<Record<string, string>>({});

watch(
  mmcMeta,
  (map) => {
    for (const instance of mmcInstances.value) {
      if (mmcNames.value[instance.path] !== undefined) continue;
      const preview = map[instance.path];
      if (!preview) continue;
      mmcNames.value = { ...mmcNames.value, [instance.path]: preview.name };
    }
  },
  { immediate: true }
);

function mmcOf(item: DroppedItem): MmcPreview | null {
  return mmcMeta.value[item.path] ?? null;
}

/// 有组件装不了时按钮改成「仅导入文件」
const mmcHasUnsupported = computed(() =>
  mmcInstances.value.some((item) =>
    mmcMeta.value[item.path]?.components.some((component) => !component.supported)
  )
);

/// 未识别的条目要等用户选好分类才能导入
const unresolved = computed(() => unknown.value.filter((item) => !overrides.value[item.path]));
const canInstall = computed(
  () => !!target.value && content.value.length > 0 && unresolved.value.length === 0
);

function kindOf(item: DroppedItem) {
  return item.kind === "unknown" ? overrides.value[item.path] ?? "" : item.kind;
}

async function installContent() {
  if (!canInstall.value || busy.value) return;
  busy.value = true;
  try {
    let count = 0;
    const installed: string[] = [];
    const failed: string[] = [];
    const unresolved: string[] = [];
    for (const item of content.value) {
      const kind = kindOf(item);
      if (!kind) continue;
      if (kind === "mods") {
        // 模组走带前置检测的通道，装完会自动补齐 Fabric API 之类的必需依赖
        const result = await enqueueJob({
          title: `导入模组 · ${item.file_name}`,
          stage: "install",
          message: "正在导入模组…",
          errorPrefix: "导入模组失败",
          key: `import-mod:${item.path}`,
          run: (jobId) => api.instanceImportMods(target.value, [item.path], jobId),
        });
        if (!result) continue;
        count += result.imported;
        installed.push(...result.dependencies.installed);
        failed.push(...result.dependencies.failed);
        unresolved.push(...result.dependencies.unresolved);
      } else {
        count += await api.instanceImportFiles(target.value, kind, [item.path]);
      }
    }
    await refreshInstanceMetas();
    store.contentRevision += 1;

    const notes: string[] = [];
    if (installed.length) notes.push(`已自动补齐前置 ${Array.from(new Set(installed)).join("、")}`);
    if (failed.length) notes.push(`前置下载失败：${Array.from(new Set(failed)).join("、")}`);
    if (unresolved.length) notes.push(`未能自动安装的前置：${Array.from(new Set(unresolved)).join("、")}`);
    notify(
      `已导入 ${count} 项到 ${target.value}${notes.length ? `，${notes.join("；")}` : ""}`,
      unresolved.length || failed.length ? "err" : "ok"
    );
    emit("done");
  } catch (err) {
    notify(`导入失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
}

async function importPacks() {
  if (!clientPacks.value.length || busy.value) return;
  busy.value = true;
  try {
    let last: string | null = null;
    for (const pack of clientPacks.value) {
      const name = packNames.value[pack.path]?.trim() || "";
      const result = await importModpack(
        pack.path,
        {
          parent_version: target.value || null,
          instance_name: name || null,
          install_optional: installOptional.value,
          chinese_id: chineseId.value
        },
        name || pack.file_name
      );
      if (result) last = result.instance_id;
    }
    if (last) emit("done");
  } finally {
    busy.value = false;
  }
}

/// Prism / MultiMC 实例：作为新实例导入，加载器在后台按组件自动安装
async function importMmc() {
  if (!mmcInstances.value.length || busy.value) return;
  busy.value = true;
  try {
    let last: string | null = null;
    for (const instance of mmcInstances.value) {
      const preview = mmcOf(instance);
      const name = mmcNames.value[instance.path]?.trim() || "";
      const result = await enqueueJob({
        title: `导入 Prism 实例 · ${name || instance.file_name}`,
        stage: "install",
        message: `准备导入 ${name || instance.file_name}…`,
        errorPrefix: "导入实例失败",
        key: `mmc-import:${instance.path}`,
        run: async (jobId, job) => {
          let outcome;
          try {
            outcome = await api.mmcImport(
              instance.path,
              preview?.suggested_id ?? null,
              name || null,
              jobId
            );
          } catch (err) {
            // 缺 Java 时弹一键安装，装完让用户重新拖入
            const required = String(err).match(/NEED_JAVA:(\d+)/)?.[1];
            if (required) {
              store.javaPrompt = {
                kind: "missing",
                message: `导入该实例需要 Java ${required}，安装完成后请重新拖入导入`,
                required: Number(required),
              };
              throw new Error(`需要 Java ${required}，请先安装后重试`);
            }
            throw err;
          }
          await refreshInstalled();
          await refreshConfig();
          await refreshInstanceMetas();
          store.contentRevision += 1;
          job.notes = outcome.warnings;
          notify(`已导入 ${outcome.display_name}（${outcome.installed_files} 个文件）`);
          return outcome;
        },
      });
      if (result) last = result.instance_id;
    }
    if (last) emit("done");
  } finally {
    busy.value = false;
  }
}

/// 服务端整合包：解压到 docl-servers，之后在联机页开服
async function importServerPacks() {
  if (!serverPacks.value.length || busy.value) return;
  busy.value = true;
  try {
    const done: string[] = [];
    let needsInstall = false;
    for (const pack of serverPacks.value) {
      const preview = packMeta.value[pack.path];
      store.installingId = `服务端 · ${pack.file_name}`;
      try {
        const result = await api.serverPackImport(
          pack.path,
          preview?.name || pack.file_name,
          preview?.suggested_id || "",
          null,
          null
        );
        done.push(result.name);
        if (result.needs_install) needsInstall = true;
      } finally {
        store.installingId = null;
      }
    }
    if (done.length) {
      notify(
        needsInstall
          ? `${done.join("、")} 已导入；首次开服会自动安装加载器（需下载依赖）`
          : `${done.join("、")} 已就绪，可在联机页一键开服`
      );
      emit("done");
    }
  } catch (err) {
    notify(`导入服务端失败：${String(err)}`, "err");
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <WoodModal title="导入文件" :width="540" @close="emit('close')">
    <p class="hint">已自动识别文件类型，确认后装到所选版本。整合包会作为新实例导入。</p>

    <ul class="drop-list">
      <li
        v-for="item in items"
        :key="item.path"
        class="drop-item"
        :class="{ 'drop-item--pack': item.kind === 'modpack' || item.kind === 'mmcinstance' }"
      >
        <span class="drop-item__icon">
          <AppIcon :name="ICONS[item.kind] ?? 'package'" :size="16" />
        </span>
        <div class="drop-item__text">
          <strong class="drop-item__name" :title="item.file_name">{{ item.file_name }}</strong>
          <span class="drop-item__meta">
            {{ item.label }}<template v-if="item.detail"> · {{ item.detail }}</template>
            <template v-if="loaderOf(item)"> · {{ loaderOf(item) }}</template>
            <template v-if="isServerPack(item)"> · 服务端整合包</template>
          </span>
          <div
            v-if="item.kind === 'modpack' && packMeta[item.path] && !isServerPack(item)"
            class="pack-name"
          >
            <WoodInput
              v-model="packNames[item.path]"
              :disabled="busy"
              placeholder="整合包名称"
            />
          </div>
          <template v-if="item.kind === 'mmcinstance'">
            <span v-if="mmcOf(item)" class="drop-item__meta">
              {{ mmcOf(item)?.game_version }} · {{ loaderLabel(mmcOf(item)?.loader ?? "") }}
              · {{ mmcOf(item)?.components.length }} 个组件 · {{ mmcOf(item)?.file_count }} 个文件
            </span>
            <span
              v-for="(warning, index) in mmcOf(item)?.warnings ?? []"
              :key="index"
              class="warn-line"
            >{{ warning }}</span>
            <div v-if="mmcOf(item)" class="pack-name">
              <WoodInput
                v-model="mmcNames[item.path]"
                :disabled="busy"
                placeholder="实例名称"
              />
            </div>
          </template>
        </div>
        <span v-if="isServerPack(item)" class="tag tag--grass">服务端</span>
        <div v-if="item.kind === 'unknown'" class="drop-item__override">
          <WoodSelect
            v-model="overrides[item.path]"
            :options="kindOptions"
          />
        </div>
      </li>
    </ul>

    <div v-if="clientPacks.length && optionalTotal" class="optional">
      <div class="optional__text">
        <strong>安装可选文件</strong>
        <span>
          清单里有 {{ optionalTotal }} 个可选文件，默认不装；可选项常是互斥的备选，全装可能冲突
        </span>
      </div>
      <WoodToggle v-model="installOptional" :disabled="busy" />
    </div>

    <div v-if="clientPacks.length" class="optional">
      <div class="optional__text">
        <strong>版本文件夹显示中文</strong>
        <span>
          开启后在 .minecraft/versions 下用带中文的目录名（更直观）；部分非中文系统区域下
          Java 不认中文路径，启动前会给出提示，遇到问题请关闭本开关改用英文目录重新导入
        </span>
      </div>
      <WoodToggle v-model="chineseId" :disabled="busy" />
    </div>

    <p v-if="unsupportedLoaders.length" class="warn">
      其中有整合包使用{{ unsupportedLoaders.join("、") }}，启动器暂不支持自动安装：会按原版导入并保留全部文件，直接启动不会加载模组。
    </p>

    <div v-if="content.length" class="target">
      <span class="target__label">安装到</span>
      <WoodSelect
        v-model="target"
        :options="versions"
        :disabled="busy"
      />
    </div>

    <p class="supported">可拖入：模组、资源包、光影、数据包、存档、投影文件、整合包（.zip / .mrpack / .jar）、Prism / MultiMC 实例</p>

    <template #footer>
      <span class="footnote">
        {{
          serverPacks.length
            ? "服务端包会解压到服务端目录，装好可在联机页开服"
            : clientPacks.length
              ? "客户端整合包将创建新实例"
              : mmcInstances.length
                ? "Prism / MultiMC 实例将创建新实例"
                : ""
        }}
      </span>
      <div class="actions">
        <WoodButton variant="ghost" :disabled="busy" @click="emit('close')">取消</WoodButton>
        <WoodButton
          v-if="mmcInstances.length"
          variant="soft"
          :disabled="busy"
          @click="importMmc"
        >
          {{ busy ? "导入中…" : `${mmcHasUnsupported ? "仅导入文件" : "导入为实例"} (${mmcInstances.length})` }}
        </WoodButton>
        <WoodButton
          v-if="clientPacks.length"
          variant="soft"
          :disabled="busy"
          @click="importPacks"
        >
          {{ busy ? "导入中…" : `作为整合包导入 (${clientPacks.length})` }}
        </WoodButton>
        <WoodButton
          v-if="serverPacks.length"
          variant="soft"
          :disabled="busy"
          @click="importServerPacks"
        >
          {{ busy ? "导入中…" : `导入为服务端 (${serverPacks.length})` }}
        </WoodButton>
        <WoodButton
          v-if="content.length"
          variant="primary"
          :disabled="busy || !canInstall"
          @click="installContent"
        >
          {{ busy ? "导入中…" : `导入到所选版本 (${content.length})` }}
        </WoodButton>
      </div>
    </template>
  </WoodModal>
</template>

<style scoped>
.hint {
  margin: 0 0 12px;
  font-size: var(--text-base);
  color: var(--muted);
  line-height: 1.6;
}

.drop-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin: 0 0 14px;
  padding: 0;
  max-height: 280px;
  overflow-y: auto;
}

.drop-item {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: 10px 12px;
  border-radius: 0;
  border: 1px solid var(--line);
  background: var(--panel-2);
  /* 列表行做成浅凹槽 */
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.06);
}

.drop-item--pack {
  border-color: color-mix(in srgb, var(--moss) 42%, var(--line-strong));
  background: var(--moss-soft);
}

.drop-item__icon {
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  border-radius: 0;
  border-style: solid;
  border-width: 1px;
  border-top-color: color-mix(in srgb, var(--line-strong) 62%, #000);
  border-left-color: color-mix(in srgb, var(--line-strong) 62%, #000);
  border-right-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  background: var(--panel);
  color: var(--moss);
  flex-shrink: 0;
}

.drop-item__text {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1;
}

.drop-item__name {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.drop-item__meta {
  font-size: var(--text-sm);
  color: var(--muted);
}

.warn-line {
  font-size: var(--text-sm);
  color: var(--ink-soft);
  line-height: 1.5;
}

.drop-item__override {
  width: 130px;
  flex-shrink: 0;
}

.pack-name {
  margin-top: 5px;
}

.pack-name :deep(.input) {
  height: 30px;
  padding: 0 10px;
  font-size: var(--text-base);
}

.target {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  margin-bottom: 10px;
}

.target__label {
  flex-shrink: 0;
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--ink-soft);
}

.target :deep(.select) {
  flex: 1;
  min-width: 0;
}

.supported {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

.optional {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  margin-bottom: 10px;
}

.optional__text {
  display: flex;
  flex-direction: column;
  gap: 3px;
  flex: 1;
  min-width: 0;
}

.optional__text strong {
  font-size: var(--text-base);
  color: var(--ink-soft);
}

.optional__text span {
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

.warn {
  margin: 0 0 10px;
  padding: 7px 10px;
  font-size: var(--text-sm);
  color: var(--ink-soft);
  line-height: 1.6;
  background: color-mix(in srgb, var(--amber) 10%, var(--panel));
  border-left: 2px solid var(--amber);
}

.footnote {
  flex: 1;
  font-size: var(--text-sm);
  color: var(--muted);
}

.actions {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}
</style>
