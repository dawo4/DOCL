<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { confirm } from "@tauri-apps/plugin-dialog";
import {
  api,
  openExternal,
  openFolder,
  pickDirectory,
  pickImage,
  pickJavaExe,
  pickSettingsFile,
  saveSettingsDialog,
  type AiProviderConfig,
  type Config,
  type CustomTheme,
  type DiskUsage,
  type GameDirEntry,
  type LauncherImportPreview,
  type SourceProbe,
  type UpdateInfo,
} from "../api";
import defaultProfileCard from "../assets/profile-card.jpg";
import defaultProfileHero from "../assets/profile-hero.jpg";
import bgForest from "../assets/backgrounds/forest.jpg";
import bgDune from "../assets/backgrounds/dune.jpg";
import bgSakura from "../assets/backgrounds/sakura.jpg";
import bgOcean from "../assets/backgrounds/ocean.jpg";
import bgAurora from "../assets/backgrounds/aurora.jpg";
import bgParchment from "../assets/backgrounds/parchment.jpg";
import bgPorcelain from "../assets/backgrounds/porcelain.jpg";
import bgCloud from "../assets/backgrounds/cloud.jpg";
import bgMist from "../assets/backgrounds/mist.jpg";
import bgGrid from "../assets/backgrounds/grid.jpg";
import bgNeon from "../assets/backgrounds/neon.jpg";
import bgChristmas from "../assets/backgrounds/christmas.jpg";
import afdianLogo from "../assets/icons/afdian.png";
import diamondBlock from "../assets/icons/tiers/diamond.png";
import goldBlock from "../assets/icons/tiers/gold.png";
import ironBlock from "../assets/icons/tiers/iron.png";
import { SPONSORS as FALLBACK_SPONSORS, type Sponsor } from "../data/sponsors";
import AppIcon from "../components/AppIcon.vue";
import type { IconName } from "../icons";
import BrandLogo from "../components/BrandLogo.vue";
import ColorField from "../components/ColorField.vue";
import IconButton from "../components/IconButton.vue";
import ThemeEditor from "../components/ThemeEditor.vue";
import WoodButton from "../components/WoodButton.vue";
import WoodInput from "../components/WoodInput.vue";
import WoodModal from "../components/WoodModal.vue";
import WoodSelect from "../components/WoodSelect.vue";
import WoodSlider from "../components/WoodSlider.vue";
import WoodToggle from "../components/WoodToggle.vue";
import {
  applyTheme,
  beginUpdateCheck,
  cancelJob,
  downloadLauncherUpdate,
  fetchSponsors,
  installJava,
  installLauncherUpdate,
  loadBackground,
  notify,
  openFeedback,
  refreshConfig,
  refreshInstanceMetas,
  refreshInstalled,
  refreshJava,
  refreshVersions,
  saveConfig,
  saveConfigResult,
  shuffleBackground,
  startupUpdate,
  store,
} from "../store";
import { filterJavaRuntimeMajors, formatBytes, skipWhenHidden } from "../utils";
import { createAutoSaver } from "../autoSave";

const form = reactive<Config>({
  game_dir: "",
  game_dirs: [],
  recent_servers: [],
  hall_url: "",
  terracotta_nodes: "",
  update_url: "",
  update_mode: "notify",
  java_path: null,
  extra_java_paths: [],
  java_install_dir: null,
  java_runtime_lts_only: true,
  memory_mb: 4096,
  memory_auto: true,
  memory_mode: "auto",
  java_args: "",
  extra_classpath: [],
  game_args: "",
  pre_launch: "",
  disable_launch_wrapper: false,
  disable_lwjgl_unsafe: false,
  prefer_gpu: false,
  window_width: 1280,
  window_height: 720,
  fullscreen: false,
  download_source: "auto",
  source_metadata: "auto",
  source_files: "auto",
  source_modrinth: "auto",
  source_curseforge: "auto",
  concurrency: 16,
  speed_limit: 0,
  link_download_dir: "",
  link_smart_detect: false,
  link_segments: 8,
  link_max_size_mb: 0,
  link_domain_blacklist: "",
  bt_enabled: false,
  bt_download_dir: "",
  bt_down_limit: 0,
  bt_up_limit: 0,
  animations: true,
  animations_follow_system: true,
  crash_rule_stats: false,
  version_isolation: true,
  selected_version: null,
  selected_account: null,
  theme: "paper",
  background_image: null,
  background_dir: null,
  background_fit: "cover",
  background_blur: 18,
  glass_opacity: 78,
  glass_blur: 14,
  home_glass_blur: null,
  home_glass_opacity: null,
  widgets_glass_blur: null,
  widgets_glass_opacity: null,
  background_dim: 0,
  profile_hero_image: null,
  profile_card_image: null,
  profile_text_color: null,
  custom_themes: [],
  ui_font: "default",
  ui_density: "normal",
  home_simple: false,
  home_widgets: ["news", "terracotta"],
  home_widget_layout: [],
  home_note: "",
  ui_radius: "default",
  ui_scale: 100,
  wood_grain: 50,
  shadow_strength: 50,
  high_contrast: false,
  window_vibrancy: false,
  xyebbs_api_key: "",
  xyebbs_api_secret: "",
  sakurafrp_token: "",
  sakurafrp_tunnel_id: null,
  mcmod_names: true,
  translate_detail: true,
  translate_api_base: "",
  translate_api_key: "",
  translate_model: "",
  translate_priority: "model",
  translate_mymemory_email: "",
  translate_official: "",
  translate_baidu_app_id: "",
  translate_baidu_secret: "",
  translate_tencent_secret_id: "",
  translate_tencent_secret_key: "",
  translate_xunfei_app_id: "",
  translate_xunfei_api_key: "",
  translate_xunfei_api_secret: "",
  ai_provider: "",
  ai_providers: [],
  remember_window: true,
  launcher_window_w: 0,
  launcher_window_h: 0,
  portable_root: null,
  low_memory: false,
});

/// 从 store 同步到表单期间要抑制自动保存，避免刚打开页面就写盘。
let syncing = false;
/// 自动保存请求进行中：期间外部刷新 store.config 不能覆盖表单里刚改的内容
let autoSaving = false;

/// 所有设置都即时保存
const autoSaveKeys: (keyof Config)[] = [
  "game_dir",
  "theme",
  "background_image",
  "background_dir",
  "background_fit",
  "background_blur",
  "glass_blur",
  "glass_opacity",
  "home_glass_blur",
  "home_glass_opacity",
  "widgets_glass_blur",
  "widgets_glass_opacity",
  "background_dim",
  "profile_hero_image",
  "profile_card_image",
  "profile_text_color",
  "custom_themes",
  "ui_font",
  "ui_density",
  "home_simple",
  "ui_radius",
  "ui_scale",
  "wood_grain",
  "shadow_strength",
  "high_contrast",
  "animations",
  "animations_follow_system",
  "hall_url",
  "terracotta_nodes",
  "update_url",
  "update_mode",
  "java_path",
  "java_install_dir",
  "java_runtime_lts_only",
  "memory_mb",
  "memory_auto",
  "memory_mode",
  "java_args",
  "game_args",
  "pre_launch",
  "disable_launch_wrapper",
  "disable_lwjgl_unsafe",
  "prefer_gpu",
  "window_width",
  "window_height",
  "fullscreen",
  "download_source",
  "source_metadata",
  "source_files",
  "source_modrinth",
  "source_curseforge",
  "concurrency",
  "speed_limit",
  "link_download_dir",
  "link_smart_detect",
  "link_segments",
  "link_max_size_mb",
  "link_domain_blacklist",
  "bt_enabled",
  "bt_download_dir",
  "version_isolation",
  "window_vibrancy",
  "xyebbs_api_key",
  "xyebbs_api_secret",
  "sakurafrp_token",
  "mcmod_names",
  "translate_detail",
  "translate_api_base",
  "translate_api_key",
  "translate_model",
  "translate_priority",
  "translate_mymemory_email",
  "translate_official",
  "translate_baidu_app_id",
  "translate_baidu_secret",
  "translate_tencent_secret_id",
  "translate_tencent_secret_key",
  "translate_xunfei_app_id",
  "translate_xunfei_api_key",
  "translate_xunfei_api_secret",
  "ai_provider",
  "ai_providers",
  "remember_window",
  "low_memory",
  "crash_rule_stats",
];

/// 设置页打开期间定时刷新内存占用
let memoryTimer: number | undefined;

async function refreshMemory() {
  try {
    store.systemMemory = await api.systemMemory();
  } catch {
    // 读取失败保留上一次数值，不打扰用户
  }
}

const optimizeBusy = ref(false);

/// 参考 PCL 百宝箱的内存优化：让各进程把闲置的工作集归还系统
async function optimizeMemory() {
  if (optimizeBusy.value) return;
  optimizeBusy.value = true;
  try {
    const result = await api.optimizeMemory();
    await refreshMemory();
    notify(
      result.freed_mb > 0
        ? `已优化 ${result.processes} 个进程，释放约 ${result.freed_mb} MB 内存`
        : `已优化 ${result.processes} 个进程`
    );
  } catch (err) {
    notify(`内存优化失败：${err}`, "err");
  } finally {
    optimizeBusy.value = false;
  }
}

function autoPatch(): Partial<Config> {
  const patch: Partial<Config> = {};
  for (const key of autoSaveKeys) {
    // 游戏目录清空时保留上一次的有效路径，避免把启动器保存成无目录状态
    if (key === "game_dir" && !form.game_dir.trim()) continue;
    (patch as Record<string, unknown>)[key] = form[key];
  }
  return patch;
}

const autoSaver = createAutoSaver<Partial<Config>>({
  beforeRun: () => nextTick(),
  // 只提交设置页维护的字段，走 store 的串行队列并在执行时合并最新配置
  read: () => autoPatch(),
  save: async (patch) => {
    autoSaving = true;
    try {
      const saved = await saveConfigResult(patch, false);
      if (!saved) throw new Error("保存设置失败");
      return saved;
    } catch (err) {
      autoSaving = false;
      throw err;
    }
  },
  apply: async (saved) => {
    const config = saved as Config;
    const previousDir = store.config?.game_dir;
    syncing = true;
    store.config = config;
    // 后端在系统不支持时会回滚毛玻璃开关，这里把表单同步回去并提示
    if (!config.window_vibrancy && form.window_vibrancy) {
      form.window_vibrancy = false;
      if (!hasBackground.value) notify("当前系统不支持毛玻璃透出，已自动关闭");
    }
    await nextTick();
    syncing = false;
    autoSaving = false;
    if (config.game_dir !== previousDir) {
      await loadDirs();
      await refreshInstalled();
      notify(`游戏目录已切换为 ${config.game_dir}`);
    }
  },
  onError: (err) => {
    autoSaving = false;
    notify(`自动保存失败：${String(err)}`, "err");
  },
  schedule: (fn, delay) => window.setTimeout(fn, delay),
  cancel: (id) => window.clearTimeout(id),
  delay: 600,
});

watch(
  () => store.config,
  async (config) => {
    if (!config) return;
    // 本地有未保存的设置或自动保存进行中时，不让外部刷新把表单回退到旧值
    if (syncing || autoSaving || autoSaver.hasPending()) return;
    syncing = true;
    Object.assign(form, config);
    normalizeSources(form);
    await nextTick();
    syncing = false;
  },
  { immediate: true }
);

/// 立即落盘待保存的设置，避免打开弹窗 / 导入时丢失刚改的内容。
/// 不依赖是否有待保存标记：同一 tick 内的修改 watcher 还没跑，必须无条件保存一次
async function flushAutoSave() {
  if (!store.config) return;
  await autoSaver.flush();
}

async function runAutoSave() {
  if (!store.config) return;
  await autoSaver.run();
}

watch(
  () => autoSaveKeys.map((key) => form[key]),
  () => {
    if (syncing) return;
    autoSaver.markDirty();
  }
);

const runtimeMajor = ref("21");
const runtimeBusy = ref(false);

type SettingsTab =
  | "game"
  | "java"
  | "appearance"
  | "performance"
  | "download"
  | "ai"
  | "multiplayer"
  | "update"
  | "about";
const settingsTab = ref<SettingsTab>("game");

const settingsTabs: { value: SettingsTab; label: string; icon: IconName }[] = [
  { value: "game", label: "游戏与启动", icon: "cube" },
  { value: "java", label: "Java 运行时", icon: "database" },
  { value: "appearance", label: "外观", icon: "image" },
  { value: "performance", label: "性能与参数", icon: "sun" },
  { value: "download", label: "下载", icon: "download" },
  { value: "ai", label: "AI 功能", icon: "sparkles" },
  { value: "multiplayer", label: "联机", icon: "globe" },
  { value: "update", label: "更新", icon: "refresh" },
  { value: "about", label: "关于", icon: "star" },
];

const translatePriorityOptions = [
  { value: "model", label: "优先大模型（失败回退免费）" },
  { value: "free", label: "优先免费接口（失败再用大模型）" },
];

const officialTranslateOptions = [
  { value: "", label: "不使用（只走 Google / MyMemory）" },
  { value: "baidu", label: "百度翻译开放平台" },
  { value: "tencent", label: "腾讯云机器翻译" },
  { value: "xunfei", label: "讯飞机器翻译" },
];

/* ---------- AI 服务商与模型配置 ---------- */

interface AiProviderPreset {
  id: string;
  name: string;
  desc: string;
  baseUrl: string;
  models: string[];
  badge: string;
  local?: boolean;
}

const AI_PROVIDER_PRESETS: AiProviderPreset[] = [
  {
    id: "deepseek",
    name: "DeepSeek",
    desc: "深度求索 · V4 系列",
    baseUrl: "https://api.deepseek.com/v1",
    models: ["deepseek-flash", "deepseek-v4-pro", "deepseek-v4-flash"],
    badge: "D",
  },
  {
    id: "openai",
    name: "OpenAI",
    desc: "GPT 6 系列",
    baseUrl: "https://api.openai.com/v1",
    models: ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.3-astra", "gpt-6.1-sol"],
    badge: "O",
  },
  {
    id: "qwen",
    name: "通义千问",
    desc: "阿里云百炼 · DashScope",
    baseUrl: "https://dashscope.aliyuncs.com/compatible-mode/v1",
    models: ["qwen3.7-plus", "qwen3.8-flash", "qwen3.8-max", "qwen4-max"],
    badge: "Q",
  },
  {
    id: "moonshot",
    name: "Kimi",
    desc: "月之暗面 · K3 / K2.7",
    baseUrl: "https://api.moonshot.cn/v1",
    models: ["kimi-k3.1-pro", "kimi-k3", "kimi-k2.7-code", "kimi-k2.6"],
    badge: "K",
  },
  {
    id: "zhipu",
    name: "智谱 GLM",
    desc: "智谱开放平台 · GLM-5 系列",
    baseUrl: "https://open.bigmodel.cn/api/paas/v4",
    models: ["glm-5.4", "glm-5.3-flash", "glm-5.3-flashx", "glm-5.3"],
    badge: "Z",
  },
  {
    id: "siliconflow",
    name: "硅基流动",
    desc: "SiliconFlow",
    baseUrl: "https://api.siliconflow.cn/v1",
    models: [
      "deepseek-ai/DeepSeek-V4.1-Flash",
      "deepseek-ai/DeepSeek-V4-Pro",
      "moonshotai/Kimi-K2.6",
    ],
    badge: "S",
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    desc: "聚合模型网关",
    baseUrl: "https://openrouter.ai/api/v1",
    models: [
      "deepseek/deepseek-v4.1-flash",
      "openai/gpt-6.2-sol",
      "anthropic/claude-sonnet-5.5",
      "qwen/qwen3.7-plus",
      "moonshotai/kimi-k2.6",
      "z-ai/glm-5.4",
    ],
    badge: "R",
  },
  {
    id: "ollama",
    name: "Ollama 本地",
    desc: "本地运行 · 可无需密钥",
    baseUrl: "http://127.0.0.1:11434/v1",
    models: ["qwen3.8:27b", "qwen4", "deepseek-v4.1-flash", "glm-5.3-flash"],
    badge: "L",
    local: true,
  },
  {
    id: "custom",
    name: "自定义",
    desc: "任意 OpenAI 兼容接口",
    baseUrl: "",
    models: [],
    badge: "+",
  },
];

/// 旧版预设里的模型 ID：已过时（接口下架 / 停服），自动从用户配置里清理
const LEGACY_AI_MODELS = new Set([
  "deepseek-chat",
  "deepseek-reasoner",
  "gpt-4o-mini",
  "gpt-4o",
  "gpt-4.1-mini",
  "qwen-plus",
  "qwen-turbo",
  "qwen-max",
  "moonshot-v1-8k",
  "moonshot-v1-32k",
  "kimi-latest",
  "glm-4-flash",
  "glm-4-air",
  "glm-4-plus",
  "deepseek-ai/DeepSeek-V3",
  "Qwen/Qwen2.5-72B-Instruct",
  "openai/gpt-4o-mini",
  "deepseek/deepseek-chat",
  "qwen2.5:7b",
  "llama3.1:8b",
]);

const aiProviderSearch = ref("");
const aiModelSearch = ref("");
const aiNewModel = ref("");
const aiTestBusy = ref(false);
const aiFetchBusy = ref(false);
const aiTestResult = ref<{ ok: boolean; text: string } | null>(null);

function aiPreset(id: string) {
  return AI_PROVIDER_PRESETS.find((item) => item.id === id);
}

function aiEntry(id: string) {
  return (form.ai_providers ?? []).find((item) => item.id === id);
}

function isLocalAiUrl(url: string) {
  return /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:|\/|$)/i.test(url.trim());
}

const aiSelectedId = computed(() => form.ai_provider?.trim() || "deepseek");
const aiCurrentPreset = computed(() => aiPreset(aiSelectedId.value));
const aiCurrentEntry = computed(() => aiEntry(aiSelectedId.value));
const aiCurrentTitle = computed(
  () =>
    aiCurrentEntry.value?.name?.trim() ||
    aiCurrentPreset.value?.name ||
    aiSelectedId.value
);
const aiCurrentDesc = computed(
  () => aiCurrentPreset.value?.desc || "自定义 OpenAI 兼容服务商"
);
const aiCurrentBadge = computed(
  () =>
    aiCurrentPreset.value?.badge ||
    aiCurrentTitle.value.slice(0, 1).toUpperCase()
);
const aiCurrentBase = computed(
  () => aiCurrentEntry.value?.base_url ?? aiCurrentPreset.value?.baseUrl ?? ""
);
const aiCurrentKey = computed(() => aiCurrentEntry.value?.api_key ?? "");
const aiCurrentEnabled = computed(() => aiCurrentEntry.value?.enabled ?? false);
const aiCurrentSavedKey = computed(() => !!aiCurrentKey.value.trim());
const aiCurrentLocal = computed(
  () => !!aiCurrentPreset.value?.local || isLocalAiUrl(aiCurrentBase.value)
);
const aiCurrentDisabled = computed(() => aiCurrentEntry.value?.disabled_models ?? []);
const aiCurrentModels = computed(() => {
  const list: string[] = [];
  const presetModels = aiCurrentPreset.value?.models ?? [];
  const push = (model: string) => {
    const value = model.trim();
    if (value && !list.includes(value)) list.push(value);
  };
  for (const model of presetModels) push(model);
  for (const model of aiCurrentEntry.value?.models ?? []) {
    if (LEGACY_AI_MODELS.has(model) && !presetModels.includes(model)) continue;
    push(model);
  }
  return list;
});
const aiEnabledModels = computed(() =>
  aiCurrentModels.value.filter((model) => !aiCurrentDisabled.value.includes(model))
);
const aiCurrentActiveModel = computed(() => {
  const entry = aiCurrentEntry.value;
  const active = entry?.active_model?.trim() ?? "";
  if (active && !aiCurrentDisabled.value.includes(active)) return active;
  return aiEnabledModels.value[0] ?? "";
});
const aiModelOptions = computed(() =>
  aiEnabledModels.value.map((model) => ({ value: model, label: model }))
);
const aiVisibleModels = computed(() => {
  const keyword = aiModelSearch.value.trim().toLowerCase();
  const list = aiCurrentModels.value;
  return keyword ? list.filter((model) => model.toLowerCase().includes(keyword)) : list;
});

interface AiProviderRow {
  id: string;
  name: string;
  desc: string;
  badge: string;
  local: boolean;
  enabled: boolean;
  configured: boolean;
}

const aiProviderList = computed<AiProviderRow[]>(() => {
  const saved = form.ai_providers ?? [];
  const canUse = (entry: AiProviderConfig | undefined, local: boolean) =>
    !!entry &&
    entry.enabled &&
    !!entry.base_url.trim() &&
    (local || !!entry.api_key.trim());
  const list: AiProviderRow[] = AI_PROVIDER_PRESETS.map((preset) => {
    const entry = saved.find((item) => item.id === preset.id);
    return {
      id: preset.id,
      name: entry?.name?.trim() || preset.name,
      desc: preset.desc,
      badge: preset.badge,
      local: !!preset.local,
      enabled: entry?.enabled ?? false,
      configured: canUse(entry, !!preset.local || isLocalAiUrl(preset.baseUrl)),
    };
  });
  for (const entry of saved) {
    if (AI_PROVIDER_PRESETS.some((preset) => preset.id === entry.id)) continue;
    const title = entry.name?.trim() || entry.id;
    list.push({
      id: entry.id,
      name: title,
      desc: entry.base_url || "自定义 OpenAI 兼容服务商",
      badge: title.slice(0, 1).toUpperCase(),
      local: isLocalAiUrl(entry.base_url),
      enabled: entry.enabled,
      configured: canUse(entry, isLocalAiUrl(entry.base_url)),
    });
  }
  const keyword = aiProviderSearch.value.trim().toLowerCase();
  if (!keyword) return list;
  return list.filter((item) =>
    `${item.name} ${item.id} ${item.desc}`.toLowerCase().includes(keyword)
  );
});

function prettyModelName(id: string) {
  const tail = id.split("/").pop() ?? id;
  return tail
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => {
      const lower = part.toLowerCase();
      if (lower === "deepseek") return "DeepSeek";
      if (lower === "gpt") return "GPT";
      if (lower === "glm") return "GLM";
      if (lower === "llm") return "LLM";
      if (lower === "qwen") return "Qwen";
      if (lower === "kimi") return "Kimi";
      if (lower === "llama") return "Llama";
      return part.charAt(0).toUpperCase() + part.slice(1);
    })
    .join(" ");
}

/// 新 AI 服务商配置已经接管翻译设置后，清理隐藏的旧版字段，避免旧密钥继续留在磁盘上
function clearLegacyAiFields() {
  if (form.translate_api_base) form.translate_api_base = "";
  if (form.translate_api_key) form.translate_api_key = "";
  if (form.translate_model) form.translate_model = "";
}

/// 选中服务商在配置里还没有记录时，用预设值创建一条并持久化；
/// 旧配置里残留的过期预设模型也会一并清理。
function ensureAiProviderSelected() {
  if (!form.ai_provider?.trim()) form.ai_provider = "deepseek";
  const id = form.ai_provider.trim();
  if (!aiEntry(id)) {
    const preset = aiPreset(id);
    const legacyBase = form.translate_api_base?.trim() ?? "";
    const legacyKey = form.translate_api_key?.trim() ?? "";
    const legacyModel = form.translate_model?.trim() ?? "";
    const useLegacy =
      !(form.ai_providers?.length) &&
      !!legacyBase &&
      (isLocalAiUrl(legacyBase) || !!legacyKey);
    const models = [...(preset?.models ?? [])];
    if (useLegacy && legacyModel && !models.includes(legacyModel)) models.unshift(legacyModel);
    const entry: AiProviderConfig = {
      id,
      name: preset?.name ?? id,
      base_url: useLegacy ? legacyBase : preset?.baseUrl ?? "",
      api_key: useLegacy ? legacyKey : "",
      models,
      disabled_models: [],
      active_model: useLegacy && legacyModel ? legacyModel : models[0] ?? "",
      enabled: true,
    };
    form.ai_providers = [...(form.ai_providers ?? []), entry];
  }
  normalizeAiProvider(id);
  clearLegacyAiFields();
}

