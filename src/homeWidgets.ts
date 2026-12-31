import { defineAsyncComponent, type Component } from "vue";

export type HomeWidgetId =
  | "news"
  | "downloads"
  | "account"
  | "notes"
  | "terracotta"
  | "sakura"
  | "servers"
  | "playtime"
  | "favorites"
  | "instances"
  | "runtime"
  | "logs";

export type HomeWidgetSize = "square" | "wide" | "tall" | "large" | "full";

export interface HomeWidgetEntry {
  id: HomeWidgetId;
  size: HomeWidgetSize;
}

export interface HomeWidgetDefinition {
  id: HomeWidgetId;
  name: string;
  description: string;
  defaultSize: HomeWidgetSize;
  allowedSizes: HomeWidgetSize[];
  component: Component;
}

/// 启动台右侧组件栏的内置组件注册表；顺序即管理弹窗里的展示顺序
export const HOME_WIDGETS: HomeWidgetDefinition[] = [
  {
    id: "news",
    name: "新闻与动态",
    description: "官方公告、版本更新与社区整合包动态",
    defaultSize: "large",
    // 三档：纵向瘦高 / 长方形大号 / 占满整栏（恢复原版铺满右侧的高度）
    allowedSizes: ["tall", "large", "full"],
    component: defineAsyncComponent(() => import("./components/home/NewsWidget.vue")),
  },
  {
    id: "downloads",
    name: "下载任务",
    description: "显示进行中的下载任务，可直接暂停或继续",
    defaultSize: "tall",
    allowedSizes: ["square", "tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/DownloadsWidget.vue")),
  },
  {
    id: "account",
    name: "当前账号",
    description: "显示账号列表并快速切换当前账号",
    defaultSize: "square",
    allowedSizes: ["square", "wide", "tall"],
    component: defineAsyncComponent(() => import("./components/home/AccountWidget.vue")),
  },
  {
    id: "notes",
    name: "便签",
    description: "记下临时想法或待办，自动保存",
    defaultSize: "square",
    allowedSizes: ["square", "tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/NotesWidget.vue")),
  },
  {
    id: "terracotta",
    name: "陶瓦联机",
    description: "直接创建 / 加入房间、复制邀请码并启动游戏加入",
    defaultSize: "large",
    // 内置创建 / 加入房间表单，需要纵向空间，不提供过扁的 square / wide
    allowedSizes: ["tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/TerracottaWidget.vue")),
  },
  {
    id: "sakura",
    name: "樱花联机",
    description: "查看樱花联机状态，快速开始 / 停止并复制公网地址",
    defaultSize: "tall",
    allowedSizes: ["square", "tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/SakuraWidget.vue")),
  },
  {
    id: "servers",
    name: "最近服务器",
    description: "显示最近服务器的在线状态、人数与延迟，可一键加入",
    defaultSize: "tall",
    allowedSizes: ["tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/RecentServersWidget.vue")),
  },
  {
    id: "playtime",
    name: "游玩统计",
    description: "统计累计游玩时长与最常玩的版本",
    defaultSize: "square",
    allowedSizes: ["square", "wide", "tall"],
    component: defineAsyncComponent(() => import("./components/home/PlaytimeWidget.vue")),
  },
  {
    id: "favorites",
    name: "收藏夹",
    description: "最近收藏的 Mod、整合包与资源包，点击直接打开",
    defaultSize: "tall",
    allowedSizes: ["square", "tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/FavoritesWidget.vue")),
  },
  {
    id: "instances",
    name: "最近实例",
    description: "最近游玩或已安装的版本，点击快速切换当前版本",
    defaultSize: "tall",
    allowedSizes: ["square", "tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/RecentInstancesWidget.vue")),
  },
  {
    id: "runtime",
    name: "运行环境",
    description: "内存分配、Java 与游戏运行状态",
    defaultSize: "square",
    allowedSizes: ["square", "wide"],
    component: defineAsyncComponent(() => import("./components/home/RuntimeWidget.vue")),
  },
  {
    id: "logs",
    name: "启动日志",
    description: "最近运行日志摘要与崩溃分析入口",
    defaultSize: "large",
    allowedSizes: ["tall", "large"],
    component: defineAsyncComponent(() => import("./components/home/LogsWidget.vue")),
  },
];

