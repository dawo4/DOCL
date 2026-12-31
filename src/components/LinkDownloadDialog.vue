<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from "vue";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { api, openExternal, openFolder, type LinkMeta, type LinkResult, type SegmentProgress } from "../api";
import { loadProxiedImage } from "../imageCache";
import AppIcon from "./AppIcon.vue";
import WoodButton from "./WoodButton.vue";
import WoodInput from "./WoodInput.vue";
import WoodModal from "./WoodModal.vue";
import WoodSlider from "./WoodSlider.vue";
import WoodToggle from "./WoodToggle.vue";
import {
  downloadLink,
  downloadTorrent,
  importDownloaded,
  notify,
  saveConfig,
  store,
} from "../store";
import { formatBytes } from "../utils";

const emit = defineEmits<{ (e: "close"): void }>();

const url = ref("");
const busy = ref(false);
const error = ref("");
const meta = ref<LinkMeta | null>(null);
const dir = ref(store.config?.link_download_dir ?? "");
const downloading = ref(false);
const result = ref<LinkResult | null>(null);

const smartEnabled = computed(() => store.config?.link_smart_detect ?? false);
const instanceLabel = computed(() => store.instanceId ?? "当前实例");
const btEnabled = computed(() => store.config?.bt_enabled ?? false);
const isTorrent = computed(() => meta.value?.kind === "torrent");

/// 当前链接任务：入队后按去重键找到它，实时读取「连接详情」
const activeJob = computed(() => {
  if (!downloading.value || !meta.value) return null;
  const key = `link:${meta.value.url}`;
  return (
    store.jobs.find(
      (job) =>
        job.key === key &&
        (job.status === "queued" || job.status === "running" || job.status === "paused")
    ) ?? null
  );
});
const live = computed(() => activeJob.value?.progress ?? null);
const liveOpen = ref(true);
const liveQueued = computed(() => activeJob.value?.status === "queued");
const showLive = computed(() => downloading.value && !isTorrent.value && !!activeJob.value);

/// 分段明细；单连接任务没有分段时按整体进度合成一行，仍能看出当前速度
const liveSegments = computed<SegmentProgress[]>(() => {
  const p = live.value;
  if (!p) return [];
  if (p.segments?.length) return p.segments;
  if (p.bytes_total > 0) {
    return [
      {
        index: 0,
        start: 0,
        end: p.bytes_total - 1,
        done: p.bytes_done,
        speed: p.bytes_per_sec,
      },
    ];
  }
  return [];
});

const liveHeadline = computed(() => {
  const job = activeJob.value;
  const p = live.value;
  if (!job || !p) return "";
  if (job.status === "queued") return "排队中";
  const parts = [`${Math.max(1, liveSegments.value.length)} 个连接`];
  if (job.status === "paused" || p.paused) parts.push("已暂停");
  else if (p.bytes_per_sec > 0) parts.push(`${formatBytes(p.bytes_per_sec)}/s`);
  return parts.join(" · ");
});

const liveStats = computed(() => {
  const p = live.value;
  if (!p) return [] as { label: string; value: string }[];
  const stats: { label: string; value: string }[] = [];
  stats.push({
    label: "总速度",
    value: p.paused ? "已暂停" : `${formatBytes(p.bytes_per_sec)}/s`,
  });
  stats.push({
    label: "已下载",
    value:
      p.bytes_total > 0
        ? `${formatBytes(p.bytes_done)} / ${formatBytes(p.bytes_total)}`
        : formatBytes(p.bytes_done),
  });
  if (p.bytes_total > 0) {
    stats.push({
      label: "剩余",
      value: formatBytes(Math.max(0, p.bytes_total - p.bytes_done)),
    });
  }
  stats.push({
    label: "限速",
    value: p.speed_limit > 0 ? `${formatBytes(p.speed_limit)}/s` : "关闭",
  });
  if (p.disk_free > 0) {
    stats.push({ label: "可用磁盘", value: formatBytes(p.disk_free) });
  }
  return stats;
});

