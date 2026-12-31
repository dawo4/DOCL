<script setup lang="ts">
import {
  computed,
  defineAsyncComponent,
  onBeforeUnmount,
  onMounted,
  reactive,
  ref,
  watch,
} from "vue";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  api,
  onTranslateProgress,
  openExternal,
  type CfFileView,
  type CfProject,
  type CfSearchResult,
  type DetailVersion,
  type ExternalLink,
  type InstanceContext,
  type PackPreview,
  type ProjectDetail,
  type TranslateProgressEvent,
} from "../api";
import AppIcon from "../components/AppIcon.vue";
import IconButton from "../components/IconButton.vue";
import LoaderIcon from "../components/LoaderIcon.vue";
import PaginationBar from "../components/PaginationBar.vue";
import ProxyImage from "../components/ProxyImage.vue";
import WoodButton from "../components/WoodButton.vue";
import WoodInput from "../components/WoodInput.vue";
import WoodModal from "../components/WoodModal.vue";
import WoodSelect from "../components/WoodSelect.vue";
import WoodToggle from "../components/WoodToggle.vue";
import {
  downloadLink,
  downloadModpack,
  importFtbModpack,
  importModpack,
  installCfFile,
  installShaderLoader,
  installWorld,
  isFavorite,
  notify,
  refreshFavorites,
  refreshVersions,
  saveConfig,
  store,
  toggleFavorite,
} from "../store";
import {
  formatBytes,
  formatDate,
  isHttpUrl,
  isSupportedLoader,
  loaderLabel,
  sortGameVersionsNewestFirst,
} from "../utils";

const props = defineProps<{ kind: string }>();

/// 富文本渲染库（markdown-it / DOMPurify）只在打开项目详情时按需加载，不拖慢首屏
const RichContent = defineAsyncComponent(
  () => import("../components/RichContent.vue")
);

const preset = store.communityContext;

type SourceKey = "curseforge" | "modrinth" | "ftb" | "bbsmc" | "xyebbs";

interface Bucket {
  items: CfProject[];
  total: number;
  next: number;
  done: boolean;
}

/// 每页条数：单来源一次取 20 条；「全部来源」每页同时取两个来源各 20 条后合并排序
const PAGE_SIZE = 20;

const LOADER_CHOICES = [
  { value: "", label: "全部" },
  { value: "fabric", label: "Fabric" },
  { value: "forge", label: "Forge" },
  { value: "neoforge", label: "NeoForge" },
  { value: "quilt", label: "Quilt" },
];

const CLASS_LABELS: Record<string, string> = {
  mods: "Mod",
  resourcepacks: "资源包",
  shaders: "光影包",
  modpacks: "整合包",
  datapacks: "数据包",
  worlds: "地图",
  languages: "汉化",
};

const CLASS_IDS: Record<string, number> = {
  mods: 6,
  resourcepacks: 12,
  shaders: 6552,
  datapacks: 6945,
  modpacks: 4471,
  worlds: 17,
};

/// CurseForge / Modrinth 分类英文名到中文的映射，未命中的显示原文。
const CATEGORY_ZH: Record<string, string> = {
  // 两个来源通用的整合包分类
  adventure: "冒险",
  "adventure and rpg": "冒险与 RPG",
  technology: "科技",
  tech: "科技",
  magic: "魔法",
  quests: "任务",
  quest: "任务",
  hardcore: "硬核",
  multiplayer: "多人",
  "sci-fi": "科幻",
  skyblock: "空岛",
  exploration: "探索",
  combat: "战斗",
  horror: "恐怖",
  cursed: "诅咒",
  food: "食物",
  "vanilla+": "原版增强",
  vanilla: "原版",
  ftb: "FTB 官方",
  "ftb official pack": "FTB 官方",
  "small / light": "小游戏/轻量",
  small: "小型",
  light: "轻量",
  medium: "中型",
  large: "大型",
  "extra large": "超大型",
  "extra-large": "超大型",
  "map based": "地图",
  budget: "低配",

  // Modrinth 通用功能分类
  utility: "实用",
  optimization: "性能优化",
  equipment: "装备",
  "game-mechanics": "游戏机制",
  "game mechanic": "游戏机制",
  logistics: "物流",
  economy: "经济",
  decoration: "装饰",
  education: "教育",
  social: "社交",
  storage: "存储",
  transportation: "运输",
  library: "支持库",
  worldgen: "世界生成",
  "world gen": "世界生成",
  mobs: "生物",
  "quality of life": "实用与优化",

  // CurseForge Mod 分类
  addons: "附属",
  automation: "自动化",
  "blood magic": "血魔法",
  buildcraft: "建筑",
  cosmetic: "装饰",
  energy: "能源",
  farming: "农业",
  inventory: "物品栏",
  "map and information": "地图与信息",
  performance: "性能优化",
  processing: "加工",
  teleportation: "传送",
  thaumcraft: "神秘时代",
  "tinkers construct": "匠魂",
  tutorials: "教程",
  "utility & qol": "实用与优化",

  // 资源包 / 光影风格（分辨率保留原样）
  traditional: "传统风",
  simplistic: "简约风",
  realistic: "写实",
  "photo realistic": "照片级写实",
  "semi-realistic": "半写实",
  "semi realistic": "半写实",
  modern: "现代风",
  themed: "主题",
  medieval: "中世纪",
  steampunk: "蒸汽朋克",
  animated: "动画",
  "mod support": "模组支持",
  "font packs": "字体",
  gui: "界面",
  misc: "杂项",
  "misc.": "杂项",
  fantasy: "奇幻",
  cartoony: "卡通风",
  cartoon: "卡通风",
  "vanilla-like": "原版风",
  vibrant: "鲜艳",

  // 以下按 CurseForge / Modrinth 真实分类全量补译
  "admin tools": "管理工具",
  "anti-griefing tools": "防破坏工具",
  "applied energistics 2": "应用能源 2",
  "armor, tools, and weapons": "护甲与武器",
  biomes: "生物群系",
  "bug fixes": "错误修复",
  "building gadgets": "建筑装置",
  "bukkit plugins": "Bukkit 插件",
  challenging: "高难度",
  "chat related": "聊天相关",
  "combat / pvp": "战斗 / PvP",
  configuration: "配置",
  create: "机械动力",
  creation: "创作",
  creativemode: "创造模式",
  customization: "自定义",
  "data packs": "数据包",
  "developer tools": "开发者工具",
  dimensions: "维度",
  "energy, fluid, and item transport": "能源、流体与物品运输",
  expert: "专家级",
  "farmer's delight": "农夫乐事",
  fixes: "修复",
  forestry: "林业",
  fun: "娱乐",
  galacticraft: "星际探险",
  "game map": "游戏地图",
  general: "通用",
  genetics: "基因",
  guidebook: "指南书",
  "hardcore questing mode": "硬核任务模式",
  "industrial craft": "工业",
  informational: "信息展示",
  "integrated dynamics": "集成动力",
  "kitchen-sink": "大杂烩",
  lightweight: "轻量",
  "lucky blocks": "幸运方块",
  management: "管理",
  mechanics: "机制",
  "mini game": "小游戏",
  minigame: "小游戏",
  modded: "模组化",
  "modded world": "模组世界",
  modpacks: "整合包",
  mods: "模组",
  "ores and resources": "矿物与资源",
  parkour: "跑酷",
  "player transport": "玩家运输",
  progression: "进阶",
  puzzle: "解谜",
  recipes: "配方",
  redstone: "红石",
  "refined storage": "精妙存储",
  "resource packs": "资源包",
  "role playing": "角色扮演",
  scenarios: "剧情",
  scripts: "脚本",
  "server utility": "服务器实用",
  shaders: "光影",
  structures: "建筑结构",
  survival: "生存",
  "tinker's construct": "匠魂",
  tweaks: "微调",
  "thermal expansion": "热力膨胀",
  "twilight forest": "暮色森林",
  "twitch integration": "Twitch 集成",
  "website administration": "网站管理",
  "world editing and management": "世界编辑与管理",
  "world generators": "世界生成器",
  worlds: "世界",
  "api and library": "API 与支持库",
  miscellaneous: "杂项",
  "512x and higher": "512x 及以上",
};

function zhCategory(name: string) {
  return CATEGORY_ZH[name.toLowerCase()] ?? name;
}

/// 社区资源来源：CurseForge / Modrinth / BBSMC 为免凭证站内来源，
/// FTB 只有整合包，XyeBBS 需要用户自行填写开发者凭证（未配置时显示引导与跳转）
/// 当前分类真正可用的来源：不同站点收录的类型不同，不显示点了会报错的来源
const sourceOptions = computed<{ value: SourceKey; label: string }[]>(() => {
  if (props.kind === "languages") {
    return [
      { value: "bbsmc", label: "BBSMC" },
      { value: "xyebbs", label: "XyeBBS" },
    ];
  }
  const options: { value: SourceKey; label: string }[] = [
    { value: "curseforge", label: "CurseForge" },
  ];
  // Modrinth 没有地图类型；BBSMC 没有数据包类型（搜索 datapack 会错误返回 mod）
  if (props.kind !== "worlds") options.push({ value: "modrinth", label: "Modrinth" });
  if (props.kind !== "datapacks") options.push({ value: "bbsmc", label: "BBSMC" });
  if (props.kind === "modpacks") options.push({ value: "ftb", label: "FTB" });
  options.push({ value: "xyebbs", label: "XyeBBS" });
  return options;
});

/// 默认只选两个最快的来源，避免一进页面就并发请求全部站点；其余来源由用户按需勾选
function defaultSources(): SourceKey[] {
  if (props.kind === "languages") return ["bbsmc"];
  if (props.kind === "worlds") return ["curseforge"];
  return ["curseforge", "modrinth"];
}

const hasXyebbsOption = computed(() =>
  sourceOptions.value.some((item) => item.value === "xyebbs")
);

/// XyeBBS 凭证由用户在设置里自行填写；未配置时只做浏览器跳转
const xyebbsConfigured = computed(
  () =>
    !!store.config?.xyebbs_api_key?.trim() &&
    !!store.config?.xyebbs_api_secret?.trim()
);

function emptyBuckets(): Record<SourceKey, Bucket> {
  return {
    curseforge: { items: [], total: 0, next: 0, done: false },
    modrinth: { items: [], total: 0, next: 0, done: false },
    ftb: { items: [], total: 0, next: 0, done: false },
    bbsmc: { items: [], total: 0, next: 0, done: false },
    xyebbs: { items: [], total: 0, next: 0, done: false },
  };
}

const instanceId = ref<string>("");
const context = ref<InstanceContext | null>(null);
const query = ref("");
/// 多选来源按分类保存到本地，切页面/跳转回来仍保持上次选择
const SOURCES_STORAGE_KEY = "docl.communitySources";

