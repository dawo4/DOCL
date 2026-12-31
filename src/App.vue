<script setup lang="ts">
import {
  computed,
  defineAsyncComponent,
  defineComponent,
  h,
  markRaw,
  onBeforeUnmount,
  onMounted,
  ref,
  watch,
} from "vue";
import type { CSSProperties } from "vue";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import TitleBar from "./components/TitleBar.vue";
import DownloadCenter from "./components/DownloadCenter.vue";
import LogPanel from "./components/LogPanel.vue";
import CrashDialog from "./components/CrashDialog.vue";
import DropImportDialog from "./components/DropImportDialog.vue";
import InstallWizardDialog from "./components/InstallWizardDialog.vue";
import FeedbackDialog from "./components/FeedbackDialog.vue";
import SupportDialog from "./components/SupportDialog.vue";
import CommandPalette from "./components/CommandPalette.vue";
import AppIcon from "./components/AppIcon.vue";
import HomeView from "./views/HomeView.vue";
import WoodModal from "./components/WoodModal.vue";
import WoodButton from "./components/WoodButton.vue";
import { api, type DroppedItem } from "./api";
import {
  applyTheme,
  beginUpdateCheck,
  cancelJob,
  downloadLauncherUpdate,
  initApp,
  installJava,
  installJavaFromPreflight,
  installLauncherUpdate,
  launchVersion,
  loadBackground,
  motionAllowed,
  notify,
  openFeedback,
  repairInstance,
  startupUpdate,
  store,
  updateJob,
  type Page,
} from "./store";

const dropActive = ref(false);
const dropItems = ref<DroppedItem[]>([]);
let unlistenDrop: (() => void) | undefined;

/// 跟随系统「减少动态效果」：系统设置变化时实时通知 store
const reduceMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
function syncReduceMotion(event?: MediaQueryListEvent) {
  store.reduceMotion = event ? event.matches : reduceMotionQuery.matches;
}
syncReduceMotion();

/// 开发模式下 F1-F7 切页面、F8 开关日志，供截图脚本按固定顺序批量采集
const devPages: Page[] = [
  "home",
  "versions",
  "download",
  "multiplayer",
  "accounts",
  "skins",
  "settings",
];

/// 演示日志，仅用于截图/录屏时填充日志面板
function seedDemoLog() {
  const demo = [
    ["system", "[DOCL] 正在启动 终焉决斗NW公测版"],
    ["stdout", "[main/INFO] Loading Minecraft 1.20.1 with Forge 47.2.0"],
    ["stdout", "[main/INFO] Java 17.0.9, 64-bit, Microsoft Windows 11"],
    ["stdout", "[main/INFO] Allocated 6.0 GB of memory"],
    ["stdout", "[modlauncher/INFO] Found 42 mods in mods folder"],
    ["stdout", "[main/INFO] Preparing spawn area: 87%"],
    ["stdout", "[Render thread/INFO] OpenGL 4.6.0 NVIDIA 552.44"],
    ["stderr", "[Render thread/ERROR] Missing texture: assets/docl/textures/gui/missing.png"],
    ["stdout", "[Render thread/INFO] Created: 1024x512x4 minecraft:textures/atlas/blocks.png"],
    ["stdout", "[main/INFO] Sound engine started"],
    ["stdout", "[Render thread/INFO] Narrator library for x64 successfully loaded"],
    ["system", "[DOCL] 游戏进程已就绪 (PID 12488)"],
  ] as const;
  store.log = demo.map(([stream, line]) => ({ stream, line }));
}

/// 截图脚本用的「主题 + 底图」组合：Shift+F1..F5 / Shift+F8 切换，Shift+F7 还原成用户自己的配置
const devLooks = [
  { theme: "paper", bg: "forest" },
  { theme: "terracotta", bg: "dune" },
  { theme: "launcher", bg: "grid" },
  { theme: "sakura", bg: "sakura" },
  { theme: "ocean", bg: "ocean" },
  { theme: "forge", bg: "aurora" },
];

function applyDevLook(event: KeyboardEvent) {
  if (!event.shiftKey) return false;
  if (event.key === "F7") {
    event.preventDefault();
    applyTheme(store.config?.theme || "paper");
    void loadBackground();
    return true;
  }
  const index = ["F1", "F2", "F3", "F4", "F5", "F8"].indexOf(event.key);
  const look = index >= 0 ? devLooks[index] : undefined;
  if (!look) return false;
  event.preventDefault();
  store.backgroundUrl = "";
  store.backgroundPreset = look.bg;
  applyTheme(look.theme);
  return true;
}

