/// 资源分页条要显示的页码：两端固定，当前页附近最多展开 5 个，其余用省略号占位
export function pageItems(page: number, totalPages: number): (number | "…")[] {
  const total = Math.max(1, Math.floor(totalPages));
  const current = Math.min(Math.max(1, Math.floor(page)), total);
  if (total <= 7) {
    return Array.from({ length: total }, (_, index) => index + 1);
  }
  const pages = new Set<number>([1, total, current]);
  for (let offset = -2; offset <= 2; offset += 1) {
    const value = current + offset;
    if (value >= 1 && value <= total) pages.add(value);
  }
  if (current <= 3) [2, 3, 4, 5].forEach((value) => pages.add(value));
  if (current >= total - 2) {
    [total - 1, total - 2, total - 3, total - 4].forEach((value) => pages.add(value));
  }
  const sorted = [...pages].filter((value) => value >= 1 && value <= total).sort((a, b) => a - b);
  const out: (number | "…")[] = [];
  let previous = 0;
  for (const value of sorted) {
    if (previous && value - previous > 1) out.push("…");
    out.push(value);
    previous = value;
  }
  return out;
}

/// 读取根节点上的界面缩放系数（--ui-scale）。
/// body 通过 transform 缩放后，getBoundingClientRect 返回视觉坐标，
/// fixed 弹层写 left/top 时需除以该系数才能落在正确位置。
export function uiScale(): number {
  if (typeof window === "undefined") return 1;
  const raw = Number.parseFloat(
    getComputedStyle(document.documentElement).getPropertyValue("--ui-scale")
  );
  return Number.isFinite(raw) && raw > 0 ? raw : 1;
}

/// 从 Minecraft 聊天/日志里解析「对局域网开放」的本地端口。
/// 兼容简中、英文与部分整合包的提示；找不到或越界时返回 null。
export function parseLanPortFromLog(line: string): number | null {
  const patterns = [
    /本地游戏已在端口\s*(\d+)\s*上开启/,
    /Local game hosted on port\s*(\d+)/i,
    /Started on port\s*(\d+)/i,
    /LAN game.*?port\s*(\d+)/i,
  ];
  for (const pattern of patterns) {
    const match = line.match(pattern);
    if (!match) continue;
    const port = Number(match[1]);
    if (Number.isInteger(port) && port > 0 && port <= 65535) return port;
  }
  return null;
}

/// 详情页外链与图片地址只接受 http(s)，避免把 javascript: / file: 交给系统浏览器或代理
export function isHttpUrl(url?: string | null): boolean {
  if (!url) return false;
  return /^https?:\/\//i.test(url.trim());
}

export function formatBytes(bytes: number): string {
  if (!bytes || bytes < 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[index]}`;
}

export function formatSpeed(bytes: number, elapsedMs: number): string {
  if (elapsedMs <= 0) return "—";
  return `${formatBytes((bytes / elapsedMs) * 1000)}/s`;
}

export function kindLabel(kind: string): string {
  switch (kind) {
    case "release":
      return "正式版";
    case "snapshot":
      return "快照";
    case "old_beta":
      return "远古 Beta";
    case "old_alpha":
      return "远古 Alpha";
    default:
      return kind || "未知";
  }
}

const SUPPORTED_LOADERS = new Set([
  "vanilla",
  "forge",
  "neoforge",
  "fabric",
  "quilt",
  "cleanroom",
  "liteloader",
]);

/// 启动器能自动安装的加载器；其余的只识别、不安装
export function isSupportedLoader(loader?: string | null): boolean {
  return !loader || SUPPORTED_LOADERS.has(loader);
}

/// Java 长期支持（LTS）大版本：8、11，以及从 17 起每 4 个大版本一个
/// （17 / 21 / 25 / 29…）。
export function isLtsJavaMajor(major: number): boolean {
  return major === 8 || major === 11 || (major >= 17 && (major - 17) % 4 === 0);
}

/// 按 Java 运行时下载筛选开关过滤可选大版本；关闭筛选时保留全部版本。
export function filterJavaRuntimeMajors(majors: number[], ltsOnly: boolean): number[] {
  return ltsOnly ? majors.filter(isLtsJavaMajor) : [...majors];
}

const LOADER_NAMES: Record<string, string> = {
  forge: "Forge",
  neoforge: "NeoForge",
  fabric: "Fabric",
  quilt: "Quilt",
  cleanroom: "Cleanroom",
  liteloader: "LiteLoader",
  unknown: "未知加载器",
};

/// 加载器在界面上的名字。装不了的带「（暂不支持）」，与后端的说明文字一致
export function loaderLabel(loader?: string | null): string {
  if (!loader || loader === "vanilla") return "原版";
  const name = LOADER_NAMES[loader] ?? loader.charAt(0).toUpperCase() + loader.slice(1);
  return isSupportedLoader(loader) ? name : `${name}（暂不支持）`;
}

export function formatDate(iso?: string | null): string {
  if (!iso) return "—";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(
    date.getDate()
  ).padStart(2, "0")}`;
}