/// 清理旧版预设模型，并补上新版预设模型
function normalizeAiProvider(id: string) {
  const entry = aiEntry(id);
  if (!entry) return;
  const presetModels = aiPreset(id)?.models ?? [];
  const models: string[] = [];
  for (const model of [...presetModels, ...entry.models]) {
    if (LEGACY_AI_MODELS.has(model) && !presetModels.includes(model)) continue;
    if (model && !models.includes(model)) models.push(model);
  }
  let active = entry.active_model;
  if (!active || (LEGACY_AI_MODELS.has(active) && !presetModels.includes(active))) {
    active = models.find((item) => !entry.disabled_models.includes(item)) ?? models[0] ?? "";
  }
  const changed =
    models.length !== entry.models.length ||
    models.some((model, index) => model !== entry.models[index]) ||
    active !== entry.active_model;
  if (changed) {
    updateAiProvider({ models, active_model: active });
  }
}

function updateAiProvider(patch: Partial<AiProviderConfig>) {
  const id = aiSelectedId.value;
  const preset = aiCurrentPreset.value;
  const existing = aiEntry(id);
  const base: AiProviderConfig = existing ?? {
    id,
    name: preset?.name ?? id,
    base_url: preset?.baseUrl ?? "",
    api_key: "",
    models: [...(preset?.models ?? [])],
    disabled_models: [],
    active_model: preset?.models?.[0] ?? "",
    enabled: true,
  };
  const updated = { ...base, ...patch };
  const others = (form.ai_providers ?? []).filter((item) => item.id !== id);
  form.ai_providers = [...others, updated];
}

function selectAiProvider(id: string) {
  if (aiSelectedId.value === id) return;
  form.ai_provider = id;
  aiModelSearch.value = "";
  aiNewModel.value = "";
  aiTestResult.value = null;
  ensureAiProviderSelected();
}

function toggleAiModel(model: string, enabled: boolean) {
  const models = [...aiCurrentModels.value];
  const disabled = new Set(aiCurrentDisabled.value);
  if (enabled) disabled.delete(model);
  else disabled.add(model);
  let active = aiCurrentActiveModel.value;
  if (!enabled && active === model) {
    active = models.find((item) => item !== model && !disabled.has(item)) ?? "";
  }
  if (enabled && !active) active = model;
  updateAiProvider({
    models,
    disabled_models: [...disabled],
    active_model: active,
  });
}

function selectAiModel(model: string) {
  if (!aiEnabledModels.value.includes(model)) return;
  updateAiProvider({ active_model: model });
}

function addAiModel() {
  const id = aiNewModel.value.trim();
  if (!id) return;
  if (aiCurrentModels.value.includes(id)) {
    notify("该模型已在列表中");
    aiNewModel.value = "";
    return;
  }
  updateAiProvider({
    models: [...aiCurrentModels.value, id],
    active_model: aiCurrentActiveModel.value || id,
  });
  aiNewModel.value = "";
  aiModelSearch.value = "";
}

const aiEffectiveText = computed(() => {
  const usable =
    !!aiCurrentEntry.value?.enabled &&
    !!aiCurrentBase.value.trim() &&
    (aiCurrentLocal.value || !!aiCurrentKey.value.trim()) &&
    !!aiCurrentActiveModel.value;
  if (form.translate_priority === "free") {
    return usable
      ? `优先免费接口，失败回退 ${aiCurrentTitle.value}`
      : "免费在线翻译";
  }
  if (usable) return `${aiCurrentTitle.value} · ${aiCurrentActiveModel.value}`;
  return "未配置可用服务商，使用免费在线翻译";
});

async function saveAiConfig() {
  ensureAiProviderSelected();
  await runAutoSave();
  notify("AI 配置已保存");
}

/// 一键从服务商 `/models` 接口拉取当前可用模型，并合并到模型列表
async function fetchAiModels() {
  if (aiFetchBusy.value) return;
  const base = aiCurrentBase.value.trim();
  if (!base) {
    notify("请先填写接口地址", "err");
    return;
  }
  aiFetchBusy.value = true;
  try {
    const list = await api.aiFetchModels(base, aiCurrentKey.value);
    if (!list.length) {
      notify("接口没有返回可用的文本模型");
      return;
    }
    const merged = [...aiCurrentModels.value];
    let added = 0;
    for (const id of list) {
      if (!merged.includes(id)) {
        merged.push(id);
        added += 1;
      }
    }
    const fetchedSet = new Set(list);
    const disabled = aiCurrentDisabled.value.filter((id) => !fetchedSet.has(id));
    const active = aiCurrentActiveModel.value || list[0];
    updateAiProvider({ models: merged, disabled_models: disabled, active_model: active });
    aiModelSearch.value = "";
    notify(`已获取 ${list.length} 个模型${added ? `，新增 ${added} 个` : ""}`);
  } catch (err) {
    notify(`获取模型失败：${String(err)}`, "err");
  } finally {
    aiFetchBusy.value = false;
  }
}

async function testAiProvider() {
  if (aiTestBusy.value) return;
  const base = aiCurrentBase.value.trim();
  if (!base) {
    notify("请先填写接口地址", "err");
    return;
  }
  const model = aiCurrentActiveModel.value;
  if (!model) {
    notify("请先启用并选择一个模型", "err");
    return;
  }
  aiTestBusy.value = true;
  aiTestResult.value = null;
  try {
    const result = await api.aiTestProvider(base, aiCurrentKey.value, model);
    aiTestResult.value = {
      ok: true,
      text: `连接成功 · ${result.latency_ms} ms · 模型回复：${result.reply}`,
    };
  } catch (err) {
    aiTestResult.value = { ok: false, text: `连接失败：${String(err)}` };
  } finally {
    aiTestBusy.value = false;
  }
}

watch(settingsTab, (tab) => {
  if (tab === "ai") ensureAiProviderSelected();
});

/// 关于页的固定入口；爱发电链接来自作者主页
const PROJECT_URL = "https://github.com/dawo4/DOCL";
const AFDIAN_URL = "https://afdian.com/a/dawo4RyOKnmjj";

async function selectTab(tab: SettingsTab) {
  settingsTab.value = tab;
  sponsorListOpen.value = false;
  // 赞助墙名单在仓库里维护，进关于页时拉一次最新版本
  if (tab === "about") void loadSponsors();
  await nextTick();
  document.querySelector(".main")?.scrollTo({ top: 0, behavior: "smooth" });
}

/// 赞助墙：优先用远程名单，拉不到或为空时保留内置名单
const sponsors = ref<Sponsor[]>([...FALLBACK_SPONSORS]);
const sponsorIndex = ref(0);

/// 上一次随机到的位置，避免连续两次进入关于页看到同一条
let lastSponsorIndex = -1;

function pickSponsorIndex(total: number) {
  if (total <= 1) return 0;
  let index = Math.floor(Math.random() * total);
  if (index === lastSponsorIndex) index = (index + 1) % total;
  lastSponsorIndex = index;
  return index;
}

async function loadSponsors() {
  const items = await fetchSponsors();
  if (items.length) sponsors.value = items;
  // 每次进入关于页随机选一条展示；完整名单仍按置顶 → 日期倒序
  sponsorIndex.value = pickSponsorIndex(sponsors.value.length);
}

/// 取昵称首字做头像；emoji 由两个 UTF-16 码元组成，不能直接 charAt
function sponsorInitial(name: string) {
  return Array.from(name)[0] ?? "?";
}

/// 回声洞式单条卡片：一次只展示一条，置顶优先，其余按时间倒序
const sponsorListOpen = ref(false);

function sponsorTime(item: Sponsor) {
  const value = item.date ?? "";
  // YYYY-MM 补成 YYYY-MM-01，避免 Date.parse 在不同浏览器里解析不一致
  const normalized = value.length === 7 ? `${value}-01` : value;
  const time = Date.parse(normalized);
  return Number.isNaN(time) ? 0 : time;
}

const sortedSponsors = computed(() =>
  [...sponsors.value].sort((a, b) => {
    if (!!a.pinned !== !!b.pinned) return a.pinned ? -1 : 1;
    return sponsorTime(b) - sponsorTime(a);
  })
);

const currentSponsor = computed(
  () => sortedSponsors.value[sponsorIndex.value] ?? null
);

function sponsorName(item: Sponsor) {
  return item.anonymous ? "匿名支持者" : item.name || "支持者";
}

const TIER_ICONS: Record<string, string> = {
  iron: ironBlock,
  gold: goldBlock,
  diamond: diamondBlock,
};

function sponsorTierLabel(item: Sponsor) {
  if (item.tier === "diamond") return "长期支持者";
  if (item.tier === "gold") return "进阶支持者";
  if (item.tier === "iron") return "支持者";
  return "";
}

function sponsorTierIcon(item: Sponsor) {
  return item.tier ? TIER_ICONS[item.tier] ?? "" : "";
}

function nextSponsor() {
  const total = sortedSponsors.value.length;
  if (total < 2) return;
  sponsorIndex.value = (sponsorIndex.value + 1) % total;
}

function previousSponsor() {
  const total = sortedSponsors.value.length;
  if (total < 2) return;
  sponsorIndex.value = (sponsorIndex.value - 1 + total) % total;
}

/// 卡片支持键盘切换：Enter / 空格 / 右方向键下一条，左方向键上一条
function onSponsorKey(event: KeyboardEvent) {
  switch (event.key) {
    case "Enter":
    case " ":
    case "ArrowRight":
    case "ArrowDown":
      event.preventDefault();
      nextSponsor();
      break;
    case "ArrowLeft":
    case "ArrowUp":
      event.preventDefault();
      previousSponsor();
      break;
  }
}

const LICENSE_URL = "https://github.com/dawo4/DOCL/blob/main/LICENSE";



/// 特别鸣谢：只列 DOCL 实际使用的项目与服务，没有链接的只作说明
interface CreditEntry {
  name: string;
  author?: string;
  desc: string;
  url?: string;
}

const credits: CreditEntry[] = [
  {
    name: "BMCLAPI",
    author: "bangbang93",
    desc: "提供 Minecraft 版本清单、资源文件与 Forge / NeoForge 安装器镜像。",
    url: "https://bmclapi2.bangbang93.com/",
  },
  {
    name: "MCIM",
    author: "z0z0r4",
    desc: "提供 CurseForge、Modrinth 的国内镜像与文件代理。",
    url: "https://mod.mcimirror.top/",
  },
  {
    name: "MC 百科",
    desc: "提供模组中文名称与资料查询。",
    url: "https://www.mcmod.cn/",
  },
  {
    name: "重庆大学开源软件镜像站",
    desc: "提供 BMCLAPI 与 Maven 依赖的 CERNET 镜像分发。",
    url: "https://mirrors.cernet.edu.cn/",
  },
  {
    name: "EasyTier",
    desc: "提供陶瓦联机使用的底层网络组件。",
    url: "https://github.com/EasyTier/EasyTier",
  },
  {
    name: "陶瓦联机",
    desc: "提供开房、加入房间与联机状态服务。",
    url: "https://github.com/burningtnt/Terracotta",
  },
  {
    name: "Prism Launcher",
    desc: "提供微软登录公共应用 ID、LiteLoader 组件清单与实例格式参考。",
    url: "https://github.com/PrismLauncher/PrismLauncher",
  },
  {
    name: "PCL2",
    author: "龙腾猫跃",
    desc: "安装流程与实例组织方式的参考，并支持导入 PCL 实例。",
    url: "https://github.com/Meloong-Git/PCL",
  },
  {
    name: "Modrinth",
    desc: "提供模组、整合包与光影等资源。",
    url: "https://modrinth.com/",
  },
  {
    name: "CurseForge",
    desc: "提供模组与整合包等资源。",
    url: "https://www.curseforge.com/minecraft",
  },
  {
    name: "LittleSkin",
    desc: "提供第三方皮肤站登录与衣柜服务。",
    url: "https://littleskin.cn/",
  },
  {
    name: "Minecraft 加载器项目",
    desc: "Forge、NeoForge、Fabric、Quilt、LiteLoader、Cleanroom 提供加载器清单、安装器与运行时。",
  },
];

/// 许可与声明
const notices = [
  {
    title: "非官方声明",
    body: "DOCL 是非官方 Minecraft 启动器，与 Mojang Studios、Microsoft 没有关联，也未获得其背书。Minecraft 的名称、商标与游戏素材归 Mojang Studios 所有。",
  },
  {
    title: "游戏本体与账号",
    body: "DOCL 不提供游戏本体、账号或付费内容。请使用自己购买的 Java 版账号登录；第三方皮肤站由对应站点独立运营，使用前请自行确认其安全性。",
  },
  {
    title: "第三方内容",
    body: "模组、整合包、光影、材质与皮肤的版权归各自作者，下载与使用请遵守对应项目的许可与分发规则。DOCL 只提供获取与安装入口。",
  },
  {
    title: "账号与本地数据",
    body: "配置、账号令牌与实例数据只保存在本机：安装版在 %APPDATA%\\McLauncher，便携版在程序目录下的 data 文件夹。微软令牌使用 Windows DPAPI 加密；DOCL 不上传这些数据，也不包含使用统计或遥测。第三方皮肤站密码仅在登录时用于换取令牌，不会保存。",
  },
  {
    title: "开源组件",
    body: "DOCL 基于 Tauri、Vue、Three.js 与 Rust 生态构建，各组件的版权与许可归其作者。DOCL 自身按 GNU AGPL-3.0 发布，修改与分发请遵守该许可。",
  },
];

const themes = [
  { value: "paper", label: "橡木", colors: ["#f3e7d2", "#6b4423", "#5f8a4a"] },
  { value: "celadon", label: "苔石", colors: ["#eceee9", "#56664f", "#7c9a5a"] },
  { value: "terracotta", label: "红砂岩", colors: ["#f5e6cf", "#a64b2a", "#c27b45"] },
  { value: "moon", label: "雪原", colors: ["#f1f6fb", "#3f5f78", "#5d93ad"] },
  { value: "sakura", label: "樱花林", colors: ["#fdf1f3", "#8f3f58", "#e27a9b"] },
  { value: "ocean", label: "珊瑚海域", colors: ["#e7f4f5", "#1f6f78", "#e07a6a"] },
  { value: "lavender", label: "紫水晶", colors: ["#f3edfb", "#6b4aa0", "#9a6fc7"] },
  { value: "graphite", label: "深暗古城", colors: ["#14191d", "#9ec9c4", "#3fb7b0"] },
  { value: "forge", label: "苦力怕", colors: ["#0d130f", "#b8d6b0", "#5ec24a"] },
  { value: "ink", label: "红石", colors: ["#f1ede5", "#a32b20", "#d94a3a"] },
  { value: "neon", label: "末地虚空", colors: ["#0b0a14", "#b79cf7", "#3ec6b8"] },
  { value: "launcher", label: "草方块", colors: ["#1d1d1d", "#6cc349", "#8a5a32"] },
  { value: "christmas", label: "圣诞", colors: ["#fff5f2", "#b3262e", "#2f7d4a"] },
];

const themeDialogOpen = ref(false);
const themeDraft = ref<CustomTheme | null>(null);
const themeEditing = ref(false);

function cssVarHex(name: string, fallback: string) {
  const raw = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.test(raw) ? raw : fallback;
}

/// 新建时以当前主题的关键色为种子；编辑时复制原主题
function openThemeEditor(existing?: CustomTheme) {
  if (existing) {
    themeDraft.value = { ...existing };
    themeEditing.value = true;
    themeDialogOpen.value = true;
    return;
  }
  const activeId = form.theme.startsWith("custom:") ? form.theme.slice(7) : "";
  const active = activeId
    ? form.custom_themes.find((item) => item.id === activeId)
    : undefined;
  const seed = active
    ? { ...active }
    : {
        paper: cssVarHex("--paper", "#f4ebdd"),
        panel: cssVarHex("--panel", "#fffdf6"),
        primary: cssVarHex("--walnut", "#6f4224"),
        accent: cssVarHex("--moss", "#5e7b49"),
        title: cssVarHex("--walnut-deep", "#462812"),
        text: cssVarHex("--ink", "#2b2118"),
        muted: cssVarHex("--muted", "#96836d"),
        line: cssVarHex("--line", "#e4d5bb"),
      };
  themeDraft.value = {
    ...seed,
    id: `theme-${Date.now().toString(36)}`,
    name: active
      ? `${active.name} 副本`
      : `自定义主题 ${form.custom_themes.length + 1}`,
  };
  themeEditing.value = false;
  themeDialogOpen.value = true;
}

function saveTheme(theme: CustomTheme) {
  const next = { ...theme, name: theme.name.trim() || "未命名主题" };
  const list = form.custom_themes.slice();
  const index = list.findIndex((item) => item.id === next.id);
  if (index >= 0) list[index] = next;
  else list.push(next);
  form.custom_themes = list;
  form.theme = `custom:${next.id}`;
  // 编辑当前主题时 form.theme 没变，watcher 不会触发，手动应用一次
  applyTheme(form.theme, form.custom_themes);
  themeDialogOpen.value = false;
  themeDraft.value = null;
  notify(index >= 0 ? `已更新主题「${next.name}」` : `已添加主题「${next.name}」`);
}

async function removeTheme(theme: CustomTheme) {
  const ok = await confirm(`删除主题「${theme.name}」？`, {
    title: "删除自定义主题",
    kind: "warning",
  });
  if (!ok) return;
  form.custom_themes = form.custom_themes.filter((item) => item.id !== theme.id);
  if (form.theme === `custom:${theme.id}`) {
    form.theme = "paper";
    applyTheme("paper", form.custom_themes);
  }
  notify(`已删除主题「${theme.name}」`);
}

const builtinBackgrounds = [
  { value: "forest", label: "晨雾森林", image: bgForest },
  { value: "dune", label: "沙漠神殿", image: bgDune },
  { value: "sakura", label: "樱花林", image: bgSakura },
  { value: "ocean", label: "珊瑚海域", image: bgOcean },
  { value: "aurora", label: "雪原极光", image: bgAurora },
  { value: "parchment", label: "下界要塞", image: bgParchment },
  { value: "porcelain", label: "冰刺雪原", image: bgPorcelain },
  { value: "cloud", label: "云上浮岛", image: bgCloud },
  { value: "mist", label: "末地虚空", image: bgMist },
  { value: "grid", label: "深暗古城", image: bgGrid },
  { value: "neon", label: "繁茂洞穴", image: bgNeon },
  { value: "christmas", label: "圣诞雪村", image: bgChristmas },
];

const densityOptions = [
  { value: "compact", label: "紧凑" },
  { value: "normal", label: "标准" },
  { value: "comfy", label: "宽松" },
];

/// 字体预览直接使用对应字体栈，点选后立即应用到整个界面
const fontOptions = [
  {
    value: "default",
    label: "默认",
    stack: '"Microsoft YaHei UI", "Microsoft YaHei", "PingFang SC", sans-serif',
  },
  {
    value: "yahei",
    label: "黑体",
    stack: '"Microsoft YaHei", "PingFang SC", "Noto Sans SC", sans-serif',
  },
  {
    value: "songti",
    label: "宋体",
    stack: '"SimSun", "Songti SC", "Noto Serif SC", serif',
  },
  {
    value: "kaiti",
    label: "楷体",
    stack: '"KaiTi", "STKaiti", "楷体", serif',
  },
];

const memoryModes = [
  { value: "auto", label: "自动（G1GC）" },
  { value: "g1gc", label: "调优 G1GC" },
  { value: "zgc", label: "ZGC（低暂停）" },
  { value: "custom", label: "自定义（不追加 GC 参数）" },
];

const totalMb = computed(() => store.systemMemory.total_mb || 0);
const usedMb = computed(() =>
  Math.max(0, totalMb.value - (store.systemMemory.available_mb || 0))
);
/// 推荐值由后端按「当前可用内存」实时计算，设置页定时刷新后随之波动
const recommendedMb = computed(() => store.systemMemory.recommended_mb || 4096);
const sliderMax = computed(() =>
  totalMb.value
    ? Math.min(32768, Math.max(2048, Math.floor((totalMb.value - 1024) / 512) * 512))
    : 16384
);
const effectiveMemory = computed(() =>
  form.memory_auto ? recommendedMb.value : form.memory_mb
);
const memoryGb = computed(() => (effectiveMemory.value / 1024).toFixed(1));
const usedPercent = computed(() =>
  totalMb.value ? Math.min(100, (usedMb.value / totalMb.value) * 100) : 0
);

/// Java 参数框里由「内存分配 / 内存管理」接管的参数：重复设置会互相覆盖
const javaArgConflicts = computed(() => {
  const args = form.java_args ?? "";
  const issues: string[] = [];
  if (/(^|\s)-Xm[sx]\S*/i.test(args)) {
    issues.push("内存大小（-Xms / -Xmx）由上方「内存分配」管理");
  }
  if (
    /(^|\s)-XX:[+-]?Use\w*GC\b/.test(args) ||
    /(^|\s)-XX:(?:G1|MaxGCPauseMillis|ConcGCThreads|ParallelGCThreads|InitiatingHeapOccupancyPercent)/i.test(
      args
    )
  ) {
    issues.push("垃圾回收策略由「内存管理」管理");
  }
  return issues;
});
const hasJavaConflict = computed(() => javaArgConflicts.value.length > 0);

/// 只剥离启动器接管的参数，保留用户自己加的额外项（如 -XX:+AlwaysPreTouch）
function stripManagedJavaArgs() {
  form.java_args = (form.java_args ?? "")
    .split(/\s+/)
    .filter((arg) => {
      if (!arg) return false;
      if (/^-Xm[sx]/i.test(arg)) return false;
      if (/^-XX:[+-]?Use\w*GC\b/.test(arg)) return false;
      if (
        /^-XX:(?:G1|MaxGCPauseMillis|ConcGCThreads|ParallelGCThreads|InitiatingHeapOccupancyPercent)/i.test(
          arg
        )
      ) {
        return false;
      }
      return true;
    })
    .join(" ");
}

function memoryLabel(mb: number) {
  return (mb / 1024).toFixed(1);
}

function setMemoryAuto() {
  form.memory_auto = true;
  form.memory_mb = recommendedMb.value;
}

function setMemoryManual() {
  form.memory_auto = false;
  if (form.memory_mb < 1024) form.memory_mb = recommendedMb.value;
}

watch(
  () => [form.memory_auto, recommendedMb.value],
  () => {
    if (form.memory_auto) form.memory_mb = recommendedMb.value;
  },
  { immediate: true }
);

watch(
  () => form.theme,
  (theme) => {
    if (theme) applyTheme(theme, form.custom_themes);
  }
);

watch(
  () => [
    form.background_blur,
    form.glass_blur,
    form.glass_opacity,
    form.home_glass_blur,
    form.home_glass_opacity,
    form.widgets_glass_blur,
    form.widgets_glass_opacity,
  ],
  () => {
    if (!store.config) return;
    store.config.background_blur = form.background_blur;
    store.config.glass_blur = form.glass_blur;
    store.config.glass_opacity = form.glass_opacity;
    // 启动台 / 组件栏独立玻璃参数即时预览
    store.config.home_glass_blur = form.home_glass_blur;
    store.config.home_glass_opacity = form.home_glass_opacity;
    store.config.widgets_glass_blur = form.widgets_glass_blur;
    store.config.widgets_glass_opacity = form.widgets_glass_opacity;
  }
);