const paletteOpen = ref(false);

/// 全局命令面板：Ctrl/Cmd + K 打开或关闭
function onGlobalKey(event: KeyboardEvent) {
  if (event.repeat) return;
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
    event.preventDefault();
    paletteOpen.value = !paletteOpen.value;
  }
}

function onDevKey(event: KeyboardEvent) {  if (!import.meta.env.DEV) return;
  if (applyDevLook(event)) return;
  if (event.ctrlKey && event.key === "F8") {
    event.preventDefault();
    seedDemoLog();
    store.logPanel = true;
    return;
  }
  if (event.ctrlKey && event.key === "F4") {
    event.preventDefault();
    store.page = "multiplayer";
    // 页面过渡结束后再切到陶瓦房间，两个时间点兜底组件挂载时机
    const push = () =>
      window.dispatchEvent(new CustomEvent("docl-dev-mp-tab", { detail: "room" }));
    window.setTimeout(push, 420);
    window.setTimeout(push, 900);
    return;
  }
  if (event.ctrlKey && event.key === "F3") {
    event.preventDefault();
    store.page = "download";
    // 社区资源默认停在原版列表，截图要的是整合包那一栏
    const push = () =>
      window.dispatchEvent(new CustomEvent("docl-dev-dl-category", { detail: "modpacks" }));
    window.setTimeout(push, 420);
    window.setTimeout(push, 900);
    return;
  }
  if (event.key === "F9") {
    event.preventDefault();
    store.maskIds = true;
    return;
  }
  if (event.key === "F10") {
    event.preventDefault();
    store.maskIds = false;
    return;
  }
  if (event.key === "F8") {
    event.preventDefault();
    store.logPanel = !store.logPanel;
    return;
  }
  const index = ["F1", "F2", "F3", "F4", "F5", "F6", "F7"].indexOf(event.key);
  if (index >= 0) {
    event.preventDefault();
    store.page = devPages[index];
  }
}

onMounted(async () => {
  reduceMotionQuery.addEventListener("change", syncReduceMotion);
  window.addEventListener("docl-open-error", (event) => {
    notify((event as CustomEvent<string>).detail, "err");
  });
  if (import.meta.env.DEV) window.addEventListener("keydown", onDevKey);
  window.addEventListener("keydown", onGlobalKey);
  await initApp();
  void checkStartupUpdate();
  void listenDrop();
});

onBeforeUnmount(() => {
  reduceMotionQuery.removeEventListener("change", syncReduceMotion);
  unlistenDrop?.();
  window.removeEventListener("keydown", onDevKey);
  window.removeEventListener("keydown", onGlobalKey);
});

/// 拖入文件后交给后端识别分类，识别结果决定弹窗里怎么装。
async function listenDrop() {
  try {
    unlistenDrop = await getCurrentWebview().onDragDropEvent((event) => {
      const payload = event.payload;
      if (payload.type === "enter" || payload.type === "over") {
        dropActive.value = true;
        return;
      }
      dropActive.value = false;
      if (payload.type === "drop") void handleDrop(payload.paths);
    });
  } catch {
    // 拖放不可用时不影响其他功能
  }
}

async function handleDrop(paths: string[]) {
  if (!paths.length) return;
  try {
    const items = await api.dropInspect(paths);
    if (!items.length) {
      notify("没有找到可导入的文件", "err");
      return;
    }
    dropItems.value = items;
  } catch (err) {
    notify(`识别文件失败：${String(err)}`, "err");
  }
}

/// 关掉 Java 提示并跳到设置页的 Java 分类
function goJavaSettings() {
  store.javaPrompt = null;
  store.settingsFocus = "java";
  store.page = "settings";
}

/// 用户明知版本不匹配仍要继续启动
function retryLaunchWithJava() {
  const retry = store.javaPrompt?.retry;
  store.javaPrompt = null;
  retry?.();
}

/// 预检弹窗里「缺少 Java N」对应的大版本号；没有这条预检项时为 null
const preflightJavaRequired = computed(() => {
  const issue = store.preflightPrompt?.issues.find((item) => item.id === "java-missing");
  if (!issue) return null;
  const match = issue.title.match(/Java (\d+)/);
  return match ? Number(match[1]) : null;
});