function segmentTotal(seg: SegmentProgress) {
  return seg.end - seg.start + 1;
}

function segmentRange(seg: SegmentProgress) {
  return `${formatBytes(seg.start)} – ${formatBytes(seg.end)}`;
}

function segmentSpeed(seg: SegmentProgress) {
  if (seg.done >= segmentTotal(seg)) return "已完成";
  if (live.value?.paused || activeJob.value?.status === "paused") return "已暂停";
  if (seg.speed > 0) return `${formatBytes(seg.speed)}/s`;
  return "等待数据…";
}

/// 项目图标走后端图片代理，避免外链图片被墙或触发防盗链
const projectIconSrc = ref("");
watch(
  () => meta.value?.project_icon ?? "",
  async (icon) => {
    projectIconSrc.value = "";
    if (!icon) return;
    try {
      const data = await loadProxiedImage(icon);
      if (meta.value?.project_icon === icon) projectIconSrc.value = data;
    } catch {
      // 加载失败时回退到默认图标
    }
  },
  { immediate: true }
);

function releaseTypeLabel(type: number) {
  if (type === 1) return "正式版";
  if (type === 2) return "Beta";
  if (type === 3) return "Alpha";
  return "";
}

/// 解析结果卡片里的补充信息：项目页显示作者/版本/游戏版本/加载器等，直链显示来源与最终地址
const metaFacts = computed(() => {
  const item = meta.value;
  if (!item) return [] as { label: string; value: string; mono?: boolean }[];
  const facts: { label: string; value: string; mono?: boolean }[] = [];
  if (item.project_author) facts.push({ label: "作者", value: item.project_author });
  const source = [item.source_label, item.host].filter((value) => !!value).join(" · ");
  if (source) facts.push({ label: "来源", value: source });
  if (item.version_name) facts.push({ label: "版本", value: item.version_name });
  if (item.game_versions.length) {
    facts.push({ label: "游戏版本", value: item.game_versions.join(" / ") });
  }
  if (item.loaders.length) facts.push({ label: "加载器", value: item.loaders.join(" / ") });
  const release = releaseTypeLabel(item.release_type);
  if (release) facts.push({ label: "发布类型", value: release });
  if (item.file_date) facts.push({ label: "发布时间", value: item.file_date.slice(0, 10) });
  if (item.dependencies > 0) facts.push({ label: "前置", value: `${item.dependencies} 项` });
  if (item.info_hash) facts.push({ label: "Info Hash", value: item.info_hash, mono: true });
  if (!item.project_name && item.kind !== "torrent" && item.final_url) {
    facts.push({ label: "最终地址", value: item.final_url, mono: true });
  }
  return facts;
});

function openProject() {
  const url = meta.value?.project_url;
  if (url) void openExternal(url);
}

/// 下载目标目录：本次指定的优先，其次默认目录。用它决定「打开」能否点，
/// 不必等下载完成——用户常常只是想先去目录里看看
const browseDir = computed(() =>
  (dir.value.trim() || store.config?.link_download_dir || "").trim()
);

/// 下载设置直接放在弹窗里，改完就走，不用再跳到设置页
const settingsOpen = ref(false);
const settings = reactive({
  link_download_dir: store.config?.link_download_dir ?? "",
  link_segments: store.config?.link_segments ?? 8,
  link_smart_detect: store.config?.link_smart_detect ?? false,
  link_max_size_mb: store.config?.link_max_size_mb ?? 0,
  link_domain_blacklist: store.config?.link_domain_blacklist ?? "",
  bt_enabled: store.config?.bt_enabled ?? false,
  bt_download_dir: store.config?.bt_download_dir ?? "",
  bt_down_limit: store.config?.bt_down_limit ?? 0,
  bt_up_limit: store.config?.bt_up_limit ?? 0,
});
const settingsHint = computed(() => {
  const parts = [`最多 ${settings.link_segments} 连接`];
  if (settings.link_smart_detect) parts.push("智能识别");
  if (settings.bt_enabled) parts.push("BT 已启用");
  return parts.join(" · ");
});