watch(
  () => [
    form.background_dim,
    form.ui_font,
    form.ui_density,
    form.home_simple,
    form.ui_radius,
    form.ui_scale,
    form.wood_grain,
    form.shadow_strength,
    form.high_contrast,
    form.animations,
    form.animations_follow_system,
    form.window_vibrancy,
    form.xyebbs_api_key,
    form.xyebbs_api_secret,
    form.sakurafrp_token,
  ],
  () => {
    if (!store.config) return;
    store.config.background_dim = form.background_dim;
    store.config.ui_font = form.ui_font;
    store.config.ui_density = form.ui_density;
    store.config.home_simple = form.home_simple;
    store.config.ui_radius = form.ui_radius;
    store.config.ui_scale = form.ui_scale;
    store.config.wood_grain = form.wood_grain;
    store.config.shadow_strength = form.shadow_strength;
    store.config.high_contrast = form.high_contrast;
    // 动效与毛玻璃即时预览，不必等 600ms 防抖保存返回
    store.config.animations = form.animations;
    store.config.animations_follow_system = form.animations_follow_system;
    store.config.window_vibrancy = form.window_vibrancy;
    store.config.xyebbs_api_key = form.xyebbs_api_key;
    store.config.xyebbs_api_secret = form.xyebbs_api_secret;
    store.config.sakurafrp_token = form.sakurafrp_token;
  }
);

async function chooseBackground() {
  const path = await pickImage();
  if (!path) return;
  try {
    const info = await api.importBackground(path);
    store.backgroundPreset = "";
    store.backgroundUrl = info.data_url;
    // 单图与文件夹互斥，设置单图时清掉文件夹；背景图与窗口毛玻璃也互斥
    form.background_dir = null;
    form.background_image = info.path;
    form.window_vibrancy = false;
    await runAutoSave();
    notify("背景已应用并自动保存");
  } catch (err) {
    notify(`设置背景失败：${String(err)}`, "err");
  }
}

async function chooseBackgroundDir() {
  const dir = await pickDirectory("选择背景图文件夹");
  if (!dir) return;
  form.background_dir = dir;
  form.background_image = null;
  form.window_vibrancy = false;
  await runAutoSave();
  await loadBackground();
  notify("背景文件夹已应用，每次启动随机一张");
}

function previewBuiltin(name: string) {
  store.backgroundPreset = name;
  store.backgroundUrl = "";
  form.background_dir = null;
  form.background_image = `builtin:${name}`;
  // 背景图与窗口毛玻璃互斥
  form.window_vibrancy = false;
  // 旧默认值偏保守，首次选择内置底图时切到更能看出磨砂质感的一组参数
  if (form.background_blur === 18) form.background_blur = 4;
  if (form.glass_blur === 14) form.glass_blur = 18;
  if (form.glass_opacity === 78) form.glass_opacity = 62;
}

function clearBackground() {
  store.backgroundUrl = "";
  store.backgroundPreset = "";
  form.background_dir = null;
  form.background_image = null;
  notify("已移除背景");
}

/* ---------- 版本页卡片底图 ---------- */

const profileHeroPreview = ref(defaultProfileHero);
const profileCardPreview = ref(defaultProfileCard);
let previewSeq = 0;

async function loadProfilePreviews() {
  const seq = (previewSeq += 1);
  let hero = defaultProfileHero;
  let card = defaultProfileCard;
  if (form.profile_hero_image) {
    try {
      hero = await api.backgroundDataUrl(form.profile_hero_image);
    } catch {
      // 文件被移动/删除时保留内置图，不打断设置页
    }
  }
  if (form.profile_card_image) {
    try {
      card = await api.backgroundDataUrl(form.profile_card_image);
    } catch {
      // 同上
    }
  }
  // 连续切换图片时只采用最后一次结果，避免旧请求覆盖新预览
  if (seq !== previewSeq) return;
  profileHeroPreview.value = hero;
  profileCardPreview.value = card;
}

watch(
  () => [form.profile_hero_image, form.profile_card_image],
  () => void loadProfilePreviews(),
  { immediate: true }
);

async function chooseProfileCardImage(kind: "hero" | "card") {
  const path = await pickImage();
  if (!path) return;
  if (kind === "hero") {
    form.profile_hero_image = path;
    notify("游玩档案底图已更新");
  } else {
    form.profile_card_image = path;
    notify("最常玩版本底图已更新");
  }
  try {
    const url = await api.backgroundDataUrl(path);
    if (kind === "hero") profileHeroPreview.value = url;
    else profileCardPreview.value = url;
  } catch {
    // 保存后由 loadProfilePreviews 再次尝试
  }
}

function resetProfileCardImage(kind: "hero" | "card") {
  if (kind === "hero") {
    form.profile_hero_image = null;
    profileHeroPreview.value = defaultProfileHero;
    notify("已恢复游玩档案内置底图");
  } else {
    form.profile_card_image = null;
    profileCardPreview.value = defaultProfileCard;
    notify("已恢复最常玩版本内置底图");
  }
}

/// 背景适应方式选项（cover 为默认铺满裁剪）
const fitOptions = [
  { value: "cover", label: "铺满裁剪", short: "裁剪" },
  { value: "contain", label: "完整显示", short: "完整" },
  { value: "stretch", label: "拉伸铺满", short: "拉伸" },
  { value: "center", label: "原始大小", short: "原图" },
];

/// 圆角风格选项
const radiusOptions = [
  { value: "default", label: "默认" },
  { value: "sharp", label: "直角" },
  { value: "round", label: "圆润" },
];

/// 界面缩放百分比
const scaleOptions = [90, 100, 110, 120];

function scaleLabel(scale: number) {
  if (scale === 90) return "紧凑";
  if (scale === 100) return "标准";
  if (scale === 110) return "较大";
  return "最大";
}

/// 界面动效三档
const animationOptions = [
  { value: "on", label: "开启", preview: "流畅" },
  { value: "system", label: "跟随系统", preview: "自动" },
  { value: "off", label: "关闭", preview: "关闭" },
];

/// 界面动效三档：开启 / 跟随系统 / 关闭
const animationMode = computed(() =>
  !form.animations ? "off" : form.animations_follow_system ? "system" : "on"
);

function setAnimationMode(mode: string) {
  if (mode === "off") {
    form.animations = false;
    form.animations_follow_system = false;
  } else if (mode === "system") {
    form.animations = true;
    form.animations_follow_system = true;
  } else {
    form.animations = true;
    form.animations_follow_system = false;
  }
}

function setWindowVibrancy(value: boolean) {
  if (value && hasBackground.value) {
    notify("背景图与毛玻璃不能同时开启，请先移除背景图", "err");
    return;
  }
  form.window_vibrancy = value;
}

/* ---------- 启动台 / 组件栏独立玻璃参数 ---------- */

const homeGlassBlur = computed({
  get: () => form.home_glass_blur ?? form.glass_blur,
  set: (value: number) => {
    form.home_glass_blur = value;
  },
});
const homeGlassOpacity = computed({
  get: () => form.home_glass_opacity ?? form.glass_opacity,
  set: (value: number) => {
    form.home_glass_opacity = value;
  },
});
const homeGlassCustomized = computed(
  () =>
    form.home_glass_blur !== null ||
    form.home_glass_opacity !== null
);

const widgetsGlassBlur = computed({
  get: () => form.widgets_glass_blur ?? form.glass_blur,
  set: (value: number) => {
    form.widgets_glass_blur = value;
  },
});
const widgetsGlassOpacity = computed({
  get: () => form.widgets_glass_opacity ?? form.glass_opacity,
  set: (value: number) => {
    form.widgets_glass_opacity = value;
  },
});
const widgetsGlassCustomized = computed(
  () =>
    form.widgets_glass_blur !== null ||
    form.widgets_glass_opacity !== null
);

function resetGlassScope(scope: "home" | "widgets") {
  if (scope === "home") {
    form.home_glass_blur = null;
    form.home_glass_opacity = null;
    return;
  }
  form.widgets_glass_blur = null;
  form.widgets_glass_opacity = null;
}

/// 一键外观预设：性能优先 / 通透美观
function applyLookPreset(kind: "performance" | "beauty") {
  // 预设同时清掉启动台 / 组件栏的单独覆盖，回到跟随全局
  resetGlassScope("home");
  resetGlassScope("widgets");
  if (kind === "performance") {
    form.background_blur = 0;
    form.glass_blur = 0;
    form.glass_opacity = 92;
    form.background_dim = 18;
    form.window_vibrancy = false;
    notify("已应用「性能优先」：关闭模糊与毛玻璃，提高面板不透明度");
    return;
  }
  form.background_blur = 8;
  form.glass_blur = 20;
  form.glass_opacity = 58;
  form.background_dim = 12;
  form.window_vibrancy = !hasBackground.value;
  notify(
    hasBackground.value
      ? "已应用「通透美观」：背景图与磨砂面板参数已优化"
      : "已应用「通透美观」：已开启窗口毛玻璃与磨砂面板"
  );
}

/// 内置底图预览，直接使用与壁纸相同的 Minecraft 风格图片
const presetPreview: Record<string, string> = Object.fromEntries(
  builtinBackgrounds.map((bg) => [bg.value, `url("${bg.image}")`])
);

const hasBackground = computed(() =>
  Boolean(
    form.background_image ||
      form.background_dir ||
      store.backgroundUrl ||
      store.backgroundPreset
  )
);

const bgPreviewStyle = computed(() => {
  const style: Record<string, string> = {};
  if (store.backgroundUrl) {
    const size =
      form.background_fit === "contain"
        ? "contain"
        : form.background_fit === "center"
          ? "auto"
          : form.background_fit === "stretch"
            ? "100% 100%"
            : "cover";
    style.backgroundImage = `url("${store.backgroundUrl}")`;
    style.backgroundSize = size;
    style.backgroundPosition = "center";
    style.backgroundRepeat = "no-repeat";
    return style;
  }
  if (store.backgroundPreset) {
    style.backgroundImage = presetPreview[store.backgroundPreset] ?? "";
    style.backgroundSize = "cover";
    style.backgroundPosition = "center";
    style.backgroundRepeat = "no-repeat";
  }
  return style;
});

/* ---------- SakuraFrp 访问密钥验证 ---------- */
const sakuraTestBusy = ref(false);
const sakuraTestMsg = ref("");
const sakuraTestOk = ref(false);

async function testSakuraToken() {
  const token = form.sakurafrp_token.trim();
  if (!token) {
    sakuraTestOk.value = false;
    sakuraTestMsg.value = "请先填写访问密钥";
    return;
  }
  sakuraTestBusy.value = true;
  sakuraTestMsg.value = "";
  try {
    const account = await api.sakurafrpTestToken(token);
    form.sakurafrp_token = token;
    await saveConfig({ sakurafrp_token: token }, false);
    sakuraTestOk.value = true;
    sakuraTestMsg.value = `密钥有效：${account.name}（剩余流量 ${formatBytes(account.traffic_left)}）`;
  } catch (err) {
    sakuraTestOk.value = false;
    sakuraTestMsg.value = String(err);
  } finally {
    sakuraTestBusy.value = false;
  }
}

const sourceOptions = [
  { value: "auto", label: "自动（推荐）" },
  { value: "official", label: "官方优先" },
  { value: "mirror", label: "镜像优先" },
];

/// 文件/加载器多一个 CERNET 静态镜像选项
const fileSourceOptions = [
  ...sourceOptions,
  { value: "cernet", label: "CERNET 优先" },
];

/// 老配置没有分来源字段时，用旧的全局选项补齐，下拉框才能显示当前真实行为
function normalizeSources(config: Config) {
  const legacy = config.download_source || "auto";
  const keys = [
    "source_metadata",
    "source_files",
    "source_modrinth",
    "source_curseforge",
  ] as const;
  for (const key of keys) {
    if (!config[key]) config[key] = legacy;
  }
}

/* ---------- 下载源测速 ---------- */

const probes = ref<SourceProbe[]>([]);
const probeBusy = ref(false);

const probeGroups = computed(() => {
  const groups = [
    { key: "mojang", label: "游戏文件与加载器" },
    { key: "runtime", label: "Java 运行时（Mojang / Temurin / Zulu / Corretto）" },
    { key: "mirror", label: "内置镜像源（Maven / Cleanroom / GitHub 加速）" },
    { key: "mod", label: "Mod 接口（CurseForge / Modrinth）" },
    { key: "community", label: "国内资源社区（BBSMC / XyeBBS）" },
  ];
  return groups
    .map((group) => ({
      ...group,
      items: probes.value
        .filter((item) => item.group === group.key)
        // 可用的排前面，同状态按延迟从低到高
        .sort((a, b) =>
          a.ok === b.ok ? a.latency_ms - b.latency_ms : a.ok ? -1 : 1
        ),
    }))
    .filter((group) => group.items.length > 0);
});

async function runProbe() {
  if (probeBusy.value) return;
  probeBusy.value = true;
  probes.value = [];
  try {
    probes.value = await api.probeDownloadSources();
  } catch (err) {
    notify(`测速失败：${String(err)}`, "err");
  } finally {
    probeBusy.value = false;
  }
}

/// 支持 Mojang 官方目录，以及常见 OpenJDK 发行版的官方下载接口
const runtimeSource = ref("mojang");
const javaSources = [
  { value: "mojang", label: "Mojang 官方" },
  { value: "temurin", label: "Eclipse Temurin" },
  { value: "zulu", label: "Azul Zulu" },
  { value: "corretto", label: "Amazon Corretto" },
  { value: "oracle", label: "Oracle JDK" },
];

/// 接口读取失败时按各发行版的实际支持范围兜底
const fallbackMajors: Record<string, number[]> = {
  mojang: [8, 16, 17, 21, 25],
  temurin: [8, 11, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27],
  zulu: Array.from({ length: 20 }, (_, index) => index + 8),
  corretto: [8, 11, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27],
  oracle: Array.from({ length: 11 }, (_, index) => index + 17),
};

const runtimeMajors = ref<number[]>(fallbackMajors.mojang);
const javaOptions = ref<{ value: string; label: string }[]>([]);

function ensureRuntimeMajor() {
  const visible = javaOptions.value;
  if (visible.length && !visible.some((option) => option.value === runtimeMajor.value)) {
    const preferred = visible.find((option) => option.value === "21") ?? visible[visible.length - 1];
    runtimeMajor.value = preferred.value;
  }
}

/// 选项列表显式重算，避免切换筛选开关后下拉还停在旧列表。
function refreshJavaOptions() {
  const majors = filterJavaRuntimeMajors(runtimeMajors.value, form.java_runtime_lts_only);
  javaOptions.value = majors.map((major) => ({ value: String(major), label: `Java ${major}` }));
  ensureRuntimeMajor();
}

watch([runtimeMajors, () => form.java_runtime_lts_only], refreshJavaOptions, { immediate: true });

let javaOptionsToken = 0;

async function loadJavaOptions(source = runtimeSource.value) {
  const token = ++javaOptionsToken;
  let majors = fallbackMajors[source] ?? [];
  try {
    const list = await api.javaRuntimeMajors(source);
    if (list.length) majors = list;
  } catch {
    // 读取失败时保留内置选项
  }
  // 快速切换源时只认最后一次请求，避免慢响应把下拉写成上一个源的版本
  if (token !== javaOptionsToken || source !== runtimeSource.value) return;
  runtimeMajors.value = majors;
}

watch(runtimeSource, (source) => void loadJavaOptions(source));

const updateModes = [
  { value: "auto", label: "有新版本时自动下载" },
  { value: "notify", label: "有新版本时提示" },
  { value: "off", label: "关闭自动检查" },
];

/// 两个默认清单地址：国内加速走 jsDelivr，GitHub 原地址更新更及时。
const updateSources = [
  {
    value: "https://cdn.jsdelivr.net/gh/dawo4/DOCL@main/update.json",
    label: "国内加速（jsDelivr）",
  },
  {
    value: "https://raw.githubusercontent.com/dawo4/DOCL/main/update.json",
    label: "GitHub 原地址",
  },
  { value: "custom", label: "自定义地址" },
];

const updateSource = computed<string>({
  get: () =>
    updateSources.some((source) => source.value === form.update_url) ? form.update_url : "custom",
  set: (value) => {
    // 选自定义时保留当前地址，方便在预设基础上改
    if (value !== "custom") form.update_url = value;
  },
});

async function chooseDir() {
  const dir = await pickDirectory();
  if (dir) form.game_dir = dir;
}

async function chooseJavaDir() {
  const dir = await pickDirectory("选择 Java 安装位置");
  if (dir) form.java_install_dir = dir;
}

const gameDirs = ref<GameDirEntry[]>([]);
const activeDir = ref("");
const officialDir = ref("");
/// 目录路径 → 该目录下的版本数
const dirCounts = ref<Record<string, number>>({});

/// 截图/录屏时把 Windows 用户名替换成 Player，避免公开本机用户名
const privacy = computed(() => import.meta.env.DEV && store.maskIds);

function maskPath(path: string) {
  if (!privacy.value) return path;
  return path.replace(/([A-Za-z]:\\Users\\)[^\\/]+/i, "$1Player");
}
const dirBusy = ref(false);

onMounted(loadDirs);

const appVersion = ref("");
const portable = ref(false);
const updateInfo = ref<UpdateInfo | null>(null);
const updateBusy = ref(false);
const updateError = ref("");
const updatePath = ref("");

/// 当前版本的启动器更新任务（统一下载队列里，支持进度、暂停与取消）
const updateJob = computed(() => {
  const latest = updateInfo.value?.latest ?? startupUpdate.value?.info.latest ?? "";
  return (
    [...store.jobs]
      .reverse()
      .find(
        (job) =>
          job.key?.startsWith("launcher-update:") &&
          (!latest || job.key.startsWith(`launcher-update:${latest}:`))
      ) ?? null
  );
});

const updateProgress = computed(() => {
  const progress = updateJob.value?.progress;
  if (!progress) return null;
  return { downloaded: progress.bytes_done, total: progress.bytes_total };
});

const updatePercent = computed(() => {
  const progress = updateProgress.value;
  if (!progress || !progress.total) return 0;
  return Math.min(100, Math.round((progress.downloaded / progress.total) * 100));
});

const updateProgressText = computed(() => {
  const progress = updateProgress.value;
  if (!progress) return "";
  if (progress.total) return `${updatePercent.value}%`;
  return `${(progress.downloaded / 1048576).toFixed(1)} MB`;
});

const updateDownloading = computed(() => {
  const job = updateJob.value;
  return (
    !!job &&
    (job.status === "queued" || job.status === "running" || job.status === "paused")
  );
});

/// 便携版优先取压缩包地址；没配便携包时回退到安装包
const updateTargetUrl = computed(() =>
  portable.value && updateInfo.value?.portable_url
    ? updateInfo.value.portable_url
    : updateInfo.value?.url ?? ""
);
const isPortablePack = computed(() => /\.zip$/i.test(updateTargetUrl.value));

async function initUpdateSection() {
  try {
    appVersion.value = await api.appVersion();
  } catch {
    appVersion.value = "";
  }
  try {
    portable.value = await api.appPortable();
  } catch {
    portable.value = false;
  }
  // 启动时已经检查到的新版本直接接续展示，不用再点一次检查
  if (startupUpdate.value) {
    updateInfo.value = startupUpdate.value.info;
    updatePath.value = startupUpdate.value.path ?? "";
  }
}

/// 主界面提示条下载完成或手动检查后同步到设置页
watch(startupUpdate, (value) => {
  if (!value) return;
  updateInfo.value = value.info;
  updatePath.value = value.path ?? "";
});

/// 从启动失败提示、联机页或主界面更新提示条跳过来时，定位到对应分类
watch(
  () => store.settingsFocus,
  (focus) => {
    if (!focus) return;
    if (focus === "java" || focus === "performance" || focus === "update") {
      settingsTab.value = focus;
    }
    store.settingsFocus = null;
  },
  { immediate: true }
);

onMounted(() => {
  void initUpdateSection();
  void refreshMemory();
  void loadJavaOptions();
  memoryTimer = window.setInterval(skipWhenHidden(() => void refreshMemory()), 2000);
});

onBeforeUnmount(() => {
  autoSaver.cancelPending();
  if (memoryTimer) window.clearInterval(memoryTimer);
  if (autoSaver.hasPending()) void runAutoSave();
});

async function checkUpdate() {
  if (updateBusy.value) return;
  const previous = startupUpdate.value;
  updateBusy.value = true;
  updateError.value = "";
  try {
    const info = await api.updateCheck(form.update_url);
    updateInfo.value = info;
    if (info.available) {
      const entry = beginUpdateCheck(info, portable.value);
      // 同一个更新包之前已经下好时保留路径，不用重新点一次下载
      if (
        previous &&
        previous.info.latest === info.latest &&
        previous.targetUrl === entry.targetUrl &&
        previous.path
      ) {
        startupUpdate.value = { ...entry, path: previous.path };
        updatePath.value = previous.path;
      } else {
        updatePath.value = entry.path ?? "";
      }
    } else {
      startupUpdate.value = null;
      updatePath.value = "";
    }
  } catch (err) {
    // 检查失败时保留上一次结果（包括已下载好的更新包），只显示错误
    startupUpdate.value = previous;
    updateError.value = String(err);
  } finally {
    updateBusy.value = false;
  }
}

async function downloadUpdate() {
  if (!updateInfo.value || updateBusy.value || updateDownloading.value) return;
  if (!startupUpdate.value && updateInfo.value.available) {
    beginUpdateCheck(updateInfo.value, portable.value);
  }
  updateBusy.value = true;
  updateError.value = "";
  try {
    const path = await downloadLauncherUpdate();
    if (path) updatePath.value = path;
  } catch (err) {
    updateError.value = String(err);
  } finally {
    updateBusy.value = false;
  }
}

async function cancelUpdate() {
  const job = updateJob.value;
  if (job) await cancelJob(job.id);
}

/// 便携版原地更新：解压、替换自身并重启，数据在程序目录内不受影响
const applyingUpdate = ref(false);

async function applyPortableUpdate() {
  if (!updatePath.value || applyingUpdate.value) return;
  applyingUpdate.value = true;
  try {
    await installLauncherUpdate();
  } catch (err) {
    notify(`便携更新失败：${String(err)}`, "err");
  } finally {
    // 用户在确认弹窗点取消时不会退出，需要恢复按钮
    applyingUpdate.value = false;
  }
}

async function installUpdate() {
  if (!updatePath.value || applyingUpdate.value) return;
  applyingUpdate.value = true;
  try {
    await installLauncherUpdate();
  } catch (err) {
    updateError.value = String(err);
  } finally {
    applyingUpdate.value = false;
  }
}

async function loadDirs() {
  try {
    const view = await api.gameDirs();
    gameDirs.value = view.dirs;
    activeDir.value = view.active;
    officialDir.value = view.official;
  } catch {
    gameDirs.value = [];
  }
  await loadDirCounts();
}

/// 每个目录下的版本数量，用于在列表里显示
async function loadDirCounts() {
  try {
    dirCounts.value = await api.gameDirVersionCounts();
  } catch {
    dirCounts.value = {};
  }
}

async function adoptConfig(config: Config) {
  syncing = true;
  store.config = config;
  Object.assign(form, config);
  normalizeSources(form);
  await nextTick();
  syncing = false;
  activeDir.value = config.game_dir;
  await refreshInstalled();
  await refreshVersions(true);
  await refreshInstanceMetas();
  await loadDirs();
  if (
    config.selected_version &&
    !store.installed.some((item) => item.id === config.selected_version)
  ) {
    await saveConfig({ selected_version: store.installed[0]?.id ?? null });
  }
}

async function switchDir(path: string) {
  if (dirBusy.value || path === activeDir.value) return;
  dirBusy.value = true;
  try {
    await flushAutoSave();
    await adoptConfig(await api.switchGameDir(path));
    notify(`已切换到 ${path}`);
  } catch (err) {
    notify(`切换目录失败：${String(err)}`, "err");
  } finally {
    dirBusy.value = false;
  }
}

async function addDir() {
  const path = await pickDirectory();
  if (!path) return;
  dirBusy.value = true;
  try {
    await flushAutoSave();
    await adoptConfig(await api.addGameDir(path));
    notify(`已添加并切换到 ${path}`);
  } catch (err) {
    notify(`添加目录失败：${String(err)}`, "err");
  } finally {
    dirBusy.value = false;
  }
}

async function useOfficialDir() {
  if (!officialDir.value) return;
  dirBusy.value = true;
  try {
    await flushAutoSave();
    await adoptConfig(await api.addGameDir(officialDir.value));
    notify("已切换到官方启动器目录");
  } catch (err) {
    notify(`切换目录失败：${String(err)}`, "err");
  } finally {
    dirBusy.value = false;
  }
}