/// 启动弹窗（LAUNCH_NO_JAVA）里缺的大版本号，从报错文案里取
const missingJavaRequired = computed(() => {
  if (store.javaPrompt?.kind !== "missing") return null;
  const match = store.javaPrompt.message.match(/Java (\d+)/);
  return match ? Number(match[1]) : null;
});

const javaInstalling = ref(false);

/// 弹窗里一键装 Java：装完自动重启触发弹窗的那个实例。
/// 预检弹窗与启动弹窗不会同时出现，两个来源里取到哪个就用哪个
async function installJavaFromPrompt() {
  const required = preflightJavaRequired.value ?? missingJavaRequired.value;
  const versionId = store.preflightPrompt?.versionId ?? store.javaPrompt?.versionId ?? "";
  if (!required || javaInstalling.value) return;
  javaInstalling.value = true;
  try {
    store.preflightPrompt = null;
    store.javaPrompt = null;
    if (versionId) {
      await installJavaFromPreflight(required, versionId);
    } else {
      // 没有版本上下文时只安装，装完让用户自己启动
      await installJava(required, "mojang", false);
      notify("Java 已安装，可回到版本列表启动游戏");
    }
  } finally {
    javaInstalling.value = false;
  }
}

const preflightRepairing = ref(false);

/// 把启动前检查的问题带进统一反馈弹窗，正文会自动附上实例与崩溃摘要
function feedbackPreflight() {
  const prompt = store.preflightPrompt;
  if (!prompt) return;
  const blocking = prompt.issues.find((issue) => issue.blocking);
  openFeedback({
    kind: "bug-crash",
    versionId: prompt.versionId,
    title: blocking ? `启动失败：${blocking.title}` : "启动前检查问题",
  });
}

/// 自检提示里点「仍然启动」
function retryLaunchAfterPreflight() {
  const retry = store.preflightPrompt?.retry;
  store.preflightPrompt = null;
  retry?.();
}

/// 自检提示里直接跑一键修复，修完重新走一遍启动流程
async function repairFromPreflight() {
  const prompt = store.preflightPrompt;
  if (!prompt || preflightRepairing.value) return;
  preflightRepairing.value = true;
  try {
    const result = await repairInstance(prompt.versionId);
    if (!result) return;
    // 修复期间用户关闭了提示或已出现新的启动提示时，不要擅自清掉并自动启动
    if (store.preflightPrompt !== prompt) return;
    store.preflightPrompt = null;
    notify("修复完成，正在重新检查…");
    await launchVersion(prompt.versionId);
  } finally {
    preflightRepairing.value = false;
  }
}

/// 按设置里的更新策略在启动时静默检查；失败不打扰用户。
async function checkStartupUpdate() {
  const config = store.config;
  if (!config || config.update_mode === "off" || !config.update_url.trim()) return;
  try {
    const info = await api.updateCheck(config.update_url);
    if (!info.available) return;
    // 便携版与安装版选不同的更新包，避免便携版自动模式把安装包当 zip 解压
    const portable = await api.appPortable().catch(() => false);
    updateBannerHidden.value = false;
    beginUpdateCheck(info, portable);
    if (config.update_mode === "auto") {
      void downloadLauncherUpdate();
    } else {
      notify(`发现新版本 v${info.latest}，可在主界面提示条或 设置 → 更新 中更新`);
    }
  } catch {
    // 静默检查失败交给设置页手动重试
  }
}

/* ---------- 主界面更新提示条 ---------- */
const updateBannerHidden = ref(false);
// 出现新的版本提示时重新展示提示条
watch(
  () => startupUpdate.value?.info.latest,
  () => {
    updateBannerHidden.value = false;
  }
);
const currentUpdateJob = computed(() => updateJob());
const updateDownloading = computed(() => {
  const job = currentUpdateJob.value;
  return (
    !!job &&
    (job.status === "queued" || job.status === "running" || job.status === "paused")
  );
});
const updateJobFailed = computed(() => currentUpdateJob.value?.status === "failed");
const updatePercentText = computed(() => {
  const progress = currentUpdateJob.value?.progress;
  if (!progress) return "";
  if (progress.bytes_total > 0) {
    return `${Math.min(100, Math.round((progress.bytes_done / progress.bytes_total) * 100))}%`;
  }
  return progress.bytes_done > 0
    ? `${(progress.bytes_done / 1048576).toFixed(1)} MB`
    : "";
});
const updateActionLabel = computed(() => {
  const current = startupUpdate.value;
  if (!current) return "";
  if (current.path) return "更新并重启";
  if (updateDownloading.value) return "下载中…";
  if (updateJobFailed.value) return "重试下载";
  return "下载更新";
});