/// 输入框每敲一个字都保存会把磁盘和 Java 刷新打满，等停手 500ms 再落盘
let settingsTimer: number | undefined;
function flushSettings() {
  if (settingsTimer) {
    window.clearTimeout(settingsTimer);
    settingsTimer = undefined;
  }
  return saveConfig({ ...settings });
}
watch(
  settings,
  () => {
    if (settingsTimer) window.clearTimeout(settingsTimer);
    settingsTimer = window.setTimeout(() => void flushSettings(), 500);
  },
  { deep: true }
);
// 开关类改动立即保存：紧接着点「开始下载」时不能还用旧值
watch([() => settings.bt_enabled, () => settings.link_smart_detect], () => void flushSettings());
onBeforeUnmount(() => {
  if (settingsTimer) void flushSettings();
});

/// 下载完成后可以直接放进实例的内容类型
const importable = ["mods", "resourcepacks", "shaderpacks", "datapacks", "schematics", "saves"];
const canImport = computed(
  () =>
    smartEnabled.value &&
    !!store.instanceId &&
    !!result.value &&
    importable.includes(result.value.kind)
);

/// 解析请求序号：连按回车时只接受最后一次的结果
let probeToken = 0;

async function probe() {
  const value = url.value.trim();
  if (!value) {
    error.value = "请先粘贴下载链接";
    return;
  }
  if (busy.value) return;
  const token = ++probeToken;
  busy.value = true;
  error.value = "";
  meta.value = null;
  result.value = null;
  try {
    const parsed = await api.linkProbe(value, store.instanceId);
    if (token !== probeToken) return;
    meta.value = parsed;
    if (!dir.value.trim()) {
      dir.value = store.config?.link_download_dir ?? "";
    }
  } catch (err) {
    if (token !== probeToken) return;
    error.value = String(err);
  } finally {
    if (token === probeToken) busy.value = false;
  }
}

async function chooseDir() {
  const picked = await openDialog({
    directory: true,
    multiple: false,
    title: "选择下载保存目录",
  });
  if (typeof picked === "string") dir.value = picked;
}

async function chooseSettingsDir(key: "link_download_dir" | "bt_download_dir", title: string) {
  const picked = await openDialog({ directory: true, multiple: false, title });
  if (typeof picked !== "string") return;
  settings[key] = picked;
  // 本次下载目录还没单独指定时，跟着新的默认目录走
  if (key === "link_download_dir" && !dir.value.trim()) dir.value = picked;
}

/// 限速输入只收非负整数 KB/s；上限 1 GB/s，挡住手滑多按几位
function setLimit(key: "bt_down_limit" | "bt_up_limit", value: string) {
  settings[key] = Math.min(1048576, Math.max(0, Math.floor(Number(value) || 0)));
}

async function start() {
  if (!meta.value || downloading.value) return;
  // 设置刚改过还没落盘时先等一次，否则后端读到的仍是旧开关
  if (settingsTimer) await flushSettings();
  if (meta.value.kind === "torrent" && !btEnabled.value) {
    error.value = "BT 下载未启用：展开上方「下载设置」打开 BT 下载后再试";
    settingsOpen.value = true;
    return;
  }
  downloading.value = true;
  liveOpen.value = true;
  error.value = "";
  try {
    if (meta.value.kind === "torrent") {
      const torrent = await downloadTorrent(
        meta.value.url,
        meta.value.file_name,
        dir.value.trim() || undefined
      );
      if (!torrent) {
        error.value = "BT 任务已取消或失败，可在下载任务面板查看";
        return;
      }
      // 复用同一个结果面板：BT 只保存文件，不提供「安装到实例」
      result.value = {
        path: torrent.path,
        file_name: torrent.name,
        size: torrent.size,
        kind: "torrent",
        label: `BT 下载（${torrent.files} 个文件）`,
        sha1: "",
        segments: 1,
      };
      return;
    }
    const job = await downloadLink(
      meta.value.url,
      meta.value.file_name,
      dir.value.trim() || undefined,
      store.instanceId
    );
    if (job) {
      result.value = job;
    } else {
      error.value = "任务已取消或失败，可在下载任务面板查看";
    }
  } catch (err) {
    error.value = String(err);
  } finally {
    downloading.value = false;
  }
}