async function removeDir(path: string) {
  dirBusy.value = true;
  try {
    await flushAutoSave();
    await adoptConfig(await api.removeGameDir(path));
    notify("已从目录列表移除，磁盘文件未删除");
  } catch (err) {
    notify(`移除目录失败：${String(err)}`, "err");
  } finally {
    dirBusy.value = false;
  }
}

async function rescanJava() {
  await refreshJava();
  notify(`检测到 ${store.javaList.length} 个 Java`);
}

const javaBusy = ref(false);

/// 手动添加自动检测不到的 Java（自定义目录、绿色版 JDK 等）
async function addManualJava() {
  if (javaBusy.value) return;
  const path = await pickJavaExe();
  if (!path) return;
  javaBusy.value = true;
  try {
    await flushAutoSave();
    const info = await api.addJava(path);
    form.java_path = info.path;
    await refreshJava();
    await refreshConfig();
    notify(`已添加 Java ${info.major}（${info.vendor} ${info.kind}），并设为优先使用`);
  } catch (err) {
    notify(`添加 Java 失败：${String(err)}`, "err");
  } finally {
    javaBusy.value = false;
  }
}

async function installRuntime() {
  if (runtimeBusy.value) return;
  runtimeBusy.value = true;
  try {
    await installJava(Number(runtimeMajor.value), runtimeSource.value);
  } finally {
    runtimeBusy.value = false;
  }
}

const backupBusy = ref(false);
const pclBusy = ref(false);
const hmclBusy = ref(false);
const launcherBusy = ref("");
const launcherKind = ref<"curseforge" | "prism">("curseforge");
const launcherRoot = ref("");
const launcherPreview = ref<LauncherImportPreview | null>(null);
const launcherSelected = ref<string[]>([]);
const cleaningJunk = ref(false);

const diskOpen = ref(false);
const diskBusy = ref(false);
const diskData = ref<DiskUsage | null>(null);
const diskExpanded = ref<Record<string, boolean>>({});

async function loadDiskUsage() {
  if (diskBusy.value) return;
  diskBusy.value = true;
  try {
    diskData.value = await api.diskUsage();
  } catch (err) {
    notify(`统计磁盘占用失败：${String(err)}`, "err");
  } finally {
    diskBusy.value = false;
  }
}

function openDiskUsage() {
  diskOpen.value = true;
  diskExpanded.value = {};
  void loadDiskUsage();
}

function toggleDiskRow(key: string) {
  diskExpanded.value = { ...diskExpanded.value, [key]: !diskExpanded.value[key] };
}

function openUsagePath(path: string | null | undefined) {
  if (path) void openFolder(path);
}

/// 清理启动器缓存与各版本的游戏日志、崩溃报告；存档与 Mod 不受影响
async function cleanJunk() {
  if (cleaningJunk.value) return;
  const ok = await confirm(
    "会删除启动器的临时文件与旧缓存，以及所有版本的游戏日志、崩溃报告。存档、Mod、配置和修复备份都不会动。继续吗？",
    { title: "清理游戏垃圾", kind: "warning" }
  );
  if (!ok) return;
  cleaningJunk.value = true;
  try {
    const result = await api.cleanJunk();
    if (result.files > 0) {
      notify(`已清理 ${result.files} 个文件，释放 ${formatBytes(result.freed)}`);
    } else {
      notify("没有找到需要清理的垃圾文件");
    }
    if (result.failed) {
      notify(`有 ${result.failed} 项删除失败，可能正被占用`, "err");
    }
  } catch (err) {
    notify(`清理失败：${String(err)}`, "err");
  } finally {
    cleaningJunk.value = false;
  }
}

/// 从 PCL 目录读取设置并迁移；账号缓存是加密的，只能重新登录
async function importFromPcl() {
  if (pclBusy.value || hmclBusy.value || launcherBusy.value) return;
  const dir = await pickDirectory("选择 PCL 所在文件夹");
  if (!dir) return;
  pclBusy.value = true;
  try {
    await flushAutoSave();
    const preview = await api.pclImportPreview(dir);
    const ok = await confirm(
      `将从 ${preview.root} 导入以下设置：\n\n${preview.findings.join("\n")}\n\n只覆盖读到的项，其余保持现状。`,
      { title: "从 PCL 迁移", kind: "info" }
    );
    if (!ok) return;
    const config = await api.pclImportApply(dir);
    await adoptConfig(config);
    await loadBackground();
    notify("已导入 PCL 设置");
  } catch (err) {
    notify(`导入 PCL 设置失败：${String(err)}`, "err");
  } finally {
    pclBusy.value = false;
  }
}

/// 从 HMCL 目录读取设置并迁移；同样只读不写，账号需要重新登录
async function importFromHmcl() {
  if (pclBusy.value || hmclBusy.value || launcherBusy.value) return;
  const dir = await pickDirectory("选择 HMCL 所在文件夹（含 hmcl.json）");
  if (!dir) return;
  hmclBusy.value = true;
  try {
    await flushAutoSave();
    const preview = await api.hmclImportPreview(dir);
    const ok = await confirm(
      `将从 ${preview.root} 导入以下设置：\n\n${preview.findings.join("\n")}\n\n只覆盖读到的项，其余保持现状。`,
      { title: "从 HMCL 迁移", kind: "info" }
    );
    if (!ok) return;
    const config = await api.hmclImportApply(dir);
    await adoptConfig(config);
    await loadBackground();
    notify("已导入 HMCL 设置");
  } catch (err) {
    notify(`导入 HMCL 设置失败：${String(err)}`, "err");
  } finally {
    hmclBusy.value = false;
  }
}

/// CurseForge / Prism 实例接管：先只读预览，再让用户勾选确认
async function openLauncherImport(kind: "curseforge" | "prism", useDefault = false) {
  if (pclBusy.value || hmclBusy.value || launcherBusy.value) return;
  launcherBusy.value = kind;
  try {
    await flushAutoSave();
    let dir: string | null;
    if (useDefault) {
      dir = await api.launcherImportDefault(kind);
      if (!dir) {
        notify(
          kind === "curseforge"
            ? "没有找到默认 CurseForge 目录，请手动选择"
            : "没有找到默认 Prism / MultiMC 目录，请手动选择",
          "err"
        );
        return;
      }
    } else {
      dir = await pickDirectory(
        kind === "curseforge"
          ? "选择 CurseForge 的 minecraft 或 Instances 目录"
          : "选择 Prism / MultiMC 启动器目录或 instances 目录"
      );
    }
    if (!dir) return;
    const preview = await api.launcherImportPreview(kind, dir);
    launcherKind.value = kind;
    launcherRoot.value = dir;
    launcherPreview.value = preview;
    launcherSelected.value = preview.instances.map((item) => item.id);
  } catch (err) {
    notify(`读取实例失败：${String(err)}`, "err");
  } finally {
    launcherBusy.value = "";
  }
}

function toggleLauncherSelected(id: string) {
  if (launcherSelected.value.includes(id)) {
    launcherSelected.value = launcherSelected.value.filter((item) => item !== id);
  } else {
    launcherSelected.value = [...launcherSelected.value, id];
  }
}

async function confirmLauncherImport() {
  if (!launcherPreview.value || launcherBusy.value) return;
  if (!launcherSelected.value.length) {
    notify("请至少勾选一个要接管的实例", "err");
    return;
  }
  const kind = launcherKind.value;
  const dir = launcherRoot.value;
  const selected = [...launcherSelected.value];
  launcherBusy.value = kind;
  try {
    await flushAutoSave();
    const result = await api.launcherImportApply(kind, dir, selected);
    await adoptConfig(result.config);
    await loadBackground();
    launcherPreview.value = null;
    if (result.skipped.length) {
      notify(
        `已接管 ${result.applied.length} 个实例，跳过 ${result.skipped.length} 个：${result.skipped.join("；")}`,
        "err"
      );
    } else {
      notify(`已接管 ${result.applied.length} 个实例，可在设置中切换游戏目录查看`);
    }
  } catch (err) {
    notify(`接管失败：${String(err)}`, "err");
  } finally {
    launcherBusy.value = "";
  }
}

async function exportSettings() {
  if (backupBusy.value) return;
  const path = await saveSettingsDialog();
  if (!path) return;
  backupBusy.value = true;
  try {
    await flushAutoSave();
    await api.exportSettings(path);
    notify("设置已导出");
  } catch (err) {
    notify(`导出设置失败：${String(err)}`, "err");
  } finally {
    backupBusy.value = false;
  }
}

async function importSettings() {
  const path = await pickSettingsFile();
  if (!path) return;
  backupBusy.value = true;
  try {
    await flushAutoSave();
    const config = await api.importSettings(path);
    await adoptConfig(config);
    await loadBackground();
    notify("设置已导入并生效");
  } catch (err) {
    notify(`导入设置失败：${String(err)}`, "err");
  } finally {
    backupBusy.value = false;
  }
}

function useAutoJava() {
  form.java_path = null;
  notify("已改为自动选择 Java");
}

/// 删除启动器下载的运行时，或把手动添加的条目从列表移除（不动磁盘文件）
async function removeJava(path: string, source: string) {
  const runtime = source === "启动器运行时";
  const ok = await confirm(
    runtime
      ? "确定删除这个 Java 运行时？删除后需要重新下载才能使用。"
      : "确定从列表里移除这个 Java？磁盘上的文件不会被删除。",
    { title: runtime ? "删除 Java 运行时" : "移除 Java", kind: "warning" }
  );
  if (!ok) return;
  try {
    await api.deleteJava(path);
    if (form.java_path === path) form.java_path = null;
    await refreshJava();
    notify(runtime ? "已删除该 Java 运行时" : "已从列表移除该 Java");
  } catch (err) {
    notify(`删除失败：${String(err)}`, "err");
  }
}
</script>