async function handleUpdateBannerAction() {
  const current = startupUpdate.value;
  if (!current) return;
  if (current.path) {
    try {
      await installLauncherUpdate();
    } catch (err) {
      notify(`启动器更新失败：${String(err)}`, "err");
    }
    return;
  }
  void downloadLauncherUpdate();
}

function openUpdateSettings() {
  store.settingsFocus = "update";
  store.page = "settings";
}

async function cancelUpdateDownload() {
  const job = currentUpdateJob.value;
  if (job) await cancelJob(job.id);
}

const appStyle = computed(() => {
  const config = store.config;
  const glassBlur = config?.glass_blur ?? 18;
  const glassOpacity = config?.glass_opacity ?? 62;
  return {
    "--bg-blur": `${config?.background_blur ?? 4}px`,
    "--glass-blur": `${glassBlur}px`,
    "--glass-alpha": String(glassOpacity / 100),
    // 启动台主卡片独立玻璃参数；未单独设置时跟随全局
    "--home-glass-blur": `${config?.home_glass_blur ?? glassBlur}px`,
    "--home-glass-alpha": String((config?.home_glass_opacity ?? glassOpacity) / 100),
    // 组件栏卡片独立玻璃参数；未单独设置时跟随全局
    "--widgets-glass-blur": `${config?.widgets_glass_blur ?? glassBlur}px`,
    "--widgets-glass-alpha": String((config?.widgets_glass_opacity ?? glassOpacity) / 100),
    "--bg-dim": String((config?.background_dim ?? 0) / 100),
  } as Record<string, string>;
});

/// 界面缩放作用在 body 上，连同 Teleport 到 body 的弹窗与下拉一起缩放；
/// 木纹与阴影变量写到根节点，保证弹窗、提示等 Teleport 内容也能读到
watch(
  () =>
    [
      store.config?.ui_scale,
      store.config?.wood_grain,
      store.config?.shadow_strength,
      store.config?.ui_radius,
      store.config?.high_contrast,
    ] as const,
  ([scale, grain, shadow, radius, contrast]) => {
    const root = document.documentElement;
    // 缩放必须限制在合理区间，0 或负数会导致 scale(0) 与 100%/0 整页白屏
    const rawScale = Number(scale ?? 100);
    const safeScale = Number.isFinite(rawScale)
      ? Math.min(140, Math.max(80, rawScale))
      : 100;
    root.style.setProperty("--ui-scale", String(safeScale / 100));
    root.style.setProperty(
      "--grain-alpha",
      String(((grain ?? 50) / 100) * 0.044)
    );
    root.style.setProperty("--shadow-k", String((shadow ?? 50) / 50));
    root.dataset.radius = radius || "default";
    root.dataset.contrast = contrast ? "high" : "normal";
  },
  { immediate: true }
);

/// 当前是否关闭界面动效：主开关、低内存或系统减少动态效果
const animationsOff = computed(() => !!store.config && !motionAllowed());

/// 动效 / 低内存 / 字体同步挂到根节点：Teleport 到 body 的弹窗、下拉与提示也要生效
watch(
  () =>
    [animationsOff.value, store.config?.low_memory, store.config?.ui_font] as const,
  ([animOff, lowMemory, font]) => {
    const root = document.documentElement;
    root.classList.toggle("no-anim", !!animOff);
    root.classList.toggle("low-memory", !!lowMemory);
    if (font && font !== "default") root.dataset.font = font;
    else delete root.dataset.font;
  },
  { immediate: true }
);

/// 背景适应方式：cover 铺满裁剪 / contain 完整显示 / stretch 拉伸 / center 原始大小
const bgFitStyle = computed<CSSProperties>(() => {
  switch (store.config?.background_fit) {
    case "contain":
      return { objectFit: "contain", transform: "none" };
    case "stretch":
      return { objectFit: "fill", transform: "none" };
    case "center":
      return { objectFit: "none", transform: "none" };
    default:
      return { objectFit: "cover" };
  }
});