function install() {
  if (!result.value || !store.instanceId) return;
  void importDownloaded(store.instanceId, result.value.path, result.value.kind, result.value.label);
  notify(`已加入安装任务：${result.value.label}`);
  emit("close");
}

function openDir() {
  const path = result.value?.path;
  if (!path) return;
  const parent = path.replace(/[\\/][^\\/]+$/, "");
  void openFolder(parent);
}

async function copyPath() {
  if (!result.value) return;
  try {
    await navigator.clipboard.writeText(result.value.path);
    notify("路径已复制");
  } catch {
    notify("复制失败，请手动选择路径", "err");
  }
}

function reset() {
  meta.value = null;
  result.value = null;
  error.value = "";
}

/// 从剪贴板直接读链接：拖入 URL 时 WebView2 只给文件路径，拿不到文本，
/// 所以多给一个显式入口；读到后顺手解析，省一次点击
async function pasteFromClipboard() {
  try {
    const text = (await navigator.clipboard.readText()).trim();
    if (!text) {
      notify("剪贴板是空的", "err");
      return;
    }
    if (!/^(https?:\/\/|magnet:\?)/i.test(text)) {
      notify("剪贴板内容不是 http(s) 链接或磁力链接", "err");
      return;
    }
    url.value = text;
    await probe();
  } catch (err) {
    notify(`读取剪贴板失败：${String(err)}`, "err");
  }
}

function typeHint(item: LinkMeta) {
  if (item.kind === "archive") return "压缩包（下载后自动识别类型）";
  if (item.kind === "torrent") {
    return "BT 种子 · 磁力链接（可在上方下载设置里启用 BT）";
  }
  return `${item.label} · ${item.content_type || "未知类型"}`;
}
</script>