<template>
  <div class="page">
    <div class="settings-layout">
      <aside class="settings-side card">
        <button
          v-for="tab in settingsTabs"
          :key="tab.value"
          class="settings-side__item"
          :class="{ 'settings-side__item--active': settingsTab === tab.value }"
          @click="selectTab(tab.value)"
        >
          <AppIcon :name="tab.icon" :size="16" />
          <span class="settings-side__label">{{ tab.label }}</span>
        </button>
      </aside>

      <div class="settings-main">
    <section v-if="settingsTab === 'game'" class="card card-pad group reveal">
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">游戏与启动</div>
        </div>
        <span class="group-line" />
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>游戏目录</strong>
          <span>versions / assets / libraries 都放在这里；路径不可直接编辑</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="dir-current">
            <span class="dir-current__path mono" :title="form.game_dir">
              {{ maskPath(form.game_dir) }}
            </span>
            <div class="dir-current__actions">
              <button class="dir-link" @click="openFolder(form.game_dir)">
                <AppIcon name="folder-open" :size="14" />
                在文件资源管理器中显示
              </button>
              <WoodButton variant="soft" size="sm" @click="chooseDir">更改目录</WoodButton>
            </div>
          </div>
        </div>
      </div>
      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>游戏目录列表</strong>
          <span>可以保存多个 .minecraft 文件夹，随时切换</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="dir-list">
            <div
              v-for="dir in gameDirs"
              :key="dir.path"
              class="dir-row"
              :class="{ 'dir-row--active': dir.path === activeDir }"
            >
              <button class="dir-row__main" @click="switchDir(dir.path)">
                <AppIcon name="folder" :size="15" />
                <span class="dir-row__text">
                  <strong>{{ dir.name }}</strong>
                  <span class="mono">{{ maskPath(dir.path) }}</span>
                </span>
                <span class="dir-row__count mono">{{ dirCounts[dir.path] ?? 0 }} 个版本</span>
                <span v-if="dir.path === activeDir" class="tag tag--grass">当前</span>
              </button>
              <IconButton
                icon="folder-open"
                label="打开目录"
                :size="28"
                @click="openFolder(dir.path)"
              />
              <IconButton
                icon="trash"
                label="从列表移除"
                :size="28"
                :disabled="gameDirs.length <= 1 || dirBusy"
                @click="removeDir(dir.path)"
              />
            </div>
          </div>
          <div class="row dir-actions">
            <WoodButton variant="soft" size="sm" :disabled="dirBusy" @click="addDir">
              <AppIcon name="plus" :size="14" />
              添加已有文件夹
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="dirBusy || !officialDir"
              @click="useOfficialDir"
            >
              官方启动器目录
            </WoodButton>
          </div>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>版本隔离</strong>
          <span>每个版本使用独立的游戏目录，存档互不影响</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.version_isolation" />
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>启动窗口尺寸</strong>
          <span>游戏内分辨率，按需调整</span>
        </div>
        <div class="setting__control">
          <div class="row resolution">
            <WoodInput
              :model-value="String(form.window_width)"
              placeholder="宽"
              @update:model-value="form.window_width = Number($event) || 1280"
            />
            <span class="muted resolution__x">×</span>
            <WoodInput
              :model-value="String(form.window_height)"
              placeholder="高"
              @update:model-value="form.window_height = Number($event) || 720"
            />
          </div>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>从 PCL 迁移</strong>
          <span>选择 PCL 所在文件夹，读取内存、Java、窗口与下载设置，并接管它的全部游戏文件夹；账号需重新登录</span>
        </div>
        <div class="setting__control">
          <WoodButton variant="ghost" size="sm" :disabled="pclBusy || hmclBusy || !!launcherBusy" @click="importFromPcl">
            <AppIcon name="package" :size="14" />
            {{ pclBusy ? "读取中…" : "选择 PCL 文件夹" }}
          </WoodButton>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>从 HMCL 迁移</strong>
          <span>选择 HMCL 所在文件夹，读取启动配置、游戏目录、内存、Java 与窗口设置；账号需重新登录</span>
        </div>
        <div class="setting__control">
          <WoodButton variant="ghost" size="sm" :disabled="pclBusy || hmclBusy || !!launcherBusy" @click="importFromHmcl">
            <AppIcon name="package" :size="14" />
            {{ hmclBusy ? "读取中…" : "选择 HMCL 文件夹" }}
          </WoodButton>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>从 CurseForge App 接管</strong>
          <span>只读扫描 CurseForge 的实例目录（默认位置会自动读取 CurseForge 设置里的 minecraftRoot，也可直接选择 CurseForge 安装目录），预览后可勾选要接管的实例；只登记游戏目录与实例元数据，不改动原目录</span>
        </div>
        <div class="setting__control">
          <div class="row">
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="pclBusy || hmclBusy || !!launcherBusy"
              @click="openLauncherImport('curseforge', true)"
            >
              <AppIcon name="package" :size="14" />
              {{ launcherBusy === "curseforge" ? "读取中…" : "默认位置" }}
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="pclBusy || hmclBusy || !!launcherBusy"
              @click="openLauncherImport('curseforge')"
            >
              选择文件夹
            </WoodButton>
          </div>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>从 Prism / MultiMC 接管</strong>
          <span>只读扫描 instances 下的 Prism / MultiMC 实例（支持便携版外层目录与 .tmp 临时实例），预览实例名、版本与加载器后勾选接管；原目录只读，不复制、不修改</span>
        </div>
        <div class="setting__control">
          <div class="row">
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="pclBusy || hmclBusy || !!launcherBusy"
              @click="openLauncherImport('prism', true)"
            >
              <AppIcon name="package" :size="14" />
              {{ launcherBusy === "prism" ? "读取中…" : "默认位置" }}
            </WoodButton>
            <WoodButton
              variant="ghost"
              size="sm"
              :disabled="pclBusy || hmclBusy || !!launcherBusy"
              @click="openLauncherImport('prism')"
            >
              选择文件夹
            </WoodButton>
          </div>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>配置备份</strong>
          <span>导出为 JSON 文件，可在另一台电脑导入；不含账号、皮肤与存档</span>
        </div>
        <div class="setting__control">
          <div class="row">
            <WoodButton variant="soft" size="sm" :disabled="backupBusy" @click="exportSettings">
              导出设置
            </WoodButton>
            <WoodButton variant="ghost" size="sm" :disabled="backupBusy" @click="importSettings">
              导入设置
            </WoodButton>
          </div>
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>清理游戏垃圾</strong>
          <span>清理启动器的临时文件与旧缓存，以及所有版本的日志、崩溃报告等可再生成的内容</span>
        </div>
        <div class="setting__control">
          <WoodButton variant="soft" size="sm" :disabled="cleaningJunk" @click="cleanJunk">
            <AppIcon name="trash" :size="14" />
            {{ cleaningJunk ? "清理中…" : "清理游戏垃圾" }}
          </WoodButton>
        </div>
      </div>
      <div class="setting setting--last">
        <div class="setting__label">
          <strong>磁盘占用</strong>
          <span>按实例与内容类型统计游戏目录和启动器数据占用的空间，可直接打开对应目录清理</span>
        </div>
        <div class="setting__control">
          <WoodButton variant="soft" size="sm" @click="openDiskUsage">
            <AppIcon name="layers" :size="14" />
            查看占用
          </WoodButton>
        </div>
      </div>
    </section>

    <section v-if="settingsTab === 'java'" class="card card-pad group reveal" style="--i: 1">
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">Java 运行时</div>
        </div>
        <span class="group-line" />
        <div class="row">
          <WoodButton variant="ghost" size="sm" @click="rescanJava">
            <AppIcon name="refresh" :size="14" />
            重新检测
          </WoodButton>
          <WoodButton variant="soft" size="sm" :disabled="javaBusy" @click="addManualJava">
            <AppIcon name="plus" :size="14" />
            {{ javaBusy ? "校验中…" : "手动添加" }}
          </WoodButton>
        </div>
      </div>

      <p class="muted small">
        按版本自动选择 Java；手动指定后优先使用。
      </p>

      <div class="java-list">
        <div
          v-for="java in store.javaList"
          :key="java.path"
          class="java-item"
          :class="{ 'java-item--active': form.java_path === java.path }"
          role="button"
          tabindex="0"
          @click="form.java_path = java.path"
          @keydown.enter="form.java_path = java.path"
        >
          <span class="java-item__major display">Java {{ java.major }}</span>
          <span class="java-item__path mono" :title="java.path">{{ java.path }}</span>
          <AppIcon
            v-if="form.java_path === java.path"
            name="check"
            :size="16"
            class="java-item__check"
          />
          <span class="tag">{{ java.vendor }} {{ java.kind }}</span>
          <span class="tag">{{ java.source }}</span>
          <IconButton
            v-if="['启动器运行时', '手动添加', '手动指定'].includes(java.source)"
            icon="trash"
            :label="java.source === '启动器运行时' ? '删除这个运行时' : '从列表移除'"
            variant="danger-quiet"
            :size="30"
            @click.stop="removeJava(java.path, java.source)"
          />
        </div>
        <div v-if="!store.javaList.length" class="java-empty">
          未检测到 Java，可手动添加或直接下载。
        </div>
      </div>

      <div class="row java-actions">
        <WoodButton variant="ghost" size="sm" @click="useAutoJava">
          <AppIcon name="refresh" :size="14" />
          恢复自动选择
        </WoodButton>
        <span class="muted small" v-if="form.java_path">指定：{{ form.java_path }}</span>
        <span class="muted small" v-else>当前：自动选择</span>
      </div>

      <div class="divider" />

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>Java 安装位置</strong>
          <span>下载的运行时保存到这里，默认使用启动器数据目录</span>
        </div>
        <div class="setting__control">
          <div class="path-card">
            <span
              class="path-card__text mono"
              :title="form.java_install_dir || '默认（启动器数据目录）'"
            >
              {{ form.java_install_dir || "默认（启动器数据目录）" }}
            </span>
            <div class="path-card__foot">
              <span class="muted small">
                {{ form.java_install_dir ? "自定义位置" : "默认位置" }}
              </span>
              <div class="path-card__buttons">
                <WoodButton variant="soft" size="sm" @click="chooseJavaDir">
                  选择目录
                </WoodButton>
                <IconButton
                  v-if="form.java_install_dir"
                  icon="trash"
                  label="恢复默认位置"
                  variant="danger-quiet"
                  :size="34"
                  @click="form.java_install_dir = null"
                />
              </div>
            </div>
          </div>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>仅列出长期支持（LTS）版本</strong>
          <span>关闭后将列出其他版本以供下载</span>
        </div>
        <div class="row runtime-filter">
          <WoodToggle v-model="form.java_runtime_lts_only" />
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>下载 Java 运行时</strong>
          <span>官方与常见发行版；Oracle JDK 需遵守 OTN 许可</span>
        </div>
        <div class="setting__control">
          <div class="row">
            <WoodSelect v-model="runtimeSource" :options="javaSources" class="runtime-source" />
            <WoodSelect v-model="runtimeMajor" :options="javaOptions" class="runtime-select" />
            <WoodButton
              variant="soft"
              size="sm"
              class="runtime-action"
              :disabled="runtimeBusy"
              @click="installRuntime"
            >
              <AppIcon name="install" :size="14" />
              {{ runtimeBusy ? "安装中…" : "下载并安装" }}
            </WoodButton>
          </div>
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'appearance'"
      class="card card-pad group reveal"
      :style="{ '--i': 2 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">外观</div>
        </div>
        <span class="group-line" />
      </div>

      <div class="appearance-group">
        <div class="appearance-group__head">
          <strong>主题与配色</strong>
          <span>主题预设与文字对比度</span>
        </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>主题配色</strong>
          <span>即时预览并自动保存</span>
        </div>
        <div class="setting__control">
          <div class="theme-cards">
            <button
              v-for="theme in themes"
              :key="theme.value"
              class="theme-card"
              :class="{ 'theme-card--active': form.theme === theme.value }"
              @click="form.theme = theme.value"
            >
              <span
                class="theme-card__preview"
                :style="{
                  '--pv-bg': theme.colors[0],
                  '--pv-main': theme.colors[1],
                  '--pv-accent': theme.colors[2],
                }"
              >
                <i class="theme-card__side" />
                <i class="theme-card__bar" />
                <i class="theme-card__line theme-card__line--long" />
                <i class="theme-card__line" />
              </span>
              <span class="theme-card__name">{{ theme.label }}</span>
            </button>

            <div
              v-for="theme in form.custom_themes"
              :key="theme.id"
              class="theme-card-wrap"
            >
              <button
                class="theme-card"
                :class="{ 'theme-card--active': form.theme === `custom:${theme.id}` }"
                @click="form.theme = `custom:${theme.id}`"
              >
                <span
                  class="theme-card__preview"
                  :style="{
                    '--pv-bg': theme.paper,
                    '--pv-main': theme.primary,
                    '--pv-accent': theme.accent,
                  }"
                >
                  <i class="theme-card__side" />
                  <i class="theme-card__bar" />
                  <i class="theme-card__line theme-card__line--long" />
                  <i class="theme-card__line" />
                </span>
                <span class="theme-card__name" :title="theme.name">{{ theme.name }}</span>
              </button>
              <button
                class="theme-card__act"
                title="编辑主题"
                @click.stop="openThemeEditor(theme)"
              >
                <AppIcon name="settings" :size="11" />
              </button>
              <button
                class="theme-card__act theme-card__act--del"
                title="删除主题"
                @click.stop="removeTheme(theme)"
              >
                <AppIcon name="trash" :size="11" />
              </button>
            </div>

            <button class="theme-card theme-card--add" @click="openThemeEditor()">
              <span class="theme-card__add">
                <AppIcon name="plus" :size="16" />
              </span>
              <span class="theme-card__name">添加主题</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>高对比度模式</strong>
          <span>提高次要文字与边框对比度，适合强光环境或视力较弱时使用</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.high_contrast" />
        </div>
      </div>
      </div>

      <div class="appearance-group">
        <div class="appearance-group__head">
          <strong>背景与壁纸</strong>
          <span>内置底图、本地图片与版本页卡片背景</span>
        </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>内置底图</strong>
          <span>点选即可预览磨砂面板效果；使用背景图时窗口材质固定为实心</span>
        </div>
        <div class="setting__control">
          <div class="bg-tiles">
            <button
              v-for="bg in builtinBackgrounds"
              :key="bg.value"
              class="bg-tile"
              :class="{
                'bg-tile--active': form.background_image === `builtin:${bg.value}`,
              }"
              @click="previewBuiltin(bg.value)"
            >
              <span
                class="bg-tile__thumb"
                :style="{ backgroundImage: `url('${bg.image}')` }"
              />
              <span class="bg-tile__label">{{ bg.label }}</span>
            </button>
            <button
              class="bg-tile"
              :class="{ 'bg-tile--active': !form.background_image && !form.background_dir }"
              @click="clearBackground"
            >
              <span class="bg-tile__thumb bg-chip__swatch--none" />
              <span class="bg-tile__label">无背景</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>背景图片</strong>
          <span>PNG / JPG / WEBP / BMP / GIF，上限 24 MB；文件夹优先于单图</span>
        </div>
        <div class="setting__control">
          <div
            class="bg-preview"
            :class="{ 'bg-preview--empty': !hasBackground }"
            :style="bgPreviewStyle"
          >
            <span v-if="!hasBackground" class="bg-preview__empty">
              还没有背景，选择一张图片或下方内置底图
            </span>
            <button class="bg-preview__pick" @click="chooseBackground">选择图片</button>
          </div>
          <div class="bg-preview__actions">
            <span class="muted small">
              {{ form.background_dir ? "使用文件夹随机图" : hasBackground ? "已设置背景" : "未设置背景" }}
            </span>
            <div class="row">
              <IconButton icon="image" label="选择背景图片" :size="34" @click="chooseBackground" />
              <IconButton icon="folder" label="选择背景文件夹" :size="34" @click="chooseBackgroundDir" />
              <IconButton
                icon="refresh"
                label="换一张"
                :size="34"
                :disabled="!form.background_dir"
                @click="shuffleBackground"
              />
              <IconButton
                icon="trash"
                label="移除背景"
                variant="danger-quiet"
                :size="34"
                :disabled="!hasBackground && !form.background_dir"
                @click="clearBackground"
              />
            </div>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>背景适应</strong>
          <span>图片与窗口的适配方式</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="fit in fitOptions"
              :key="fit.value"
              class="option-card"
              :class="{ 'option-card--active': (form.background_fit || 'cover') === fit.value }"
              @click="form.background_fit = fit.value"
            >
              <span class="option-card__preview option-card__preview--text">
                {{ fit.short }}
              </span>
              <span class="option-card__name">{{ fit.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>版本页卡片底图</strong>
          <span>分别使用你自己的图片；不设置时沿用内置风景图</span>
        </div>
        <div class="setting__control">
          <div class="profile-bg-grid">
            <div class="profile-bg-card">
              <span
                class="profile-bg-card__preview"
                :style="{ backgroundImage: `url(${profileHeroPreview})` }"
              />
              <div class="profile-bg-card__body">
                <strong>游玩档案</strong>
                <span>{{ form.profile_hero_image ? "自定义底图" : "内置森林落日" }}</span>
              </div>
              <div class="profile-bg-card__actions">
                <WoodButton variant="soft" size="sm" @click="chooseProfileCardImage('hero')">
                  选择图片
                </WoodButton>
                <WoodButton
                  variant="ghost"
                  size="sm"
                  :disabled="!form.profile_hero_image"
                  @click="resetProfileCardImage('hero')"
                >
                  恢复默认
                </WoodButton>
              </div>
            </div>

            <div class="profile-bg-card">
              <span
                class="profile-bg-card__preview"
                :style="{ backgroundImage: `url(${profileCardPreview})` }"
              />
              <div class="profile-bg-card__body">
                <strong>最常玩版本</strong>
                <span>{{ form.profile_card_image ? "自定义底图" : "内置林间小屋" }}</span>
              </div>
              <div class="profile-bg-card__actions">
                <WoodButton variant="soft" size="sm" @click="chooseProfileCardImage('card')">
                  选择图片
                </WoodButton>
                <WoodButton
                  variant="ghost"
                  size="sm"
                  :disabled="!form.profile_card_image"
                  @click="resetProfileCardImage('card')"
                >
                  恢复默认
                </WoodButton>
              </div>
            </div>
          </div>
        </div>
      </div>

      <div class="setting setting--stack setting--last">
        <div class="setting__label">
          <strong>卡片字体颜色</strong>
          <span>底图与文字对比度不够时调整，默认使用浅色</span>
        </div>
        <div class="setting__control">
          <ColorField
            v-model="form.profile_text_color"
            label="卡片文字"
            fallback="#fff4e2"
            hint="只影响版本页的游玩档案与最常玩版本卡片"
          />
        </div>
      </div>
      </div>

      <div class="appearance-group">
        <div class="appearance-group__head">
          <strong>玻璃与材质</strong>
          <span>窗口材质、背景模糊与玻璃效果</span>
        </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>外观预设</strong>
          <span>一键组合背景模糊、玻璃模糊、遮罩与窗口材质，不用逐项调</span>
        </div>
        <div class="setting__control">
          <div class="row">
            <WoodButton variant="soft" size="sm" @click="applyLookPreset('performance')">
              性能优先
            </WoodButton>
            <WoodButton variant="soft" size="sm" @click="applyLookPreset('beauty')">
              通透美观
            </WoodButton>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>窗口材质</strong>
          <span v-if="hasBackground">
            已设置背景图，窗口材质固定为实心窗口；背景图与毛玻璃不能同时开启
          </span>
          <span v-else>毛玻璃会透出桌面实时画面；Win10 上拖动窗口时系统会临时降级</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              class="option-card"
              :class="{ 'option-card--active': !form.window_vibrancy }"
              @click="setWindowVibrancy(false)"
            >
              <span class="option-card__preview option-card__preview--solid" />
              <span class="option-card__name">实心窗口</span>
            </button>
            <button
              class="option-card"
              :class="{ 'option-card--active': form.window_vibrancy && !hasBackground }"
              :disabled="hasBackground"
              @click="setWindowVibrancy(true)"
            >
              <span class="option-card__preview option-card__preview--glass" />
              <span class="option-card__name">毛玻璃</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>背景模糊</strong>
          <span>{{ form.background_blur }} px，越大越柔和</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.background_blur" :min="0" :max="30" :step="1" />
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>玻璃模糊</strong>
          <span>{{ form.glass_blur }} px，磨砂面板的雾化程度</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.glass_blur" :min="0" :max="24" :step="1" />
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>玻璃不透明度</strong>
          <span>{{ form.glass_opacity }}%，越低越透出背景</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.glass_opacity" :min="12" :max="95" :step="1" />
        </div>
      </div>

      <div class="glass-scope">
        <div class="glass-scope__head">
          <div>
            <strong>启动台玻璃</strong>
            <span>单独控制启动台主卡片的模糊与不透明度</span>
          </div>
          <WoodButton
            v-if="homeGlassCustomized"
            variant="ghost"
            size="sm"
            @click="resetGlassScope('home')"
          >
            跟随全局
          </WoodButton>
        </div>
        <div class="setting">
          <div class="setting__label">
            <strong>玻璃模糊</strong>
            <span>{{ homeGlassBlur }} px，启动台卡片的雾化程度（0 为关闭磨砂）</span>
          </div>
          <div class="setting__control setting__control--wide">
            <WoodSlider v-model="homeGlassBlur" :min="0" :max="24" :step="1" />
          </div>
        </div>
        <div class="setting setting--last">
          <div class="setting__label">
            <strong>玻璃不透明度</strong>
            <span>{{ homeGlassOpacity }}%，越低越透出背景</span>
          </div>
          <div class="setting__control setting__control--wide">
            <WoodSlider v-model="homeGlassOpacity" :min="12" :max="95" :step="1" />
          </div>
        </div>
      </div>

      <div class="glass-scope">
        <div class="glass-scope__head">
          <div>
            <strong>组件栏玻璃</strong>
            <span>单独控制右侧组件栏卡片的模糊与不透明度</span>
          </div>
          <WoodButton
            v-if="widgetsGlassCustomized"
            variant="ghost"
            size="sm"
            @click="resetGlassScope('widgets')"
          >
            跟随全局
          </WoodButton>
        </div>
        <div class="setting">
          <div class="setting__label">
            <strong>玻璃模糊</strong>
            <span>{{ widgetsGlassBlur }} px，组件栏卡片的雾化程度（0 为关闭磨砂）</span>
          </div>
          <div class="setting__control setting__control--wide">
            <WoodSlider v-model="widgetsGlassBlur" :min="0" :max="24" :step="1" />
          </div>
        </div>
        <div class="setting setting--last">
          <div class="setting__label">
            <strong>玻璃不透明度</strong>
            <span>{{ widgetsGlassOpacity }}%，越低越透出背景</span>
          </div>
          <div class="setting__control setting__control--wide">
            <WoodSlider v-model="widgetsGlassOpacity" :min="12" :max="95" :step="1" />
          </div>
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>背景遮罩</strong>
          <span>{{ form.background_dim }}%，压暗底图让内容更清晰</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.background_dim" :min="0" :max="60" :step="2" />
        </div>
      </div>
      </div>

      <div class="appearance-group">
        <div class="appearance-group__head">
          <strong>界面与质感</strong>
          <span>字体、间距、缩放、圆角与纹理阴影</span>
        </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>界面字体</strong>
          <span>标题与正文统一切换，点击后立即生效</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="opt in fontOptions"
              :key="opt.value"
              class="option-card"
              :class="{ 'option-card--active': form.ui_font === opt.value }"
              @click="form.ui_font = opt.value"
            >
              <span
                class="option-card__preview option-card__preview--font"
                :style="{ fontFamily: opt.stack }"
              >
                Aa 字体
              </span>
              <span class="option-card__name">{{ opt.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>界面密度</strong>
          <span>控制间距与留白，小窗口可用紧凑</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="opt in densityOptions"
              :key="opt.value"
              class="option-card"
              :class="{ 'option-card--active': form.ui_density === opt.value }"
              @click="form.ui_density = opt.value"
            >
              <span
                class="option-card__preview option-card__preview--density"
                :class="`density--${opt.value}`"
              >
                <i /><i /><i />
              </span>
              <span class="option-card__name">{{ opt.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>启动台简洁模式</strong>
          <span>只保留当前版本、启动按钮与版本切换，隐藏顶部栏、动态流和次要信息</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.home_simple" />
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>界面缩放</strong>
          <span>{{ form.ui_scale }}%，高分屏或小窗口时调整整体大小</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="scale in scaleOptions"
              :key="scale"
              class="option-card"
              :class="{ 'option-card--active': form.ui_scale === scale }"
              @click="form.ui_scale = scale"
            >
              <span
                class="option-card__preview option-card__preview--text"
                :style="{ fontSize: `${Math.round(15 * scale / 100)}px` }"
              >
                Aa
              </span>
              <span class="option-card__name">{{ scale }}% · {{ scaleLabel(scale) }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>圆角风格</strong>
          <span>控制卡片、按钮与弹窗的边角形状</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="opt in radiusOptions"
              :key="opt.value"
              class="option-card"
              :class="{ 'option-card--active': form.ui_radius === opt.value }"
              @click="form.ui_radius = opt.value"
            >
              <span
                class="option-card__preview option-card__preview--radius"
                :class="`radius--${opt.value}`"
              >
                <i />
              </span>
              <span class="option-card__name">{{ opt.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>木纹强度</strong>
          <span>{{ form.wood_grain }}%，页面底色的细微纹理，0 为纯色</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.wood_grain" :min="0" :max="100" :step="5" />
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>阴影强度</strong>
          <span>{{ form.shadow_strength }}%，卡片与浮层的投影深浅</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.shadow_strength" :min="0" :max="100" :step="5" />
        </div>
      </div>
      </div>

      <div class="appearance-group">
        <div class="appearance-group__head">
          <strong>动效与窗口</strong>
          <span>界面过渡动画与窗口尺寸记忆</span>
        </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>界面动效</strong>
          <span v-if="animationMode === 'system'">
            跟随系统「减少动态效果」：{{ store.reduceMotion ? "系统已开启，当前动效已关闭" : "系统未开启，当前动效正常" }}
          </span>
          <span v-else>关闭后页面切换与控件过渡立即完成</span>
        </div>
        <div class="setting__control">
          <div class="option-cards">
            <button
              v-for="opt in animationOptions"
              :key="opt.value"
              class="option-card"
              :class="{ 'option-card--active': animationMode === opt.value }"
              @click="setAnimationMode(opt.value)"
            >
              <span class="option-card__preview option-card__preview--text">
                {{ opt.preview }}
              </span>
              <span class="option-card__name">{{ opt.label }}</span>
            </button>
          </div>
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>记住窗口大小</strong>
          <span>关闭启动器时记录当前尺寸，下次打开自动恢复；关闭开关则每次都使用默认大小</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.remember_window" />
        </div>
      </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'performance'"
      class="card card-pad group reveal"
      :style="{ '--i': 3 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">性能与参数</div>
        </div>
        <span class="group-line" />
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>内存分配</strong>
          <span>自动按当前可用内存推荐，随系统占用实时变化；也可以切到自定义手动拖动</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="memory">
            <div class="memory__head">
              <div class="memory__modes">
                <button
                  class="memory__mode"
                  :class="{ 'memory__mode--active': form.memory_auto }"
                  @click="setMemoryAuto"
                >
                  自动配置
                </button>
                <button
                  class="memory__mode"
                  :class="{ 'memory__mode--active': !form.memory_auto }"
                  @click="setMemoryManual"
                >
                  自定义
                </button>
              </div>
              <span class="memory__alloc display">{{ memoryGb }} GB</span>
            </div>
            <div class="memory__slider" :class="{ 'memory__slider--off': form.memory_auto }">
              <WoodSlider v-model="form.memory_mb" :min="1024" :max="sliderMax" :step="512" />
            </div>
            <div class="memory__bar">
              <span class="memory__bar-fill" :style="{ width: `${usedPercent}%` }" />
            </div>
            <div class="memory__legend">
              <span>已使用 {{ memoryLabel(usedMb) }} GB / {{ memoryLabel(totalMb) }} GB</span>
              <span>游戏分配 {{ memoryGb }} GB</span>
            </div>
          </div>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>内存管理</strong>
          <span>决定追加的垃圾回收参数，自定义时不追加</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.memory_mode" :options="memoryModes" />
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>内存优化</strong>
          <span>让各程序把闲置内存还给系统，不会结束任何进程</span>
        </div>
        <div class="setting__control">
          <WoodButton variant="soft" size="sm" :disabled="optimizeBusy" @click="optimizeMemory">
            {{ optimizeBusy ? "优化中…" : "立即优化" }}
          </WoodButton>
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>低内存模式</strong>
          <span>降低 WebView2 缓存与 JS 堆上限，并关闭毛玻璃、背景模糊和动效；重启启动器后生效</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.low_memory" />
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>Java 虚拟机参数</strong>
          <span>只填额外参数；内存大小与 GC 已由上方滑块和「内存管理」接管，这里重复设置会互相覆盖</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodInput
            v-model="form.java_args"
            mono
            placeholder="-XX:-OmitStackTraceInFastThrow -Dfml.ignorePatchDiscrepancies=true"
          />
          <p v-if="hasJavaConflict" class="java-conflict">
            <span>
              检测到：{{ javaArgConflicts.join("；") }}。两边同时设置可能互相覆盖，甚至导致启动失败。
            </span>
            <button class="java-conflict__fix" @click="stripManagedJavaArgs">一键移除冲突参数</button>
          </p>
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>游戏参数</strong>
          <span>追加到游戏主类之后，例如 --width 1600 --height 900</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodInput v-model="form.game_args" mono placeholder="--width 1600 --height 900" />
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>启动前执行命令</strong>
          <span>工作目录为游戏目录，命中退出码不影响继续启动</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodInput v-model="form.pre_launch" mono placeholder="例如 java -jar packwiz-installer-bootstrap.jar ..." />
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>禁用 Java Launch Wrapper</strong>
          <span>不再向游戏注入 DOCL 启动器标识，部分反作弊需要关闭</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.disable_launch_wrapper" />
        </div>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>禁用 LWJGL Unsafe Agent</strong>
          <span>Java 24+ 默认放行 LWJGL 的 Unsafe 内存访问，关闭后可能告警或崩溃</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.disable_lwjgl_unsafe" />
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>使用高性能显卡</strong>
          <span>为当前 Java 写入 Windows 显卡偏好，下次启动生效</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.prefer_gpu" />
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'download'"
      class="card card-pad group reveal"
      :style="{ '--i': 4 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">下载源与速度</div>
        </div>
        <span class="group-line" />
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>Minecraft 元数据</strong>
          <span>版本清单与版本 JSON；国内镜像走 BMCLAPI</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.source_metadata" :options="sourceOptions" />
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>Minecraft 文件、加载器与 Java</strong>
          <span>游戏库、资源、加载器安装器与 Java 运行时；可选 CERNET 教育网镜像</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.source_files" :options="fileSourceOptions" />
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>Modrinth</strong>
          <span>搜索、项目与版本查询，以及文件下载；镜像走 MCIM</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.source_modrinth" :options="sourceOptions" />
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>CurseForge</strong>
          <span>搜索、项目与文件查询，以及文件下载；镜像走 MCIM</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.source_curseforge" :options="sourceOptions" />
        </div>
      </div>
      <div class="setting">
        <div class="setting__label">
          <strong>并发下载数</strong>
          <span>
            当前 {{ form.concurrency }}；建议 8-32，超过 64 容易触发源站限速，下载失败时会自动降并发
          </span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.concurrency" :min="1" :max="128" :step="1" />
        </div>
      </div>
      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>下载源测速</strong>
          <span>并发测试官方与镜像的连通性；结果仅供参考，实际下载仍会自动换源</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="probe">
            <div class="probe__head">
              <span class="muted small">
                Mod 接口全红时，CurseForge 的模组信息与整合包文件会取不到；游戏文件全红时安装会卡住。
              </span>
              <WoodButton variant="soft" size="sm" :disabled="probeBusy" @click="runProbe">
                <AppIcon name="refresh" :size="14" />
                {{ probeBusy ? "测速中…" : "开始测速" }}
              </WoodButton>
            </div>
            <div v-if="probeGroups.length" class="probe__groups">
              <div v-for="group in probeGroups" :key="group.key" class="probe__group">
                <div class="probe__group-title">{{ group.label }}</div>
                <div v-for="item in group.items" :key="item.id" class="probe__row">
                  <span class="probe__dot" :class="{ 'probe__dot--ok': item.ok }" />
                  <span class="probe__name">{{ item.name }}</span>
                  <span class="probe__ms mono" :class="{ 'probe__ms--err': !item.ok }">
                    {{ item.ok ? `${item.latency_ms} ms` : item.error }}
                  </span>
                </div>
              </div>
            </div>
            <p v-else-if="!probeBusy" class="muted small">还没测过，点「开始测速」会同时请求所有源。</p>
          </div>
        </div>
      </div>

      <div class="setting setting--last">
        <div class="setting__label">
          <strong>速度限制</strong>
          <span>{{ form.speed_limit ? `上限 ${form.speed_limit} MiB/s` : "不限速" }}</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodSlider v-model="form.speed_limit" :min="0" :max="64" :step="4" />
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'ai'"
      class="card card-pad group reveal ai-settings"
      :style="{ '--i': 5 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">AI 功能</div>
        </div>
        <span class="group-line" />
        <span class="ai-top-badge" :class="{ 'ai-top-badge--on': form.translate_detail }">
          <span class="ai-top-badge__dot" />
          {{ form.translate_detail ? "自动汉化运行中" : "自动汉化已关闭" }}
        </span>
      </div>

      <div class="ai-overview">
        <div class="ai-feature">
          <div class="ai-feature__head">
            <span class="ai-feature__icon">
              <AppIcon name="search" :size="15" />
            </span>
            <div class="ai-feature__title">
              <strong>模组中文名</strong>
              <span class="muted small">从 MC 百科补全项目中文名，缓存 30 天</span>
            </div>
            <WoodToggle v-model="form.mcmod_names" />
          </div>
        </div>
        <div class="ai-feature">
          <div class="ai-feature__head">
            <span class="ai-feature__icon">
              <AppIcon name="sparkles" :size="15" />
            </span>
            <div class="ai-feature__title">
              <strong>详情页自动汉化</strong>
              <span class="muted small">自动翻译简介正文与更新日志，可随时切回原文</span>
            </div>
            <WoodToggle v-model="form.translate_detail" />
          </div>
        </div>
        <div class="ai-feature ai-feature--select">
          <div class="ai-feature__head">
            <span class="ai-feature__icon">
              <AppIcon name="sliders" :size="15" />
            </span>
            <div class="ai-feature__title">
              <strong>翻译优先级</strong>
              <span class="muted small">决定大模型与免费接口谁先用</span>
            </div>
          </div>
          <WoodSelect v-model="form.translate_priority" :options="translatePriorityOptions" />
        </div>
      </div>

      <div class="ai-official">
        <div class="ai-official__head">
          <div class="ai-official__text">
            <strong>官方免费额度翻译接口</strong>
            <span class="muted small">
              配置后优先于 Google / MyMemory 使用，额度更稳定；凭证只保存在本机配置中。未配置或调用失败会自动回退其它免费接口。
            </span>
          </div>
          <div class="ai-official__select">
            <WoodSelect v-model="form.translate_official" :options="officialTranslateOptions" />
          </div>
        </div>
        <div v-if="form.translate_official === 'baidu'" class="ai-official__fields">
          <label class="ai-official__field">
            <span>AppID</span>
            <WoodInput v-model="form.translate_baidu_app_id" mono placeholder="百度翻译 AppID" />
          </label>
          <label class="ai-official__field">
            <span>密钥</span>
            <WoodInput
              v-model="form.translate_baidu_secret"
              type="password"
              mono
              placeholder="百度翻译密钥"
            />
          </label>
          <p class="muted small ai-official__hint">
            在百度翻译开放平台申请「通用文本翻译」：个人开发者有免费字符额度（认证后更高），QPS 受限或调用失败会自动回退其它免费接口。
          </p>
        </div>
        <div v-else-if="form.translate_official === 'tencent'" class="ai-official__fields">
          <label class="ai-official__field">
            <span>SecretId</span>
            <WoodInput
              v-model="form.translate_tencent_secret_id"
              mono
              placeholder="腾讯云 SecretId"
            />
          </label>
          <label class="ai-official__field">
            <span>SecretKey</span>
            <WoodInput
              v-model="form.translate_tencent_secret_key"
              type="password"
              mono
              placeholder="腾讯云 SecretKey"
            />
          </label>
          <p class="muted small ai-official__hint">
            在腾讯云控制台开通「机器翻译 TMT」，使用 API 密钥管理里的 SecretId / SecretKey；免费额度以腾讯云当前活动为准。
          </p>
        </div>
        <div v-else-if="form.translate_official === 'xunfei'" class="ai-official__fields">
          <label class="ai-official__field">
            <span>AppID</span>
            <WoodInput v-model="form.translate_xunfei_app_id" mono placeholder="讯飞 AppID" />
          </label>
          <label class="ai-official__field">
            <span>APIKey</span>
            <WoodInput v-model="form.translate_xunfei_api_key" mono placeholder="讯飞 APIKey" />
          </label>
          <label class="ai-official__field">
            <span>APISecret</span>
            <WoodInput
              v-model="form.translate_xunfei_api_secret"
              type="password"
              mono
              placeholder="讯飞 APISecret"
            />
          </label>
          <p class="muted small ai-official__hint">
            在讯飞开放平台开通「机器翻译」后，在控制台获取 AppID、APIKey 与 APISecret；单次请求文本有限长，会自动分段翻译。
          </p>
        </div>
      </div>

      <div class="ai-free-bar">
        <div class="ai-free-bar__text">
          <strong>免费翻译额度</strong>
          <span class="muted small">
            未开启代理时走可直连的 MyMemory：匿名约 5000 字符/天；填写邮箱可提升到 50000 字符/天（可选，仅传给 MyMemory）。开启系统代理时优先使用 Google 免费接口。
          </span>
        </div>
        <div class="ai-free-bar__input">
          <WoodInput
            v-model="form.translate_mymemory_email"
            placeholder="MyMemory 邮箱（可选）"
          />
        </div>
      </div>

      <div class="ai-workspace">
        <aside class="ai-providers">
          <div class="ai-panel-title">
            <span>服务商</span>
            <span class="ai-count-chip">{{ aiProviderList.length }}</span>
          </div>
          <label class="ai-search">
            <AppIcon name="search" :size="14" />
            <input v-model="aiProviderSearch" placeholder="搜索服务商" />
          </label>
          <div class="ai-provider-list">
            <button
              v-for="item in aiProviderList"
              :key="item.id"
              type="button"
              class="ai-provider-row"
              :class="{ 'ai-provider-row--on': aiSelectedId === item.id }"
              @click="selectAiProvider(item.id)"
            >
              <span class="ai-provider-badge">
                {{ item.badge }}
              </span>
              <span class="ai-provider-row__text">
                <strong>{{ item.name }}</strong>
                <small>{{ item.desc }}</small>
              </span>
              <span
                class="ai-provider-state"
                :class="{ 'ai-provider-state--on': item.configured && item.enabled }"
                :title="item.configured && item.enabled ? '已启用并已配置' : '未启用或未配置'"
              >
                <span class="ai-provider-dot" />
              </span>
            </button>
            <p v-if="!aiProviderList.length" class="muted small ai-provider-empty">
              没有匹配的服务商
            </p>
          </div>
          <div class="ai-side-status">
            <span class="ai-side-status__label">当前翻译来源</span>
            <strong class="ai-side-status__value">
              {{ form.translate_detail ? aiEffectiveText : "自动汉化已关闭" }}
            </strong>
          </div>
        </aside>

        <div class="ai-config">
          <div class="ai-config__hero">
            <span
              class="ai-provider-badge ai-provider-badge--xl"
            >
              {{ aiCurrentBadge }}
            </span>
            <div class="ai-config__title">
              <div class="ai-config__name-row">
                <h3>{{ aiCurrentTitle }}</h3>
                <span class="ai-status-chip" :class="{ 'ai-status-chip--on': aiCurrentEnabled }">
                  <span class="ai-status-chip__dot" />
                  {{ aiCurrentEnabled ? "已启用" : "已禁用" }}
                </span>
              </div>
              <span class="muted small mono">{{ aiSelectedId }} · {{ aiCurrentDesc }}</span>
            </div>
            <div class="ai-config__switch">
              <span class="muted small">启用服务商</span>
              <WoodToggle
                :model-value="aiCurrentEnabled"
                @update:model-value="updateAiProvider({ enabled: $event })"
              />
            </div>
          </div>

          <div class="ai-meta-strip">
            <div class="ai-meta">
              <span class="muted small">协议</span>
              <strong>OpenAI 兼容</strong>
            </div>
            <div class="ai-meta">
              <span class="muted small">模型</span>
              <strong>{{ aiEnabledModels.length }} / {{ aiCurrentModels.length }} 已启用</strong>
            </div>
            <div class="ai-meta">
              <span class="muted small">密钥</span>
              <strong>{{ aiCurrentSavedKey ? "已保存" : aiCurrentLocal ? "无需密钥" : "未填写" }}</strong>
            </div>
          </div>

          <div class="ai-section">
            <div class="ai-section__head">
              <div class="ai-section__title">
                <strong>连接配置</strong>
                <span class="muted small">填写服务商提供的 OpenAI 兼容接口地址与密钥</span>
              </div>
            </div>
            <div class="ai-fields">
              <label class="ai-field">
                <span class="ai-field__label">API 端点</span>
                <WoodInput
                  :model-value="aiCurrentBase"
                  mono
                  placeholder="https://api.deepseek.com/v1"
                  @update:model-value="updateAiProvider({ base_url: $event })"
                />
                <span class="ai-field__hint muted small">
                  会自动补全 /chat/completions，例如 https://api.deepseek.com/v1
                </span>
              </label>
              <label class="ai-field">
                <span class="ai-field__label">API 密钥</span>
                <WoodInput
                  :model-value="aiCurrentKey"
                  type="password"
                  mono
                  placeholder="sk-..."
                  @update:model-value="updateAiProvider({ api_key: $event })"
                />
                <span class="ai-field__hint muted small">
                  {{
                    aiCurrentSavedKey
                      ? "密钥已保存在本机配置，不会上传到其它地方"
                      : aiCurrentLocal
                        ? "本地服务可无需密钥；如果接口要求鉴权再填写"
                        : "尚未填写密钥；未配置可用服务商时自动使用免费在线翻译"
                  }}
                </span>
              </label>
            </div>
          </div>

          <div class="ai-section">
            <div class="ai-section__head">
              <div class="ai-section__title">
                <strong>可用模型</strong>
                <span class="muted small">点击条目设为当前翻译模型，右侧开关控制是否启用</span>
              </div>
              <div class="ai-models__tools">
                <label class="ai-search ai-search--models">
                  <AppIcon name="search" :size="14" />
                  <input v-model="aiModelSearch" placeholder="搜索模型" />
                </label>
                <WoodButton
                  variant="soft"
                  size="sm"
                  :disabled="aiFetchBusy"
                  title="从当前服务商的 /models 接口拉取最新可用模型"
                  @click="fetchAiModels"
                >
                  <AppIcon name="refresh" :size="13" />
                  {{ aiFetchBusy ? "获取中…" : "一键获取模型" }}
                </WoodButton>
              </div>
            </div>
            <div class="ai-model-list">
              <div
                v-for="model in aiVisibleModels"
                :key="model"
                class="ai-model-row"
                :class="{
                  'ai-model-row--active': aiCurrentActiveModel === model,
                  'ai-model-row--off': aiCurrentDisabled.includes(model),
                }"
                @click="selectAiModel(model)"
              >
                <span class="ai-model-icon">{{ prettyModelName(model).slice(0, 1) }}</span>
                <span class="ai-model-text">
                  <strong>{{ prettyModelName(model) }}</strong>
                  <small class="mono">
                    {{ model }} · {{ aiCurrentPreset?.models.includes(model) ? "内置" : "自定义" }}
                  </small>
                </span>
                <span v-if="aiCurrentActiveModel === model" class="ai-model-active">当前</span>
                <span class="ai-model-toggle" @click.stop>
                  <WoodToggle
                    :model-value="!aiCurrentDisabled.includes(model)"
                    @update:model-value="toggleAiModel(model, $event)"
                  />
                </span>
              </div>
              <p v-if="!aiVisibleModels.length" class="muted small ai-model-empty">
                没有匹配的模型，可在下方手动添加
              </p>
            </div>
            <div class="ai-model-add">
              <WoodInput v-model="aiNewModel" mono placeholder="输入模型 ID，例如 deepseek-chat" />
              <WoodButton
                variant="soft"
                size="sm"
                :disabled="!aiNewModel.trim()"
                @click="addAiModel"
              >
                <AppIcon name="plus" :size="14" />
                添加模型
              </WoodButton>
            </div>
          </div>

          <div class="ai-footer">
            <div class="ai-footer__model">
              <span class="muted small">当前翻译模型</span>
              <WoodSelect
                v-if="aiEnabledModels.length"
                :model-value="aiCurrentActiveModel"
                :options="aiModelOptions"
                @update:model-value="updateAiProvider({ active_model: $event })"
              />
              <span v-else class="muted small ai-model-empty">请先在上方启用至少一个模型</span>
            </div>
            <div class="ai-footer__actions">
              <WoodButton variant="soft" size="sm" :disabled="aiTestBusy" @click="testAiProvider">
                <AppIcon name="play" :size="13" />
                {{ aiTestBusy ? "测试中…" : "测试连接" }}
              </WoodButton>
              <WoodButton variant="primary" size="sm" @click="saveAiConfig">
                <AppIcon name="check" :size="13" />
                保存配置
              </WoodButton>
            </div>
          </div>

          <p
            v-if="aiTestResult"
            class="ai-test-result"
            :class="{ 'ai-test-result--ok': aiTestResult.ok }"
          >
            {{ aiTestResult.text }}
          </p>
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'multiplayer'"
      class="card card-pad group reveal"
      :style="{ '--i': 6 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">联机</div>
        </div>
        <span class="group-line" />
      </div>

      <div class="setting setting--stack setting--last">
        <div class="setting__label">
          <strong>房间大厅地址</strong>
          <span>默认关闭大厅；填写可返回 JSON 列表的地址后，启动器会按此拉取房间</span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodInput
            v-model="form.hall_url"
            mono
            placeholder="https://example.com/docl-rooms.json"
          />
        </div>
      </div>

      <p class="muted small settings-hall-hint">
        支持 <span class="mono">{ "rooms": [ ... ] }</span> 或直接返回数组；每个房间至少包含
        <span class="mono">room</span>（陶瓦邀请码），可选 name、motd、players、max_players、version、loader、mods、updated（Unix 秒）。
      </p>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>EasyTier 公共节点</strong>
          <span>
            可选。陶瓦默认使用内置公共节点；直连困难时可填自建或第三方节点，多个用逗号或空格分隔，开房/加入时追加
          </span>
        </div>
        <div class="setting__control setting__control--wide">
          <WoodInput
            v-model="form.terracotta_nodes"
            mono
            placeholder="https://etnode.example.org/node1, https://etnode.example.org/node2"
          />
        </div>
      </div>

      <div class="setting setting--stack setting--last">
        <div class="setting__label">
          <strong>SakuraFrp 访问密钥</strong>
          <span>
            用于联机页「樱花联机」。在 SakuraFrp 管理面板「账号信息」复制访问密钥，只保存在本机并加密
          </span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="sakura-cred-row">
            <WoodInput
              v-model="form.sakurafrp_token"
              type="password"
              mono
              placeholder="粘贴访问密钥"
            />
            <WoodButton
              variant="soft"
              size="sm"
              :disabled="sakuraTestBusy || !form.sakurafrp_token.trim()"
              @click="testSakuraToken"
            >
              {{ sakuraTestBusy ? "验证中…" : "验证密钥" }}
            </WoodButton>
          </div>
          <p
            v-if="sakuraTestMsg"
            class="muted small sakura-cred-msg"
            :class="{ 'sakura-cred-msg--err': !sakuraTestOk }"
          >
            {{ sakuraTestMsg }}
          </p>
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'update'"
      class="card card-pad group reveal"
      :style="{ '--i': 6 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">启动器更新</div>
        </div>
        <span class="group-line" />
        <span v-if="portable" class="tag mono">便携版</span>
        <span class="tag mono">v{{ appVersion || "—" }}</span>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>启动器更新</strong>
          <span>启动时按此策略检查；关闭后仍可在这里手动检查</span>
        </div>
        <div class="setting__control">
          <WoodSelect v-model="form.update_mode" :options="updateModes" />
        </div>
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>更新清单地址</strong>
          <span>国内网络选加速地址；需要最快拿到新版选 GitHub 原地址</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="update-source">
            <WoodSelect v-model="updateSource" :options="updateSources" />
            <WoodButton
              variant="soft"
              size="sm"
              :disabled="updateBusy || !form.update_url.trim()"
              @click="checkUpdate"
            >
              <AppIcon name="refresh" :size="14" />
              {{ updateBusy ? "检查中…" : "检查更新" }}
            </WoodButton>
          </div>
          <WoodInput
            v-model="form.update_url"
            mono
            :disabled="updateSource !== 'custom'"
            placeholder="https://example.com/docl-update.json"
          />
        </div>
      </div>

      <p class="muted small update-hint">
        清单格式：
        <span class="mono">{ "version": "0.2.0", "url": "https://…/DOCL_0.2.0-setup.exe", "portable_url": "https://…/DOCL_0.2.0_portable.zip", "sha256": "…", "portable_sha256": "…", "notes": "更新说明" }</span>（两个哈希字段可选，填写后会校验更新包）。
        <template v-if="portable">
          便携版下载后点「更新并重启」，自动完成替换，全程不弹安装向导。
        </template>
        <template v-else>
          发现新版本后下载的是完整安装包，点击「更新并重启」会自动关闭启动器、以被动模式完成安装并自动重启，无需点安装向导。
        </template>
      </p>

      <div v-if="updateError" class="update-error">
        <AppIcon name="error" :size="14" />
        {{ updateError }}
        <WoodButton variant="ghost" size="sm" @click="checkUpdate">重试</WoodButton>
        <WoodButton
          variant="ghost"
          size="sm"
          @click="openFeedback({ kind: 'bug-other', title: '启动器更新失败' })"
        >
          反馈
        </WoodButton>
      </div>

      <div v-else-if="updateInfo" class="update-panel">
        <div class="update-panel__head">
          <strong>
            {{ updateInfo.available ? `发现新版本 ${updateInfo.latest}` : "已经是最新版本" }}
          </strong>
          <span class="muted small mono">当前 v{{ updateInfo.current }}</span>
        </div>
        <p v-if="updateInfo.notes" class="update-notes">{{ updateInfo.notes }}</p>
        <div v-if="updateInfo.available" class="update-actions">
          <div v-if="updateProgress" class="update-progress">
            <span class="update-progress__bar">
              <span :style="{ width: `${updatePercent}%` }" />
            </span>
            <span class="muted small mono">{{ updateProgressText }}</span>
          </div>
          <WoodButton
            v-if="updateDownloading"
            variant="ghost"
            size="sm"
            @click="cancelUpdate"
          >
            取消下载
          </WoodButton>
          <WoodButton
            v-else-if="!updatePath"
            variant="primary"
            size="sm"
            :disabled="updateBusy"
            @click="downloadUpdate"
          >
            <AppIcon name="download" :size="14" />
            {{ updateBusy ? "下载中…" : isPortablePack ? "下载便携包" : "下载安装包" }}
          </WoodButton>
          <WoodButton
            v-else-if="isPortablePack"
            variant="primary"
            size="sm"
            :disabled="applyingUpdate"
            @click="applyPortableUpdate"
          >
            <AppIcon name="refresh" :size="14" />
            {{ applyingUpdate ? "正在更新…" : "更新并重启" }}
          </WoodButton>
          <WoodButton
            v-else
            variant="primary"
            size="sm"
            :disabled="applyingUpdate"
            @click="installUpdate"
          >
            <AppIcon name="refresh" :size="14" />
            {{ applyingUpdate ? "正在更新…" : "更新并重启" }}
          </WoodButton>
        </div>
      </div>
    </section>

    <section
      v-if="settingsTab === 'about'"
      class="card card-pad group reveal"
      :style="{ '--i': 7 }"
    >
      <div class="group-head">
        <div class="group-titles">
          <div class="section-title">关于 DOCL</div>
        </div>
        <span class="group-line" />
        <span v-if="portable" class="tag mono">便携版</span>
        <span class="tag mono">v{{ appVersion || "—" }}</span>
      </div>

      <div class="setting">
        <div class="setting__label">
          <strong>本地崩溃规则统计</strong>
          <span>只在本机记录命中的规则 id、置信度与是否被忽略，不记录日志正文与账号信息；默认关闭，用于后续减少误报</span>
        </div>
        <div class="setting__control">
          <WoodToggle v-model="form.crash_rule_stats" />
        </div>
      </div>

      <div class="about-hero">
        <BrandLogo :size="64" :gap="16" name-size="30px" />
      </div>

      <div class="setting setting--stack">
        <div class="setting__label">
          <strong>项目与反馈</strong>
          <span>源码、更新记录和问题反馈都在 GitHub</span>
        </div>
        <div class="setting__control setting__control--wide">
          <div class="about-links">
            <WoodButton variant="soft" size="sm" @click="openExternal(PROJECT_URL)">
              <AppIcon name="link" :size="14" />
              项目主页
            </WoodButton>
            <WoodButton variant="soft" size="sm" @click="openFeedback({ kind: 'bug-other' })">
              <AppIcon name="help" :size="14" />
              提交反馈
            </WoodButton>
          </div>
          <p class="muted small about-hint">
            提交时会自动整理版本、系统、Java 与游戏目录等信息，可先预览再复制；崩溃或启动失败请先在崩溃分析页点「分享日志」。
          </p>
        </div>
      </div>

      <div class="about-sponsor">
        <div class="about-sponsor__head">
          <span class="about-sponsor__icon">
            <img :src="afdianLogo" alt="爱发电" />
          </span>
          <div class="about-sponsor__title">
            <strong>支持 DOCL</strong>
            <span>如果这个启动器帮到了你，可以请我喝杯咖啡</span>
          </div>
        </div>
        <ul class="about-sponsor__list">
          <li>赞助会用于后续更新、维护，以及持续适配新版本等工作。</li>
          <li>赞助完全自愿：所有功能对所有人免费开放，不会因为没赞助而限制速度或体验。</li>
          <li>不提供付费独占功能，也不会把已经免费的功能改成收费。</li>
        </ul>
        <div class="about-sponsor__actions">
          <WoodButton variant="primary" size="sm" @click="openExternal(AFDIAN_URL)">
            <AppIcon name="star" :size="14" />
            前往爱发电
          </WoodButton>
          <span class="about-sponsor__hint">
            爱发电主页可查看赞助档位与留言；感谢每一份支持。
          </span>
        </div>

        <div class="sponsor-wall">
          <div class="sponsor-wall__head">
            <strong>赞助墙</strong>
            <span v-if="sortedSponsors.length">共 {{ sortedSponsors.length }} 位支持者</span>
          </div>

          <div v-if="currentSponsor" class="sponsor-cave-wrap">
            <button
              type="button"
              class="sponsor-cave"
              @click="nextSponsor"
              @keydown="onSponsorKey"
            >
              <span class="sponsor-cave__body">
                <span class="sponsor-cave__top">
                  <strong>{{ sponsorName(currentSponsor) }}</strong>
                  <span
                    v-if="sponsorTierLabel(currentSponsor)"
                    class="sponsor-tier"
                    :class="`sponsor-tier--${currentSponsor.tier}`"
                  >
                    <img
                      v-if="sponsorTierIcon(currentSponsor)"
                      :src="sponsorTierIcon(currentSponsor)"
                      class="sponsor-tier__icon"
                      alt=""
                    />
                    {{ sponsorTierLabel(currentSponsor) }}
                  </span>
                  <span v-if="currentSponsor.pinned" class="sponsor-pin">置顶</span>
                </span>
                <span class="sponsor-cave__message" aria-live="polite">
                  {{ currentSponsor.message || "感谢支持。" }}
                </span>
                <span class="sponsor-cave__meta">
                  <span v-if="currentSponsor.date" class="mono">{{ currentSponsor.date }}</span>
                  <span v-if="sortedSponsors.length > 1" class="sponsor-cave__hint">
                    点击或按 Enter 换一条
                  </span>
                </span>
              </span>
            </button>
            <div class="sponsor-cave__bar">
              <span>留言由赞助者提供，不代表 DOCL 观点。</span>
              <button
                type="button"
                class="sponsor-cave__all"
                @click="sponsorListOpen = true"
              >
                查看全部 {{ sortedSponsors.length }} 位
              </button>
            </div>
          </div>
          <p v-else class="sponsor-wall__empty">
            赞助墙还空着。愿意支持的话，你的名字会出现在这里。
          </p>
        </div>
      </div>

      <div class="about-block">
        <div class="about-block__head">
          <strong>特别鸣谢</strong>
          <span class="about-block__line" />
        </div>
        <ul class="credit-list">
          <li v-for="item in credits" :key="item.name" class="credit">
            <span class="credit__avatar">{{ sponsorInitial(item.name) }}</span>
            <div class="credit__body">
              <strong>
                {{ item.name }}
                <span v-if="item.author">· {{ item.author }}</span>
              </strong>
              <span>{{ item.desc }}</span>
            </div>
            <WoodButton
              v-if="item.url"
              variant="soft"
              size="sm"
              @click="openExternal(item.url)"
            >
              <AppIcon name="external" :size="13" />
              打开
            </WoodButton>
          </li>
        </ul>
      </div>

      <div class="about-block">
        <div class="about-block__head">
          <strong>许可与声明</strong>
          <span class="about-block__line" />
        </div>
        <div class="notice-list">
          <article v-for="item in notices" :key="item.title" class="notice">
            <strong>{{ item.title }}</strong>
            <p>{{ item.body }}</p>
          </article>
        </div>

        <div class="about-links notice-actions">
          <WoodButton variant="soft" size="sm" @click="openExternal(LICENSE_URL)">
            <AppIcon name="link" :size="14" />
            查看 DOCL 许可（AGPL-3.0）
          </WoodButton>
        </div>
      </div>
    </section>
      </div>
    </div>

    <ThemeEditor
      v-if="themeDialogOpen && themeDraft"
      :theme="themeDraft"
      :editing="themeEditing"
      @save="saveTheme"
      @close="themeDialogOpen = false"
    />

    <WoodModal
      v-if="sponsorListOpen"
      title="赞助者名单"
      :width="560"
      :z-index="130"
      @close="sponsorListOpen = false"
    >
      <div class="sponsor-list">
        <p class="sponsor-list__hint">
          共 {{ sortedSponsors.length }} 位支持者 · 置顶在前，其余按时间倒序
        </p>
        <ul class="sponsor-list__items">
          <li
            v-for="(item, index) in sortedSponsors"
            :key="`${item.name}-${index}`"
            class="sponsor"
          >
            <div class="sponsor__text">
              <strong>
                {{ sponsorName(item) }}
                <span
                  v-if="sponsorTierLabel(item)"
                  class="sponsor-tier"
                  :class="`sponsor-tier--${item.tier}`"
                >
                  <img
                    v-if="sponsorTierIcon(item)"
                    :src="sponsorTierIcon(item)"
                    class="sponsor-tier__icon"
                    alt=""
                  />
                  {{ sponsorTierLabel(item) }}
                </span>
                <span v-if="item.pinned" class="sponsor-pin">置顶</span>
              </strong>
              <span v-if="item.message">{{ item.message }}</span>
            </div>
            <span v-if="item.date" class="sponsor__date mono">{{ item.date }}</span>
          </li>
        </ul>
        <p class="sponsor-list__note">
          留言由赞助者提供，不代表 DOCL 观点；需要撤回或修改请联系作者。
        </p>
      </div>
    </WoodModal>

    <WoodModal
      v-if="diskOpen"
      title="磁盘占用"
      :width="620"
      :z-index="130"
      @close="diskOpen = false"
    >
      <div class="disk-panel">
        <div v-if="diskBusy && !diskData" class="disk-state">
          <span class="skeleton" />
          <span class="muted small">正在统计磁盘占用…</span>
        </div>
        <template v-else-if="diskData">
          <div class="disk-total">
            <span class="muted small">合计占用</span>
            <strong>{{ formatBytes(diskData.total) }}</strong>
          </div>

          <section class="disk-section">
            <header class="disk-section__head">
              <strong>游戏目录</strong>
              <span class="muted small mono" :title="diskData.game_dir">
                {{ diskData.game_dir }} · {{ formatBytes(diskData.game_bytes) }}
              </span>
            </header>
            <div v-if="!diskData.instances.length" class="muted small">还没有安装版本</div>
            <div
              v-for="item in diskData.instances"
              :key="item.id"
              class="disk-row"
            >
              <button class="disk-row__head" @click="toggleDiskRow(item.id)">
                <span class="disk-row__arrow">{{ diskExpanded[item.id] ? "▾" : "▸" }}</span>
                <span class="disk-row__name">
                  {{ item.display_name }}
                  <span v-if="item.dependency" class="tag">依赖</span>
                </span>
                <span class="muted small mono">{{ formatBytes(item.bytes) }}</span>
              </button>
              <div v-if="diskExpanded[item.id]" class="disk-buckets">
                <div v-for="bucket in item.buckets" :key="bucket.key" class="disk-bucket">
                  <span>{{ bucket.label }}</span>
                  <span class="muted small mono">{{ formatBytes(bucket.bytes) }}</span>
                  <button
                    v-if="bucket.path"
                    class="disk-link"
                    @click="openUsagePath(bucket.path)"
                  >
                    打开
                  </button>
                </div>
              </div>
            </div>

            <div v-for="bucket in diskData.shared" :key="bucket.key" class="disk-bucket disk-bucket--shared">
              <span>{{ bucket.label }}</span>
              <span class="muted small mono">{{ formatBytes(bucket.bytes) }}</span>
              <button v-if="bucket.path" class="disk-link" @click="openUsagePath(bucket.path)">
                打开
              </button>
            </div>
          </section>

          <section class="disk-section">
            <header class="disk-section__head">
              <strong>启动器数据</strong>
              <span class="muted small mono" :title="diskData.data_dir">
                {{ diskData.data_dir }} · {{ formatBytes(diskData.data_bytes) }}
              </span>
            </header>
            <div v-if="!diskData.data_buckets.length" class="muted small">暂无数据</div>
            <div v-for="bucket in diskData.data_buckets" :key="bucket.key" class="disk-bucket">
              <span>{{ bucket.label }}</span>
              <span class="muted small mono">{{ formatBytes(bucket.bytes) }}</span>
              <button v-if="bucket.path" class="disk-link" @click="openUsagePath(bucket.path)">
                打开
              </button>
            </div>
          </section>
        </template>
        <div v-else class="muted small">暂无统计数据</div>
      </div>
      <template #footer>
        <WoodButton variant="ghost" size="sm" :disabled="diskBusy" @click="loadDiskUsage">
          <AppIcon name="refresh" :size="13" />
          {{ diskBusy ? "统计中…" : "重新统计" }}
        </WoodButton>
        <WoodButton variant="primary" size="sm" @click="diskOpen = false">关闭</WoodButton>
      </template>
    </WoodModal>

    <WoodModal
      v-if="launcherPreview"
      :title="launcherKind === 'curseforge' ? '接管 CurseForge 实例' : '接管 Prism / MultiMC 实例'"
      :width="620"
      :z-index="130"
      @close="!launcherBusy && (launcherPreview = null)"
    >
      <div class="launcher-import">
        <p class="muted small">
          扫描目录：<span class="mono">{{ launcherPreview.root }}</span>
          · 只读预览，接管只登记游戏目录与实例元数据，不改动原目录。
        </p>
        <div class="launcher-import__list">
          <label
            v-for="item in launcherPreview.instances"
            :key="item.id"
            class="launcher-import__item"
            :class="{ 'launcher-import__item--on': launcherSelected.includes(item.id) }"
          >
            <input
              type="checkbox"
              :checked="launcherSelected.includes(item.id)"
              @change="toggleLauncherSelected(item.id)"
            />
            <span class="launcher-import__body">
              <strong>
                {{ item.name }}
                <span class="tag">{{ item.game_version }}</span>
                <span v-if="item.loader && item.loader !== 'vanilla'" class="tag">
                  {{ item.loader }}{{ item.loader_version ? ` ${item.loader_version}` : "" }}
                </span>
              </strong>
              <span class="muted small mono">{{ item.game_dir }}</span>
              <span class="muted small">
                {{
                  item.versions.length
                    ? `可识别版本：${item.versions.join("、")}`
                    : "没有找到 versions 清单，登记后不会直接出现在版本列表"
                }}
              </span>
              <span v-for="note in item.notes" :key="note" class="muted small">
                · {{ note }}
              </span>
            </span>
          </label>
        </div>
        <p v-if="!launcherPreview.instances.length" class="muted small">
          没有可接管的实例。
        </p>
      </div>
      <template #footer>
        <WoodButton
          variant="ghost"
          size="sm"
          :disabled="!!launcherBusy"
          @click="launcherPreview = null"
        >
          取消
        </WoodButton>
        <WoodButton
          variant="primary"
          size="sm"
          :disabled="!!launcherBusy || !launcherSelected.length"
          @click="confirmLauncherImport"
        >
          {{ launcherBusy ? "接管中…" : `接管所选（${launcherSelected.length}）` }}
        </WoodButton>
      </template>
    </WoodModal>
  </div>
</template>

<style scoped>
.launcher-import {
  display: grid;
  gap: 12px;
}

.launcher-import__list {
  display: grid;
  gap: 8px;
  max-height: 360px;
  overflow: auto;
}

.launcher-import__item {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 9px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  cursor: pointer;
}

.launcher-import__item--on {
  border-color: var(--moss);
  background: color-mix(in srgb, var(--moss) 8%, var(--paper-2));
}

.launcher-import__item input {
  margin-top: 3px;
  flex: none;
}

.launcher-import__body {
  display: grid;
  gap: 3px;
  min-width: 0;
  overflow-wrap: anywhere;
}

.launcher-import__body strong {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: var(--text-sm);
}

.settings-hall-hint {
  margin: 0;
  line-height: 1.6;
}

.update-source {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.update-source :deep(.select) {
  flex: 1;
  min-width: 0;
}

.update-hint {
  margin: 0;
  line-height: 1.7;
}

.update-error {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 10px 12px;
  border-radius: 0;
  border: 1px solid color-mix(in srgb, var(--danger) 34%, var(--line-strong));
  background: var(--danger-soft);
  box-shadow: inset 0 1px 2px rgba(90, 40, 30, 0.12);
  color: var(--danger);
  font-size: var(--text-base);
}

.update-error .btn {
  margin-left: auto;
}

.about-hero {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  height: 108px;
  overflow: hidden;
  border: 1px solid var(--line-strong);
  background: var(--panel-2);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.06);
}

/* 细网格底纹，和方块素材一起组成一段像素带 */
.about-hero::before {
  content: "";
  position: absolute;
  inset: 0;
  background-image:
    linear-gradient(to right, color-mix(in srgb, var(--line) 55%, transparent) 1px, transparent 1px),
    linear-gradient(to bottom, color-mix(in srgb, var(--line) 55%, transparent) 1px, transparent 1px);
  background-size: 18px 18px;
  opacity: 0.5;
}

.about-hero::after {
  content: "";
  position: absolute;
  inset: 0;
  z-index: 2;
  pointer-events: none;
  background: linear-gradient(
    to right,
    var(--panel-2) 0%,
    transparent 12%,
    transparent 88%,
    var(--panel-2) 100%
  );
}

.about-hero > :deep(.brand) {
  position: relative;
  z-index: 1;
}

.about-links {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.about-hint {
  margin: 8px 0 0;
  line-height: 1.6;
}

.about-sponsor {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-top: 16px;
  padding: 14px;
  border: 1px solid color-mix(in srgb, var(--amber) 32%, var(--line-strong));
  background: color-mix(in srgb, var(--amber) 7%, var(--panel));
}

.about-sponsor__head {
  display: flex;
  align-items: center;
  gap: 10px;
}

.about-sponsor__icon {
  display: grid;
  place-items: center;
  width: 34px;
  height: 34px;
  flex-shrink: 0;
  border: 1px solid var(--line-strong);
  background: var(--panel);
  color: var(--amber);
}

.about-sponsor__icon img {
  display: block;
  width: 22px;
  height: 22px;
}

.about-sponsor__title {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.about-sponsor__title strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.about-sponsor__title span {
  font-size: var(--text-base);
  color: var(--muted);
}

.about-sponsor__list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin: 0;
  padding-left: 20px;
  color: var(--ink-soft);
  font-size: var(--text-base);
  line-height: 1.6;
}

.about-sponsor__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 12px;
}

.about-sponsor__hint {
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.5;
}

.sponsor-wall {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 6px;
  padding-top: 12px;
  border-top: 1px dashed color-mix(in srgb, var(--amber) 34%, var(--line));
}

.sponsor-wall__head {
  display: flex;
  align-items: baseline;
  gap: 8px;
}

.sponsor-wall__head strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.sponsor-wall__head span {
  font-size: var(--text-sm);
  color: var(--muted);
}

.sponsor-wall__list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin: 0;
  padding: 0;
  list-style: none;
}

.sponsor {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 10px;
  border: 1px solid var(--line);
  background: var(--panel);
}

.sponsor__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.sponsor__text strong {
  font-size: var(--text-base);
  color: var(--ink-soft);
}

.sponsor__text > span {
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.sponsor__date {
  flex-shrink: 0;
  font-size: var(--text-sm);
  color: var(--muted);
}

.sponsor-wall__empty {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

/* 回声洞式单条留言卡片 */
.sponsor-cave-wrap {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sponsor-cave {
  display: flex;
  align-items: flex-start;
  gap: 12px;
  width: 100%;
  height: 150px;
  padding: 12px;
  overflow: hidden;
  text-align: left;
  font: inherit;
  color: var(--ink);
  border: 1px solid var(--line-strong);
  border-radius: 0;
  background: var(--panel);
  cursor: pointer;
  transition: border-color var(--dur-2) ease, transform var(--dur-2) var(--ease-out-expo),
    box-shadow var(--dur-2) ease;
}

.sponsor-cave:hover {
  border-color: var(--moss);
  transform: translateY(-1px);
  box-shadow: 0 4px 12px rgba(40, 28, 16, 0.08);
}

.sponsor-cave:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--moss) 55%, transparent);
  outline-offset: 2px;
}

.sponsor-cave__body {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  flex: 1;
}

.sponsor-cave__top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.sponsor-cave__top strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.sponsor-cave__message {
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
  font-size: var(--text-base);
  color: var(--ink-soft);
  line-height: 1.55;
  overflow-wrap: anywhere;
}

.sponsor-cave__meta {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  font-size: var(--text-xs);
  color: var(--muted);
}

.sponsor-cave__hint {
  opacity: 0.8;
}

.sponsor-cave__bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  font-size: var(--text-xs);
  color: var(--muted);
}

.sponsor-cave__all {
  padding: 0;
  border: 0;
  background: none;
  color: var(--moss);
  font: inherit;
  font-size: var(--text-sm);
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}

.sponsor-cave__all:hover {
  color: var(--walnut);
}

.sponsor-tier {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 1px 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  font-size: var(--text-xs);
  font-weight: 600;
  color: var(--muted);
}

.sponsor-tier__icon {
  width: 16px;
  height: 16px;
  flex-shrink: 0;
  image-rendering: pixelated;
}

.sponsor-tier--iron {
  border-color: color-mix(in srgb, #8b98a3 55%, var(--line));
  background: color-mix(in srgb, #8b98a3 12%, transparent);
  color: #5f6b76;
}

.sponsor-tier--gold {
  border-color: color-mix(in srgb, #b8862f 55%, var(--line));
  background: color-mix(in srgb, #b8862f 12%, transparent);
  color: #8a6318;
}

.sponsor-tier--diamond {
  border-color: color-mix(in srgb, #3aa6b0 55%, var(--line));
  background: color-mix(in srgb, #3aa6b0 12%, transparent);
  color: #1f7a83;
}

.sponsor-pin {
  padding: 1px 5px;
  border: 1px solid var(--line);
  border-radius: 2px;
  font-size: var(--text-xs);
  color: var(--muted);
}

.sponsor-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sponsor-list__hint,
.sponsor-list__note {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

.sponsor-list__items {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin: 0;
  padding: 0;
  list-style: none;
  max-height: min(56vh, 460px);
  overflow-y: auto;
}

.sponsor__text strong {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.about-block {
  margin-top: 18px;
  padding-top: 14px;
  border-top: 1px dashed color-mix(in srgb, var(--line-strong) 62%, transparent);
}

.about-block__head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  margin-bottom: 10px;
}

.about-block__head strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.about-block__line {
  flex: 1;
  height: 1px;
  background: var(--line);
}

.credit-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin: 0;
  padding: 0;
  list-style: none;
}

.credit {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 11px;
  border: 1px solid var(--line);
  background: var(--panel);
}

.credit__avatar {
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  flex-shrink: 0;
  border: 1px solid var(--line-strong);
  background: var(--moss-soft);
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 700;
}

.credit__body {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.credit__body strong {
  font-size: var(--text-base);
  color: var(--ink-soft);
}

.credit__body strong span {
  color: var(--muted);
  font-weight: 400;
}

.credit__body > span {
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.55;
  overflow-wrap: anywhere;
}

.notice-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.notice {
  padding: 10px 12px;
  border: 1px solid var(--line);
  background: var(--panel-2);
}

.notice strong {
  display: block;
  margin-bottom: 4px;
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.notice p {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.7;
  overflow-wrap: anywhere;
}

.notice-actions {
  margin-top: 12px;
}

.update-panel {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  padding: 12px 14px;
  border: 2px solid var(--frame);
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-radius: 2px;
  background: var(--panel-2);
}

.update-panel__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}

.update-panel__head strong {
  font-size: var(--text-lg);
  color: var(--ink);
}

.update-notes {
  margin: 0;
  font-size: var(--text-base);
  color: var(--ink-soft);
  line-height: 1.6;
  white-space: pre-wrap;
}

.update-actions {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  flex-wrap: wrap;
}

.update-progress {
  flex: 1;
  min-width: 180px;
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.update-progress__bar {
  flex: 1;
  height: 8px;
  border-radius: 2px;
  border: 1px solid var(--line);
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.14);
  overflow: hidden;
}

.update-progress__bar > span {
  display: block;
  height: 100%;
  border-radius: 1px;
  background: var(--moss);
  box-shadow: inset 0 -2px 0 rgba(0, 0, 0, 0.18);
  transition: width 0.2s ease;
}

.settings-layout {
  display: grid;
  grid-template-columns: 190px minmax(0, 1fr);
  gap: var(--space-6);
  align-items: start;
}

/* 侧栏和联机页一致：行距收紧、纯色块高亮，不做按键浮雕 */
.settings-side {
  padding: 10px 8px;
  display: flex;
  flex-direction: column;
  gap: 2px;
  position: sticky;
  top: 0;
}

.settings-side__item {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border-radius: 0;
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 600;
  text-align: left;
  transition: background var(--dur-1) ease, color var(--dur-1) ease;
}

.settings-side__item .icon {
  color: var(--muted);
  transition: color var(--dur-1) ease;
}

.settings-side__item:hover {
  background: rgba(var(--accent-rgb), 0.07);
  color: var(--walnut-deep);
}

.settings-side__item:hover .icon {
  color: var(--walnut);
}

.settings-side__item--active,
.settings-side__item--active:hover {
  background: var(--moss-soft);
  color: var(--moss);
}

.settings-side__item--active .icon,
.settings-side__item--active:hover .icon {
  color: var(--moss);
}

.settings-side__label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.settings-main {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  min-width: 0;
}

.group-head {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  margin-bottom: 6px;
}

.group-titles {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.group-line {
  flex: 1;
  height: 1px;
  background: linear-gradient(90deg, var(--line), transparent);
  margin: 0 4px;
}

/* 外观页分组：主题 / 背景 / 玻璃 / 界面质感 / 动效，避免控件风格混在一起 */
.appearance-group {
  margin-top: 14px;
}

.appearance-group + .appearance-group {
  margin-top: 20px;
  padding-top: 16px;
  border-top: 1px solid var(--line);
}

.appearance-group__head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  margin-bottom: 2px;
}

.appearance-group__head strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
  letter-spacing: 0.02em;
}

.appearance-group__head span {
  font-size: var(--text-sm);
  color: var(--muted);
}

.setting {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-row-gap);
  padding: var(--space-row) 0;
  border-bottom: 1px dashed var(--line);
}

.setting--last {
  border-bottom: none;
  padding-bottom: 2px;
}

/* 启动台 / 组件栏独立玻璃参数：2px 直角凹槽分组，沿用木质浮雕风格 */
.glass-scope {
  margin: 4px 0 8px;
  padding: 10px 12px 2px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.glass-scope + .glass-scope {
  margin-top: 10px;
}

.glass-scope__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding-bottom: 6px;
}

.glass-scope__head strong {
  display: block;
  font-size: var(--text-base);
  color: var(--walnut-deep);
  letter-spacing: 0.01em;
}

.glass-scope__head span {
  display: block;
  font-size: var(--text-sm);
  color: var(--muted);
}

/* 目录这类内容较长的设置改为上下布局，避免左右互相挤压 */
.setting--stack {
  flex-direction: column;
  align-items: stretch;
  gap: var(--space-4);
}

.setting--stack .setting__control {
  flex-direction: column;
  align-items: stretch;
  gap: var(--space-3);
  width: 100%;
  max-width: none;
}

.setting--stack .row {
  width: 100%;
}

.setting--stack .row .input {
  flex: 1;
  min-width: 0;
}

.setting__label {
  display: flex;  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.setting__label strong {
  font-size: var(--text-lg);
  color: var(--ink);
}

.setting__label span {
  font-size: var(--text-base);
  color: var(--muted);
}

.setting__control {
  flex-shrink: 0;
  min-width: 150px;
  display: flex;
  justify-content: flex-end;
}

/* 下拉框按固定宽度显示，长选项在内部省略而不是把整行撑破 */
.setting__control .select {
  width: 230px;
  min-width: 0;
  max-width: 100%;
}

.setting__control .row .select {
  width: 180px;
}

.setting__control--wide {
  flex: 1;
  max-width: 430px;
}

.resolution {
  width: 300px;
}

.memory {
  width: 100%;
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.memory__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}

/* 与其它分段控件一致：浅凹槽 + 按下键面 */
.memory__modes {
  display: flex;
  gap: 2px;
  padding: 3px;
  border-radius: 2px;
  border: 1px solid var(--line);
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.08);
}

.memory__mode {
  --face: var(--panel);
  height: 28px;
  padding: 0 13px;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-color: transparent;
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 600;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease, transform var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.memory__mode:not(.memory__mode--active):hover {
  color: var(--walnut-deep);
  background: rgba(var(--accent-rgb), 0.07);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 72%, #000);
}

.memory__mode:active,
.memory__mode--active {
  background: var(--face);
  color: var(--walnut-deep);
  font-weight: 700;
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 72%, #000);
  border-left-color: color-mix(in srgb, var(--face) 72%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.memory__alloc {
  font-size: 24px;
  line-height: 1;
  color: var(--walnut-deep);
}

.memory__slider--off {
  opacity: 0.55;
  pointer-events: none;
}

.memory__bar {
  height: 8px;
  border-radius: 2px;
  border: 1px solid var(--line);
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.14);
  overflow: hidden;
}

.memory__bar-fill {
  display: block;
  height: 100%;
  border-radius: 1px;
  background: var(--moss);
  box-shadow: inset 0 -2px 0 rgba(0, 0, 0, 0.18);
  transition: width var(--dur-3) var(--ease-out-expo);
}

.memory__legend {
  display: flex;
  justify-content: space-between;
  gap: var(--space-5);
  font-size: var(--text-sm);
  color: var(--muted);
}

.resolution__x {
  font-size: var(--text-lg);
}

.dir-current {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  width: 100%;
  padding: 12px 14px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.dir-current__path {
  overflow: hidden;
  color: var(--muted);
  font-size: var(--text-base);
  text-overflow: ellipsis;
  white-space: nowrap;
  user-select: text;
}

.dir-current__actions {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  flex-wrap: wrap;
}

.dir-link {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  padding: 0;
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 700;
}

.dir-link:hover {
  text-decoration: underline;
}

.dir-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  width: 100%;
  padding: var(--space-2);
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
}

.dir-row {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: 0 2px;
  border: 1px solid transparent;
  border-radius: 0;
  background: transparent;
  transition: background var(--dur-2) ease, border-color var(--dur-2) ease;
}

.dir-row:hover {
  background: var(--panel-2);
}

.dir-row--active {
  border-color: color-mix(in srgb, var(--moss) 42%, transparent);
  background: var(--moss-soft);
}

.dir-row__count {
  flex-shrink: 0;
  color: var(--muted);
  font-size: var(--text-xs);
}

.dir-row__main {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 9px;
  height: 42px;
  padding: 0 9px;
  border-radius: 0;
  text-align: left;
  color: var(--ink-soft);
}

.dir-row__text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.dir-row__text strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dir-row__text span {
  font-size: var(--text-xs);
  color: var(--muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.dir-actions {
  margin-top: 8px;
}

.path-card {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  width: 100%;
  padding: 10px 12px;
  /* 路径是一段只读信息，做成凹进面板的槽 */
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--line-strong) 45%, var(--ink));
  border-left-color: color-mix(in srgb, var(--line-strong) 45%, var(--ink));
  border-right-color: color-mix(in srgb, var(--line-strong) 58%, #fff);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 58%, #fff);
  border-radius: 2px;
  background: var(--panel-2);
  box-shadow: inset 0 1px 3px rgba(40, 28, 16, 0.14);
}

.path-card__text {
  overflow: hidden;
  color: var(--muted);
  font-size: var(--text-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
  user-select: text;
}

.path-card__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
}

.path-card__buttons {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

/* 内置底图改成一排缩略图卡片 */
.bg-tiles {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(104px, 1fr));
  gap: var(--space-4);
  width: 100%;
}

.bg-tile {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  padding: var(--space-2);
  border-radius: 2px;
  border-style: solid;
  border-width: 2px;
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  background: var(--panel-2);
  transition: border-color var(--dur-2) ease, box-shadow var(--dur-2) ease,
    transform var(--dur-2) var(--ease-out-expo);
}

.bg-tile:not(.bg-tile--active):hover {
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 86%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 86%, #000);
}

.bg-tile--active,
.bg-tile--active:hover {
  background: var(--moss-soft);
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  box-shadow: var(--shadow-inset-soft);
}

.bg-tile__thumb {
  display: block;
  width: 100%;
  height: 56px;
  border-radius: 0;
  border: 1px solid var(--line-strong);
  background-size: cover;
  background-position: center;
  /* 缩略图像一小块屏幕：下缘压暗，做出实体感 */
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.35),
    inset 0 -1px 0 rgba(0, 0, 0, 0.18);
}

.bg-tile__label {
  padding-left: 2px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
  text-align: left;
}

/* 运行时列表是一只实体托盘，和卡片、按键共用外框 */
.java-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 14px 0;
  padding: var(--space-2);
  border: 2px solid var(--frame);
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-radius: 2px;
  background: var(--panel);
}

.java-item {
  display: flex;
  align-items: center;
  gap: 13px;
  padding: 10px 12px;
  border-radius: 0;
  border: 1px solid transparent;
  background: transparent;
  text-align: left;
  position: relative;
  overflow: hidden;
  cursor: pointer;
  transition: background var(--dur-2) ease, border-color var(--dur-2) ease;
}

.java-item:hover {
  background: var(--panel-2);
}

.java-item--active {
  border-color: color-mix(in srgb, var(--moss) 42%, transparent);
  background: var(--moss-soft);
}

.java-item--active::after {
  content: "";
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  width: 3px;
  background: var(--moss);
}

.java-item__major {
  font-size: var(--text-xl);
  color: var(--walnut-deep);
  min-width: 84px;
}

.java-item__path {
  flex: 1;
  min-width: 0;
  font-size: var(--text-sm);
  color: var(--ink-soft);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.java-item__check {
  color: var(--moss);
}

.java-empty {
  padding: 18px;
  border-radius: 0;
  background: var(--panel-2);
  border: 1px dashed var(--line-strong);
  color: var(--muted);
  font-size: var(--text-base);
  text-align: center;
}

.java-actions {
  justify-content: space-between;
}

/* 运行时发行版/版本下拉固定宽度，避免和「下载并安装」按钮一起撑出卡片 */
.runtime-source {
  width: 160px;
}

.runtime-select {
  width: 110px;
}

.java-progress {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  margin-top: 10px;
}

.runtime-action {
  width: 118px;
}

.runtime-control {
  flex-direction: column;
  align-items: flex-end;
  gap: 10px;
}

.runtime-filter {
  align-items: center;
  gap: var(--space-2);
}

.theme-cards {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(104px, 1fr));
  gap: var(--space-4);
  width: 100%;
}

/* 主题卡和按键同源：2px 浮雕外框，选中时像被按进面板 */
.theme-card {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  padding: var(--space-2);
  border-radius: 2px;
  border-style: solid;
  border-width: 2px;
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  background: var(--panel-2);
  transition: border-color var(--dur-2) ease, box-shadow var(--dur-2) ease,
    transform var(--dur-2) var(--ease-out-expo);
}

.theme-card:not(.theme-card--active):hover {
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 86%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 86%, #000);
}

.theme-card--active,
.theme-card--active:hover {
  background: var(--moss-soft);
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  box-shadow: var(--shadow-inset-soft);
}

/* 自定义主题卡：右上角挂编辑 / 删除小方块 */
.theme-card-wrap {
  position: relative;
}

.theme-card-wrap .theme-card {
  width: 100%;
  height: 100%;
}

.theme-card__act {
  position: absolute;
  top: 4px;
  right: 4px;
  width: 18px;
  height: 18px;
  display: grid;
  place-items: center;
  border-radius: 2px;
  border: 1px solid var(--line-strong);
  background: rgba(var(--glass-rgb), 0.92);
  color: var(--ink-soft);
  opacity: 0;
  transition: opacity var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease;
}

.theme-card__act--del {
  right: 24px;
}

.theme-card-wrap:hover .theme-card__act {
  opacity: 1;
}

.theme-card__act:hover {
  color: var(--danger);
  border-color: var(--danger);
}

/* 添加主题：虚线卡，和实心主题卡同一尺寸 */
.theme-card--add {
  justify-content: center;
  border-style: dashed;
  background: transparent;
  color: var(--muted);
}

.theme-card--add:hover {
  color: var(--moss);
  border-color: var(--moss);
}

.theme-card__add {
  display: grid;
  place-items: center;
  height: 54px;
  border-radius: 0;
  background: var(--panel-2);
  color: inherit;
}

.theme-card__preview {
  position: relative;
  height: 54px;
  border-radius: 0;
  overflow: hidden;
  background: var(--pv-bg);
  border: 1px solid var(--line-strong);
}

.theme-card__side {
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  width: 22%;
  background: color-mix(in srgb, var(--pv-main) 24%, transparent);
  border-right: 1px solid rgba(0, 0, 0, 0.06);
}

.theme-card__bar {
  position: absolute;
  left: 30%;
  top: 11px;
  width: 28%;
  height: 5px;
  border-radius: 0;
  background: var(--pv-main);
}

.theme-card__line {
  position: absolute;
  left: 30%;
  right: 12%;
  top: 35px;
  height: 3px;
  border-radius: 0;
  background: color-mix(in srgb, var(--pv-main) 30%, transparent);
}

/* 预览右下角压两枚像素块，用主题的强调色，卡片一眼能区分 */
.theme-card__preview::after {
  content: "";
  position: absolute;
  right: 6px;
  bottom: 6px;
  width: 8px;
  height: 8px;
  background: var(--pv-accent);
  box-shadow: -8px 0 0 color-mix(in srgb, var(--pv-accent) 42%, transparent);
}

.theme-card__line--long {
  top: 24px;
  right: 24%;
}

.theme-card__name {
  padding-left: 2px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
  text-align: left;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 外观选项预览卡（窗口材质 / 密度 / 圆角） */
.option-cards {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-4);
  width: 100%;
}

.option-card {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  width: 112px;
  padding: var(--space-2);
  border-radius: 2px;
  border-style: solid;
  border-width: 2px;
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  background: var(--panel-2);
  transition: border-color var(--dur-2) ease, box-shadow var(--dur-2) ease,
    transform var(--dur-2) var(--ease-out-expo);
}

.option-card:not(.option-card--active):hover {
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 78%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 86%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 86%, #000);
}

.option-card:disabled {
  opacity: var(--opacity-disabled, 0.45);
  cursor: not-allowed;
}

.option-card:disabled:hover {
  transform: none;
}

.option-card--active,
.option-card--active:hover {
  background: var(--moss-soft);
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 46%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  box-shadow: var(--shadow-inset-soft);
}

/* 选中的方块卡右上角盖一枚像素阶梯角标，比打勾更像像素画 */
.theme-card--active::after,
.option-card--active::after,
.bg-tile--active::after {
  content: "";
  position: absolute;
  top: 5px;
  right: 5px;
  width: 5px;
  height: 5px;
  background: var(--moss);
  box-shadow:
    -5px 5px 0 var(--moss),
    -10px 10px 0 var(--moss);
  pointer-events: none;
}

.option-card__name {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
  text-align: left;
}

.option-card__preview {
  position: relative;
  display: block;
  height: 46px;
  border-radius: 0;
  border: 1px solid rgba(0, 0, 0, 0.08);
  overflow: hidden;
}

.option-card__preview--font {
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--panel);
  color: var(--walnut-deep);
  font-size: var(--text-xl);
  letter-spacing: 0.02em;
}

/* 纯文字预览卡：背景适应、界面缩放、界面动效共用同一种卡片样式 */
.option-card__preview--text {
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--panel);
  color: var(--walnut-deep);
  font-size: var(--text-lg);
  font-weight: 700;
  letter-spacing: 0.04em;
}

.option-card__preview--solid {
  background: linear-gradient(160deg, var(--panel-2), var(--panel));
}

.option-card__preview--solid::after {
  content: "";
  position: absolute;
  inset: 8px 10px auto 10px;
  height: 24px;
  border-radius: 0;
  background: var(--panel);
  border: 1px solid var(--line);
}

.option-card__preview--glass {
  background: radial-gradient(circle at 28% 30%, rgba(255, 255, 255, 0.6), transparent 62%),
    linear-gradient(160deg, #90b2a2, #cbd6c5);
}

.option-card__preview--glass::after {
  content: "";
  position: absolute;
  inset: 8px 10px auto 10px;
  height: 24px;
  border-radius: 0;
  background: rgba(255, 255, 255, 0.5);
  border: 1px solid rgba(255, 255, 255, 0.55);
  backdrop-filter: blur(4px);
}

.option-card__preview--density {
  display: flex;
  flex-direction: column;
  justify-content: center;
  padding: 0 12px;
  background: var(--panel);
}

.option-card__preview--density i {
  display: block;
  height: 3px;
  border-radius: 2px;
  background: var(--line-strong);
}

.option-card__preview--density i:last-child {
  width: 58%;
}

.option-card__preview--radius {
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--panel);
}

.option-card__preview--radius i {
  display: block;
  width: 36px;
  height: 26px;
  border: 2px solid var(--frame);
  background: var(--panel-2);
}

.radius--default i {
  border-radius: 2px;
}

.radius--sharp i {
  border-radius: 0;
}

.radius--round i {
  border-radius: 8px;
}

.density--compact i + i {
  margin-top: 3px;
}

.density--normal i + i {
  margin-top: 6px;
}

.density--comfy i + i {
  margin-top: 9px;
}

/* 背景预览 */
.bg-preview {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  max-width: 560px;
  height: 156px;
  padding: var(--space-4);
  border-radius: 2px;
  border: 1px solid var(--line-strong);
  background-color: var(--panel-2);
  background-position: center;
  background-repeat: no-repeat;
  overflow: hidden;
}

.bg-preview--empty {
  background-image: repeating-linear-gradient(
    135deg,
    transparent 0 8px,
    rgba(var(--accent-rgb), 0.06) 8px 16px
  );
}

.bg-preview__empty {
  padding: 0 14px;
  color: var(--muted);
  font-size: var(--text-sm);
  text-align: center;
}

.bg-preview__pick {
  position: absolute;
  right: 10px;
  bottom: 10px;
  height: 26px;
  padding: 0 12px;
  border-radius: 99px;
  border: 1px solid rgba(255, 255, 255, 0.6);
  background: rgba(255, 255, 255, 0.82);
  color: var(--walnut-deep);
  font-size: var(--text-sm);
  font-weight: 700;
  box-shadow: 0 2px 6px rgba(60, 44, 26, 0.16);
}

.bg-preview__pick:hover {
  background: #fff;
}

.bg-preview__actions {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  width: 100%;
  margin-top: 8px;
  flex-wrap: wrap;
}

.bg-presets {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
  width: 100%;
}

.bg-chip {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 34px;
  padding: 0 10px;
  border-radius: 0;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--frame) 62%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 62%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 72%, #000);
  background: var(--panel-2);
  color: var(--ink-soft);
  font-size: var(--text-base);
  font-weight: 600;
  transition: border-color var(--dur-2) ease, transform var(--dur-2) var(--ease-out-expo),
    box-shadow var(--dur-2) ease;
}

.bg-chip:hover {
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 74%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 74%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 82%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 82%, #000);
}

/* 选中：按进面板的苔藓凹槽，和主题卡、选项卡同一套 */
.bg-chip--active,
.bg-chip--active:hover {
  background: var(--moss-soft);
  border-top-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  color: var(--moss);
  transform: translateY(1px);
  box-shadow: var(--shadow-inset-soft);
}

.bg-chip__swatch {
  width: 22px;
  height: 16px;
  border-radius: 0;
  border: 1px solid rgba(0, 0, 0, 0.14);
  background-size: cover;
}

.bg-chip__swatch--none {
  background-image: linear-gradient(135deg, var(--panel) 0 50%, var(--panel-2) 50%);
}

/* ---------- 下载源测速 ---------- */
.link-dir {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  width: 100%;
}

.link-dir :deep(.input) {
  flex: 1;
}

.probe {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  width: 100%;
}

.probe__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
  flex-wrap: wrap;
}

.probe__groups {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.probe__group {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
}

.probe__group-title {
  font-size: var(--text-base);
  font-weight: 800;
  color: var(--walnut-deep);
}

.probe__row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  padding: 6px 9px;
  border: 1px solid var(--line-strong);
  border-radius: 0;
  background: var(--panel-2);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.06);
  font-size: var(--text-base);
}

.probe__dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--danger);
  flex-shrink: 0;
}

.probe__dot--ok {
  background: var(--moss);
}

.probe__name {
  flex: 1;
  min-width: 0;
  color: var(--ink);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.probe__ms {
  flex-shrink: 0;
  font-size: var(--text-sm);
  color: var(--ink-soft);
}

.probe__ms--err {
  color: var(--danger);
  max-width: 55%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 版本页卡片底图选择 */
.profile-bg-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--space-4);
  width: 100%;
}

.profile-bg-card {
  display: grid;
  grid-template-columns: 96px minmax(0, 1fr);
  grid-template-rows: auto auto;
  gap: 8px 12px;
  padding: var(--space-4);
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: rgba(var(--glass-rgb), 0.82);
}

.profile-bg-card__preview {
  grid-row: 1 / span 2;
  width: 96px;
  height: 76px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background-color: var(--panel-2);
  background-position: center;
  background-size: cover;
}

.profile-bg-card__body {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.profile-bg-card__body strong {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.profile-bg-card__body span {
  overflow: hidden;
  color: var(--muted);
  font-size: var(--text-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.profile-bg-card__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-2);
}

/* Java 参数与内存/GC 控件冲突提示 */
.java-conflict {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  margin: 8px 0 0;
  padding: 7px 10px;
  border-left: 2px solid var(--amber);
  background: color-mix(in srgb, var(--amber) 12%, var(--panel-2));
  color: color-mix(in srgb, var(--amber) 48%, var(--walnut-deep));
  font-size: var(--text-sm);
  line-height: 1.55;
}

.java-conflict__fix {
  padding: 1px 7px;
  border: 1px dashed currentColor;
  border-radius: 0;
  color: var(--moss);
  font-size: var(--text-sm);
  font-weight: 600;
}

.java-conflict__fix:hover {
  background: var(--moss-soft);
}

/* 磁盘占用面板 */
.disk-panel {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.disk-state {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 18px 0;
}

.disk-state .skeleton {
  width: 120px;
  height: 14px;
  border-radius: 4px;
}

.disk-total {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  background: var(--panel-2);
}

.disk-total strong {
  font-size: var(--text-xl);
  color: var(--walnut-deep);
}

.disk-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.disk-section__head {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
  padding-bottom: 4px;
  border-bottom: 1px dashed var(--line);
}

.disk-section__head strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
}

.disk-section__head .mono {
  overflow-wrap: anywhere;
}

.disk-row {
  border: 1px solid var(--line);
  background: var(--panel);
}

.disk-row__head {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border: none;
  background: none;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
}

.disk-row__head:hover {
  background: var(--panel-2);
}

.disk-row__arrow {
  width: 12px;
  flex-shrink: 0;
  color: var(--muted);
}

.disk-row__name {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.disk-buckets {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 4px 10px 8px 30px;
  border-top: 1px dashed var(--line);
}

.disk-bucket {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 0;
  font-size: var(--text-sm);
}

.disk-bucket > span:first-child {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.disk-bucket--shared {
  padding: 5px 4px;
  border-bottom: 1px dashed color-mix(in srgb, var(--line) 70%, transparent);
}

.disk-link {
  padding: 1px 6px;
  border: 1px dashed var(--line-strong);
  border-radius: 0;
  background: none;
  color: var(--moss);
  font-size: var(--text-xs);
  cursor: pointer;
}

.disk-link:hover {
  background: var(--moss-soft);
}

/* ---------- AI 功能设置页 ---------- */
.ai-top-badge {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: none;
  padding: 2px 8px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  color: var(--muted);
  font-size: var(--text-xs);
}

.ai-top-badge__dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--line-strong);
}

.ai-top-badge--on {
  color: var(--moss);
}

.ai-top-badge--on .ai-top-badge__dot {
  background: var(--moss);
}

.ai-overview {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(224px, 1fr));
  gap: 10px;
  margin-bottom: 16px;
}

.ai-feature {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  padding: 12px 13px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.ai-feature__head {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  min-width: 0;
}

.ai-feature__icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  flex: none;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
  color: var(--muted);
}

.ai-feature__title {
  display: grid;
  gap: 3px;
  flex: 1;
  min-width: 0;
}

.ai-feature__title strong {
  font-size: var(--text-sm);
  line-height: 1.35;
}

.ai-feature__title span {
  line-height: 1.5;
}

.ai-feature__head :deep(.toggle) {
  flex: none;
}

.ai-feature--select {
  justify-content: space-between;
}

.ai-feature--select :deep(.select) {
  width: 100%;
}

.ai-official {
  display: grid;
  gap: 12px;
  margin-bottom: 14px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.ai-official__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
}

.ai-official__text {
  display: grid;
  gap: 3px;
  min-width: 0;
}

.ai-official__text strong {
  font-size: var(--text-sm);
}

.ai-official__text span {
  line-height: 1.45;
}

.ai-official__select {
  flex: 0 0 230px;
  min-width: 0;
}

.ai-official__fields {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 10px 14px;
  padding-top: 10px;
  border-top: 1px dashed var(--line);
}

.ai-official__field {
  display: grid;
  gap: 5px;
  min-width: 0;
}

.ai-official__field > span {
  color: var(--ink-soft);
  font-size: var(--text-xs);
  font-weight: 700;
}

.ai-official__hint {
  grid-column: 1 / -1;
  margin: 0;
  line-height: 1.45;
}

.ai-free-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  margin-bottom: 14px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.ai-free-bar__text {
  display: grid;
  gap: 3px;
  min-width: 0;
}

.ai-free-bar__text strong {
  font-size: var(--text-sm);
}

.ai-free-bar__text span {
  line-height: 1.45;
}

.ai-free-bar__input {
  flex: 0 0 220px;
  min-width: 0;
}

.ai-workspace {
  display: grid;
  grid-template-columns: 248px minmax(0, 1fr);
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
  overflow: hidden;
}

.ai-providers {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 540px;
  padding: 13px 12px 12px;
  border-right: 1px solid var(--line);
  background: var(--paper-2);
}

.ai-panel-title {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 2px;
  font-weight: 700;
  font-size: var(--text-sm);
}

.ai-count-chip {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 20px;
  height: 18px;
  padding: 0 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
  color: var(--muted);
  font-size: 11px;
  font-weight: 600;
}

.ai-search {
  display: flex;
  align-items: center;
  gap: 7px;
  height: 32px;
  padding: 0 9px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--muted);
  transition: border-color 0.15s ease;
}

.ai-search:focus-within {
  border-color: var(--moss);
}

.ai-search input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: transparent;
  color: var(--ink);
  font-size: var(--text-sm);
}

.ai-search input::placeholder {
  color: var(--muted);
}

.ai-provider-list {
  display: grid;
  gap: 3px;
  align-content: start;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding-right: 2px;
  scrollbar-width: thin;
  scrollbar-color: var(--line-strong) transparent;
}

.ai-provider-list::-webkit-scrollbar,
.ai-model-list::-webkit-scrollbar {
  width: 6px;
}

.ai-provider-list::-webkit-scrollbar-thumb,
.ai-model-list::-webkit-scrollbar-thumb {
  background: var(--line-strong);
}

.ai-provider-row {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 7px 8px;
  border: 1px solid transparent;
  border-radius: 2px;
  background: transparent;
  color: var(--ink);
  text-align: left;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease;
}

.ai-provider-row:hover {
  background: var(--panel);
}

.ai-provider-row--on {
  background: var(--moss-soft);
  border-color: color-mix(in srgb, var(--moss) 34%, var(--line));
}

.ai-provider-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  flex: none;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--ink-soft);
  font-weight: 700;
  font-size: 13px;
  line-height: 1;
}

.ai-provider-row--on .ai-provider-badge {
  border-color: color-mix(in srgb, var(--moss) 36%, var(--line-strong));
  color: var(--moss);
}

.ai-provider-badge--xl {
  width: 42px;
  height: 42px;
  font-size: 17px;
  color: var(--moss);
}

.ai-provider-row__text {
  display: grid;
  gap: 2px;
  flex: 1;
  min-width: 0;
}

.ai-provider-row__text strong {
  font-size: var(--text-sm);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ai-provider-row__text small {
  color: var(--muted);
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ai-provider-state {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  flex: none;
}

.ai-provider-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--line-strong);
}

.ai-provider-state--on .ai-provider-dot {
  background: var(--moss);
}

.ai-provider-empty {
  padding: 14px 6px;
  text-align: center;
}

.ai-side-status {
  display: grid;
  gap: 3px;
  padding: 9px 10px;
  border: 1px dashed var(--line-strong);
  border-radius: 2px;
  background: transparent;
}

.ai-side-status__label {
  color: var(--muted);
  font-size: 11px;
}

.ai-side-status__value {
  color: var(--ink-soft);
  font-size: var(--text-xs);
  line-height: 1.45;
  word-break: break-word;
}

.ai-config {
  display: grid;
  gap: 15px;
  align-content: start;
  min-width: 0;
  padding: 17px 19px 19px;
}

.ai-config__hero {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  padding-bottom: 13px;
  border-bottom: 1px dashed var(--line);
}

.ai-config__title {
  display: grid;
  gap: 3px;
  flex: 1;
  min-width: 0;
}

.ai-config__name-row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.ai-config__name-row h3 {
  margin: 0;
  font-size: 17px;
  line-height: 1.25;
  color: var(--ink);
  font-family: var(--font-display);
}

.ai-status-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 1px 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  color: var(--muted);
  font-size: 11px;
}

.ai-status-chip__dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: var(--line-strong);
}