/// 毛玻璃模式下让页面背景透出，配合系统 Acrylic 看到桌面；
/// 低内存模式强制关闭，设置背景图时也与毛玻璃互斥
watch(
  () =>
    [
      store.config?.window_vibrancy,
      store.config?.low_memory,
      store.backgroundUrl,
      store.backgroundPreset,
    ] as const,
  ([vibrancy, lowMemory, backgroundUrl, backgroundPreset]) =>
    document.documentElement.classList.toggle(
      "vibrancy",
      !!vibrancy && !lowMemory && !backgroundUrl && !backgroundPreset
    ),
  { immediate: true }
);

/// 页面按需加载：首屏只加载首页，其余页面在第一次切换时下载对应 chunk
const loadingStyle =
  "display:flex;align-items:center;gap:12px;margin:12vh auto 0;max-width:420px;";
const ViewLoading = defineComponent({
  name: "ViewLoading",
  render: () =>
    h("div", { class: "view-loading card card-pad", style: loadingStyle }, [
      h("span", { class: "skeleton", style: "width:120px;height:12px;" }),
      h("span", { class: "muted small" }, "正在加载页面…"),
    ]),
});

const ViewError = defineComponent({
  name: "ViewError",
  render: () =>
    h("div", { class: "view-loading card card-pad", style: loadingStyle }, [
      h("span", { class: "muted small" }, "页面加载失败，请切换页面后重试"),
    ]),
});

function lazyView(loader: () => Promise<any>) {
  return defineAsyncComponent({
    loader,
    loadingComponent: ViewLoading,
    errorComponent: ViewError,
    delay: 120,
    timeout: 20000,
    onError(error, _retry, fail) {
      notify(`页面加载失败：${String(error)}`, "err");
      // 不调用 fail 会一直停在「正在加载页面…」
      fail();
    },
  });
}

const VersionsView = lazyView(() => import("./views/VersionsView.vue"));
const DownloadView = lazyView(() => import("./views/DownloadView.vue"));
const AccountsView = lazyView(() => import("./views/AccountsView.vue"));
const SkinsView = lazyView(() => import("./views/SkinsView.vue"));
const InstanceView = lazyView(() => import("./views/InstanceView.vue"));
const MultiplayerView = lazyView(() => import("./views/MultiplayerView.vue"));
const SettingsView = lazyView(() => import("./views/SettingsView.vue"));

const views = {
  home: markRaw(HomeView),
  versions: markRaw(VersionsView),
  download: markRaw(DownloadView),
  accounts: markRaw(AccountsView),
  skins: markRaw(SkinsView),
  instance: markRaw(InstanceView),
  multiplayer: markRaw(MultiplayerView),
  settings: markRaw(SettingsView),
};

/// 离开目标页面时清掉一次性跳转状态，避免加载失败或中途返回后下次进入意外触发
watch(
  () => store.page,
  (page) => {
    if (page !== "download") {
      store.pendingFavorite = null;
      store.pendingDownloadCategory = "";
    }
    if (page !== "multiplayer") store.pendingMultiplayerTab = "";
  }
);

const currentView = computed(() => views[store.page as Page]);
</script>