function readSavedSources(): Record<string, string[]> {
  try {
    const raw = localStorage.getItem(SOURCES_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const result: Record<string, string[]> = {};
    for (const [kind, value] of Object.entries(parsed)) {
      if (Array.isArray(value)) {
        result[kind] = value.filter((item): item is string => typeof item === "string");
      }
    }
    return result;
  } catch {
    return {};
  }
}

function loadSavedSources(kind: string): SourceKey[] {
  const saved = readSavedSources()[kind];
  if (Array.isArray(saved) && saved.length) {
    const allowed = new Set(sourceOptions.value.map((item) => item.value));
    const filtered = saved.filter((item): item is SourceKey => allowed.has(item as SourceKey));
    if (filtered.length) return filtered;
  }
  return defaultSources();
}

function saveSources(kind: string, list: SourceKey[]) {
  try {
    const saved = readSavedSources();
    saved[kind] = list;
    localStorage.setItem(SOURCES_STORAGE_KEY, JSON.stringify(saved));
  } catch {
    // 本地存储不可用时忽略，不影响本次浏览
  }
}

/// 多选来源：可同时勾选多个站点，结果合并排序
const selectedSources = ref<SourceKey[]>(loadSavedSources(props.kind));

/// 仅选中一个来源时才启用类型筛选（不同站点分类体系不通用）
const singleSource = computed<SourceKey | null>(() =>
  selectedSources.value.length === 1 ? selectedSources.value[0] : null
);

function isSourceSelected(key: SourceKey) {
  return selectedSources.value.includes(key);
}

function toggleSource(key: SourceKey) {
  const next = selectedSources.value.includes(key)
    ? selectedSources.value.filter((item) => item !== key)
    : [...selectedSources.value, key];
  // 至少保留一个来源，避免空选后没有任何结果
  if (!next.length) return;
  selectedSources.value = next;
  saveSources(props.kind, next);
  category.value = "";
  void loadCategories();
  void search(true);
}

function selectAllSources() {
  selectedSources.value = sourceOptions.value.map((item) => item.value);
  saveSources(props.kind, selectedSources.value);
  category.value = "";
  void loadCategories();
  void search(true);
}

function resetSources() {
  selectedSources.value = defaultSources();
  saveSources(props.kind, selectedSources.value);
  category.value = "";
  void loadCategories();
  void search(true);
}
const versionMode = ref("all");
const sortField = ref("2");
const category = ref("");
/// 模组加载器筛选：空字符串为全部；实例切换时自动跟随实例加载器
const loaderFilter = ref("");
const currentPage = ref(1);
const scrolledDown = ref(false);
const resultsAnchor = ref<HTMLElement | null>(null);
let scrollContainer: HTMLElement | null = null;
const versions = ref<string[]>([]);
const cfCategories = ref<{ id: number; name: string }[]>([]);
const mrCategories = ref<string[]>([]);
const bbsmcCategories = ref<string[]>([]);
const buckets = ref<Record<SourceKey, Bucket>>(emptyBuckets());
const loading = ref(false);
const error = ref("");
/// 搜索请求令牌：新请求发起后旧响应直接丢弃，避免加载中切换来源 / 筛选被忽略或旧结果覆盖新结果
let searchToken = 0;
/// 点击刷新时强制重新拉取 FTB 列表（绕过 6 小时本地缓存）
let forceFtbRefresh = false;
const active = ref<CfProject | null>(null);
const projectStack = ref<CfProject[]>([]);
const files = ref<CfFileView[]>([]);
const depFile = ref<CfFileView | null>(null);
const depProjects = ref<CfProject[]>([]);
const depLoading = ref(false);
const depError = ref("");
const filesLoading = ref(false);
const filesError = ref("");
/// 文件列表按 MC 版本筛选的 tab
const versionTab = ref("all");
type DetailTab = "intro" | "versions" | "changelog" | "gallery";
/// 详情页附加信息：简介正文、更新日志、图库与侧栏
const detail = ref<ProjectDetail | null>(null);
const detailLoading = ref(false);
const detailError = ref("");
/// CurseForge 的简介正文单独请求，不阻塞详情其它部分
const detailBody = ref<{ body: string; format: string } | null>(null);
const detailBodyLoading = ref(false);
const detailTab = ref<DetailTab>("intro");
const expandedChangelog = ref("");
const galleryLightbox = ref(-1);
let detailToken = 0;
/// 详情正文语言：默认显示中文译文，可一键切回原文
const detailLang = ref<"zh" | "original">("zh");
const bodyTranslation = ref<{ key: string; text: string } | null>(null);
const bodyTranslating = ref(false);
const bodyTranslateError = ref("");
let bodyTranslatingKey = "";
let bodyTranslateSeq = 0;
const changelogTranslations = ref<Record<string, { key: string; text: string }>>({});
const changelogTranslating = ref<Record<string, boolean>>({});
const changelogErrors = ref<Record<string, string>>({});
const translationEnabled = computed(() => store.config?.translate_detail !== false);
/// 翻译进度（后端逐批上报）：按请求 id 关联到简介或某个版本的更新日志
const bodyProgress = ref<{ done: number; total: number } | null>(null);
const changelogProgress = ref<Record<string, { done: number; total: number }>>({});
const translateRequests = new Map<
  string,
  { kind: "body" | "changelog"; versionId?: string }
>();
let translateRequestSeq = 0;
let unlistenTranslateProgress: (() => void) | null = null;
let viewUnmounted = false;
/// 光影类目下自动检测出的加载器推荐（缺加载器时展示）
const shaderLoaderHint = ref<{
  name: string;
  summary: string;
  /// 推荐的光影加载器项目；原版实例没有
  project: CfProject | null;
  /// 原版实例需要先装的加载器
  vanilla: { loader: string; gameVersion: string } | null;
} | null>(null);

const showImport = ref(false);
const packPath = ref("");
const packPreview = ref<PackPreview | null>(null);
const pendingFtb = ref<{
  packId: string;
  versionId: string;
  name: string;
  version: string;
  logoUrl: string;
} | null>(null);
const inspecting = ref(false);
const importForm = reactive({
  name: "",
  id: "",
  loaderVersion: "",
  parentVersion: "",
  optional: false,
  /// 安装为服务端：按清单跳过仅客户端文件
  server: false,
  /// 版本文件夹（实例目录）是否保留中文名；默认只保留 ASCII
  chineseId: false,
});

const label = computed(() => CLASS_LABELS[props.kind] ?? "资源");

/// 当前资源的外部页面链接（来源站点项目页 + MC 百科搜索）
const projectLinks = computed(() => {
  const project = active.value;
  if (!project) return [];
  const links: { label: string; url: string }[] = [];
  if (project.website_url) {
    links.push({
      label:
        project.source === "modrinth"
          ? "转到 Modrinth"
          : project.source === "ftb"
            ? "转到 FTB 官网"
            : project.source === "bbsmc"
              ? "转到 BBSMC"
              : project.source === "xyebbs"
                ? "转到 XyeBBS"
                : "转到 CurseForge",
      url: project.website_url,
    });
  }
  links.push({
    label: "转到 MC 百科",
    url:
      mcNames.value[`${project.source}-${project.id}`]?.url ||
      `https://search.mcmod.cn/s?key=${encodeURIComponent(project.name)}&site=mcm&filter=0`,
  });
  return links;
});

const detailTabs = computed<{ value: DetailTab; label: string; count: number }[]>(() => [
  { value: "intro", label: "简介", count: 0 },
  {
    value: "versions",
    label: "版本",
    count: files.value.length || detail.value?.versions.length || 0,
  },
  {
    value: "changelog",
    label: "更新日志",
    count: detail.value?.versions.filter((item) => item.changelog.trim()).length ?? 0,
  },
  { value: "gallery", label: "图库", count: detail.value?.gallery.length ?? 0 },
]);

const detailBodyInfo = computed(() => {
  if (detail.value?.body?.trim()) {
    return { body: detail.value.body, format: detail.value.body_format || "markdown" };
  }
  if (detailBody.value?.body?.trim()) return detailBody.value;
  return null;
});
const bodyTranslationKey = computed(() => {
  const info = detailBodyInfo.value;
  return info ? `${info.format}\n${info.body}` : "";
});
const displayBodyInfo = computed(() => {
  const info = detailBodyInfo.value;
  if (!info) return null;
  if (translationEnabled.value && detailLang.value === "zh") {
    const translated = bodyTranslation.value;
    if (translated && translated.key === bodyTranslationKey.value) {
      return { body: translated.text, format: info.format };
    }
  }
  return info;
});
const bodyTranslationPending = computed(
  () =>
    translationEnabled.value &&
    detailLang.value === "zh" &&
    !!detailBodyInfo.value &&
    bodyTranslation.value?.key !== bodyTranslationKey.value
);
const changelogVersions = computed(() =>
  (detail.value?.versions ?? []).filter((item) => item.changelog.trim())
);
const galleryImages = computed(() => detail.value?.gallery ?? []);
const lightboxImage = computed(() => galleryImages.value[galleryLightbox.value] ?? null);
const detailCategories = computed(() => {
  const list = detail.value?.categories ?? [];
  return list.length ? list : active.value?.categories ?? [];
});
const detailLinks = computed(() => {
  const list: { label: string; url: string }[] = [];
  const seen = new Set<string>();
  const add = (label: string, url: string) => {
    const value = url.trim();
    if (!isHttpUrl(value) || seen.has(value)) return;
    seen.add(value);
    list.push({ label: label.trim() || "相关链接", url: value });
  };
  for (const link of detail.value?.links ?? []) add(link.label, link.url);
  for (const link of projectLinks.value) add(link.label, link.url);
  return list;
});
const detailGameVersions = computed(() =>
  sortGameVersionsNewestFirst(detail.value?.game_versions ?? []).slice(0, 8)
);
const extraGameVersionCount = computed(() =>
  Math.max(0, (detail.value?.game_versions?.length ?? 0) - 8)
);

function resetTranslations() {
  bodyTranslatingKey = "";
  bodyTranslateSeq += 1;
  bodyTranslation.value = null;
  bodyTranslating.value = false;
  bodyTranslateError.value = "";
  bodyProgress.value = null;
  changelogTranslations.value = {};
  changelogTranslating.value = {};
  changelogErrors.value = {};
  changelogProgress.value = {};
  translateRequests.clear();
}

function resetDetail() {
  detailToken += 1;
  detail.value = null;
  detailError.value = "";
  detailBody.value = null;
  detailLoading.value = false;
  detailBodyLoading.value = false;
  detailTab.value = "intro";
  expandedChangelog.value = "";
  galleryLightbox.value = -1;
  resetTranslations();
}

async function loadCurseBody(project: CfProject, token: number) {
  detailBodyLoading.value = true;
  try {
    const result = await api.projectDescription(project.source, project.id);
    if (token !== detailToken) return;
    if (result.body.trim()) detailBody.value = result;
  } catch {
    if (token !== detailToken) return;
    detailBody.value = null;
  } finally {
    if (token === detailToken) detailBodyLoading.value = false;
  }
}

async function loadDetail(project: CfProject) {
  const token = ++detailToken;
  detail.value = null;
  detailError.value = "";
  detailBody.value = null;
  detailBodyLoading.value = false;
  detailLoading.value = true;
  resetTranslations();
  if (project.source === "curseforge") void loadCurseBody(project, token);
  try {
    const result = await api.projectDetail(project.source, project.id);
    if (token !== detailToken) return;
    detail.value = result;
    expandedChangelog.value =
      result.versions.find((item) => item.changelog.trim())?.id ?? "";
  } catch (err) {
    if (token !== detailToken) return;
    detailError.value = String(err);
  } finally {
    if (token === detailToken) detailLoading.value = false;
  }
}

function retryDetail() {
  if (active.value) void loadDetail(active.value);
}

function toggleChangelog(id: string) {
  expandedChangelog.value = expandedChangelog.value === id ? "" : id;
}

function nextTranslateRequest(kind: "body" | "changelog", versionId?: string) {
  const id = `tr-${++translateRequestSeq}`;
  translateRequests.set(id, { kind, versionId });
  return id;
}

function handleTranslateProgress(event: TranslateProgressEvent) {
  const context = translateRequests.get(event.request_id);
  if (!context) return;
  if (context.kind === "body") {
    if (event.stage === "progress" || event.stage === "finishing") {
      bodyProgress.value = { done: event.done, total: event.total };
    } else if (event.stage === "start") {
      bodyProgress.value = { done: 0, total: 0 };
    } else {
      bodyProgress.value = null;
    }
    return;
  }
  if (!context.versionId) return;
  const id = context.versionId;
  if (event.stage === "progress" || event.stage === "finishing") {
    changelogProgress.value = { ...changelogProgress.value, [id]: { done: event.done, total: event.total } };
  } else if (event.stage === "start") {
    changelogProgress.value = { ...changelogProgress.value, [id]: { done: 0, total: 0 } };
  } else {
    const next = { ...changelogProgress.value };
    delete next[id];
    changelogProgress.value = next;
  }
}

async function ensureBodyTranslation(force = false) {
  const info = detailBodyInfo.value;
  if (!info || !translationEnabled.value || detailLang.value !== "zh") return;
  const key = bodyTranslationKey.value;
  if (!key) return;
  if (!force && bodyTranslation.value?.key === key) return;
  if (bodyTranslating.value && bodyTranslatingKey === key) return;
  const token = detailToken;
  const seq = ++bodyTranslateSeq;
  const requestId = nextTranslateRequest("body");
  bodyTranslatingKey = key;
  bodyTranslating.value = true;
  bodyTranslateError.value = "";
  bodyProgress.value = { done: 0, total: 0 };
  try {
    const translated = await api.translateContent(info.body, info.format, requestId);
    if (token !== detailToken || seq !== bodyTranslateSeq || bodyTranslationKey.value !== key) return;
    bodyTranslation.value = { key, text: translated };
  } catch (err) {
    if (token !== detailToken || seq !== bodyTranslateSeq || bodyTranslationKey.value !== key) return;
    bodyTranslateError.value = String(err);
  } finally {
    translateRequests.delete(requestId);
    if (seq === bodyTranslateSeq) {
      bodyTranslating.value = false;
      bodyTranslatingKey = "";
      bodyProgress.value = null;
    }
  }
}

function changelogKey(version: DetailVersion) {
  return `${version.changelog_format || "markdown"}\n${version.changelog}`;
}

function changelogNeedsTranslation(version: DetailVersion) {
  if (!translationEnabled.value || detailLang.value !== "zh") return false;
  if (!version.changelog.trim()) return false;
  const cached = changelogTranslations.value[version.id];
  return !cached || cached.key !== changelogKey(version);
}

function changelogBody(version: DetailVersion) {
  if (translationEnabled.value && detailLang.value === "zh") {
    const cached = changelogTranslations.value[version.id];
    if (cached && cached.key === changelogKey(version)) return cached.text;
  }
  return version.changelog;
}

async function ensureChangelogTranslation(version: DetailVersion, force = false) {
  if (!changelogNeedsTranslation(version)) return;
  if (changelogTranslating.value[version.id]) return;
  const token = detailToken;
  const id = version.id;
  const key = changelogKey(version);
  const requestId = nextTranslateRequest("changelog", id);
  changelogTranslating.value = { ...changelogTranslating.value, [id]: true };
  changelogProgress.value = { ...changelogProgress.value, [id]: { done: 0, total: 0 } };
  if (force || changelogErrors.value[id]) {
    const nextErrors = { ...changelogErrors.value };
    delete nextErrors[id];
    changelogErrors.value = nextErrors;
  }
  try {
    const translated = await api.translateContent(
      version.changelog,
      version.changelog_format || "markdown",
      requestId
    );
    if (token !== detailToken) return;
    changelogTranslations.value = {
      ...changelogTranslations.value,
      [id]: { key, text: translated },
    };
  } catch (err) {
    if (token !== detailToken) return;
    changelogErrors.value = { ...changelogErrors.value, [id]: String(err) };
  } finally {
    translateRequests.delete(requestId);
    // 切换项目后旧请求收尾不能清掉新项目同名版本的翻译状态
    if (token === detailToken) {
      const next = { ...changelogTranslating.value };
      delete next[id];
      changelogTranslating.value = next;
      const nextProgress = { ...changelogProgress.value };
      delete nextProgress[id];
      changelogProgress.value = nextProgress;
    }
  }
}

interface TranslateIndicator {
  key: string;
  label: string;
  done: number;
  total: number;
  error: string;
  retry: (() => void) | null;
}

/// 右下角半透明翻译状态：正在翻译的进度、失败原因与重试入口
const translateIndicators = computed<TranslateIndicator[]>(() => {
  const list: TranslateIndicator[] = [];
  if (bodyTranslationPending.value) {
    if (bodyTranslating.value) {
      const progress = bodyProgress.value;
      list.push({
        key: "body",
        label: "正在翻译简介",
        done: progress?.done ?? 0,
        total: progress?.total ?? 0,
        error: "",
        retry: null,
      });
    } else if (bodyTranslateError.value) {
      list.push({
        key: "body",
        label: "简介翻译失败，已显示原文",
        done: 0,
        total: 0,
        error: bodyTranslateError.value,
        retry: () => void ensureBodyTranslation(true),
      });
    }
  }
  if (detailTab.value === "changelog" && expandedChangelog.value) {
    const version = changelogVersions.value.find(
      (item) => item.id === expandedChangelog.value
    );
    if (version && changelogNeedsTranslation(version)) {
      if (changelogTranslating.value[version.id]) {
        const progress = changelogProgress.value[version.id];
        list.push({
          key: `cl-${version.id}`,
          label: "正在翻译更新日志",
          done: progress?.done ?? 0,
          total: progress?.total ?? 0,
          error: "",
          retry: null,
        });
      } else if (changelogErrors.value[version.id]) {
        list.push({
          key: `cl-${version.id}`,
          label: "更新日志翻译失败，已显示原文",
          done: 0,
          total: 0,
          error: changelogErrors.value[version.id],
          retry: () => void ensureChangelogTranslation(version, true),
        });
      }
    }
  }
  return list;
});

watch([bodyTranslationKey, detailLang, translationEnabled], () => {
  void ensureBodyTranslation();
});

watch([expandedChangelog, detailLang, translationEnabled, detailTab], () => {
  if (detailTab.value !== "changelog" || !expandedChangelog.value) return;
  const version = changelogVersions.value.find(
    (item) => item.id === expandedChangelog.value
  );
  if (version) void ensureChangelogTranslation(version);
});

function openGallery(index: number) {
  if (galleryImages.value[index]) galleryLightbox.value = index;
}

function closeGallery() {
  galleryLightbox.value = -1;
}

function stepGallery(delta: number) {
  const total = galleryImages.value.length;
  if (!total) return;
  galleryLightbox.value = (galleryLightbox.value + delta + total) % total;
}

function handleLightboxKey(event: KeyboardEvent) {
  if (galleryLightbox.value < 0) return;
  if (event.key === "Escape") closeGallery();
  else if (event.key === "ArrowLeft") stepGallery(-1);
  else if (event.key === "ArrowRight") stepGallery(1);
}

async function copyProjectName() {
  if (!active.value) return;
  try {
    await navigator.clipboard.writeText(active.value.name);
    notify("名称已复制");
  } catch {
    notify("复制失败，请手动选中复制", "err");
  }
}

/// 文件列表的版本 tab：与官方版本表求交集，滤掉 CurseForge 混入的
/// 加载器 / 环境 token（Fabric、Client、Java 17 等），按版本发布时间新→旧取前 11 个
const versionTabs = computed(() => {
  const official = new Map(store.versions.map((v) => [v.id, v.release_time]));
  const counter = new Map<string, number>();
  for (const file of files.value) {
    for (const version of file.game_versions) {
      if (!official.has(version)) continue;
      counter.set(version, (counter.get(version) ?? 0) + 1);
    }
  }
  const top = [...counter.keys()]
    .sort((a, b) => (official.get(b) ?? "").localeCompare(official.get(a) ?? ""))
    .slice(0, 11);
  return ["all", ...top];
});

const visibleFiles = computed(() =>
  versionTab.value === "all"
    ? files.value
    : files.value.filter((file) => file.game_versions.includes(versionTab.value))
);

watch([active, files], () => {
  versionTab.value = "all";
});

/// 进入光影包详情或切换实例时，自动检测并展示缺失的光影加载器
watch([active, instanceId, () => props.kind], () => {
  void loadShaderLoaderHint();
});
const parentOptions = computed(() =>
  store.installed
    .filter((item) => !item.dependency)
    .map((item) => ({ value: item.id, label: item.id }))
);
const instanceOptions = computed(() => [
  // 允许只浏览搜索结果，不绑定任何实例
  { value: "", label: "不指定（仅浏览）" },
  ...store.installed
    .filter((item) => !item.dependency)
    .map((v) => ({ value: v.id, label: v.id })),
]);
const versionOptions = computed(() => [
  {
    value: "instance",
    label: context.value ? `跟随实例 · ${context.value.game_version}` : "跟随实例",
  },
  { value: "all", label: "全部版本" },
  ...versions.value.map((version) => ({ value: version, label: version })),
]);
const sortOptions = [
  { value: "2", label: "按热度" },
  { value: "3", label: "最近更新" },
  { value: "6", label: "总下载量" },
];
const typeOptions = computed(() => {
  if (singleSource.value === "curseforge") {
    return cfCategories.value.map((item) => ({
      value: String(item.id),
      label: zhCategory(item.name),
    }));
  }
  if (singleSource.value === "modrinth") {
    return mrCategories.value.map((name) => ({
      value: name,
      label: zhCategory(name),
    }));
  }
  if (singleSource.value === "bbsmc") {
    return bbsmcCategories.value.map((name) => ({
      value: name,
      label: name,
    }));
  }
  return [];
});
/// 不同来源分类体系不同：多选来源时不提供类型筛选；FTB / XyeBBS 暂不支持类型筛选
const typeDisabled = computed(
  () =>
    selectedSources.value.length !== 1 ||
    singleSource.value === "ftb" ||
    singleSource.value === "xyebbs" ||
    typeOptions.value.length === 0
);
const typeSelectOptions = computed(() => [
  {
    value: "",
    label: typeDisabled.value
      ? selectedSources.value.length !== 1
        ? "单选来源后可筛选"
        : singleSource.value === "ftb"
          ? "FTB 暂不支持类型筛选"
          : singleSource.value === "xyebbs"
            ? "XyeBBS 暂不支持类型筛选"
            : "该来源暂无可筛选类型"
      : "全部类型",
  },
  ...typeOptions.value,
]);
const queryGameVersion = computed(() => {
  if (versionMode.value === "all") return null;
  if (versionMode.value === "instance") return context.value?.game_version ?? null;
  return versionMode.value;
});
const loader = computed(() => {
  const value =
    context.value && context.value.loader !== "vanilla"
      ? context.value.loader
      : !instanceId.value && preset?.loader && preset.loader !== "vanilla"
        ? preset.loader
        : null;
  // 装不了的加载器（例如 Cleanroom）不拿来筛：源站没有对应的筛选项，带上会筛成 0 条
  return value && isSupportedLoader(value) ? value : null;
});
/// 加载器筛选只对 Mod 和整合包有意义；光影/资源包/数据包带上它会被筛成 0 条
const showLoaderFilter = computed(
  () => props.kind === "mods" || props.kind === "modpacks"
);
/// 只保留源站可筛选的加载器；Cleanroom / LiteLoader 等实例退回「全部」
const filterableLoader = computed(() => {
  const value = loader.value;
  return LOADER_CHOICES.some((option) => option.value && option.value === value)
    ? value ?? ""
    : "";
});
const searchLoader = computed(() =>
  showLoaderFilter.value ? loaderFilter.value || null : null
);
// 绑定实例或切换资源类型时，默认跟随实例加载器；用户手动选的加载器不会被覆盖
watch(
  [filterableLoader, () => props.kind],
  () => {
    loaderFilter.value = filterableLoader.value;
  },
  { immediate: true }
);

function pickLoader(value: string) {
  if (loaderFilter.value === value) return;
  loaderFilter.value = value;
  void search(true);
}

/// 实际发起请求的来源：过滤掉当前分类不支持或未配置凭证的 XyeBBS
const activeSources = computed<SourceKey[]>(() =>
  selectedSources.value.filter((key) => {
    if (!sourceOptions.value.some((option) => option.value === key)) return false;
    if (key === "xyebbs" && !xyebbsConfigured.value) return false;
    return true;
  })
);
const items = computed(() => {
  const list = activeSources.value.flatMap((key) => buckets.value[key].items);
  const sorted = [...list].sort((a, b) =>
    sortField.value === "3"
      ? b.updated.localeCompare(a.updated)
      : b.download_count - a.download_count
  );
  return sorted;
});
const total = computed(() =>
  activeSources.value.reduce((sum, key) => sum + buckets.value[key].total, 0)
);
const totalPages = computed(() => {
  const max = Math.max(
    0,
    ...activeSources.value.map((key) => buckets.value[key].total)
  );
  return Math.max(1, Math.ceil(max / PAGE_SIZE));
});
/// 下滑到结果列表区域后，浮出几乎透明的页码条，悬停变清晰
const showFloatingPager = computed(
  () =>
    !active.value &&
    items.value.length > 0 &&
    totalPages.value > 1 &&
    scrolledDown.value
);

function handleMainScroll() {
  scrolledDown.value = (scrollContainer?.scrollTop ?? 0) > 240;
}

onMounted(() => {
  viewUnmounted = false;
  scrollContainer = document.querySelector<HTMLElement>(".main");
  scrollContainer?.addEventListener("scroll", handleMainScroll, { passive: true });
  window.addEventListener("keydown", handleLightboxKey);
  void onTranslateProgress(handleTranslateProgress).then((unlisten) => {
    if (viewUnmounted) unlisten();
    else unlistenTranslateProgress = unlisten;
  });
});

onBeforeUnmount(() => {
  viewUnmounted = true;
  scrollContainer?.removeEventListener("scroll", handleMainScroll);
  scrollContainer = null;
  window.removeEventListener("keydown", handleLightboxKey);
  unlistenTranslateProgress?.();
  unlistenTranslateProgress = null;
});

onMounted(async () => {
  void refreshFavorites();
  selectedSources.value = loadSavedSources(props.kind);
  // 从收藏/详情带进来的项目如果来自其他来源，自动把它勾选上
  if (preset?.project) {
    const sourceKey = preset.project.source as SourceKey;
    if (
      sourceOptions.value.some((option) => option.value === sourceKey) &&
      !selectedSources.value.includes(sourceKey)
    ) {
      selectedSources.value = [...selectedSources.value, sourceKey];
    }
  }
  const fromPreset =
    preset?.instanceId &&
    store.installed.some((v) => v.id === preset.instanceId)
      ? preset.instanceId
      : "";
  // 默认不绑定实例（仅浏览），仅当从实例页带 preset 进入时才预选
  instanceId.value = props.kind === "modpacks" ? "" : fromPreset;
  if (instanceId.value) {
    versionMode.value = "instance";
  } else if (preset?.gameVersion) {
    versionMode.value = preset.gameVersion;
  } else {
    versionMode.value = "all";
  }
  if (preset?.query) query.value = preset.query;
  loadVersions();
  void loadCategories();
  if (preset?.project) {
    // 从收藏 / 外部入口进来：直接展开详情，不等待「加载全部资源」的列表搜索；
    // 列表在后台加载，关闭详情后即可看到。
    void loadContext();
    openProject(preset.project);
    void search(true);
    if (!store.versions.length) void refreshVersions();
  } else {
    await loadContext();
    await search(true);
    // 版本 tab 需要与官方版本表求交集，确保 manifest 已加载
    if (!store.versions.length) void refreshVersions();
    if (preset?.projectId) {
      const hit =
        items.value.find((project) => project.id === preset.projectId) ??
        items.value[0];
      if (hit) openProject(hit);
    }
  }
  store.communityContext = null;
});

watch(instanceId, async () => {
  versionMode.value = instanceId.value ? "instance" : "all";
  active.value = null;
  resetDetail();
  await loadContext();
  await search(true);
});

watch(
  () => props.kind,
  async () => {
    active.value = null;
    resetDetail();
    category.value = "";
    currentPage.value = 1;
    selectedSources.value = loadSavedSources(props.kind);
    void loadCategories();
    await search(true);
  }
);

watch(category, () => {
  if (typeDisabled.value) return;
  void search(true);
});

async function loadVersions() {
  try {
    versions.value = await api.cfGameVersions();
  } catch {
    versions.value = [];
  }
}

/// 类型下拉数据：只有单选来源时才加载该来源的分类标签
async function loadCategories() {
  cfCategories.value = [];
  mrCategories.value = [];
  bbsmcCategories.value = [];
  const only = singleSource.value;
  if (!only || only === "ftb" || only === "xyebbs") return;
  const tasks: Promise<void>[] = [];
  if (only === "curseforge") {
    const classId = CLASS_IDS[props.kind] ?? 6;
    tasks.push(
      api
        .cfCategories(classId)
        .then((list) => {
          cfCategories.value = list;
        })
        .catch(() => {
          cfCategories.value = [];
        })
    );
  } else if (only === "modrinth") {
    tasks.push(
      api
        .modrinthCategories(props.kind)
        .then((list) => {
          mrCategories.value = list;
        })
        .catch(() => {
          mrCategories.value = [];
        })
    );
  } else if (only === "bbsmc") {
    tasks.push(
      api
        .bbsmcCategories(props.kind)
        .then((list) => {
          bbsmcCategories.value = list;
        })
        .catch(() => {
          bbsmcCategories.value = [];
        })
    );
  }
  await Promise.allSettled(tasks);
}

async function loadContext() {
  context.value = null;
  if (!instanceId.value) {
    if (showLoaderFilter.value) loaderFilter.value = filterableLoader.value;
    return;
  }
  try {
    context.value = await api.instanceContext(instanceId.value);
  } catch {
    context.value = null;
  }
  // 绑定实例变化后，在发起搜索前先把加载器筛选对齐到实例加载器
  if (showLoaderFilter.value) loaderFilter.value = filterableLoader.value;
}

async function search(reset = true) {
  const token = ++searchToken;
  const page = reset ? 1 : currentPage.value;
  const offset = (page - 1) * PAGE_SIZE;
  const targets = activeSources.value;
  const forceFtb = forceFtbRefresh;
  forceFtbRefresh = false;
  if (reset) {
    currentPage.value = 1;
    buckets.value = emptyBuckets();
  } else if (targets.length) {
    // 翻页时先清空目标桶：请求失败不会继续展示上一页的旧结果
    const next = { ...buckets.value };
    for (const key of targets) {
      next[key] = { ...next[key], items: [], next: offset };
    }
    buckets.value = next;
  }
  error.value = "";
  if (!targets.length) {
    loading.value = false;
    return;
  }
  loading.value = true;
  const results = await Promise.allSettled(
    targets.map((key) => fetchBucket(key, offset, token, forceFtb && key === "ftb"))
  );
  if (token !== searchToken) return;
  const failed = results.find((result) => result.status === "rejected");
  if (failed && failed.status === "rejected") {
    error.value = String(failed.reason);
  }
  loading.value = false;
}

function retrySearch() {
  if (currentPage.value > 1) void search(false);
  else void search(true);
}

/// 项目中文简介（在线接口只提供简介翻译）
const zhNames = ref<Record<string, { summary: string }>>({});

/// MC 百科中文名：key 为 `source-id`
const mcNames = ref<Record<string, { name: string; url: string }>>({});

function displayName(project: CfProject) {
  return mcNames.value[`${project.source}-${project.id}`]?.name || project.name;
}

function displaySummary(project: CfProject) {
  return zhNames.value[`${project.source}-${project.id}`]?.summary || project.summary;
}

/// 没缓存过的项目去 MC 百科查中文名（后端有节流与 30 天缓存）
async function loadChineseNames(list: CfProject[]) {
  if (!list.length) return;
  const queries: { key: string; title: string; slug: string }[] = [];
  const queued = new Set<string>();
  for (const project of list) {
    const key = `${project.source}-${project.id}`;
    if (mcNames.value[key] || queued.has(key)) continue;
    // BBSMC / XyeBBS 本身就是中文站，不再走 MC 百科查询
    if (project.source === "bbsmc" || project.source === "xyebbs") continue;
    // 源站本身就写中文的不用查
    if (/[\u4e00-\u9fff]/.test(project.name)) continue;
    queued.add(key);
    queries.push({ key, title: project.name, slug: project.slug || "" });
  }
  if (!queries.length) return;
  try {
    const map = await api.mcmodNames(queries);
    if (Object.keys(map).length) {
      mcNames.value = { ...mcNames.value, ...map };
    }
  } catch {
    // 查询失败保持英文名
  }
}

async function fetchBucket(key: SourceKey, offset: number, token: number, force = false) {
  const version = queryGameVersion.value;
  const selected = category.value;
  const only = singleSource.value;
  const cfCategory =
    only === "curseforge" && selected ? Number(selected) : null;
  const mrCategory =
    only === "modrinth" && selected ? selected : null;
  const bbsmcCategory =
    only === "bbsmc" && selected ? selected : null;
  let result: CfSearchResult;
  if (key === "curseforge") {
    result = await api.cfSearch(
      CLASS_IDS[props.kind] ?? 6,
      query.value,
      version,
      searchLoader.value,
      offset,
      Number(sortField.value),
      cfCategory
    );
  } else if (key === "modrinth") {
    result = await api.modrinthSearch(
      props.kind,
      query.value,
      version,
      searchLoader.value,
      offset,
      Number(sortField.value),
      mrCategory
    );
  } else if (key === "bbsmc") {
    result = await api.bbsmcSearch(
      props.kind,
      query.value,
      version,
      searchLoader.value,
      offset,
      Number(sortField.value),
      bbsmcCategory
    );
  } else if (key === "xyebbs") {
    result = await api.xyebbsSearch(
      props.kind,
      query.value,
      version,
      searchLoader.value,
      offset,
      Number(sortField.value),
      null
    );
  } else {
    result = await api.ftbSearch(
      query.value,
      version,
      searchLoader.value,
      offset,
      Number(sortField.value),
      force
    );
  }
  if (token !== searchToken) return;
  buckets.value = {
    ...buckets.value,
    [key]: {
      items: result.items,
      total: result.total,
      next: offset + PAGE_SIZE,
      done: offset + result.items.length >= result.total,
    },
  };
  void loadTranslations(result.items);
  void loadChineseNames(result.items);
}

async function loadTranslations(list: CfProject[]) {
  if (!list.length) return;
  // 同一来源一次请求，两个来源分别取
  for (const source of ["curseforge", "modrinth"] as const) {
    const ids = list.filter((item) => item.source === source).map((item) => item.id);
    if (!ids.length) continue;
    try {
      const map = await api.projectTranslations(source, ids);
      const next = { ...zhNames.value };
      for (const [id, value] of Object.entries(map)) {
        if (value.summary) next[`${source}-${id}`] = value;
      }
      zhNames.value = next;
    } catch {
      // 翻译失败保持英文原名
    }
  }
}

function resetSearch() {
  query.value = "";
  // 来源选择由用户手动勾选并自动保存，重置条件时不覆盖
  versionMode.value = instanceId.value ? "instance" : "all";
  sortField.value = "2";
  category.value = "";
  loaderFilter.value = filterableLoader.value;
  void loadCategories();
  void search(true);
}

/// 翻页：取新一页替换旧结果，并滚回结果列表顶部，避免停在半截内容上
async function goToPage(page: number) {
  if (loading.value) return;
  const next = Math.min(Math.max(1, Math.floor(page)), totalPages.value);
  if (next === currentPage.value) return;
  currentPage.value = next;
  await search(false);
  resultsAnchor.value?.scrollIntoView({ behavior: "smooth", block: "start" });
}

function openProject(project: CfProject) {
  if (active.value && active.value.id !== project.id) {
    projectStack.value.push(active.value);
  }
  active.value = project;
  files.value = [];
  filesError.value = "";
  depFile.value = null;
  resetDetail();
  void loadTranslations([project]);
  void loadChineseNames([project]);
  void loadDetail(project);
  loadFiles(project);
}

/// 切换收藏；列表行里的点击要阻止冒泡，避免顺带打开详情
async function toggleFav(project: CfProject) {
  await toggleFavorite(props.kind, project);
}

/// 返回上一级项目（从前置跳进来时），没有历史就回到搜索结果。
function goBack() {
  const previous = projectStack.value.pop();
  if (!previous) {
    active.value = null;
    resetDetail();
    return;
  }
  active.value = previous;
  files.value = [];
  filesError.value = "";
  depFile.value = null;
  resetDetail();
  void loadDetail(previous);
  void loadFiles(previous);
}

/// 展开某个文件的前置列表；再次点击收起。
async function toggleDeps(file: CfFileView) {
  if (depFile.value?.id === file.id) {
    depFile.value = null;
    return;
  }
  depFile.value = file;
  depProjects.value = [];
  depError.value = "";
  if (!file.dependencies.length) return;
  depLoading.value = true;
  try {
    depProjects.value = await api.contentProjects(
      active.value?.source ?? "modrinth",
      file.dependencies
    );
  } catch (err) {
    depError.value = String(err);
  } finally {
    depLoading.value = false;
  }
}

let filesToken = 0;

async function loadFiles(project: CfProject) {
  const token = ++filesToken;
  filesLoading.value = true;
  filesError.value = "";
  depFile.value = null;
  try {
    const loaderParam = props.kind === "mods" ? searchLoader.value : null;
    const list =
      project.source === "modrinth"
        ? await api.modrinthFiles(project.id, queryGameVersion.value, loaderParam)
        : project.source === "bbsmc"
          ? await api.bbsmcFiles(project.id, queryGameVersion.value, loaderParam)
          : project.source === "xyebbs"
            ? await api.xyebbsFiles(project.id, queryGameVersion.value, loaderParam)
            : project.source === "ftb"
              ? await api.ftbFiles(project.id, queryGameVersion.value, searchLoader.value)
              : await api.cfFiles(project.id, queryGameVersion.value, loaderParam);
    // 快速切换项目时旧请求晚返回，不能覆盖当前项目的版本列表
    if (token !== filesToken || active.value?.id !== project.id || active.value?.source !== project.source) {
      return;
    }
    files.value = list;
  } catch (err) {
    if (token !== filesToken || active.value?.id !== project.id || active.value?.source !== project.source) {
      return;
    }
    filesError.value = String(err);
  } finally {
    if (token === filesToken) filesLoading.value = false;
  }
}

/// 网盘域名判断：BBSMC / XyeBBS 的整合包很多只提供网盘链接，不能当直链下载
function isNetdiskUrl(url?: string | null) {
  if (!url) return false;
  const lower = url.toLowerCase();
  return [
    "pan.quark.cn",
    "pan.baidu.com",
    "yun.baidu.com",
    "123pan.com",
    "lanzou",
    "pan.xunlei.com",
    "cloud.189.cn",
  ].some((host) => lower.includes(host));
}

function isNetdiskFile(file: CfFileView) {
  return file.disk_only || isNetdiskUrl(file.disk_url) || isNetdiskUrl(file.download_url);
}

/// 是否可以直接交给启动器下载 / 安装：网盘与纯外链版本只做跳转
function canDownloadFile(file: CfFileView) {
  if (isNetdiskFile(file)) return false;
  if (file.links.length > 0 && !file.needs_link) return false;
  return !!file.download_url || file.needs_link;
}

function diskLabel(platform?: string | null) {
  switch ((platform || "").toLowerCase()) {
    case "quark":
      return "夸克网盘";
    case "baidu":
    case "baidu_pan":
      return "百度网盘";
    case "pan123":
      return "123 云盘";
    case "lanzou":
    case "lan_zou":
      return "蓝奏云";
    case "xunlei":
    case "xun_lei":
      return "迅雷网盘";
    case "tianyi":
      return "天翼云盘";
    case "curseforge":
    case "cf":
      return "CurseForge";
    case "modrinth":
    case "mr":
      return "Modrinth";
    case "github":
      return "GitHub";
    case "direct":
      return "直接下载";
    default:
      return "外部链接";
  }
}

function hasQrDisplay(display?: string | null) {
  return (display || "").toLowerCase().includes("qr");
}

/* ---------- 外部链接二维码（XyeBBS URL_QR_CODE / QR_CODE、BBSMC qrcode） ---------- */
const qrOpen = ref(false);
const qrBusy = ref(false);
const qrUrl = ref("");
const qrTitle = ref("");
const qrDataUrl = ref("");
/// 二维码请求序号：快速切换链接时只接受最后一次结果
let qrToken = 0;

/* ---------- XyeBBS 凭证小弹窗（不跳设置页） ---------- */
const credOpen = ref(false);
const credBusy = ref(false);
const credKey = ref("");
const credSecret = ref("");
const credError = ref("");
const credOk = ref("");

function openCredDialog() {
  credKey.value = store.config?.xyebbs_api_key ?? "";
  credSecret.value = store.config?.xyebbs_api_secret ?? "";
  credError.value = "";
  credOk.value = "";
  credOpen.value = true;
}

async function saveCredential(close = true): Promise<boolean> {
  const key = credKey.value.trim();
  const secret = credSecret.value.trim();
  if (!key || !secret) {
    credError.value = "请同时填写 Api-Key 与 Api-Secret";
    credOk.value = "";
    return false;
  }
  credBusy.value = true;
  credError.value = "";
  credOk.value = "";
  try {
    const saved = await saveConfig(
      { xyebbs_api_key: key, xyebbs_api_secret: secret },
      false
    );
    if (!saved) {
      credError.value = "保存失败，请稍后重试";
      return false;
    }
    credKey.value = key;
    credSecret.value = secret;
    credOk.value = "凭证已保存";
    if (close) {
      credOpen.value = false;
      notify("XyeBBS 凭证已保存");
    }
    if (selectedSources.value.includes("xyebbs")) void search(true);
    return true;
  } finally {
    credBusy.value = false;
  }
}

async function testCredential() {
  const saved = await saveCredential(false);
  if (!saved) return;
  credBusy.value = true;
  try {
    await api.xyebbsTestCredential();
    credOk.value = "凭证有效，可以站内搜索与获取下载地址";
    credError.value = "";
  } catch (err) {
    credError.value = String(err);
    credOk.value = "";
  } finally {
    credBusy.value = false;
  }
}

async function clearCredential() {
  credBusy.value = true;
  try {
    const saved = await saveConfig({ xyebbs_api_key: "", xyebbs_api_secret: "" }, false);
    if (!saved) {
      credError.value = "清除凭证失败，请稍后重试";
      return;
    }
    credKey.value = "";
    credSecret.value = "";
    credError.value = "";
    credOk.value = "已清除凭证";
    if (selectedSources.value.includes("xyebbs")) void search(true);
    notify("已清除 XyeBBS 凭证");
  } finally {
    credBusy.value = false;
  }
}

async function openQrCode(url: string, title: string) {
  const value = url.trim();
  if (!isHttpUrl(value)) {
    notify("该链接不是有效的 http(s) 地址", "err");
    return;
  }
  const token = ++qrToken;
  qrUrl.value = value;
  qrTitle.value = title;
  qrDataUrl.value = "";
  qrOpen.value = true;
  qrBusy.value = true;
  try {
    // qrcode 只在打开二维码弹窗时按需加载，不进入首屏包
    const QRCode = (await import("qrcode")).default;
    const dataUrl = await QRCode.toDataURL(value, {
      width: 220,
      margin: 1,
      color: { dark: "#2b2118", light: "#fffaf0" },
    });
    if (token !== qrToken) return;
    qrDataUrl.value = dataUrl;
  } catch (err) {
    if (token !== qrToken) return;
    notify(`生成二维码失败：${String(err)}`, "err");
    qrOpen.value = false;
  } finally {
    if (token === qrToken) qrBusy.value = false;
  }
}

/// 直链直接返回；XyeBBS 站内文件在用户点击下载时才申请临时地址
async function resolveFileUrl(
  project: CfProject,
  file: CfFileView
): Promise<string | null> {
  if (file.download_url && !file.disk_only) return file.download_url;
  if (project.source === "xyebbs" && file.needs_link) {
    try {
      return await api.xyebbsFileLink(project.id, file.id);
    } catch (err) {
      notify(`获取 XyeBBS 下载地址失败：${String(err)}`, "err");
      return null;
    }
  }
  return null;
}

/* ---------- 统一的资源下载 / 安装弹窗 ---------- */
interface FileActionTarget {
  project: CfProject;
  file: CfFileView;
}

const fileAction = ref<FileActionTarget | null>(null);
const fileActionMode = ref<"instance" | "download">("download");
const fileActionInstance = ref("");
const fileActionDir = ref("");
const fileActionBusy = ref(false);
const fileActionError = ref("");
/// 解析外链后可能得到与当前分类不同的类型（例如 Mod 分类里解析出资源包）
const fileActionKindOverride = ref("");

function currentFileActionKind() {
  return fileActionKindOverride.value || props.kind;
}

const fileActionInstanceOptions = computed(() =>
  store.installed
    .filter((item) => !item.dependency)
    .map((item) => ({ value: item.id, label: item.id }))
);

const fileActionKindLabel = computed(() => {
  if (!fileAction.value) return "";
  const kind = currentFileActionKind();
  if (kind === "languages") return "汉化包";
  return CLASS_LABELS[kind] ?? "";
});

/// 安装到实例时说明会放进哪个目录；汉化包额外提示安装方式不固定
const fileActionTargetHint = computed(() => {
  if (!fileAction.value) return "";
  const kind = currentFileActionKind();
  if (kind === "worlds") return "将解压到所选实例的 saves 存档目录。";
  if (kind === "languages") {
    return "汉化包会作为资源包放入所选实例的 resourcepacks 目录；如果这个汉化包的安装方式不同，建议选择「仅下载文件」后按说明自行放置。";
  }
  const folder =
    kind === "mods"
      ? "mods"
      : kind === "shaders"
        ? "shaderpacks"
        : kind === "datapacks"
          ? "datapacks"
          : "resourcepacks";
  return `将放入所选实例的 ${folder} 目录。`;
});

function openFileAction(project: CfProject, file: CfFileView, kindOverride = "") {
  fileActionKindOverride.value = kindOverride;
  fileAction.value = { project, file };
  const preferred =
    instanceId.value ||
    store.installed.find((item) => !item.dependency)?.id ||
    "";
  fileActionInstance.value = preferred;
  // 没有实例时默认仅下载，避免强迫用户先建实例
  fileActionMode.value = preferred ? "instance" : "download";
  fileActionDir.value = store.config?.link_download_dir ?? "";
  fileActionError.value = "";
  fileActionBusy.value = false;
}

function closeFileAction() {
  if (fileActionBusy.value) return;
  fileAction.value = null;
  fileActionKindOverride.value = "";
}

async function chooseFileActionDir() {
  const picked = await openDialog({
    directory: true,
    multiple: false,
    title: "选择下载保存目录",
  });
  if (typeof picked === "string") fileActionDir.value = picked;
}

async function runFileAction() {
  const target = fileAction.value;
  if (!target || fileActionBusy.value) return;
  if (fileActionMode.value === "instance" && !fileActionInstance.value) {
    fileActionError.value = "请选择要安装到的实例，或改为「仅下载文件」";
    return;
  }
  fileActionBusy.value = true;
  fileActionError.value = "";
  try {
    const url = await resolveFileUrl(target.project, target.file);
    if (!url) {
      fileActionError.value = "没有可用的下载地址";
      return;
    }
    const title = `${target.project.name} ${target.file.name}`;
    if (fileActionMode.value === "download") {
      // 仅下载：走通用链接下载队列，保存到指定目录或启动器默认下载目录
      void downloadLink(
        url,
        target.file.file_name,
        fileActionDir.value.trim() || undefined,
        null
      );
      notify(`已开始下载 ${target.file.file_name}`);
      fileAction.value = null;
      return;
    }
    const kind = currentFileActionKind();
    if (kind === "worlds") {
      installWorld(fileActionInstance.value, url, target.file.file_name, title);
    } else {
      installCfFile(
        fileActionInstance.value,
        preset?.installKind ?? (kind === "languages" ? "resourcepacks" : kind),
        url,
        target.file.file_name,
        title
      );
    }
    fileAction.value = null;
    fileActionKindOverride.value = "";
  } finally {
    fileActionBusy.value = false;
  }
}

/* ---------- 国内资源外链下载弹窗（网盘 / 外部平台链接） ---------- */
const externalDialog = ref<FileActionTarget | null>(null);
const externalFileId = ref("");
const externalResolving = ref("");
const externalError = ref("");

const externalKindLabel = computed(() => {
  if (props.kind === "languages") return "汉化包";
  return CLASS_LABELS[props.kind] ?? "";
});

/// 该项目所有提供外部链接的版本，供弹窗里的版本下拉切换
const externalVersions = computed<CfFileView[]>(() => {
  const list = files.value.filter((file) => isNetdiskFile(file) || file.links.length > 0);
  const current = externalDialog.value?.file;
  if (current && !list.some((file) => file.id === current.id)) {
    return [current, ...list];
  }
  return list;
});

const externalFile = computed<CfFileView | null>(() => {
  const current = externalDialog.value?.file ?? null;
  if (!current) return null;
  return externalVersions.value.find((file) => file.id === externalFileId.value) ?? current;
});

const externalVersionOptions = computed(() =>
  externalVersions.value.map((file) => ({
    value: file.id,
    label: [file.name, releaseTag(file.release_type), shortVersions(file.game_versions) || "全部版本"]
      .filter(Boolean)
      .join(" · "),
  }))
);

/// 当前版本的平台链接：XyeBBS 用 links；BBSMC 用 disk_url 合成一条
const externalLinks = computed<ExternalLink[]>(() => {
  const file = externalFile.value;
  if (!file) return [];
  if (file.links.length) return file.links.filter((link) => isHttpUrl(link.url));
  if (isNetdiskFile(file)) {
    const url = file.disk_url || file.download_url || "";
    if (!isHttpUrl(url)) return [];
    return [
      {
        platform: file.disk_platform || "other",
        url,
        info: "",
        display: file.disk_display || "",
      },
    ];
  }
  return [];
});

const externalHint = computed(() => {
  if (props.kind === "modpacks") return "在浏览器中下载后，可在「实例」中导入整合包。";
  if (props.kind === "worlds") return "在浏览器中下载后，可解压到实例的 saves 目录或导入存档。";
  if (props.kind === "languages") {
    return "在浏览器中下载后，请按汉化包说明安装（资源包格式可放到 resourcepacks）。";
  }
  return "在浏览器中下载后，可在实例页手动导入或安装到实例。";
});

function openExternalDialog(project: CfProject, file: CfFileView) {
  externalDialog.value = { project, file };
  externalFileId.value = file.id;
  externalError.value = "";
  externalResolving.value = "";
}

function closeExternalDialog() {
  externalDialog.value = null;
  externalError.value = "";
  externalResolving.value = "";
}

/// 只有 Modrinth / CurseForge 链接可以直接解析成具体文件
function canResolveLink(link: ExternalLink) {
  const platform = link.platform.toUpperCase();
  if (["MR", "CF", "MODRINTH", "CURSEFORGE"].includes(platform)) return true;
  return /modrinth\.com|curseforge\.com/i.test(link.url);
}

/// 解析 Modrinth / CurseForge 外链：后端按当前实例选出适配文件，再走直链下载/导入弹窗
async function resolveExternalLink(link: ExternalLink) {
  const dialog = externalDialog.value;
  if (!dialog || externalResolving.value) return;
  externalResolving.value = link.url;
  externalError.value = "";
  try {
    const meta = await api.linkProbe(link.url, instanceId.value || null, true);
    const isModrinth = /modrinth\.com/i.test(link.url);
    const source = isModrinth ? "modrinth" : /curseforge\.com/i.test(link.url) ? "curseforge" : dialog.project.source;
    const resolvedProject: CfProject = {
      ...dialog.project,
      source,
      id: link.url,
      slug: dialog.project.slug || "",
      website_url: link.url,
      name: dialog.project.name,
    };
    const resolvedFile: CfFileView = {
      id: `resolved-${link.url}`,
      name: meta.label || "解析结果",
      file_name: meta.file_name || `${dialog.project.name}.jar`,
      file_date: "",
      size: meta.size,
      download_url: meta.url,
      game_versions: [],
      release_type: 1,
      is_server_pack: false,
      server_pack_file_id: null,
      dependencies: [],
      disk_only: false,
      disk_platform: null,
      disk_url: null,
      disk_display: null,
      needs_link: false,
      links: [],
    };
    const resolvedKind =
      meta.kind === "mods"
        ? "mods"
        : meta.kind === "resourcepacks"
          ? "resourcepacks"
          : meta.kind === "shaderpacks"
            ? "shaders"
            : meta.kind === "datapacks"
              ? "datapacks"
              : "";
    closeExternalDialog();
    if (meta.kind === "archive" || meta.kind === "modpacks") {
      installPack(resolvedProject, resolvedFile);
    } else {
      openFileAction(resolvedProject, resolvedFile, resolvedKind);
    }
  } catch (err) {
    externalError.value = `解析失败：${String(err)}`;
  } finally {
    externalResolving.value = "";
  }
}

/// 进入光影包详情时自动检测实例的光影加载器，缺了就给出推荐项
async function loadShaderLoaderHint() {
  shaderLoaderHint.value = null;
  const target = instanceId.value;
  if (props.kind !== "shaders" || !target) return;
  try {
    const support = await api.shaderSupport(target);
    if (support.provider) return;
    if (support.recommend) {
      shaderLoaderHint.value = {
        name: support.recommend_label ?? support.recommend,
        summary: "装好这个光影加载器，光影包才能在当前实例生效",
        project: null,
        vanilla: null,
      };
      try {
        const list = await api.contentProjects("modrinth", [support.recommend]);
        const project =
          list.find((item) => item.id === support.recommend) ?? list[0] ?? null;
        if (project) {
          shaderLoaderHint.value = {
            name: project.name,
            summary: project.summary,
            project,
            vanilla: null,
          };
          void loadTranslations([project]);
          void loadChineseNames([project]);
        }
      } catch {
        // 取不到项目详情就保留占位推荐
      }
      return;
    }
    shaderLoaderHint.value = {
      name: "Fabric",
      summary: "原版实例需要先装 Fabric，再装 Iris 才能加载光影",
      project: null,
      vanilla: { loader: "fabric", gameVersion: support.game_version },
    };
  } catch {
    shaderLoaderHint.value = null;
  }
}

/// 点击推荐项：直接装光影加载器；原版实例只是提示，不跳转
async function installHintLoader() {
  const hint = shaderLoaderHint.value;
  const target = instanceId.value;
  if (!hint || !target || hint.vanilla) return;
  const installed = await installShaderLoader(target);
  if (installed) shaderLoaderHint.value = null;
}

function releaseTag(type: number) {
  if (type === 1) return "正式版";
  if (type === 2) return "测试版";
  if (type === 3) return "Alpha";
  return "";
}

function sourceLabel(value: string) {
  if (value === "modrinth") return "Modrinth";
  if (value === "ftb") return "FTB";
  if (value === "bbsmc") return "BBSMC";
  if (value === "xyebbs") return "XyeBBS";
  return "CurseForge";
}

function compactNumber(value: number) {
  if (value >= 100_000_000) return `${(value / 100_000_000).toFixed(1)} 亿`;
  if (value >= 10_000) return `${(value / 10_000).toFixed(1)} 万`;
  return String(value);
}

function updatedLabel(iso: string) {
  if (!iso) return "";
  const time = new Date(iso).getTime();
  if (Number.isNaN(time)) return "";
  const diff = Date.now() - time;
  const hour = 3_600_000;
  const day = 24 * hour;
  if (diff < hour) return "刚刚更新";
  if (diff < day) return `${Math.floor(diff / hour)} 小时前`;
  if (diff < 30 * day) return `${Math.floor(diff / day)} 天前`;
  return formatDate(iso);
}

function shortVersions(list: string[]) {
  return list.slice(0, 2).join(" / ");
}

function refresh() {
  notify("正在刷新社区资源");
  forceFtbRefresh = true;
  loadVersions();
  void search(true);
}

async function openPreview(path: string, fromTemp: boolean) {
  inspecting.value = true;
  try {
    const preview = await api.modpackInspect(path);
    pendingFtb.value = null;
    packPath.value = path;
    packPreview.value = preview;
    importForm.name = preview.name;
    importForm.id = preview.suggested_id;
    importForm.loaderVersion = preview.loader_version ?? "";
    const installedIds = store.installed.map((item) => item.id);
    importForm.parentVersion =
      preview.detected_parent && installedIds.includes(preview.detected_parent)
        ? preview.detected_parent
        : installedIds[0] ?? "";
    importForm.optional = false;
    importForm.server = false;
    importForm.chineseId = false;
    showImport.value = true;
  } catch (err) {
    notify(`读取整合包失败：${String(err)}`, "err");
    if (fromTemp) api.modpackTempRemove(path).catch(() => {});
  } finally {
    inspecting.value = false;
  }
}

async function pickPack() {
  const selection = await openDialog({
    multiple: false,
    directory: false,
    title: "选择整合包压缩包",
    filters: [{ name: "整合包", extensions: ["zip", "mrpack"] }],
  });
  const path = Array.isArray(selection) ? selection[0] : selection;
  if (!path) return;
  await openPreview(path, false);
}

/// 表单前置模式：还没下载的整合包（清单未知，确认后才开始下载）
interface PendingPack {
  url: string;
  fileName: string;
  title: string;
  name: string;
  suggestedId: string;
  sourceLabel: string;
  /// 资源页项目图标，导入后作为实例图标
  iconUrl: string;
}

const pendingPack = ref<PendingPack | null>(null);

// 表单关闭时清掉未下载的挂起状态，避免残留影响下一次打开
watch(showImport, (open) => {
  if (!open) {
    pendingPack.value = null;
    pendingFtb.value = null;
    packPreview.value = null;
  }
});

/// 后台导入任务：表单确认后立即关闭，下载、解析、安装全部在后台执行，
/// 进度走下载中心，取消也在下载中心操作
interface PackImportJob {
  path: string | null;
  pending: PendingPack | null;
  options: {
    instance_name: string | null;
    instance_id: string | null;
    loader_version: string | null;
    parent_version: string | null;
    install_optional: boolean;
    server: boolean;
    chinese_id: boolean;
    icon_url: string | null;
  };
}

async function runPackImport(job: PackImportJob) {
  let path = job.path;
  const fromTemp = job.pending != null;
  if (!path && job.pending) {
    path = await downloadModpack(job.pending.url, job.pending.fileName, job.pending.title);
    if (!path) return;
  }
  let preview: PackPreview;
  try {
    preview = await api.modpackInspect(path!);
  } catch (err) {
    notify(`读取整合包失败：${String(err)}`, "err");
    if (fromTemp) api.modpackTempRemove(path!).catch(() => {});
    return;
  }
  // 用户留空的字段用清单解析值补齐
  const options = { ...job.options };
  if (!options.loader_version) options.loader_version = preview.loader_version ?? null;
  if (preview.format === "generic") {
    const installedIds = store.installed.map((item) => item.id);
    const current = options.parent_version;
    options.parent_version =
      current && installedIds.includes(current)
        ? current
        : preview.detected_parent && installedIds.includes(preview.detected_parent)
          ? preview.detected_parent
          : installedIds[0] ?? null;
    if (!options.parent_version) {
      notify("该压缩包需要父版本，请先安装一个基础版本再导入", "err");
      if (fromTemp) api.modpackTempRemove(path!).catch(() => {});
      return;
    }
  }
  const result = await importModpack(path!, options, preview.name);
  if (result) {
    if (fromTemp) api.modpackTempRemove(path!).catch(() => {});
    notify(
      options.server
        ? `${preview.name} 服务端已就绪，可在联机页一键开服`
        : `${preview.name} 导入完成，已加入版本列表`
    );
  }
}

async function installPack(project: CfProject, file: CfFileView) {
  if (inspecting.value) return;
  const url = await resolveFileUrl(project, file);
  if (!url) return;
  const slug =
    project.slug ||
    project.name
      .toLowerCase()
      .replace(/[^a-z0-9\u4e00-\u9fa5]+/g, "-")
      .replace(/^-+|-+$/g, "") ||
    project.name;
  pendingPack.value = {
    url,
    fileName: file.file_name,
    title: `${project.name} ${file.name}`,
    name: project.name,
    suggestedId: slug,
    sourceLabel:
      project.source === "curseforge"
        ? "CurseForge 整合包"
        : project.source === "bbsmc"
          ? "BBSMC 整合包"
          : project.source === "xyebbs"
            ? "XyeBBS 整合包"
            : "Modrinth 整合包",
    iconUrl: project.logo_url || "",
  };
  importForm.name = project.name;
  importForm.id = slug;
  importForm.loaderVersion = "";
  importForm.parentVersion = "";
  importForm.optional = false;
  importForm.server = false;
  importForm.chineseId = false;
  showImport.value = true;
}

/// FTB 整合包：打开导入表单前先向接口确认版本信息，确认后走专用导入任务
async function installFtbPack(project: CfProject, file: CfFileView) {
  if (inspecting.value) return;
  inspecting.value = true;
  try {
    const preview = await api.ftbInspect(project.id, file.id);
    pendingPack.value = null;
    pendingFtb.value = {
      packId: project.id,
      versionId: file.id,
      name: project.name,
      version: file.name,
      logoUrl: project.logo_url || "",
    };
    packPath.value = "";
    packPreview.value = preview;
    importForm.name = preview.name;
    importForm.id = preview.suggested_id;
    importForm.loaderVersion = preview.loader_version ?? "";
    importForm.parentVersion = "";
    importForm.optional = false;
    importForm.server = false;
    importForm.chineseId = false;
    showImport.value = true;
  } catch (err) {
    notify(`读取 FTB 整合包失败：${String(err)}`, "err");
  } finally {
    inspecting.value = false;
  }
}

/// 从源站文件元数据提取游戏版本与加载器，作为服务端包导入的提示
function packHints(file: CfFileView) {
  const mc = file.game_versions.find((value) => /^\d+\.\d+(\.\d+)?$/.test(value)) ?? "";
  const lower = file.game_versions.map((value) => value.toLowerCase());
  const loader = lower.includes("neoforge")
    ? "neoforge"
    : lower.includes("forge")
      ? "forge"
      : lower.includes("fabric")
        ? "fabric"
        : "";
  return { mc, loader };
}

/// 下载服务端包并导入到服务端目录，成功后联机页可直接开服
async function importServerArchive(
  url: string,
  fileName: string,
  title: string,
  slug: string,
  gameVersion = "",
  loader = ""
) {
  const path = await downloadModpack(url, fileName, title);
  if (!path) return;
  // 解压可能耗时，占用安装标记避免并发任务冲突
  store.installingId = `服务端 · ${title}`;
  notify(`正在解压 ${title}…`);
  try {
    const pack = await api.serverPackImport(
      path,
      title,
      slug,
      gameVersion || null,
      loader || null
    );
    notify(
      pack.needs_install
        ? `${pack.name} 已导入；首次开服会自动安装 ${pack.loader}（需下载依赖）`
        : `${pack.name} 已就绪，可在联机页一键开服`
    );
  } finally {
    store.installingId = null;
    api.modpackTempRemove(path).catch(() => {});
  }
}

/// 一键下载配套服务端包（客户端包 → 指向的服务端包）
async function installServerPack(file: CfFileView) {
  const fileId = file.server_pack_file_id;
  if (!active.value || !fileId || inspecting.value || store.installingId) return;
  const project = active.value;
  inspecting.value = true;
  try {
    const link = await api.cfFileLink(project.id, fileId);
    const hints = packHints(file);
    await importServerArchive(
      link.url,
      link.file_name,
      `${project.name} 服务端`,
      `${project.slug || project.id}-server`,
      hints.mc,
      hints.loader
    );
  } catch (err) {
    notify(`下载服务端失败：${String(err)}`, "err");
  } finally {
    inspecting.value = false;
  }
}

/// 文件本身就是服务端包（作者单独上传）
async function importServerFile(file: CfFileView) {
  if (!active.value || !file.download_url || inspecting.value || store.installingId) return;
  const project = active.value;
  inspecting.value = true;
  try {
    const hints = packHints(file);
    await importServerArchive(
      file.download_url,
      file.file_name,
      `${project.name} 服务端`,
      `${project.slug || project.id}-server`,
      hints.mc,
      hints.loader
    );
  } catch (err) {
    notify(`导入服务端失败：${String(err)}`, "err");
  } finally {
    inspecting.value = false;
  }
}

/// 本地服务端整合包：直接解压到服务端目录
async function importLocalAsServer() {
  const preview = packPreview.value;
  const path = packPath.value;
  if (!preview || !path || store.installingId) return;
  store.installingId = `服务端 · ${preview.name}`;
  try {
    const pack = await api.serverPackImport(
      path,
      preview.name,
      preview.suggested_id,
      null,
      null
    );
    showImport.value = false;
    notify(
      pack.needs_install
        ? `${pack.name} 已导入；首次开服会自动安装 ${pack.loader}（需下载依赖）`
        : `${pack.name} 已就绪，可在联机页一键开服`
    );
  } catch (err) {
    notify(`导入服务端失败：${String(err)}`, "err");
  } finally {
    store.installingId = null;
  }
}

async function confirmImport() {
  if (showImport.value === false) return;
  const pending = pendingPack.value;
  const preview = packPreview.value;
  if (!pending && !preview) return;
  const ftb = pendingFtb.value;
  if (ftb) {
    const options = {
      instance_name: importForm.name.trim() || null,
      instance_id: importForm.id.trim() || null,
      // FTB 导入固定使用版本元数据里的加载器版本，忽略表单值
      loader_version: null,
      parent_version: null,
      install_optional: importForm.optional,
      server: false,
      chinese_id: importForm.chineseId,
      icon_url: ftb.logoUrl || null,
      source_label: "FTB",
    };
    showImport.value = false;
    // FTB 的加载器版本由整合包对应版本决定，表单里不提供修改；
    // 完成 / 部分失败提示统一由 store 的导入任务给出，这里不再重复 notify
    void importFtbModpack(ftb.packId, ftb.versionId, options, `${ftb.name} ${ftb.version}`);
    return;
  }
  // 本地文件路径：已有清单，保持原校验
  if (!pending && preview?.format === "generic" && !importForm.parentVersion) {
    notify("请选择一个已安装的父版本", "err");
    return;
  }
  // 快照参数后立即关表单，任务转后台执行
  const job: PackImportJob = {
    path: pending ? null : packPath.value,
    pending,
    options: {
      instance_name: importForm.name.trim() || null,
      instance_id: importForm.id.trim() || null,
      loader_version: importForm.loaderVersion.trim() || null,
      parent_version: importForm.parentVersion || null,
      install_optional: importForm.optional,
      server: importForm.server,
      chinese_id: importForm.chineseId,
      icon_url: pending?.iconUrl || null,
    },
  };
  showImport.value = false;
  void runPackImport(job);
}
</script>

<template>
  <div class="cf">
    <section class="card card-pad cf-search">
      <div class="cf-search__head">
        <div class="cf-search__title">搜索{{ label }}</div>
        <span v-if="context" class="tag">
          {{ loaderLabel(context.loader) }} · {{ context.game_version }}
        </span>
      </div>

      <div class="cf-fields">
        <div v-if="sourceOptions.length > 1" class="cf-field cf-field--source">
          <div class="cf-field__head">
            <span class="cf-field__label">
              来源（可多选，已选 {{ selectedSources.length }} 个）
            </span>
            <div class="cf-source-actions">
              <button type="button" class="cf-link" @click="selectAllSources">全选</button>
              <button type="button" class="cf-link" @click="resetSources">默认</button>
              <button v-if="hasXyebbsOption" type="button" class="cf-link" @click="openCredDialog">
                {{ xyebbsConfigured ? "XyeBBS 凭证" : "配置 XyeBBS 凭证" }}
              </button>
            </div>
          </div>
          <div class="cf-source-tabs" role="group" aria-label="资源来源（可多选）">
            <button
              v-for="option in sourceOptions"
              :key="option.value"
              type="button"
              class="cf-source-tab"
              :class="{ 'cf-source-tab--on': isSourceSelected(option.value) }"
              :aria-pressed="isSourceSelected(option.value)"
              @click="toggleSource(option.value)"
            >
              {{ option.label }}
              <span
                v-if="option.value === 'xyebbs' && !xyebbsConfigured"
                class="cf-source-tab__note"
              >
                需凭证
              </span>
            </button>
          </div>
        </div>

        <label class="cf-field cf-field--wide">
          <span class="cf-field__label">名称</span>
          <WoodInput
            v-model="query"
            :placeholder="`输入${label}名称，默认浏览全部`"
            @keyup.enter="search(true)"
          />
        </label>

        <label class="cf-field">
          <span class="cf-field__label">版本</span>
          <WoodSelect v-model="versionMode" :options="versionOptions" />
        </label>

        <label class="cf-field">
          <span class="cf-field__label">排序</span>
          <WoodSelect v-model="sortField" :options="sortOptions" />
        </label>

        <label class="cf-field">
          <span class="cf-field__label">目标实例</span>
          <span v-if="kind === 'modpacks'" class="cf-field__fallback muted small">
            导入时自动创建
          </span>
          <WoodSelect
            v-else-if="store.installed.length"
            v-model="instanceId"
            :options="instanceOptions"
          />
          <span v-else class="cf-field__fallback muted small">暂未安装版本</span>
        </label>

        <label class="cf-field cf-field--type">
          <span class="cf-field__label">类型</span>
          <WoodSelect
            v-model="category"
            :options="typeSelectOptions"
            :disabled="typeDisabled"
          />
        </label>
      </div>

      <div v-if="showLoaderFilter" class="cf-loader-filter">
        <span class="cf-field__label">模组加载器</span>
        <div class="cf-loader-chips" role="group" aria-label="模组加载器筛选">
          <button
            v-for="option in LOADER_CHOICES"
            :key="option.value || 'all'"
            type="button"
            class="cf-loader-chip"
            :class="{ 'cf-loader-chip--on': loaderFilter === option.value }"
            :aria-pressed="loaderFilter === option.value"
            @click="pickLoader(option.value)"
          >
            <LoaderIcon v-if="option.value" :loader="option.value" :size="15" />
            {{ option.label }}
          </button>
        </div>
      </div>

      <div class="cf-actions">
        <WoodButton variant="primary" sheen :disabled="loading" @click="search(true)">
          <AppIcon name="grid" :size="15" />
          搜索
        </WoodButton>
        <WoodButton variant="ghost" @click="resetSearch">重置条件</WoodButton>
        <WoodButton
          v-if="kind === 'modpacks'"
          variant="soft"
          :disabled="inspecting"
          @click="pickPack"
        >
          <AppIcon name="package" :size="15" />
          {{ inspecting ? "读取中…" : "导入整合包" }}
        </WoodButton>
        <IconButton
          icon="refresh"
          label="刷新列表"
          variant="soft"
          :size="38"
          @click="refresh"
        />
        <span v-if="!instanceOptions.length && kind !== 'modpacks'" class="muted small cf-actions__hint">
          还没安装版本也可以浏览；下载文件前需要先在「原版游戏」里安装一个实例。
        </span>
      </div>
    </section>

    <template v-if="active">
      <div class="cf-detail-head">
        <IconButton
          icon="chevron-left"
          label="返回上一级"
          :size="34"
          @click="goBack"
        />
        <ProxyImage v-if="active.logo_url" class="cf-detail__logo" :src="active.logo_url" alt="" />
        <div class="cf-detail__text">
          <div class="cf-detail__title-row">
            <h2 class="cf-detail__title">{{ displayName(active) }}</h2>
            <span class="tag">{{ sourceLabel(active.source) }}</span>
            <IconButton
              icon="star"
              :label="isFavorite(active) ? '取消收藏' : '收藏'"
              :active="isFavorite(active)"
              variant="soft"
              :size="30"
              @click="toggleFav(active)"
            />
            <span
              v-for="category in active.categories.slice(0, 3)"
              :key="category"
              class="chip"
            >
              {{ zhCategory(category) }}
            </span>
          </div>
          <p v-if="displayName(active) !== active.name" class="muted small cf-detail__origin">
            {{ active.name }}
          </p>
          <p class="muted small">
            {{ active.author || "未知作者" }} · {{ compactNumber(active.download_count) }} 次下载
            <template v-if="active.updated"> · {{ updatedLabel(active.updated) }}</template>
          </p>
          <p class="muted small cf-detail__summary">{{ displaySummary(active) }}</p>
          <div class="cf-detail__links">
            <button
              v-for="link in projectLinks"
              :key="link.label"
              class="cf-link"
              @click="openExternal(link.url)"
            >
              <AppIcon name="external" :size="13" />
              {{ link.label }}
            </button>
            <button class="cf-link" @click="copyProjectName">
              <AppIcon name="copy" :size="13" />
              复制名称
            </button>
            <div
              v-if="translationEnabled"
              class="cf-lang-switch"
              role="group"
              aria-label="正文语言"
            >
              <button
                type="button"
                class="cf-lang-btn"
                :class="{ 'cf-lang-btn--on': detailLang === 'zh' }"
                @click="detailLang = 'zh'"
              >
                中文
              </button>
              <button
                type="button"
                class="cf-lang-btn"
                :class="{ 'cf-lang-btn--on': detailLang === 'original' }"
                @click="detailLang = 'original'"
              >
                原文
              </button>
            </div>
          </div>
        </div>
      </div>

      <div v-if="shaderLoaderHint" class="card card-pad shader-loader reveal">
        <span class="cf-deps__title">光影加载器</span>
        <div class="cf-deps__list">
          <component
            :is="shaderLoaderHint.vanilla ? 'div' : 'button'"
            class="cf-dep"
            :class="{ 'cf-dep--static': shaderLoaderHint.vanilla }"
            :type="shaderLoaderHint.vanilla ? undefined : 'button'"
            @click="installHintLoader"
          >
            <ProxyImage
              v-if="shaderLoaderHint.project?.logo_url"
              class="cf-dep__logo"
              :src="shaderLoaderHint.project.logo_url"
              alt=""
            />
            <span v-else class="cf-dep__logo cf-dep__logo--empty" />
            <div class="cf-dep__text">
              <strong>
                {{
                  shaderLoaderHint.project
                    ? displayName(shaderLoaderHint.project)
                    : shaderLoaderHint.name
                }}
              </strong>
              <span>
                {{
                  shaderLoaderHint.project
                    ? displaySummary(shaderLoaderHint.project)
                    : shaderLoaderHint.summary
                }}
              </span>
            </div>
            <span class="tag">{{ shaderLoaderHint.vanilla ? "加载器" : "Modrinth" }}</span>
            <AppIcon
              v-if="!shaderLoaderHint.vanilla"
              class="shader-loader__go"
              name="download"
              :size="14"
            />
          </component>
        </div>
      </div>

      <div class="cf-detail-tabs" role="tablist" aria-label="项目详情">
        <button
          v-for="tab in detailTabs"
          :key="tab.value"
          type="button"
          class="cf-detail-tab"
          :class="{ 'cf-detail-tab--on': detailTab === tab.value }"
          role="tab"
          :aria-selected="detailTab === tab.value"
          @click="detailTab = tab.value"
        >
          {{ tab.label }}
          <span v-if="tab.count" class="cf-detail-tab__count">{{ tab.count }}</span>
        </button>
      </div>

      <div class="cf-detail-layout">
        <div class="cf-detail-main">
          <section v-if="detailTab === 'intro'" class="card card-pad cf-detail-pane">
            <div v-if="detailBodyInfo">
              <RichContent
                v-if="displayBodyInfo"
                :body="displayBodyInfo.body"
                :format="displayBodyInfo.format"
              />
            </div>
            <div v-else-if="detailLoading" class="cf-files__state">
              <span class="skeleton" />
              <span class="muted small">正在获取项目详情…</span>
            </div>
            <template v-else>
              <p class="cf-detail-fallback">
                {{ displaySummary(active) || "该来源暂未提供简介正文。" }}
              </p>
              <div v-if="detailBodyLoading" class="cf-files__state cf-files__state--inline">
                <span class="skeleton" />
                <span class="muted small">正在获取完整简介…</span>
              </div>
              <div v-else-if="detailError" class="cf-detail-notice">
                <span>获取附加详情失败：{{ detailError }}</span>
                <button class="cf-link" type="button" @click="retryDetail">重新获取</button>
              </div>
              <p
                v-else-if="active.source === 'curseforge'"
                class="muted small cf-detail-note"
              >
                CurseForge 未返回完整简介时显示上面的摘要；加载完整简介不会影响下载与安装。
              </p>
              <p
                v-else-if="detail && !detail.body"
                class="muted small cf-detail-note"
              >
                该项目的详情页没有填写正文简介，以上为项目摘要。
              </p>
            </template>
          </section>

          <section
            v-if="detailTab === 'versions'"
            class="card card-pad cf-files"
          >
            <div class="row-between">
              <div>
                <div class="section-title">可用文件</div>
                <p class="muted small">
                  {{ queryGameVersion ? `按 ${queryGameVersion} 筛选` : "全部版本" }}
                  <template v-if="showLoaderFilter && searchLoader">
                    · {{ loaderLabel(searchLoader) }}
                  </template>
                  <template v-if="kind === 'modpacks'"> · 点下载直接安装成新实例</template>
                </p>
              </div>
            </div>

            <div v-if="filesLoading" class="cf-files__state">
              <span class="skeleton" />
              <span class="muted small">正在获取文件列表…</span>
            </div>
            <div v-else-if="filesError" class="cf-files__state cf-files__state--error">
              {{ filesError }}
            </div>
            <div v-else-if="!files.length" class="cf-files__state muted small">
              没有找到适配当前筛选的文件。
            </div>
            <template v-else>
              <div v-if="versionTabs.length > 2" class="cf-version-tabs">
                <button
                  v-for="version in versionTabs"
                  :key="version"
                  class="cf-version-tab"
                  :class="{ 'cf-version-tab--active': versionTab === version }"
                  @click="versionTab = version"
                >
                  {{ version === "all" ? "全部" : version }}
                </button>
              </div>
              <div v-else class="cf-version-tabs cf-version-tabs--empty" />
              <div class="cf-file-list">
                <div v-for="file in visibleFiles" :key="file.id" class="cf-file">
                <div class="cf-file__main">
                  <span class="cf-file__name">{{ file.name }}</span>
                  <span class="cf-file__meta mono">
                    {{ shortVersions(file.game_versions) }}
                    <template v-if="file.game_versions.length > 2">…</template>
                  </span>
                </div>
                <span v-if="releaseTag(file.release_type)" class="tag">
                  {{ releaseTag(file.release_type) }}
                </span>
                <span v-if="file.is_server_pack" class="tag tag--grass">服务端</span>
                <button
                  v-if="kind === 'modpacks' && file.is_server_pack && file.download_url"
                  class="cf-file__deps"
                  title="解压到服务端目录，可在联机页开服"
                  :disabled="inspecting || !!store.installingId"
                  @click="importServerFile(file)"
                >
                  导入服务端
                </button>
                <button
                  v-else-if="kind === 'modpacks' && file.server_pack_file_id"
                  class="cf-file__deps"
                  title="下载该整合包配套的服务端包"
                  :disabled="inspecting || !!store.installingId"
                  @click="installServerPack(file)"
                >
                  下载服务端
                </button>
                <button
                  v-if="file.dependencies.length"
                  class="cf-file__deps"
                  :class="{ 'cf-file__deps--open': depFile?.id === file.id }"
                  :title="`查看 ${file.dependencies.length} 项前置`"
                  @click="toggleDeps(file)"
                >
                  前置 {{ file.dependencies.length }}
                </button>
                <span v-if="file.size" class="cf-file__size mono">{{ formatBytes(file.size) }}</span>
                <span v-else class="cf-file__size mono">—</span>
                <span class="cf-file__date mono">{{ formatDate(file.file_date) }}</span>
                <IconButton
                  v-if="canDownloadFile(file) && kind === 'modpacks' && !file.is_server_pack"
                  icon="install"
                  :label="`安装 ${file.name}`"
                  variant="soft"
                  :size="30"
                  :disabled="inspecting"
                  @click="
                    active.source === 'ftb' ? installFtbPack(active, file) : installPack(active, file)
                  "
                />
                <IconButton
                  v-else-if="canDownloadFile(file)"
                  icon="download"
                  :label="`下载 ${file.name}`"
                  variant="soft"
                  :size="30"
                  @click="openFileAction(active, file)"
                />
                <IconButton
                  v-else-if="isNetdiskFile(file) || file.links.length"
                  icon="download"
                  :label="`下载 ${file.name}`"
                  variant="soft"
                  :size="30"
                  @click="openExternalDialog(active, file)"
                />
                <span
                  v-else
                  class="muted small cf-file__hint"
                >
                  无下载地址
                </span>

                <div v-if="depFile?.id === file.id" class="cf-deps">
                  <span v-if="depLoading" class="cf-deps__state muted small">正在读取前置资源…</span>
                  <span v-else-if="depError" class="cf-deps__state muted small">{{ depError }}</span>
                  <span v-else-if="!depProjects.length" class="cf-deps__state muted small">
                    没有取到前置详情，安装时会自动尝试补齐。
                  </span>
                  <template v-else>
                    <span class="cf-deps__title">前置资源</span>
                    <div class="cf-deps__list">
                      <button
                        v-for="dep in depProjects"
                        :key="dep.id"
                        type="button"
                        class="cf-dep"
                        :title="`查看 ${displayName(dep)}`"
                        @click="openProject(dep)"
                      >
                        <ProxyImage v-if="dep.logo_url" :src="dep.logo_url" alt="" class="cf-dep__logo" />
                        <span v-else class="cf-dep__logo cf-dep__logo--empty" />
                        <div class="cf-dep__text">
                          <strong>{{ displayName(dep) }}</strong>
                          <span>{{ displaySummary(dep) }}</span>
                        </div>
                        <span class="tag">{{ sourceLabel(dep.source) }}</span>
                        <AppIcon class="cf-dep__go" name="chevron-left" :size="12" />
                      </button>
                    </div>
                  </template>
                </div>
              </div>
            </div>
            </template>
          </section>

          <section v-if="detailTab === 'changelog'" class="card card-pad cf-changelog">
            <div class="row-between">
              <div>
                <div class="section-title">更新日志</div>
                <p class="muted small">
                  {{
                    detail?.versions.length
                      ? `按发布时间展示最近 ${detail.versions.length} 个版本`
                      : "版本更新记录"
                  }}
                </p>
              </div>
            </div>
            <div v-if="detailLoading" class="cf-files__state">
              <span class="skeleton" />
              <span class="muted small">正在获取更新日志…</span>
            </div>
            <div v-else-if="detailError" class="cf-files__state cf-files__state--error">
              <span>{{ detailError }}</span>
              <button class="cf-link" type="button" @click="retryDetail">重新获取</button>
            </div>
            <div v-else-if="!changelogVersions.length" class="cf-files__state muted small">
              {{
                active.source === "curseforge"
                  ? "CurseForge 接口暂未提供更新日志，可点击上方链接前往项目页面查看。"
                  : "该项目暂未提供更新日志。"
              }}
            </div>
            <div v-else class="cf-changelog__list">
              <article
                v-for="version in changelogVersions"
                :key="version.id"
                class="cf-changelog__item"
              >
                <button
                  type="button"
                  class="cf-changelog__head"
                  :aria-expanded="expandedChangelog === version.id"
                  @click="toggleChangelog(version.id)"
                >
                  <span class="cf-changelog__toggle">
                    <AppIcon
                      :name="expandedChangelog === version.id ? 'chevron-up' : 'chevron-down'"
                      :size="14"
                    />
                  </span>
                  <span class="cf-changelog__title">
                    {{ version.name || version.version_number }}
                  </span>
                  <span v-if="releaseTag(version.release_type)" class="tag">
                    {{ releaseTag(version.release_type) }}
                  </span>
                  <span class="cf-changelog__meta mono">
                    <template v-if="version.downloads != null">
                      {{ compactNumber(version.downloads) }} 次下载 ·
                    </template>
                    {{ formatDate(version.date) }}
                  </span>
                </button>
                <div
                  v-if="expandedChangelog === version.id"
                  class="cf-changelog__body"
                >
                  <div
                    v-if="version.game_versions.length || version.loaders.length"
                    class="cf-changelog__compat muted small"
                  >
                    <span v-if="version.game_versions.length">
                      {{ version.game_versions.slice(0, 4).join(" / ") }}
                    </span>
                    <span v-if="version.loaders.length">
                      {{ version.loaders.map(loaderLabel).join(" / ") }}
                    </span>
                  </div>
                  <RichContent
                    :body="changelogBody(version)"
                    :format="version.changelog_format || 'markdown'"
                  />
                </div>
              </article>
            </div>
          </section>

          <section v-if="detailTab === 'gallery'" class="card card-pad cf-gallery">
            <div class="row-between">
              <div>
                <div class="section-title">图库</div>
                <p class="muted small">
                  {{ galleryImages.length ? `共 ${galleryImages.length} 张图片` : "项目图片" }}
                </p>
              </div>
            </div>
            <div v-if="detailLoading" class="cf-files__state">
              <span class="skeleton" />
              <span class="muted small">正在获取图库…</span>
            </div>
            <div v-else-if="detailError" class="cf-files__state cf-files__state--error">
              <span>{{ detailError }}</span>
              <button class="cf-link" type="button" @click="retryDetail">重新获取</button>
            </div>
            <div v-else-if="!galleryImages.length" class="cf-files__state muted small">
              该项目暂未上传图片。
            </div>
            <div v-else class="cf-gallery__grid">
              <button
                v-for="(image, index) in galleryImages"
                :key="`${image.thumbnail || image.url}-${index}`"
                type="button"
                class="cf-gallery__item"
                :title="image.title || '查看大图'"
                @click="openGallery(index)"
              >
                <ProxyImage
                  class="cf-gallery__thumb"
                  :src="image.thumbnail || image.url"
                  :alt="image.title || ''"
                />
                <span v-if="image.title" class="cf-gallery__caption">{{ image.title }}</span>
              </button>
            </div>
          </section>
        </div>

        <aside class="card card-pad cf-detail-side">
          <div class="cf-side__section">
            <div class="cf-side__label">作者</div>
            <div v-if="detail?.authors?.length" class="cf-side__authors">
              <component
                :is="author.url ? 'button' : 'div'"
                v-for="author in detail.authors"
                :key="`${author.name}-${author.role}`"
                class="cf-side__author"
                :type="author.url ? 'button' : undefined"
                :title="author.url ? `打开 ${author.name} 的主页` : author.name"
                @click="author.url && openExternal(author.url)"
              >
                <ProxyImage
                  v-if="author.avatar_url"
                  class="cf-side__avatar"
                  :src="author.avatar_url"
                  :alt="author.name"
                />
                <span v-else class="cf-side__avatar cf-side__avatar--empty">
                  {{ author.name.slice(0, 1).toUpperCase() }}
                </span>
                <span class="cf-side__author-text">
                  <strong>{{ author.name }}</strong>
                  <small v-if="author.role" class="muted">{{ author.role }}</small>
                </span>
              </component>
            </div>
            <div v-else-if="active.author" class="cf-side__author">
              <span class="cf-side__avatar cf-side__avatar--empty">
                {{ active.author.slice(0, 1).toUpperCase() }}
              </span>
              <span class="cf-side__author-text">
                <strong>{{ active.author }}</strong>
              </span>
            </div>
            <p v-else class="muted small">未知作者</p>
          </div>

          <div v-if="detailCategories.length" class="cf-side__section">
            <div class="cf-side__label">标签</div>
            <div class="cf-side__tags">
              <span v-for="category in detailCategories" :key="category" class="chip">
                {{ zhCategory(category) }}
              </span>
            </div>
          </div>

          <div
            v-if="detail && (detail.game_versions.length || detail.loaders.length)"
            class="cf-side__section"
          >
            <div class="cf-side__label">兼容性</div>
            <div v-if="detail.loaders.length" class="cf-side__loaders">
              <span v-for="loader in detail.loaders" :key="loader" class="tag">
                <LoaderIcon :loader="loader" :size="13" />
                {{ loaderLabel(loader) }}
              </span>
            </div>
            <div v-if="detail.game_versions.length" class="cf-side__versions mono">
              <span v-for="version in detailGameVersions" :key="version">{{ version }}</span>
              <span v-if="extraGameVersionCount" class="cf-side__more">+{{ extraGameVersionCount }}</span>
            </div>
          </div>

          <div v-if="detailLinks.length" class="cf-side__section">
            <div class="cf-side__label">相关链接</div>
            <div class="cf-side__links">
              <button
                v-for="link in detailLinks"
                :key="`${link.label}-${link.url}`"
                type="button"
                class="cf-side__link"
                :title="link.url"
                @click="openExternal(link.url)"
              >
                <AppIcon name="external" :size="12" />
                <span>{{ link.label }}</span>
              </button>
            </div>
          </div>

          <div class="cf-side__section">
            <div class="cf-side__label">信息</div>
            <dl class="cf-side__info">
              <div>
                <dt>下载量</dt>
                <dd>{{ compactNumber(detail?.downloads || active.download_count) }}</dd>
              </div>
              <div v-if="detail?.followers">
                <dt>关注</dt>
                <dd>{{ compactNumber(detail.followers) }}</dd>
              </div>
              <div v-if="detail?.published">
                <dt>发布</dt>
                <dd>{{ formatDate(detail.published) }}</dd>
              </div>
              <div v-if="detail?.updated || active.updated">
                <dt>更新</dt>
                <dd>{{ formatDate(detail?.updated || active.updated) }}</dd>
              </div>
              <div v-if="detail?.license">
                <dt>许可证</dt>
                <dd>{{ detail.license }}</dd>
              </div>
              <div>
                <dt>来源</dt>
                <dd>{{ sourceLabel(active.source) }}</dd>
              </div>
            </dl>
          </div>
        </aside>
      </div>
    </template>

    <template v-else>
      <div v-if="items.length" ref="resultsAnchor" class="cf-results-head">
        <span class="muted small">共 {{ total }} 个项目</span>
        <PaginationBar
          :page="currentPage"
          :total-pages="totalPages"
          :loading="loading"
          @change="goToPage"
        />
      </div>

      <div v-if="error" class="card card-pad cf-state cf-state--error">
        <span>{{ error }}</span>
        <WoodButton variant="ghost" size="sm" @click="retrySearch">重试</WoodButton>
      </div>

      <div v-if="loading && !items.length" class="cf-list">
        <div v-for="n in 8" :key="n" class="cf-row cf-row--skeleton">
          <span class="skeleton cf-row__logo" />
          <div class="cf-row__body">
            <span class="skeleton cf-skeleton__title" />
            <span class="skeleton cf-skeleton__line" />
          </div>
        </div>
      </div>

      <div v-else-if="!items.length && !error" class="card card-pad cf-state">
        <template
          v-if="selectedSources.includes('xyebbs') && !xyebbsConfigured && !activeSources.length"
        >
          <AppIcon name="settings" :size="30" />
          <div>
            <p class="cf-state__title">XyeBBS 需要开发者凭证</p>
            <p class="muted small">
              在 XyeBBS 的「开发者 → API 管理」创建 Api-Key 与 Api-Secret，点「配置凭证」在弹窗里填写后即可站内搜索与下载。
            </p>
            <div class="row cf-state__actions">
              <WoodButton variant="soft" size="sm" @click="openCredDialog">
                配置凭证
              </WoodButton>
              <WoodButton
                variant="ghost"
                size="sm"
                @click="openExternal('https://www.xyebbs.com/members/apis')"
              >
                获取凭证
              </WoodButton>
              <WoodButton
                variant="ghost"
                size="sm"
                @click="openExternal('https://www.xyebbs.com/')"
              >
                打开 XyeBBS
              </WoodButton>
            </div>
          </div>
        </template>
        <template v-else>
          <AppIcon name="package" :size="30" />
          <div>
            <p class="cf-state__title">没有匹配的{{ label }}</p>
            <p class="muted small">换个关键词，或者把版本切换为「全部版本」再试。</p>
          </div>
        </template>
      </div>

      <div v-else-if="items.length" class="cf-list">
        <div
          v-for="(project, i) in items"
          :key="`${project.source}-${project.id}`"
          class="cf-row"
          :style="{ '--i': i }"
          role="button"
          tabindex="0"
          @click="openProject(project)"
          @keydown.enter.prevent="openProject(project)"
        >
          <ProxyImage
            v-if="project.logo_url"
            class="cf-row__logo"
            :src="project.logo_url"
            alt=""
          />
          <span v-else class="cf-row__logo cf-row__logo--empty">
            {{ project.name.slice(0, 1) }}
          </span>

          <div class="cf-row__body">
            <div class="cf-row__title">
              <strong class="cf-row__name">{{ displayName(project) }}</strong>
              <span
                v-if="displayName(project) !== project.name"
                class="cf-row__origin muted small"
              >
                {{ project.name }}
              </span>
              <span class="cf-row__source">{{ sourceLabel(project.source) }}</span>
              <span
                v-for="category in project.categories.slice(0, 2)"
                :key="category"
                class="chip"
              >
                {{ zhCategory(category) }}
              </span>
            </div>
            <p class="cf-row__summary">{{ displaySummary(project) }}</p>
          </div>

          <div class="cf-row__meta">
            <span class="cf-row__stat cf-row__stat--author">
              <AppIcon name="user" :size="12" />
              <span>{{ project.author || "未知作者" }}</span>
            </span>
            <span class="cf-row__stat cf-row__stat--count">
              <AppIcon name="download" :size="12" />
              <span>{{ compactNumber(project.download_count) }}</span>
            </span>
            <span v-if="project.updated" class="cf-row__stat cf-row__stat--date">
              <AppIcon name="refresh" :size="12" />
              <span>{{ updatedLabel(project.updated) }}</span>
            </span>
          </div>

          <button
            class="cf-fav"
            :class="{ 'cf-fav--on': isFavorite(project) }"
            :aria-label="isFavorite(project) ? '取消收藏' : '收藏'"
            @click.stop="toggleFav(project)"
          >
            <AppIcon name="star" :size="16" />
          </button>
        </div>
      </div>

    </template>

    <Transition name="cf-translate-float">
      <div
        v-if="translateIndicators.length"
        class="cf-translate-float"
        aria-live="polite"
      >
        <div
          v-for="item in translateIndicators"
          :key="item.key"
          class="cf-translate-float__row"
        >
          <div class="cf-translate-float__head">
            <span v-if="!item.error" class="cf-translate-float__spinner" />
            <AppIcon v-else name="error" :size="13" />
            <span class="cf-translate-float__label">{{ item.label }}</span>
            <span v-if="!item.error && item.total > 0" class="mono cf-translate-float__count">
              {{ Math.min(item.done, item.total) }}/{{ item.total }}
            </span>
          </div>
          <div
            v-if="!item.error && item.total > 0"
            class="cf-translate-float__bar"
            :title="`${item.done}/${item.total}`"
          >
            <span
              :style="{
                width: `${Math.max(4, Math.min(100, Math.round((item.done / item.total) * 100)))}%`,
              }"
            />
          </div>
          <div v-if="item.error" class="cf-translate-float__error" :title="item.error">
            <span class="cf-translate-float__errtext">{{ item.error }}</span>
            <button
              v-if="item.retry"
              class="cf-translate-float__retry"
              type="button"
              @click="item.retry()"
            >
              重试
            </button>
          </div>
        </div>
      </div>
    </Transition>

    <Teleport to="body">
      <Transition name="pack-modal">
        <div v-if="showImport && (packPreview || pendingPack)" class="pack-modal">
          <div class="pack-modal__mask" @click="showImport = false" />
          <div class="pack-modal__card">
            <header class="pack-modal__head">
              <div>
                <span class="section-title">整合包</span>
                <h2 class="pack-modal__title">{{ pendingPack?.name ?? packPreview?.name }}</h2>
                <p class="muted small">
                  <template v-if="pendingPack">
                    {{ pendingPack.sourceLabel }}
                    <template v-if="packPreview"> · {{ packPreview.version }}</template>
                  </template>
                  <template v-else-if="packPreview">
                    {{
                      packPreview.format === "curseforge"
                        ? "CurseForge 整合包"
                        : packPreview.format === "mrpack"
                          ? "Modrinth 整合包"
                          : packPreview.format === "ftb"
                            ? "FTB 整合包"
                            : "通用压缩包"
                    }}
                    <template v-if="packPreview.version"> · {{ packPreview.version }}</template>
                    <template v-if="packPreview.game_version"> · {{ packPreview.game_version }}</template>
                  </template>
                </p>
              </div>
              <IconButton icon="close" label="关闭" :size="32" @click="showImport = false" />
            </header>

            <div class="pack-modal__body">
              <div class="pack-summary">
                <template v-if="pendingPack">
                  <span class="tag">清单将在下载后解析</span>
                  <span class="tag">{{ pendingPack.fileName }}</span>
                </template>
                <template v-else-if="packPreview">
                  <span class="tag">{{ packPreview.file_count }} 个文件</span>
                  <span v-if="packPreview.download_bytes" class="tag">
                    下载 {{ formatBytes(packPreview.download_bytes) }}
                  </span>
                  <span v-if="packPreview.override_bytes" class="tag">
                    覆盖文件 {{ formatBytes(packPreview.override_bytes) }}
                  </span>
                  <span class="tag">
                    {{ loaderLabel(packPreview.loader) }}
                    <template v-if="packPreview.loader_version && packPreview.loader_supported">
                      {{ packPreview.loader_version }}
                    </template>
                  </span>
                  <span v-if="packPreview.optional_count" class="tag">
                    可选模组 {{ packPreview.optional_count }} 个
                  </span>
                </template>
              </div>

              <label class="pack-field">
                <span class="pack-field__label">实例名称</span>
                <WoodInput v-model="importForm.name" placeholder="显示在版本列表里的名字" />
              </label>

              <label class="pack-field">
                <span class="pack-field__label">实例 ID</span>
                <WoodInput v-model="importForm.id" mono placeholder="用于版本目录名" />
              </label>

              <div class="pack-toggle">
                <div>
                  <strong>版本文件夹显示中文</strong>
                  <span>
                    开启后在 .minecraft/versions 下用带中文的目录名（更直观）；部分非中文系统区域下
                    Java 不认中文路径，启动前会给出提示，遇到问题请关闭本开关改用英文目录重新导入
                  </span>
                </div>
                <WoodToggle v-model="importForm.chineseId" />
              </div>

              <!-- 装不了的加载器没有版本可选：实例按原版导入，文件保留 -->
              <label
                v-if="
                  !pendingFtb &&
                  (pendingPack ||
                    (packPreview && packPreview.loader_supported && packPreview.loader !== 'vanilla'))
                "
                class="pack-field"
              >
                <span class="pack-field__label">加载器版本</span>
                <WoodInput v-model="importForm.loaderVersion" mono placeholder="默认自动选择" />
              </label>

              <label v-if="packPreview?.format === 'generic'" class="pack-field">
                <span class="pack-field__label">父版本</span>
                <WoodSelect
                  v-if="parentOptions.length"
                  v-model="importForm.parentVersion"
                  :options="parentOptions"
                />
                <span v-else class="muted small pack-field__empty">
                  还没有已安装版本，请先去原版游戏安装一个。
                </span>
              </label>

              <div v-if="pendingPack || packPreview?.optional_count" class="pack-toggle">
                <div>
                  <strong>安装可选文件</strong>
                  <span v-if="packPreview?.optional_count">
                    清单里有 {{ packPreview.optional_count }} 个可选文件，默认不装。可选项常是互斥的备选
                    （例如两种性能模组二选一），全装可能冲突
                  </span>
                  <span v-else>
                    清单里标记为可选的文件默认不装；可选项常是互斥的备选，全装可能冲突
                  </span>
                </div>
                <WoodToggle v-model="importForm.optional" />
              </div>

              <div
                v-if="!pendingFtb && (pendingPack || packPreview?.format !== 'generic')"
                class="pack-toggle"
              >
                <div>
                  <strong>安装为服务端</strong>
                  <span>跳过仅客户端可用的 Mod，装好后可在联机页一键开服</span>
                </div>
                <WoodToggle v-model="importForm.server" />
              </div>

              <ul v-if="packPreview?.warnings.length" class="pack-warnings">
                <li v-for="warning in packPreview.warnings" :key="warning">{{ warning }}</li>
              </ul>

              <div v-if="packPreview?.server_like" class="pack-server-hint">
                <div>
                  <strong>这看起来是服务端整合包</strong>
                  <span>
                    直接导入到服务端目录即可开服，不需要选择父版本；装成实例也能玩单机。
                  </span>
                </div>
                <WoodButton
                  variant="soft"
                  size="sm"
                  :disabled="!!store.installingId"
                  @click="importLocalAsServer"
                >
                  导入为服务端
                </WoodButton>
              </div>
            </div>

            <footer class="pack-modal__foot">
              <span class="muted small">
                {{
                  pendingPack
                    ? "确认后表单即关闭，下载与安装在后台进行，进度见右上角下载中心。"
                    : "导入在后台进行，进度见下载中心，完成后会通知你。"
                }}
              </span>
              <div class="row">
                <WoodButton variant="ghost" @click="showImport = false">取消</WoodButton>
                <WoodButton
                  variant="primary"
                  sheen
                  :disabled="packPreview?.format === 'generic' && !importForm.parentVersion"
                  @click="confirmImport"
                >
                  <AppIcon name="import" :size="15" />
                  {{ pendingPack ? "下载并导入" : "开始导入" }}
                </WoodButton>
              </div>
            </footer>
          </div>
        </div>
      </Transition>
    </Teleport>

    <Teleport to="body">
      <Transition name="lightbox-fade">
        <div v-if="lightboxImage" class="cf-lightbox" @click.self="closeGallery">
          <button
            type="button"
            class="cf-lightbox__close"
            aria-label="关闭图片预览"
            @click="closeGallery"
          >
            <AppIcon name="close" :size="18" />
          </button>
          <button
            v-if="galleryImages.length > 1"
            type="button"
            class="cf-lightbox__nav cf-lightbox__nav--prev"
            aria-label="上一张"
            @click="stepGallery(-1)"
          >
            <AppIcon name="chevron-left" :size="20" />
          </button>
          <figure class="cf-lightbox__figure">
            <ProxyImage
              :key="lightboxImage.url"
              class="cf-lightbox__image"
              :src="lightboxImage.url"
              :alt="lightboxImage.title || ''"
            />
            <figcaption
              v-if="lightboxImage.title || lightboxImage.description"
              class="cf-lightbox__caption"
            >
              <strong v-if="lightboxImage.title">{{ lightboxImage.title }}</strong>
              <span v-if="lightboxImage.description">{{ lightboxImage.description }}</span>
            </figcaption>
          </figure>
          <button
            v-if="galleryImages.length > 1"
            type="button"
            class="cf-lightbox__nav cf-lightbox__nav--next"
            aria-label="下一张"
            @click="stepGallery(1)"
          >
            <AppIcon name="chevron-right" :size="20" />
          </button>
          <span class="cf-lightbox__count mono">
            {{ galleryLightbox + 1 }} / {{ galleryImages.length }}
          </span>
        </div>
      </Transition>
    </Teleport>

    <Transition name="pager-fade">
      <div v-if="showFloatingPager" class="cf-pager-float">
        <PaginationBar
          :page="currentPage"
          :total-pages="totalPages"
          :loading="loading"
          @change="goToPage"
        />
      </div>
    </Transition>

    <WoodModal
      v-if="externalDialog"
      :title="`下载${externalKindLabel}`"
      :width="540"
      @close="closeExternalDialog"
    >
      <div class="cf-external">
        <div class="cf-external__head">
          <ProxyImage
            v-if="externalDialog.project.logo_url"
            class="cf-action__logo"
            :src="externalDialog.project.logo_url"
            alt=""
          />
          <div class="cf-action__meta">
            <strong>{{ externalDialog.project.name }}</strong>
            <span class="muted small">{{ sourceLabel(externalDialog.project.source) }}</span>
          </div>
        </div>
        <label class="cf-action__field">
          <span>版本</span>
          <WoodSelect v-model="externalFileId" :options="externalVersionOptions" />
        </label>
        <p class="muted small cf-action__hint">{{ externalHint }}</p>
        <div class="cf-external__links">
          <div
            v-for="link in externalLinks"
            :key="`${link.platform}-${link.url}`"
            class="cf-external__link"
          >
            <div class="cf-external__link-main">
              <strong>{{ diskLabel(link.platform) }}</strong>
              <span v-if="link.info" class="muted small">{{ link.info }}</span>
            </div>
            <div class="cf-external__link-actions">
              <WoodButton
                v-if="canResolveLink(link)"
                variant="soft"
                size="sm"
                :disabled="!!externalResolving"
                @click="resolveExternalLink(link)"
              >
                {{ externalResolving === link.url ? "解析中…" : "解析安装" }}
              </WoodButton>
              <WoodButton variant="ghost" size="sm" @click="openExternal(link.url)">
                打开 {{ diskLabel(link.platform) }}
              </WoodButton>
              <WoodButton
                v-if="hasQrDisplay(link.display)"
                variant="ghost"
                size="sm"
                @click="
                  openQrCode(
                    link.url,
                    `${externalDialog?.project.name ?? ''} · ${diskLabel(link.platform)}`
                  )
                "
              >
                二维码
              </WoodButton>
            </div>
          </div>
          <p v-if="!externalLinks.length" class="muted small cf-action__hint">
            这个版本没有可用的外部链接。
          </p>
        </div>
        <p v-if="externalError" class="cf-cred__error">{{ externalError }}</p>
      </div>
      <template #footer>
        <WoodButton variant="ghost" size="sm" @click="closeExternalDialog">关闭</WoodButton>
      </template>
    </WoodModal>

    <WoodModal
      v-if="fileAction"
      :title="`下载${fileActionKindLabel}`"
      :width="520"
      @close="closeFileAction"
    >
      <div class="cf-action">
        <div class="cf-action__head">
          <ProxyImage
            v-if="fileAction.project.logo_url"
            class="cf-action__logo"
            :src="fileAction.project.logo_url"
            alt=""
          />
          <div class="cf-action__meta">
            <strong>{{ fileAction.project.name }}</strong>
            <span class="muted small">
              {{ fileAction.file.name }} · {{ fileAction.file.file_name }}
            </span>
            <span class="muted small">
              {{ sourceLabel(fileAction.project.source) }} ·
              {{ fileAction.file.size ? formatBytes(fileAction.file.size) : "大小未知" }}
            </span>
          </div>
        </div>

        <div class="cf-action__modes" role="group" aria-label="处理方式">
          <button
            type="button"
            class="cf-source-tab"
            :class="{ 'cf-source-tab--on': fileActionMode === 'instance' }"
            :aria-pressed="fileActionMode === 'instance'"
            @click="fileActionMode = 'instance'"
          >
            安装到实例
          </button>
          <button
            type="button"
            class="cf-source-tab"
            :class="{ 'cf-source-tab--on': fileActionMode === 'download' }"
            :aria-pressed="fileActionMode === 'download'"
            @click="fileActionMode = 'download'"
          >
            仅下载文件
          </button>
        </div>

        <template v-if="fileActionMode === 'instance'">
          <label class="cf-action__field">
            <span>目标实例</span>
            <WoodSelect
              v-if="fileActionInstanceOptions.length"
              v-model="fileActionInstance"
              :options="fileActionInstanceOptions"
            />
            <span v-else class="muted small">
              还没有安装实例，请选择「仅下载文件」，或先创建一个实例。
            </span>
          </label>
          <p class="muted small cf-action__hint">{{ fileActionTargetHint }}</p>
        </template>

        <template v-else>
          <label class="cf-action__field">
            <span>保存目录</span>
            <div class="cf-action__dir">
              <WoodInput v-model="fileActionDir" mono placeholder="留空使用默认下载目录" />
              <WoodButton variant="ghost" size="sm" @click="chooseFileActionDir">
                选择目录
              </WoodButton>
            </div>
          </label>
          <p class="muted small cf-action__hint">
            {{
              fileActionDir.trim()
                ? `将保存到：${fileActionDir.trim()}`
                : "将保存到启动器默认下载目录（设置里的链接下载目录；未设置时为启动器的 downloads 目录）。仅下载不会自动安装。"
            }}
          </p>
          <p v-if="kind === 'languages'" class="muted small cf-action__hint">
            不同汉化包的安装方式可能不同：资源包格式可以再安装到实例的 resourcepacks，其他格式请按汉化包说明自行放置。
          </p>
        </template>

        <p v-if="fileActionError" class="cf-cred__error">{{ fileActionError }}</p>
      </div>
      <template #footer>
        <WoodButton variant="ghost" size="sm" :disabled="fileActionBusy" @click="closeFileAction">
          取消
        </WoodButton>
        <WoodButton variant="primary" size="sm" :disabled="fileActionBusy" @click="runFileAction">
          {{
            fileActionBusy
              ? "处理中…"
              : fileActionMode === "instance"
                ? "安装到实例"
                : "开始下载"
          }}
        </WoodButton>
      </template>
    </WoodModal>

    <WoodModal
      v-if="credOpen"
      title="配置 XyeBBS 凭证"
      :width="480"
      @close="credOpen = false"
    >
      <div class="cf-cred">
        <p class="muted small cf-cred__hint">
          在 XyeBBS 登录后进入「开发者 → API 管理」创建 Api-Key 与 Api-Secret，填到这里即可站内搜索、查看版本并获取下载地址。
          凭证只保存在本机，Api-Secret 使用系统 DPAPI 加密，不会写入日志。
        </p>
        <label class="cf-cred__field">
          <span>Api-Key</span>
          <WoodInput v-model="credKey" mono placeholder="XyeBBS Api-Key" />
        </label>
        <label class="cf-cred__field">
          <span>Api-Secret</span>
          <WoodInput
            v-model="credSecret"
            type="password"
            mono
            placeholder="XyeBBS Api-Secret"
          />
        </label>
        <p v-if="credError" class="cf-cred__error">{{ credError }}</p>
        <p v-else-if="credOk" class="cf-cred__ok">{{ credOk }}</p>
        <div class="row cf-cred__links">
          <WoodButton
            variant="ghost"
            size="sm"
            @click="openExternal('https://www.xyebbs.com/members/apis')"
          >
            获取凭证
          </WoodButton>
          <WoodButton
            variant="ghost"
            size="sm"
            @click="openExternal('https://www.xyebbs.com/')"
          >
            打开 XyeBBS
          </WoodButton>
        </div>
      </div>
      <template #footer>
        <WoodButton
          v-if="store.config?.xyebbs_api_key || store.config?.xyebbs_api_secret"
          variant="ghost"
          size="sm"
          :disabled="credBusy"
          @click="clearCredential"
        >
          清除凭证
        </WoodButton>
        <WoodButton variant="ghost" size="sm" @click="credOpen = false">取消</WoodButton>
        <WoodButton variant="soft" size="sm" :disabled="credBusy" @click="testCredential">
          {{ credBusy ? "测试中…" : "测试并保存" }}
        </WoodButton>
        <WoodButton
          variant="primary"
          size="sm"
          :disabled="credBusy"
          @click="saveCredential(true)"
        >
          保存
        </WoodButton>
      </template>
    </WoodModal>

    <WoodModal v-if="qrOpen" title="扫码打开" :width="400" @close="qrOpen = false">
      <div class="cf-qr">
        <p class="muted small cf-qr__title">{{ qrTitle }}</p>
        <div class="cf-qr__frame">
          <img v-if="qrDataUrl" :src="qrDataUrl" alt="二维码" class="cf-qr__img" />
          <span v-else class="muted small">{{ qrBusy ? "正在生成二维码…" : "二维码生成失败" }}</span>
        </div>
        <p class="mono small cf-qr__url">{{ qrUrl }}</p>
      </div>
      <template #footer>
        <WoodButton variant="ghost" size="sm" @click="qrOpen = false">关闭</WoodButton>
        <WoodButton variant="primary" size="sm" @click="openExternal(qrUrl)">在浏览器打开</WoodButton>
      </template>
    </WoodModal>
  </div>