.ai-status-chip--on {
  border-color: color-mix(in srgb, var(--moss) 30%, var(--line));
  color: var(--moss);
}

.ai-status-chip--on .ai-status-chip__dot {
  background: var(--moss);
}

.ai-config__title > span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ai-config__switch {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}

.ai-meta-strip {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

.ai-meta {
  display: grid;
  gap: 2px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.ai-meta strong {
  color: var(--ink-soft);
  font-size: var(--text-xs);
  font-weight: 600;
  word-break: break-word;
}

.ai-section {
  display: grid;
  gap: 10px;
}

.ai-section__head {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

.ai-section__title {
  display: grid;
  gap: 2px;
  min-width: 0;
}

.ai-section__title strong {
  font-size: var(--text-sm);
}

.ai-fields {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}

.ai-field {
  display: grid;
  gap: 5px;
  min-width: 0;
}

.ai-field__label {
  color: var(--ink-soft);
  font-size: var(--text-xs);
  font-weight: 700;
}

.ai-field__hint {
  line-height: 1.45;
}

.ai-models__tools {
  display: flex;
  align-items: center;
  gap: 8px;
  flex: none;
}

.ai-search--models {
  width: 190px;
  height: 32px;
}

.ai-model-list {
  display: grid;
  gap: 5px;
  max-height: 300px;
  overflow-y: auto;
  padding-right: 2px;
  scrollbar-width: thin;
  scrollbar-color: var(--line-strong) transparent;
}

.ai-model-row {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: transparent;
  cursor: pointer;
  transition: border-color 0.15s ease, background 0.15s ease, opacity 0.15s ease;
}

.ai-model-row:hover {
  background: var(--paper-2);
}

.ai-model-row--active {
  background: var(--moss-soft);
  border-color: color-mix(in srgb, var(--moss) 34%, var(--line));
}

.ai-model-row--off {
  opacity: 0.55;
}

.ai-model-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  flex: none;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--muted);
  font-size: 12px;
  font-weight: 700;
  line-height: 1;
}

.ai-model-row--active .ai-model-icon {
  color: var(--moss);
}

.ai-model-text {
  display: grid;
  gap: 2px;
  flex: 1;
  min-width: 0;
}

.ai-model-text strong {
  font-size: var(--text-sm);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ai-model-text small {
  color: var(--muted);
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ai-model-active {
  flex: none;
  padding: 1px 6px;
  border: 1px solid color-mix(in srgb, var(--moss) 30%, var(--line));
  border-radius: 2px;
  background: var(--panel);
  color: var(--moss);
  font-size: 11px;
  font-weight: 600;
}

.ai-model-toggle {
  display: inline-flex;
  flex: none;
}

.ai-model-empty {
  margin: 0;
  padding: 10px 4px;
}

.ai-model-add {
  display: flex;
  align-items: center;
  gap: 8px;
}

.ai-model-add :deep(.input) {
  height: 32px;
}

.ai-footer {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  gap: 14px;
  flex-wrap: wrap;
  padding-top: 13px;
  border-top: 1px dashed var(--line);
}

.ai-footer__model {
  display: grid;
  gap: 5px;
  flex: 1;
  min-width: 240px;
}

.ai-footer__actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.ai-test-result {
  margin: -4px 0 0;
  padding: 8px 10px;
  border: 1px solid color-mix(in srgb, var(--danger) 45%, var(--line));
  border-radius: 2px;
  background: var(--danger-soft);
  color: var(--danger);
  font-size: var(--text-xs);
  line-height: 1.5;
  overflow-wrap: anywhere;
}

.ai-test-result--ok {
  border-color: color-mix(in srgb, var(--moss) 42%, var(--line));
  background: var(--moss-soft);
  color: var(--moss);
}

@media (max-width: 1040px) {
  .profile-bg-grid {
    grid-template-columns: minmax(0, 1fr);
  }

  .ai-workspace {
    grid-template-columns: 1fr;
  }

  .ai-providers {
    min-height: 0;
    border-right: none;
    border-bottom: 1px solid var(--line);
  }

  .ai-provider-list {
    max-height: 230px;
  }

  .ai-fields {
    grid-template-columns: 1fr;
  }
}

@media (max-width: 720px) {
  .ai-overview {
    grid-template-columns: 1fr;
  }

  .ai-official__head {
    flex-direction: column;
    align-items: stretch;
  }

  .ai-official__select {
    flex: none;
  }

  .ai-official__fields {
    grid-template-columns: 1fr;
  }

  .ai-free-bar {
    flex-direction: column;
    align-items: stretch;
  }

  .ai-free-bar__input {
    flex: none;
  }

  .ai-meta-strip {
    grid-template-columns: 1fr;
  }

  .ai-section__head {
    flex-direction: column;
    align-items: stretch;
  }

  .ai-models__tools {
    flex-wrap: wrap;
  }

  .ai-search--models {
    width: auto;
    flex: 1;
    min-width: 140px;
  }

  .ai-config__hero {
    flex-wrap: wrap;
  }

  .ai-config__switch {
    width: 100%;
    justify-content: flex-end;
  }
}

.sakura-cred-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.sakura-cred-row .input {
  flex: 1;
  min-width: 0;
}

.sakura-cred-row :deep(.btn) {
  flex: none;
}

.sakura-cred-msg {
  margin: 8px 0 0;
}

.sakura-cred-msg--err {
  color: var(--danger);
}
</style>