<template>
  <div
    class="app glass"
    :class="{
      'no-anim': animationsOff,
      'low-memory': store.config?.low_memory,
    }"
    :data-density="store.config?.ui_density ?? 'normal'"
    :data-font="store.config?.ui_font ?? 'default'"
    :style="appStyle"
  >
    <div
      v-if="store.backgroundUrl || store.backgroundPreset"
      class="wallpaper"
      :class="store.backgroundPreset ? `wallpaper--${store.backgroundPreset}` : ''"
      aria-hidden="true"
    >
      <img
        v-if="store.backgroundUrl"
        :src="store.backgroundUrl"
        :style="bgFitStyle"
        alt=""
      />
      <span v-else class="wallpaper__builtin" />
      <span class="wallpaper__tint" />
      <span class="wallpaper__dim" />
    </div>

    <TitleBar />

    <Transition name="update-banner">
      <div
        v-if="startupUpdate && startupUpdate.info.available && !updateBannerHidden"
        class="update-banner"
      >
        <AppIcon name="update" :size="14" />
        <span class="update-banner__text">
          发现新版本 <strong class="mono">v{{ startupUpdate.info.latest }}</strong>
        </span>
        <span
          v-if="updateDownloading && updatePercentText"
          class="update-banner__progress muted small mono"
        >
          下载中 {{ updatePercentText }}
        </span>
        <span
          v-else-if="startupUpdate.path"
          class="update-banner__progress muted small"
        >
          已下载，可安装
        </span>
        <span
          v-else-if="updateJobFailed"
          class="update-banner__progress update-banner__progress--err small"
        >
          下载失败
        </span>
        <span class="update-banner__spacer" />
        <WoodButton
          v-if="updateDownloading"
          variant="ghost"
          size="sm"
          @click="cancelUpdateDownload"
        >
          取消
        </WoodButton>
        <WoodButton
          v-else
          variant="primary"
          size="sm"
          @click="handleUpdateBannerAction"
        >
          {{ updateActionLabel }}
        </WoodButton>
        <WoodButton variant="ghost" size="sm" @click="openUpdateSettings">
          详情
        </WoodButton>
        <WoodButton variant="ghost" size="sm" @click="updateBannerHidden = true">
          稍后
        </WoodButton>
      </div>
    </Transition>

    <main class="main" :class="{ 'main--flush': store.page === 'home' }">
      <Transition name="page" mode="out-in">
        <component :is="currentView" :key="store.page" />
      </Transition>
    </main>

    <DownloadCenter />
    <LogPanel />
    <CrashDialog />
    <CommandPalette v-if="paletteOpen" @close="paletteOpen = false" />

    <WoodModal
      v-if="store.javaPrompt"
      :title="store.javaPrompt.kind === 'missing' ? '缺少 Java 运行时' : 'Java 版本不匹配'"
      :width="440"
      :z-index="120"
      @close="store.javaPrompt = null"
    >
      <p class="java-prompt__text">{{ store.javaPrompt.message }}</p>
      <p class="java-prompt__hint muted small">
        <template v-if="store.javaPrompt.kind === 'missing'">
          可以到「设置 → Java 运行时」选择本机已有的 Java，或让启动器下载一个。
        </template>
        <template v-else>
          建议到「设置 → Java 运行时」把 Java 路径改为自动，或改选匹配的版本。
        </template>
      </p>
      <template #footer>
        <WoodButton variant="ghost" size="sm" @click="store.javaPrompt = null">取消</WoodButton>
        <WoodButton
          v-if="store.javaPrompt.kind === 'missing' && missingJavaRequired"
          variant="primary"
          size="sm"
          :disabled="javaInstalling"
          @click="installJavaFromPrompt"
        >
          {{ javaInstalling ? "安装中…" : `安装 Java ${missingJavaRequired}` }}
        </WoodButton>
        <WoodButton
          v-if="store.javaPrompt.retry"
          variant="soft"
          size="sm"
          @click="retryLaunchWithJava()"
        >
          仍然启动
        </WoodButton>
        <WoodButton variant="primary" size="sm" @click="goJavaSettings()">
          前往设置
        </WoodButton>
      </template>
    </WoodModal>

    <WoodModal
      v-if="store.preflightPrompt"
      title="启动前检查"
      :width="480"
      :z-index="120"
      @close="store.preflightPrompt = null"
    >
      <p class="java-prompt__text">
        {{
          store.preflightPrompt.blocking
            ? "发现会阻止启动的问题，建议先修复再启动："
            : "发现一些可能影响游戏运行的问题："
        }}
      </p>
      <ul class="preflight-list">
        <li v-for="issue in store.preflightPrompt.issues" :key="issue.id">
          <span
            class="preflight-list__tag"
            :class="{ 'preflight-list__tag--warn': !issue.blocking }"
          >
            {{ issue.blocking ? "必须处理" : "注意" }}
          </span>
          <div class="preflight-list__body">
            <strong>{{ issue.title }}</strong>
            <span>{{ issue.detail }}</span>
          </div>
        </li>
      </ul>
      <p class="java-prompt__hint muted small">
        自检不会修改任何文件；一键修复会先备份再处理。
      </p>
      <template #footer>
        <WoodButton variant="ghost" size="sm" @click="store.preflightPrompt = null">
          取消
        </WoodButton>
        <WoodButton variant="ghost" size="sm" @click="feedbackPreflight">
          <AppIcon name="help" :size="13" />
          反馈
        </WoodButton>
        <WoodButton
          v-if="store.preflightPrompt.issues.some((issue) => issue.fixable)"
          variant="soft"
          size="sm"
          :disabled="preflightRepairing"
          @click="repairFromPreflight"
        >
          {{ preflightRepairing ? "修复中…" : "一键修复" }}
        </WoodButton>
        <WoodButton
          v-if="preflightJavaRequired"
          variant="primary"
          size="sm"
          :disabled="javaInstalling"
          @click="installJavaFromPrompt"
        >
          {{ javaInstalling ? "安装中…" : `安装 Java ${preflightJavaRequired}` }}
        </WoodButton>
        <WoodButton
          v-if="!store.preflightPrompt.blocking"
          variant="primary"
          size="sm"
          @click="retryLaunchAfterPreflight"
        >
          仍然启动
        </WoodButton>
      </template>
    </WoodModal>

    <Transition name="drop">
      <div v-if="dropActive" class="drop-hint">
        <div class="drop-hint__card">
          <AppIcon name="package" :size="30" />
          <strong>松开以导入</strong>
          <span>自动识别模组、资源包、光影、数据包、存档与整合包</span>
        </div>
      </div>
    </Transition>

    <DropImportDialog
      v-if="dropItems.length"
      :items="dropItems"
      @close="dropItems = []"
      @done="dropItems = []"
    />

    <SupportDialog v-if="store.supportPrompt" />
    <InstallWizardDialog v-if="store.installWizardOpen" />
    <FeedbackDialog v-if="store.feedbackPrompt" />

    <Transition name="toast">
      <div v-if="store.toast" class="toast" :class="{ 'toast--err': store.toast.kind === 'err' }">
        {{ store.toast.text }}
      </div>
    </Transition>
  </div>