<template>
  <WoodModal title="链接下载" :width="640" @close="emit('close')">
    <div class="link-dl">
      <div class="link-dl__row">
        <WoodInput
          v-model="url"
          mono
          placeholder="粘贴任意 http(s) 链接或 magnet 磁力链接"
          @keyup.enter="probe"
        />
        <WoodButton
          variant="ghost"
          size="sm"
          :disabled="busy"
          title="从剪贴板读取链接并解析"
          @click="pasteFromClipboard"
        >
          <AppIcon name="paste" :size="14" />
          粘贴
        </WoodButton>
        <WoodButton variant="soft" size="sm" :disabled="busy" @click="probe">
          <AppIcon name="link" :size="14" />
          {{ busy ? "解析中…" : "解析" }}
        </WoodButton>
      </div>

      <button
        class="link-dl__settings-toggle"
        :class="{ 'link-dl__settings-toggle--open': settingsOpen }"
        @click="settingsOpen = !settingsOpen"
      >
        <AppIcon name="settings" :size="13" />
        下载设置
        <span class="muted small">{{ settingsHint }}</span>
        <span class="link-dl__chev" />
      </button>

      <div v-if="settingsOpen" class="link-dl__settings">
        <div class="link-dl__set-row">
          <span class="link-dl__label">默认目录</span>
          <div class="link-dl__dir">
            <WoodInput
              v-model="settings.link_download_dir"
              mono
              placeholder="留空使用数据目录下的 downloads"
            />
            <WoodButton
              variant="ghost"
              size="sm"
              @click="chooseSettingsDir('link_download_dir', '选择链接下载保存目录')"
            >
              <AppIcon name="folder" :size="13" />
              选择
            </WoodButton>
          </div>
        </div>

        <div class="link-dl__set-row">
          <span class="link-dl__label">最大分块连接</span>
          <div class="link-dl__set-slider">
            <WoodSlider v-model="settings.link_segments" :min="1" :max="128" :step="1" />
            <span class="muted small mono">{{ settings.link_segments }}</span>
          </div>
        </div>
        <p class="link-dl__set-hint muted small">
          按下载的文件大小自行调整：文件越大可开得越多（最高 128），小文件多开只会增加合并与磁盘开销；小于 4 MB 的文件不分块。
        </p>

        <div class="link-dl__set-row">
          <span class="link-dl__label">智能识别</span>
          <WoodToggle v-model="settings.link_smart_detect" />
        </div>

        <div class="link-dl__set-row">
          <span class="link-dl__label">大小上限</span>
          <div class="link-dl__set-inline">
            <WoodInput
              type="number"
              :model-value="String(settings.link_max_size_mb)"
              placeholder="0"
              @update:model-value="
                settings.link_max_size_mb = Math.min(
                  102400,
                  Math.max(0, Math.floor(Number($event) || 0))
                )
              "
            />
            <span class="muted small">MB，0 不限</span>
          </div>
        </div>

        <div class="link-dl__set-row">
          <span class="link-dl__label">域名黑名单</span>
          <WoodInput
            v-model="settings.link_domain_blacklist"
            mono
            placeholder="ad.example.com, *.bad.net"
          />
        </div>

        <div class="link-dl__set-sep" />

        <div class="link-dl__set-row">
          <span class="link-dl__label">BT 下载</span>
          <div class="link-dl__set-inline">
            <WoodToggle v-model="settings.bt_enabled" />
            <span class="muted small">Apache-2.0 引擎，会同时上传，完成后停止做种</span>
          </div>
        </div>

        <template v-if="settings.bt_enabled">
          <div class="link-dl__set-row">
            <span class="link-dl__label">BT 目录</span>
            <div class="link-dl__dir">
              <WoodInput
                v-model="settings.bt_download_dir"
                mono
                placeholder="留空跟随默认目录"
              />
              <WoodButton
                variant="ghost"
                size="sm"
                @click="chooseSettingsDir('bt_download_dir', '选择 BT 下载保存目录')"
              >
                <AppIcon name="folder" :size="13" />
                选择
              </WoodButton>
            </div>
          </div>

          <div class="link-dl__set-row">
            <span class="link-dl__label">BT 下载限速</span>
            <div class="link-dl__set-inline">
              <WoodInput
                type="number"
                :model-value="String(settings.bt_down_limit)"
                placeholder="0"
                @update:model-value="setLimit('bt_down_limit', $event)"
              />
              <span class="muted small">KB/s，0 不限</span>
            </div>
          </div>

          <div class="link-dl__set-row">
            <span class="link-dl__label">BT 上传限速</span>
            <div class="link-dl__set-inline">
              <WoodInput
                type="number"
                :model-value="String(settings.bt_up_limit)"
                placeholder="0"
                @update:model-value="setLimit('bt_up_limit', $event)"
              />
              <span class="muted small">KB/s，0 不限</span>
            </div>
          </div>
        </template>
      </div>

      <p v-if="error" class="link-dl__error">{{ error }}</p>

      <div v-if="meta" class="link-dl__card">
        <div class="link-dl__head">
          <span class="link-dl__icon">
            <img v-if="projectIconSrc" :src="projectIconSrc" alt="" class="link-dl__logo" />
            <AppIcon v-else :name="meta.project_name ? 'package' : 'download'" :size="16" />
          </span>
          <div class="link-dl__titles">
            <strong :title="meta.project_name || meta.file_name">
              {{ meta.project_name || meta.file_name }}
            </strong>
            <span class="muted small">
              <template v-if="meta.project_name">{{ meta.file_name }} · </template>
              {{ meta.size ? formatBytes(meta.size) : "大小未知" }} ·
              {{ typeHint(meta) }}
            </span>
          </div>
          <span class="link-dl__range">
            {{ meta.supports_range ? "支持分块" : "单连接" }}
          </span>
        </div>

        <p v-if="meta.project_summary" class="link-dl__summary" :title="meta.project_summary">
          {{ meta.project_summary }}
        </p>
        <div v-if="metaFacts.length" class="link-dl__facts">
          <div v-for="fact in metaFacts" :key="fact.label" class="link-dl__fact">
            <span class="link-dl__fact-label">{{ fact.label }}</span>
            <span
              class="link-dl__fact-value"
              :class="{ mono: fact.mono }"
              :title="fact.value"
            >
              {{ fact.value }}
            </span>
          </div>
        </div>
        <div v-if="meta.project_url" class="link-dl__project-row">
          <WoodButton variant="ghost" size="sm" @click="openProject">
            <AppIcon name="external" :size="12" />
            打开项目主页
          </WoodButton>
        </div>

        <div class="link-dl__field">
          <span class="link-dl__label">保存到</span>
          <div class="link-dl__dir">
            <WoodInput
              v-model="dir"
              mono
              placeholder="留空使用默认下载目录"
            />
            <WoodButton variant="ghost" size="sm" @click="chooseDir">
              <AppIcon name="folder" :size="13" />
              选择
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="!browseDir"
              :title="browseDir ? '打开下载目录' : '还没有设置下载目录'"
              @click="openFolder(browseDir)"
            >
              <AppIcon name="external" :size="13" />
              打开
            </WoodButton>
          </div>
        </div>

        <p v-if="smartEnabled" class="link-dl__hint">
          <AppIcon name="info" :size="12" />
          智能识别已开启：下载完成后可以一键安装到 {{ instanceLabel }}。
        </p>
        <p v-else class="link-dl__hint muted">
          智能识别已关闭：只保存文件，不解析项目页。可在上方「下载设置」里打开。
        </p>
        <template v-if="isTorrent">
          <p v-if="btEnabled" class="link-dl__hint">
            <AppIcon name="info" :size="12" />
            BT 下载会同时向其他节点上传分片，完成后任务自动停止；文件只保存到目录，不会自动安装或执行。
          </p>
          <p v-else class="link-dl__hint muted">
            BT 下载未启用：展开上方「下载设置」打开 BT 下载后再试。
          </p>
        </template>
      </div>

      <div v-if="showLive" class="link-dl__live">
        <button
          class="link-dl__live-toggle"
          :class="{ 'link-dl__live-toggle--open': liveOpen }"
          @click="liveOpen = !liveOpen"
        >
          <AppIcon name="server" :size="13" />
          连接详情
          <span class="muted small">{{ liveHeadline }}</span>
          <span class="link-dl__chev" />
        </button>
        <div v-if="liveOpen" class="link-dl__live-body">
          <p v-if="liveQueued" class="muted small link-dl__live-wait">
            排队中，等待前面的任务完成…
          </p>
          <template v-else>
            <div v-if="liveStats.length" class="link-dl__live-stats">
              <div v-for="stat in liveStats" :key="stat.label" class="link-dl__live-stat">
                <span class="link-dl__live-stat-label">{{ stat.label }}</span>
                <strong class="link-dl__live-stat-value mono">{{ stat.value }}</strong>
              </div>
            </div>
            <div v-if="liveSegments.length" class="link-dl__segs">
              <div v-for="seg in liveSegments" :key="seg.index" class="link-dl__seg">
                <span class="link-dl__seg-index mono">#{{ seg.index + 1 }}</span>
                <span class="link-dl__seg-range mono" :title="segmentRange(seg)">
                  {{ segmentRange(seg) }}
                </span>
                <span
                  class="link-dl__seg-speed mono"
                  :class="{ 'link-dl__seg-speed--done': seg.done >= segmentTotal(seg) }"
                >
                  {{ segmentSpeed(seg) }}
                </span>
              </div>
            </div>
          </template>
        </div>
      </div>

      <div v-if="result" class="link-dl__done">
        <div class="link-dl__done-head">
          <AppIcon name="check" :size="15" />
          <strong>下载完成 · {{ result.label }}</strong>
          <span class="muted small mono">{{ result.segments }} 连接</span>
        </div>
        <p class="link-dl__path mono" :title="result.path">{{ result.path }}</p>
        <div class="link-dl__actions">
          <WoodButton variant="ghost" size="sm" @click="openDir">
            <AppIcon name="folder-open" :size="13" />
            打开文件夹
          </WoodButton>
          <WoodButton variant="ghost" size="sm" @click="copyPath">
            <AppIcon name="copy" :size="13" />
            复制路径
          </WoodButton>
          <WoodButton v-if="canImport" variant="primary" size="sm" @click="install">
            <AppIcon name="install" :size="13" />
            安装到 {{ instanceLabel }}
          </WoodButton>
        </div>
        <p v-if="result.kind === 'modpack'" class="link-dl__hint muted">
          这是整合包，请到「整合包」页用这个文件创建实例。
        </p>
        <p v-else-if="result.kind === 'schematics'" class="link-dl__hint muted">
          投影会直接放进当前实例的 schematics 文件夹，可在「投影」页查看元数据、材料清单和 3D 预览。
        </p>
        <p v-else-if="result.kind === 'torrent'" class="link-dl__hint muted">
          BT 任务已停止做种。文件只保存在下载目录，需要安装的话请到对应页面手动导入。
        </p>
      </div>
    </div>

    <template #footer>
      <WoodButton v-if="result" variant="ghost" size="sm" @click="reset">再下一个</WoodButton>
      <WoodButton variant="ghost" size="sm" @click="emit('close')">关闭</WoodButton>
      <WoodButton
        v-if="meta && !result"
        variant="primary"
        size="sm"
        :disabled="downloading || (isTorrent && !btEnabled)"
        @click="start"
      >
        {{
          downloading
            ? "已加入队列…"
            : isTorrent
              ? "开始 BT 下载"
              : "开始下载"
        }}
      </WoodButton>
    </template>
  </WoodModal>