</template>

<style scoped>
.cf {
  display: flex;
  flex-direction: column;
  gap: var(--space-6);
  container-type: inline-size;
}

/* 搜索面板 */
.cf-search {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.cf-search__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
}

.cf-search__title {
  font-size: 15px;
  font-weight: 800;
  color: var(--walnut-deep);
}

.cf-fields {
  display: grid;
  grid-template-columns: minmax(230px, 1fr) minmax(0, 1fr) minmax(0, 1fr);
  gap: var(--space-5);
}

/* 来源选项较多（全部 / CF / MR / BBSMC / XyeBBS），独占一整行避免被输入框挤截断 */
.cf-field--source {
  grid-column: 1 / -1;
}

/* 类型筛选独占第三行，宽度与单个下拉对齐 */
.cf-field--type {
  max-width: 320px;
}

.cf-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  min-width: 0;
}

.cf-field--wide {
  grid-column: span 2;
}

.cf-field__label {
  font-size: var(--text-sm);
  color: var(--muted);
  letter-spacing: 0.04em;
}

.cf-field__fallback {
  display: flex;
  align-items: center;
  height: 38px;
}

.cf-actions {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}

.cf-actions__hint {
  margin-left: 4px;
}

/* 模组加载器筛选：沿用来源分段控件的木槽 + 浮雕按键风格，不使用圆角胶囊 */
.cf-loader-filter {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.cf-loader-chips {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px;
  width: fit-content;
  padding: 3px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.cf-loader-chip {
  --face: var(--panel-2);
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 30px;
  padding: 0 11px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-color: transparent;
  border-radius: 2px;
  background: transparent;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
  white-space: nowrap;
  cursor: pointer;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease, transform var(--dur-0) ease, box-shadow var(--dur-0) ease;
}

.cf-loader-chip :deep(.loader-icon) {
  opacity: 0.72;
  filter: saturate(0.55);
}

.cf-loader-chip:not(.cf-loader-chip--on):hover {
  color: var(--walnut-deep);
  background: var(--hover);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 42%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 42%, #000);
}

.cf-loader-chip:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 42%, #000);
  border-left-color: color-mix(in srgb, var(--face) 42%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.cf-loader-chip--on,
.cf-loader-chip--on:hover {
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

.cf-loader-chip--on :deep(.loader-icon) {
  opacity: 1;
  filter: none;
}

/* 结果统计与顶部页码 */
.cf-results-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: var(--space-4);
  padding: 0 2px;
  scroll-margin-top: 18px;
}

/* 下滑后浮出的页码条：方角木牌样式，静止时几乎透明，悬停 / 聚焦时变清晰 */
.cf-pager-float {
  position: fixed;
  left: 50%;
  bottom: 16px;
  z-index: 45;
  transform: translateX(-50%);
  padding: 5px 9px;
  border: 2px solid var(--frame);
  border-radius: 2px;
  background: color-mix(in srgb, var(--panel) 88%, transparent);
  box-shadow: 0 5px 16px color-mix(in srgb, var(--ink) 15%, transparent);
  backdrop-filter: blur(4px);
  opacity: 0.18;
  transition: opacity var(--dur-2) ease;
}

.cf-pager-float:hover,
.cf-pager-float:focus-within {
  opacity: 1;
}

.pager-fade-enter-active,
.pager-fade-leave-active {
  transition: opacity var(--dur-2) ease, transform var(--dur-2) ease;
}

.pager-fade-enter-from,
.pager-fade-leave-to {
  opacity: 0;
  transform: translate(-50%, 8px);
}

/* 来源切换：宽度跟随按钮内容，窄窗口自动换行，不裁切标签文字 */
.cf-source-tabs {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px;
  width: fit-content;
  max-width: 100%;
  min-height: 38px;
  padding: 3px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

/* 分段按键：未选中平面，悬停带浮雕边浮起，选中压进凹槽 */
.cf-source-tab {
  --face: var(--panel-2);
  flex: 0 0 auto;
  height: 30px;
  padding: 0 10px;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-color: transparent;
  font-size: var(--text-sm);
  font-weight: 700;
  color: var(--ink-soft);
  white-space: nowrap;
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    border-color var(--dur-1) ease, transform var(--dur-0) ease, box-shadow var(--dur-0) ease;
}

.cf-source-tab:not(.cf-source-tab--on):hover {
  color: var(--walnut-deep);
  background: var(--hover);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 42%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 42%, #000);
}

.cf-source-tab:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 42%, #000);
  border-left-color: color-mix(in srgb, var(--face) 42%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.cf-source-tab--on {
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

/* 结果列表 */
.cf-list {
  display: flex;
  flex-direction: column;
  gap: 1px;
  border: 2px solid var(--frame);
  border-radius: 2px;
  background: var(--line);
  overflow: hidden;
}

.cf-row {
  display: grid;
  grid-template-columns: 48px minmax(0, 1fr) 296px 30px;
  align-items: center;
  gap: 14px;
  width: 100%;
  padding: 11px 16px;
  text-align: left;
  color: var(--ink);
  background: var(--panel);
  cursor: pointer;
  transition: background var(--dur-1) ease;
  animation: rise-in var(--dur-3) var(--ease-out-expo) both;
  animation-delay: calc(var(--i, 0) * 14ms);
}

.cf-row:hover {
  background: rgba(var(--accent-rgb), 0.05);
}

.cf-row:focus-visible {
  outline: 2px solid rgba(94, 123, 73, 0.55);
  outline-offset: -2px;
}

/* 收藏星标：未收藏是灰色描边，收藏后填充琥珀色 */
.cf-fav {
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  color: var(--muted);
  border-radius: 2px;
  transition: color var(--dur-1) ease, background var(--dur-1) ease;
}

.cf-fav:hover {
  color: var(--amber);
  background: rgba(var(--accent-rgb), 0.08);
}

.cf-fav--on {
  color: var(--amber);
}

.cf-fav--on .icon {
  fill: currentColor;
}

.cf-row__logo {
  width: 48px;
  height: 48px;
  border-radius: 2px;
  object-fit: cover;
  background: var(--paper-2);
}

.cf-row__logo--empty {
  display: grid;
  place-items: center;
  font-family: var(--font-display);
  font-size: 20px;
  color: var(--moss);
  background: var(--moss-soft);
}

.cf-row__body {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.cf-row__title {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.cf-row__origin {
  min-width: 0;
  max-width: 40%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-sm);
  opacity: 0.75;
}

.cf-detail__origin {
  font-family: var(--font-mono);
  font-size: var(--text-sm);
  opacity: 0.8;
}

.cf-row__name {
  min-width: 0;
  font-size: var(--text-lg);
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-row__source {
  flex-shrink: 0;
  font-family: var(--font-mono);
  font-size: 9.5px;
  letter-spacing: 0.06em;
  color: var(--muted);
  padding: 2px 5px;
  border-radius: 4px;
  border: 1px solid var(--line);
}

.cf-row__summary {
  min-width: 0;
  font-size: var(--text-sm);
  line-height: 1.45;
  color: var(--ink-soft);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.chip {
  flex-shrink: 0;
  font-size: var(--text-xs);
  line-height: 1;
  padding: 3px 5px;
  border-radius: 0;
  color: var(--moss);
  background: var(--moss-soft);
  white-space: nowrap;
}

.cf-row__meta {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 72px 86px;
  align-items: center;
  gap: var(--space-4);
  font-size: var(--text-xs);
  color: var(--muted);
}

.cf-row__stat {
  display: inline-flex;
  align-items: center;
  gap: var(--space-1);
  min-width: 0;
  white-space: nowrap;
}

.cf-row__stat--author {
  overflow: hidden;
}

.cf-row__stat--author > span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-row__stat--count,
.cf-row__stat--date {
  justify-content: flex-end;
  font-family: var(--font-mono);
}

.cf-row--skeleton {
  pointer-events: none;
  animation: none;
}

.cf-skeleton__title {
  width: 150px;
  height: 13px;
}

.cf-skeleton__line {
  width: 62%;
  height: 10px;
}

/* 空态 / 错误 */
.cf-state {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 34px 26px;
  color: var(--walnut);
}

.cf-state--error {
  color: var(--danger);
}

/* 来源多选：标题行 + 全选/默认/凭证入口 + 可换行按钮组 */
.cf-field__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  flex-wrap: wrap;
}

.cf-source-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.cf-source-tab__note {
  margin-left: 4px;
  color: var(--muted);
  font-size: var(--text-xs);
  font-weight: 600;
}

/* 国内资源外链下载弹窗：版本选择 + 平台链接 */
.cf-external {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.cf-external__head {
  display: flex;
  align-items: center;
  gap: 10px;
}

.cf-external__links {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.cf-external__link {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.cf-external__link-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.cf-external__link-main strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.cf-external__link-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

/* 统一资源下载/安装弹窗 */
.cf-action {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.cf-action__head {
  display: flex;
  align-items: center;
  gap: 10px;
}

.cf-action__logo {
  flex: 0 0 auto;
  width: 48px;
  height: 48px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  object-fit: cover;
}

.cf-action__meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.cf-action__meta strong {
  color: var(--walnut-deep);
  font-size: var(--text-lg);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-action__modes {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  width: fit-content;
  max-width: 100%;
  padding: 3px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.cf-action__modes .cf-source-tab {
  height: 30px;
  padding: 0 12px;
}

.cf-action__field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cf-action__field > span {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
}

.cf-action__dir {
  display: flex;
  align-items: center;
  gap: 6px;
}

.cf-action__dir > :first-child {
  flex: 1;
  min-width: 0;
}

.cf-action__hint {
  margin: 0;
  line-height: 1.5;
}

/* XyeBBS 凭证小弹窗 */
.cf-cred {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cf-cred__hint {
  margin: 0;
  line-height: 1.55;
}

.cf-cred__field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cf-cred__field > span {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 700;
}

.cf-cred__error {
  margin: 0;
  color: var(--danger);
  font-size: var(--text-sm);
  overflow-wrap: anywhere;
}

.cf-cred__ok {
  margin: 0;
  color: var(--moss);
  font-size: var(--text-sm);
}

.cf-cred__links {
  flex-wrap: wrap;
  gap: 8px;
}

.cf-qr {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
  text-align: center;
}

.cf-qr__title {
  margin: 0;
}

.cf-qr__frame {
  display: grid;
  place-items: center;
  width: 236px;
  height: 236px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.cf-qr__img {
  width: 220px;
  height: 220px;
  image-rendering: pixelated;
}

.cf-qr__url {
  margin: 0;
  color: var(--ink-soft);
  font-size: var(--text-xs);
  word-break: break-all;
}

.cf-state__title {
  font-size: 15px;
  font-weight: 800;
  color: var(--walnut-deep);
  margin-bottom: 3px;
}

/* 详情 */
.cf-detail-head {
  display: flex;
  align-items: flex-start;
  gap: 13px;
}

.cf-detail__logo {
  width: 54px;
  height: 54px;
  border-radius: 2px;
  object-fit: cover;
  flex-shrink: 0;
  background: var(--paper-2);
}

.cf-detail__text {
  min-width: 0;
}

.cf-detail__title-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}

.cf-detail__title {
  font-family: var(--font-display);
  font-size: 30px;
  line-height: 1.1;
  color: var(--walnut-deep);
}

.cf-detail__summary {
  margin-top: 4px;
  max-width: 720px;
}

.cf-detail__links {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
  margin-top: 10px;
}

.cf-link {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  --face: var(--panel-2);
  height: 30px;
  padding: 0 12px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 72%, #000);
  border-radius: 2px;
  background: var(--face);
  color: var(--ink-soft);
  font-size: var(--text-base);
  transition: border-color var(--dur-1) ease, color var(--dur-1) ease,
    background var(--dur-1) ease, transform var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.cf-link:hover {
  --face: var(--hover);
  background: var(--face);
  color: var(--walnut-deep);
  transform: translateY(-1px);
}

.cf-link:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 72%, #000);
  border-left-color: color-mix(in srgb, var(--face) 72%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.cf-version-tabs {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-1);
  padding: 8px 10px;
  /* 筛选条做成和分段控件一样的浅凹槽 */
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.08);
}

.cf-version-tabs--empty {
  border: none;
  background: transparent;
  padding: 0;
  min-height: 2px;
}

.cf-version-tab {
  height: 26px;
  padding: 0 11px;
  border-radius: 2px;
  color: var(--muted);
  font-size: var(--text-base);
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.cf-version-tab:hover {
  color: var(--walnut-deep);
  background: rgba(var(--accent-rgb), 0.08);
}

/* 选中项压进凹槽，和分段按键、导航选中态保持同一种读法 */
.cf-version-tab--active,
.cf-version-tab--active:hover {
  color: var(--moss);
  background: var(--moss-soft);
  font-weight: 700;
  box-shadow: inset 0 1px 2px rgba(0, 0, 0, 0.1),
    0 0 0 1px color-mix(in srgb, var(--moss) 26%, transparent);
}

.cf-files {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.cf-files__state {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 12px 4px;
  color: var(--muted);
  font-size: var(--text-base);
}

.cf-files__state .skeleton {
  width: 90px;
  height: 12px;
}

.cf-files__state--error {
  color: var(--danger);
}

.cf-file-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.cf-file {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-4);
  padding: 9px 11px;
  border-radius: 0;
  transition: background var(--dur-1) ease, box-shadow var(--dur-1) ease;
}

.cf-file:hover {
  background: var(--hover);
  box-shadow: inset 3px 0 0 var(--moss);
}

.cf-file__main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.cf-file__name {
  font-size: var(--text-lg);
  color: var(--ink);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-file__meta {
  font-size: var(--text-xs);
  color: var(--muted);
}

.cf-file__size,
.cf-file__date {
  font-size: var(--text-xs);
  color: var(--muted);
  flex-shrink: 0;
}

.cf-file__size {
  width: 72px;
  text-align: right;
}

.cf-file__date {
  width: 78px;
  text-align: right;
}

.cf-file__hint {
  font-size: var(--text-sm);
}

.cf-file__deps {
  flex-shrink: 0;
  height: 21px;
  padding: 0 8px;
  border-radius: 0;
  border: 1px solid var(--line-strong);
  background: var(--panel-2);
  color: var(--muted);
  font-size: var(--text-xs);
  font-weight: 700;
  transition: border-color var(--dur-1) ease, color var(--dur-1) ease,
    background var(--dur-1) ease;
}

.cf-file__deps:hover,
.cf-file__deps--open {
  border-color: var(--moss);
  color: var(--moss);
  background: var(--moss-soft);
}

.cf-deps {
  flex: 0 0 100%;
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  margin: 2px 0 4px;
  padding: 10px 12px;
  /* 依赖信息是附属内容，做成凹槽嵌在行内 */
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--line-strong) 45%, var(--ink));
  border-left-color: color-mix(in srgb, var(--line-strong) 45%, var(--ink));
  border-right-color: color-mix(in srgb, var(--line-strong) 58%, #fff);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 58%, #fff);
  background: var(--panel-2);
  box-shadow: inset 0 1px 3px rgba(40, 28, 16, 0.1);
}

.shader-loader {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.shader-loader__go {
  flex-shrink: 0;
  color: var(--muted);
}

.cf-dep--static {
  cursor: default;
}

.cf-dep--static:hover {
  background: transparent;
  border-color: transparent;
}

.cf-deps__title {
  font-size: var(--text-xs);
  letter-spacing: 0.12em;
  color: var(--muted);
  font-family: var(--font-mono);
}

.cf-deps__state {
  font-size: var(--text-sm);
}

.cf-deps__list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.cf-dep {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 5px 6px;
  margin: 0 -6px;
  border-radius: 3px;
  border: 1px solid transparent;
  background: transparent;
  text-align: left;
  cursor: pointer;
  transition: background var(--dur-1) ease, border-color var(--dur-1) ease;
}

.cf-dep:hover {
  background: var(--panel);
  border-color: var(--line);
}

.cf-dep__go {
  flex-shrink: 0;
  color: var(--muted);
  transform: scaleX(-1);
}

.cf-dep__logo {
  width: 30px;
  height: 30px;
  border-radius: 0;
  border: 1px solid var(--line-strong);
  object-fit: cover;
  background: var(--panel);
  flex-shrink: 0;
}

.cf-dep__logo--empty {
  display: block;
}

.cf-dep__text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.cf-dep__text strong {
  font-size: var(--text-base);
  color: var(--ink);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-dep__text span {
  font-size: var(--text-xs);
  color: var(--muted);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* 导入整合包弹层 */
.pack-modal {
  position: fixed;
  inset: 0;
  z-index: 140;
  display: grid;
  place-items: center;
}

.pack-modal__mask {
  position: absolute;
  inset: 0;
  background: rgba(28, 20, 12, 0.38);
  backdrop-filter: blur(3px);
}

.pack-modal__card {
  position: relative;
  width: min(560px, calc(100vw / var(--ui-scale, 1) - 56px));
  max-height: calc(100vh / var(--ui-scale, 1) - 72px);
  overflow-y: auto;
  padding: 20px 22px;
  border-radius: 2px;
  border: 2px solid var(--frame);
  border-top-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 66%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 74%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 74%, #000);
  background: rgba(var(--glass-rgb), 0.97);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--panel) 46%, #fff),
    var(--shadow-2);
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.pack-modal__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-5);
}

.pack-modal__title {
  font-family: var(--font-display);
  font-size: 28px;
  line-height: 1.1;
  color: var(--walnut-deep);
  margin: 2px 0;
}

.pack-modal__body {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.pack-summary {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.pack-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.pack-field__label {
  font-size: var(--text-sm);
  color: var(--muted);
  letter-spacing: 0.04em;
}

.pack-field__empty {
  display: flex;
  align-items: center;
  height: 38px;
}

.pack-toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-6);
  padding: 10px 0;
  border-top: 1px dashed var(--line);
  border-bottom: 1px dashed var(--line);
}

.pack-toggle strong {
  display: block;
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.pack-toggle span {
  font-size: var(--text-sm);
  color: var(--muted);
}

.pack-warnings {
  margin: 0;
  padding: 8px 12px 8px 26px;
  border-radius: 0;
  background: rgba(var(--accent-rgb), 0.06);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.06);
  color: var(--ink-soft);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.pack-server-hint {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-5);
  margin-top: 12px;
  padding: 10px 12px;
  border: 1px solid #d3dfc8;
  border-radius: 4px;
  background: var(--moss-soft);
}

.pack-server-hint > div {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.pack-server-hint strong {
  font-size: var(--text-base);
  color: var(--moss);
}

.pack-server-hint span {
  font-size: var(--text-sm);
  color: var(--ink-soft);
  line-height: 1.6;
}

.pack-modal__foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding-top: 10px;
  border-top: 1px dashed var(--line);
}

.pack-modal__foot > .muted {
  max-width: 260px;
  line-height: 1.5;
}

.pack-modal-enter-active,
.pack-modal-leave-active {
  transition: opacity var(--dur-1) ease;
}

.pack-modal-enter-active .pack-modal__card,
.pack-modal-leave-active .pack-modal__card {
  transition: transform var(--dur-2) var(--ease-out-expo);
}

.pack-modal-enter-from,
.pack-modal-leave-to {
  opacity: 0;
}

.pack-modal-enter-from .pack-modal__card,
.pack-modal-leave-to .pack-modal__card {
  transform: translateY(10px) scale(0.98);
}

@container (max-width: 800px) {
  .cf-row {
    grid-template-columns: 44px minmax(0, 1fr) 196px;
  }

  .cf-row__meta {
    grid-template-columns: minmax(0, 1fr) 68px;
  }

  .cf-row__stat--date {
    display: none;
  }

  .cf-file__date {
    display: none;
  }
}

@container (max-width: 720px) {
  .cf-fields {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  }

  .cf-field--source,
  .cf-field--wide {
    grid-column: span 2;
  }
}

@container (max-width: 560px) {
  .cf-row {
    grid-template-columns: 44px minmax(0, 1fr);
    row-gap: 6px;
  }

  .cf-row__logo {
    width: 44px;
    height: 44px;
  }

  .cf-row__meta {
    grid-column: 2;
    grid-template-columns: auto auto auto;
    justify-content: flex-start;
    gap: 14px;
  }

  .cf-row__stat--date {
    display: inline-flex;
  }
}

/* 详情页页签与增强信息 */
.cf-detail-tabs {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-1);
  padding: 6px 8px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.08);
}

.cf-detail-tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  height: 34px;
  padding: 0 15px;
  border-radius: 2px;
  color: var(--muted);
  font-family: var(--font-display);
  font-size: var(--text-lg);
  transition: background var(--dur-1) ease, color var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.cf-detail-tab:hover {
  color: var(--walnut-deep);
  background: rgba(var(--accent-rgb), 0.08);
}

.cf-detail-tab--on,
.cf-detail-tab--on:hover {
  color: var(--moss);
  background: var(--moss-soft);
  font-weight: 700;
  box-shadow: inset 0 1px 2px rgba(0, 0, 0, 0.1),
    0 0 0 1px color-mix(in srgb, var(--moss) 26%, transparent);
}

.cf-detail-tab__count {
  font-family: var(--font-mono);
  font-size: 10px;
  font-weight: 400;
  padding: 1px 5px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--muted);
}

.cf-detail-layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 264px;
  gap: var(--space-5);
  align-items: start;
}

.cf-detail-main {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.cf-detail-pane {
  min-height: 140px;
}

.cf-detail-fallback {
  color: var(--ink-soft);
  font-size: var(--text-lg);
  line-height: 1.7;
  white-space: pre-wrap;
}

.cf-detail-notice {
  margin-top: 12px;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
  color: var(--danger);
  font-size: var(--text-sm);
}

.cf-detail-note {
  margin-top: 10px;
}

.cf-files__state--inline {
  margin-top: 8px;
  padding: 4px 0;
}

.cf-changelog {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.cf-changelog__list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.cf-changelog__item {
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
  overflow: hidden;
}

.cf-changelog__head {
  width: 100%;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding: 10px 12px;
  text-align: left;
  color: var(--ink);
  background: transparent;
  transition: background var(--dur-1) ease;
}

.cf-changelog__head:hover {
  background: var(--hover);
}

.cf-changelog__toggle {
  display: inline-flex;
  align-items: center;
  color: var(--muted);
}

.cf-changelog__title {
  min-width: 0;
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
  overflow-wrap: anywhere;
}

.cf-changelog__meta {
  margin-left: auto;
  font-size: var(--text-xs);
  color: var(--muted);
  white-space: nowrap;
}

.cf-changelog__body {
  padding: 6px 14px 14px 34px;
  border-top: 1px dashed var(--line);
}

.cf-changelog__compat {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 8px 0 4px;
  font-family: var(--font-mono);
  font-size: var(--text-xs);
}

.cf-gallery {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.cf-gallery__grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
  gap: var(--space-3);
}

.cf-gallery__item {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  box-shadow: inset 0 1px 2px rgba(40, 28, 16, 0.06);
  text-align: left;
  transition: border-color var(--dur-1) ease, transform var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.cf-gallery__item:hover {
  border-color: var(--line-strong);
  transform: translateY(-1px);
  box-shadow: 0 2px 6px rgba(40, 28, 16, 0.12);
}

.cf-gallery__thumb {
  width: 100%;
  aspect-ratio: 16 / 10;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.cf-gallery__caption {
  font-size: var(--text-sm);
  color: var(--ink-soft);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-detail-side {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.cf-side__section {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-bottom: 12px;
  border-bottom: 1px dashed var(--line);
}

.cf-side__section:last-child {
  padding-bottom: 0;
  border-bottom: none;
}

.cf-side__label {
  font-family: var(--font-mono);
  font-size: 10px;
  letter-spacing: 0.12em;
  color: var(--muted);
}

.cf-side__authors {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.cf-side__author {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 4px;
  margin: 0 -4px;
  border: 1px solid transparent;
  border-radius: 2px;
  background: transparent;
  text-align: left;
  transition: background var(--dur-1) ease, border-color var(--dur-1) ease;
}

button.cf-side__author:hover {
  background: var(--hover);
  border-color: var(--line);
}

.cf-side__avatar {
  width: 28px;
  height: 28px;
  flex-shrink: 0;
  border-radius: 2px;
  object-fit: cover;
  background: var(--paper-2);
}

.cf-side__avatar--empty {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-family: var(--font-display);
  font-size: 14px;
  color: var(--moss);
  background: var(--moss-soft);
}

.cf-side__author-text {
  min-width: 0;
  display: flex;
  flex-direction: column;
  line-height: 1.3;
}

.cf-side__author-text strong {
  font-size: var(--text-base);
  color: var(--walnut-deep);
  overflow-wrap: anywhere;
}

.cf-side__author-text small {
  font-size: var(--text-xs);
}

.cf-side__tags,
.cf-side__loaders {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.cf-side__loaders .tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}

.cf-side__versions {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 6px;
  font-size: var(--text-xs);
  color: var(--ink-soft);
}

.cf-side__versions > span {
  padding: 1px 5px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.cf-side__more {
  color: var(--muted);
}

.cf-side__links {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.cf-side__link {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 6px;
  margin: 0 -6px;
  border-radius: 2px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  text-align: left;
  transition: color var(--dur-1) ease, background var(--dur-1) ease;
}

.cf-side__link:hover {
  color: var(--moss);
  background: var(--moss-soft);
}

.cf-side__link span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-side__info {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin: 0;
  font-size: var(--text-sm);
}

.cf-side__info > div {
  display: flex;
  justify-content: space-between;
  gap: 10px;
}

.cf-side__info dt {
  flex-shrink: 0;
  color: var(--muted);
}

.cf-side__info dd {
  margin: 0;
  color: var(--ink-soft);
  text-align: right;
  overflow-wrap: anywhere;
}

.cf-lightbox {
  position: fixed;
  inset: 0;
  z-index: 1200;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 42px 56px 56px;
  background: rgba(24, 18, 12, 0.86);
  backdrop-filter: blur(4px);
}

.cf-lightbox__figure {
  margin: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
  max-width: min(1280px, calc(92vw / var(--ui-scale, 1)));
  max-height: calc(90vh / var(--ui-scale, 1));
}

.cf-lightbox__image {
  max-width: min(1280px, calc(92vw / var(--ui-scale, 1)));
  max-height: calc(78vh / var(--ui-scale, 1));
  min-width: 180px;
  min-height: 120px;
  object-fit: contain;
  border: 1px solid rgba(255, 255, 255, 0.16);
  border-radius: 2px;
  background: rgba(0, 0, 0, 0.35);
  box-shadow: 0 12px 40px rgba(0, 0, 0, 0.45);
}

.cf-lightbox__caption {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  max-width: 720px;
  color: #f0e6d8;
  font-size: var(--text-sm);
  text-align: center;
}

.cf-lightbox__caption strong {
  font-size: var(--text-lg);
  color: #fff7ea;
}

.cf-lightbox__close,
.cf-lightbox__nav {
  position: fixed;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 38px;
  height: 38px;
  border: 1px solid rgba(255, 255, 255, 0.24);
  border-radius: 2px;
  background: rgba(30, 22, 14, 0.72);
  color: #f4eadc;
  transition: background var(--dur-1) ease, color var(--dur-1) ease;
}

.cf-lightbox__close:hover,
.cf-lightbox__nav:hover {
  background: rgba(58, 44, 28, 0.9);
  color: #fff;
}

.cf-lightbox__close {
  top: 18px;
  right: 22px;
}

.cf-lightbox__nav--prev {
  left: 18px;
  top: 50%;
  transform: translateY(-50%);
}

.cf-lightbox__nav--next {
  right: 18px;
  top: 50%;
  transform: translateY(-50%);
}

.cf-lightbox__count {
  position: fixed;
  bottom: 18px;
  left: 50%;
  transform: translateX(-50%);
  padding: 3px 8px;
  border: 1px solid rgba(255, 255, 255, 0.18);
  border-radius: 2px;
  background: rgba(30, 22, 14, 0.6);
  color: #e9dcc8;
  font-size: var(--text-xs);
}

.lightbox-fade-enter-active,
.lightbox-fade-leave-active {
  transition: opacity var(--dur-2) ease;
}

.lightbox-fade-enter-from,
.lightbox-fade-leave-to {
  opacity: 0;
}

@container (max-width: 980px) {
  .cf-detail-layout {
    grid-template-columns: minmax(0, 1fr);
  }

  .cf-detail-side {
    order: 2;
  }
}

@container (max-width: 720px) {
  .cf-detail-tab {
    height: 30px;
    padding: 0 10px;
    font-size: var(--text-base);
  }

  .cf-gallery__grid {
    grid-template-columns: repeat(auto-fill, minmax(130px, 1fr));
  }

  .cf-changelog__body {
    padding-left: 14px;
  }

  .cf-changelog__meta {
    width: 100%;
    margin-left: 0;
    padding-left: 22px;
    white-space: normal;
  }
}

.cf-lang-switch {
  display: inline-flex;
  align-items: center;
  border: 1px solid var(--line-strong);
  background: var(--panel);
  margin-left: 4px;
}

.cf-lang-btn {
  padding: 3px 9px;
  border: none;
  background: none;
  color: var(--muted);
  font-size: var(--text-xs);
  cursor: pointer;
}

.cf-lang-btn + .cf-lang-btn {
  border-left: 1px solid var(--line);
}

.cf-lang-btn--on {
  background: var(--moss-soft);
  color: var(--moss-deep, var(--moss));
  font-weight: 600;
}

/* 半透明悬浮翻译状态：固定在右下角，不挤占正文排版 */
.cf-translate-float {
  position: fixed;
  right: 26px;
  bottom: 26px;
  z-index: 60;
  display: grid;
  gap: 8px;
  width: min(320px, calc(100vw / var(--ui-scale, 1) - 40px));
  padding: 10px 12px;
  border: 1px solid color-mix(in srgb, var(--line-strong) 55%, transparent);
  border-radius: 3px;
  background: color-mix(in srgb, var(--panel) 68%, transparent);
  box-shadow: 0 6px 22px rgba(30, 20, 10, 0.14);
  backdrop-filter: blur(10px);
  opacity: 0.86;
  pointer-events: none;
}

.cf-translate-float:hover {
  opacity: 0.96;
}

.cf-translate-float__row {
  display: grid;
  gap: 5px;
}

.cf-translate-float__head {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: var(--text-xs);
  color: var(--ink-soft);
}

.cf-translate-float__spinner {
  width: 12px;
  height: 12px;
  flex: none;
  border: 1.5px solid color-mix(in srgb, var(--moss) 28%, transparent);
  border-top-color: var(--moss);
  border-radius: 50%;
  animation: cf-translate-spin 0.8s linear infinite;
}

@keyframes cf-translate-spin {
  to {
    transform: rotate(360deg);
  }
}

.cf-translate-float__label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.cf-translate-float__count {
  margin-left: auto;
  color: var(--muted);
  flex: none;
}

.cf-translate-float__bar {
  height: 3px;
  overflow: hidden;
  border-radius: 2px;
  background: color-mix(in srgb, var(--line) 70%, transparent);
}

.cf-translate-float__bar > span {
  display: block;
  height: 100%;
  border-radius: 2px;
  background: var(--moss);
  transition: width 0.25s ease;
}

.cf-translate-float__error {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  min-width: 0;
  font-size: var(--text-xs);
  color: var(--muted);
}

.cf-translate-float__errtext {
  display: -webkit-box;
  min-width: 0;
  overflow: hidden;
  line-height: 1.45;
  overflow-wrap: anywhere;
  white-space: normal;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}

.cf-translate-float__retry {
  margin-left: auto;
  margin-top: -1px;
  flex: none;
  padding: 1px 7px;
  border: 1px dashed var(--line-strong);
  background: none;
  color: var(--moss);
  font-size: var(--text-xs);
  cursor: pointer;
  pointer-events: auto;
}

.cf-translate-float-enter-active,
.cf-translate-float-leave-active {
  transition: opacity 0.2s ease, transform 0.2s ease;
}

.cf-translate-float-enter-from,
.cf-translate-float-leave-to {
  opacity: 0;
  transform: translateY(6px);
}

@media (max-width: 720px) {
  .cf-lightbox {
    padding: 52px 12px 60px;
  }

  .cf-lightbox__nav--prev {
    left: 8px;
  }

  .cf-lightbox__nav--next {
    right: 8px;
  }

  .cf-lightbox__image {
    max-height: calc(68vh / var(--ui-scale, 1));
  }
}
</style>