</template>

<style scoped>
.view-loading {
  display: flex;
  align-items: center;
  gap: 12px;
  margin: 12vh auto 0;
  max-width: 420px;
}

.view-loading .skeleton {
  width: 120px;
  height: 12px;
}

.java-prompt__text {
  margin: 0 0 8px;
  font-size: var(--text-lg);
  line-height: 1.7;
  color: var(--ink);
}

.java-prompt__hint {
  margin: 0;
  line-height: 1.7;
}

.preflight-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  margin: 0 0 10px;
  padding: 0;
  list-style: none;
}

.preflight-list li {
  display: flex;
  align-items: flex-start;
  gap: var(--space-3);
  padding: 9px 11px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.preflight-list__tag {
  flex-shrink: 0;
  padding: 1px 6px;
  border-radius: 3px;
  background: color-mix(in srgb, var(--danger) 16%, transparent);
  color: var(--danger);
  font-family: var(--font-mono);
  font-size: 9.5px;
  letter-spacing: 0.06em;
}

.preflight-list__tag--warn {
  background: color-mix(in srgb, var(--amber) 22%, transparent);
  color: color-mix(in srgb, var(--amber) 72%, var(--walnut-deep));
}

.preflight-list__body {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.preflight-list__body strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.preflight-list__body span {
  font-size: var(--text-sm);
  line-height: 1.6;
  color: var(--muted);
  word-break: break-all;
}

.drop-hint {
  position: fixed;
  inset: 0;
  z-index: 78;
  display: grid;
  place-items: center;
  background: rgba(52, 38, 24, 0.26);
  backdrop-filter: blur(4px);
  pointer-events: none;
}

.drop-hint__card {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-3);
  padding: 30px 46px;
  border-radius: 2px;
  border: 2px dashed var(--moss);
  background: var(--panel);
  box-shadow: 0 24px 60px rgba(50, 34, 18, 0.28);
  color: var(--walnut-deep);
}

.drop-hint__card strong {
  font-size: var(--text-xl);
  letter-spacing: 0.04em;
}

.drop-hint__card span {
  font-size: var(--text-base);
  color: var(--muted);
}

.drop-enter-active,
.drop-leave-active {
  transition: opacity var(--dur-1) ease;
}

.drop-enter-from,
.drop-leave-to {
  opacity: 0;
}

.toast-enter-active,
.toast-leave-active {
  transition: opacity var(--dur-1) ease;
}

.toast-enter-from,
.toast-leave-to {
  opacity: 0;
}

.update-banner {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 16px;
  background: var(--panel);
  border-bottom: 2px solid var(--frame);
  color: var(--walnut-deep);
  position: relative;
  z-index: 18;
}

.update-banner__text {
  font-size: var(--text-sm);
}

.update-banner__spacer {
  flex: 1;
}

.update-banner__progress--err {
  color: var(--danger);
}

.update-banner-enter-active,
.update-banner-leave-active {
  transition: opacity var(--dur-1) ease;
}

.update-banner-enter-from,
.update-banner-leave-to {
  opacity: 0;
}
</style>