</template>

<style scoped>
.link-dl {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  min-width: 0;
}

.link-dl__row {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.link-dl__row :deep(.input) {
  flex: 1;
}

/* 下载设置：默认折叠，避免弹窗一打开就一大片表单 */
.link-dl__settings-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
  align-self: flex-start;
  padding: 3px 2px;
  border: 0;
  background: transparent;
  color: var(--ink-soft);
  font-size: var(--text-sm);
}

.link-dl__settings-toggle:hover {
  color: var(--moss);
}

.link-dl__chev {
  width: 6px;
  height: 6px;
  margin-left: 2px;
  border-right: 1.5px solid currentColor;
  border-bottom: 1.5px solid currentColor;
  transform: rotate(45deg) translateY(-1px);
  transition: transform var(--dur-2) var(--ease-out-expo);
}

.link-dl__settings-toggle--open .link-dl__chev {
  transform: rotate(225deg) translateY(-1px);
}

.link-dl__settings {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.link-dl__set-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  min-height: 28px;
}

.link-dl__set-row > :deep(.input),
.link-dl__set-row > .link-dl__dir {
  flex: 1;
  min-width: 0;
}

.link-dl__set-row > .link-dl__label {
  flex: none;
  width: 74px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
}

.link-dl__set-slider {
  display: flex;
  flex: 1;
  align-items: center;
  gap: var(--space-2);
}