export function formatDuration(ms: number): string {
  const total = Math.floor(ms / 1000);
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return minutes > 0 ? `${minutes} 分 ${seconds} 秒` : `${seconds} 秒`;
}

/// 窗口最小化 / 被完全遮挡时跳过这一轮轮询：
/// 定时器本身不销毁，恢复可见后由下一次触发自然刷新，避免积压请求。
export function skipWhenHidden<A extends unknown[]>(fn: (...args: A) => void) {
  return (...args: A) => {
    if (document.hidden) return;
    fn(...args);
  };
}

export interface IconPreset {
  value: string;
  label: string;
  color: string;
}

/// 版本图标预设，版本列表与版本设置共用
export const ICON_PRESETS: IconPreset[] = [
  { value: "auto", label: "自动", color: "#8b9d6f" },
  { value: "grass", label: "草方块", color: "#6f8f5a" },
  { value: "diamond", label: "钻石", color: "#5fa7a0" },
  { value: "gold", label: "黄金", color: "#cf9f45" },
  { value: "redstone", label: "红石", color: "#b8543f" },
  { value: "nether", label: "下界", color: "#7c4a3f" },
  { value: "end", label: "末地", color: "#6f5f86" },
];

export function iconColor(value?: string): string {
  return ICON_PRESETS.find((preset) => preset.value === value)?.color ?? "#8b9d6f";
}

/* ---------- 版本分类 ---------- */

/// 官方清单里的愚人节彩蛋版本（kind 都标成 snapshot，按 id 单独归一档）
export const APRIL_FOOLS_IDS: ReadonlySet<string> = new Set([
  "2.0",
  "15w14a",
  "1.RV-Pre1",
  "20w14infinite",
  "3D Shareware v1.34",
  "22w13oneBlockAtATime",
  "23w13a_or_b",
  "24w14potato",
  "25w14craftmine",
]);

export type VersionFilter = "release" | "snapshot" | "legacy" | "april";

export function matchVersionFilter(kind: string, id: string, target: VersionFilter): boolean {
  switch (target) {
    case "release":
      return kind === "release";
    case "snapshot":
      return kind === "snapshot" && !APRIL_FOOLS_IDS.has(id);
    case "april":
      return APRIL_FOOLS_IDS.has(id);
    case "legacy":
      return kind === "old_alpha" || kind === "old_beta";
  }
}

interface GameVersionKey {
  parts: number[];
  suffix: string;
  numeric: boolean;
}

function parseGameVersion(value: string): GameVersionKey {
  const text = value.trim();
  const match = /^(\d+(?:\.\d+)*)(.*)$/.exec(text);
  if (!match) {
    return { parts: [], suffix: text.toLowerCase(), numeric: false };
  }
  const suffix = match[2].trim().toLowerCase();
  // `24w14a` 这类周快照不是数字版本号，按快照文本处理
  if (suffix.startsWith("w")) {
    return { parts: [], suffix: text.toLowerCase(), numeric: false };
  }
  return {
    parts: match[1].split(".").map(Number),
    suffix,
    numeric: true,
  };
}

/// 比较两个 Minecraft 版本：返回正数表示 a 比 b 新。
/// 支持 `1.21.1`、`1.21` 这类数字版本与带后缀的预览版本。
export function compareGameVersions(a: string, b: string): number {
  const left = parseGameVersion(a);
  const right = parseGameVersion(b);
  if (left.numeric && right.numeric) {
    const length = Math.max(left.parts.length, right.parts.length);
    for (let i = 0; i < length; i += 1) {
      const diff = (left.parts[i] ?? 0) - (right.parts[i] ?? 0);
      if (diff !== 0) return diff;
    }
    // 数字前缀相同：带后缀的预览版比正式版旧
    if (!left.suffix && right.suffix) return 1;
    if (left.suffix && !right.suffix) return -1;
    return left.suffix.localeCompare(right.suffix);
  }
  if (left.numeric) return 1;
  if (right.numeric) return -1;
  return left.suffix.localeCompare(right.suffix);
}

/// 把游戏版本列表按新→旧排序（Modrinth 接口按旧→新返回，直接截取会展示最旧版本）。
export function sortGameVersionsNewestFirst(list: string[]): string[] {
  return [...list].sort((a, b) => compareGameVersions(b, a));
}