export const DEFAULT_HOME_WIDGETS: HomeWidgetId[] = ["news", "terracotta"];

const widgetIds = new Set<string>(HOME_WIDGETS.map((item) => item.id));
const widgetSizes: HomeWidgetSize[] = ["square", "wide", "tall", "large", "full"];

export function widgetDefinition(id: HomeWidgetId): HomeWidgetDefinition | undefined {
  return HOME_WIDGETS.find((item) => item.id === id);
}

/// 规范化尺寸：非法值或当前组件不支持的尺寸回退到组件默认尺寸
export function normalizeHomeWidgetSize(
  id: HomeWidgetId,
  size: unknown
): HomeWidgetSize {
  const def = widgetDefinition(id);
  if (!def) return "wide";
  if (typeof size === "string" && widgetSizes.includes(size as HomeWidgetSize)) {
    if (def.allowedSizes.includes(size as HomeWidgetSize)) return size as HomeWidgetSize;
  }
  return def.defaultSize;
}

function entryFromId(id: HomeWidgetId): HomeWidgetEntry {
  const def = widgetDefinition(id);
  return { id, size: def?.defaultSize ?? "wide" };
}

export function defaultHomeWidgetLayout(): HomeWidgetEntry[] {
  return DEFAULT_HOME_WIDGETS.map(entryFromId);
}

/// 规范化配置里的组件 ID：去重、过滤未知项；数组为空表示玩家主动关闭了全部组件
export function normalizeHomeWidgets(value: unknown): HomeWidgetId[] {
  if (!Array.isArray(value)) return [...DEFAULT_HOME_WIDGETS];
  const seen = new Set<string>();
  const out: HomeWidgetId[] = [];
  for (const item of value) {
    if (typeof item !== "string" || !widgetIds.has(item) || seen.has(item)) continue;
    seen.add(item);
    out.push(item as HomeWidgetId);
  }
  return out;
}

/// 规范化第三版布局数组；兼容字符串项（按默认尺寸处理）
export function normalizeHomeWidgetLayout(value: unknown): HomeWidgetEntry[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const out: HomeWidgetEntry[] = [];
  for (const item of value) {
    let rawId: unknown;
    let rawSize: unknown;
    if (typeof item === "string") {
      rawId = item;
    } else if (item && typeof item === "object") {
      rawId = (item as { id?: unknown }).id;
      rawSize = (item as { size?: unknown }).size;
    } else {
      continue;
    }
    if (typeof rawId !== "string" || !widgetIds.has(rawId) || seen.has(rawId)) continue;
    seen.add(rawId);
    const id = rawId as HomeWidgetId;
    out.push({ id, size: normalizeHomeWidgetSize(id, rawSize) });
  }
  return out;
}

/// 解析最终布局：优先使用第三版 layout，缺失时从旧的 home_widgets 迁移
export function resolveHomeWidgetLayout(
  config: { home_widgets?: unknown; home_widget_layout?: unknown } | null | undefined
): HomeWidgetEntry[] {
  if (!config) return defaultHomeWidgetLayout();
  const layout = normalizeHomeWidgetLayout(config.home_widget_layout);
  if (layout.length) return layout;
  if (Array.isArray(config.home_widgets)) {
    return normalizeHomeWidgets(config.home_widgets).map(entryFromId);
  }
  return defaultHomeWidgetLayout();
}

/// 上移 / 下移组件，越界时返回原顺序的副本
export function moveHomeWidget<T>(list: T[], index: number, delta: -1 | 1): T[] {
  const target = index + delta;
  if (index < 0 || index >= list.length || target < 0 || target >= list.length) {
    return [...list];
  }
  const next = [...list];
  [next[index], next[target]] = [next[target], next[index]];
  return next;
}

/// 拖拽排序：把 fromId 移到 toId 所在位置，返回新数组
export function reorderHomeWidget<T extends { id: string }>(
  list: T[],
  fromId: string,
  toId: string
): T[] {
  const from = list.findIndex((item) => item.id === fromId);
  const to = list.findIndex((item) => item.id === toId);
  if (from < 0 || to < 0 || from === to) return [...list];
  const next = [...list];
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}