.link-dl__set-slider :deep(.slider) {
  flex: 1;
}

.link-dl__set-inline {
  display: flex;
  flex: 1;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
}

.link-dl__set-inline :deep(.input) {
  width: 110px;
}

.link-dl__set-sep {
  height: 1px;
  background: var(--line);
  margin: 2px 0;
}

/* 设置项的补充说明：跟着上一行，与输入区左对齐 */
.link-dl__set-hint {
  margin: -4px 0 0 calc(74px + var(--space-3));
}

.link-dl__error {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--danger);
  word-break: break-all;
}

.link-dl__card {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  padding: 11px 12px;
  background: var(--panel-2);
  border: 1px solid var(--line);
  border-radius: 2px;
}

.link-dl__head {
  display: flex;
  align-items: flex-start;
  gap: var(--space-3);
  min-width: 0;
}

.link-dl__icon {
  flex: none;
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  color: var(--moss);
  background: color-mix(in srgb, var(--moss) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--moss) 26%, var(--line));
}

.link-dl__titles {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.link-dl__titles strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink);
}

.link-dl__logo {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.link-dl__summary {
  display: -webkit-box;
  margin: 0;
  overflow: hidden;
  font-size: var(--text-xs);
  line-height: 1.5;
  color: var(--ink-soft);
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}

.link-dl__facts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px 16px;
  margin: 0;
}

.link-dl__fact {
  display: flex;
  gap: 8px;
  min-width: 0;
  font-size: var(--text-xs);
}

.link-dl__fact-label {
  flex: none;
  width: 56px;
  color: var(--muted);
}

.link-dl__fact-value {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink-soft);
}

.link-dl__project-row {
  display: flex;
  justify-content: flex-end;
}

.link-dl__range {
  flex: none;
  margin-left: auto;
  font-size: var(--text-xs);
  color: var(--muted);
}

.link-dl__field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.link-dl__label {
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--muted);
}

.link-dl__dir {
  display: flex;
  align-items: center;
  gap: var(--space-2);
}

.link-dl__dir :deep(.input) {
  flex: 1;
}

.link-dl__hint {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 0;
  font-size: var(--text-xs);
  color: var(--moss);
}

.link-dl__done {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  padding: 11px 12px;
  background: color-mix(in srgb, var(--moss) 7%, var(--panel-2));
  border: 1px solid color-mix(in srgb, var(--moss) 28%, var(--line));
  border-radius: 2px;
}

.link-dl__done-head {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--moss);
}

.link-dl__done-head strong {
  color: var(--ink);
}

.link-dl__done-head .muted {
  margin-left: auto;
}

.link-dl__path {
  margin: 0;
  font-size: var(--text-xs);
  color: var(--muted);
  word-break: break-all;
}

.link-dl__actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

/* 连接详情：下载进行中展示分段区间、实时速度、剩余大小、限速与磁盘空间 */
.link-dl__live {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 9px 12px 11px;
  background: var(--panel-2);
  border: 1px solid var(--line);
  border-radius: 2px;
}

.link-dl__live-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 2px 0;
  border: 0;
  background: transparent;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  text-align: left;
}

.link-dl__live-toggle:hover {
  color: var(--moss);
}

.link-dl__live-toggle .muted {
  margin-left: auto;
  font-weight: 400;
}

.link-dl__live-toggle--open .link-dl__chev {
  transform: rotate(225deg) translateY(-1px);
}

.link-dl__live-body {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.link-dl__live-wait {
  margin: 0;
}

.link-dl__live-stats {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 18px;
}

.link-dl__live-stat {
  display: flex;
  align-items: baseline;
  gap: 6px;
  font-size: var(--text-xs);
}

.link-dl__live-stat-label {
  color: var(--muted);
}

.link-dl__live-stat-value {
  color: var(--ink);
  font-weight: 600;
}

.link-dl__segs {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 4px 10px;
  max-height: 148px;
  overflow-y: auto;
  padding-right: 2px;
}

.link-dl__seg {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  padding: 3px 6px;
  background: color-mix(in srgb, var(--ink) 4%, transparent);
  border: 1px solid var(--line);
  border-radius: 2px;
  font-size: var(--text-xs);
}

.link-dl__seg-index {
  flex: none;
  color: var(--muted);
}

.link-dl__seg-range {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--ink-soft);
}

.link-dl__seg-speed {
  flex: none;
  color: var(--moss);
}

.link-dl__seg-speed--done {
  color: var(--muted);
}
</style>
