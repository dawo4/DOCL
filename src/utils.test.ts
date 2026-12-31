import { describe, expect, it } from "vitest";
import {
  compareGameVersions,
  formatBytes,
  formatDuration,
  formatSpeed,
  filterJavaRuntimeMajors,
  isHttpUrl,
  isLtsJavaMajor,
  isSupportedLoader,
  loaderLabel,
  matchVersionFilter,
  pageItems,
  parseLanPortFromLog,
  sortGameVersionsNewestFirst,
} from "./utils";

describe("pageItems", () => {
  it("总页数较少时全部展示", () => {
    expect(pageItems(1, 1)).toEqual([1]);
    expect(pageItems(3, 5)).toEqual([1, 2, 3, 4, 5]);
    expect(pageItems(7, 7)).toEqual([1, 2, 3, 4, 5, 6, 7]);
  });

  it("靠前页保留当前页附近与末尾", () => {
    expect(pageItems(1, 20)).toEqual([1, 2, 3, 4, 5, "…", 20]);
    expect(pageItems(3, 20)).toEqual([1, 2, 3, 4, 5, "…", 20]);
  });

  it("中间页两端固定并展开当前页附近", () => {
    expect(pageItems(10, 20)).toEqual([1, "…", 8, 9, 10, 11, 12, "…", 20]);
    expect(pageItems(18, 20)).toEqual([1, "…", 16, 17, 18, 19, 20]);
    expect(pageItems(20, 20)).toEqual([1, "…", 16, 17, 18, 19, 20]);
  });
});

describe("formatBytes", () => {
  it("处理空值与负数", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(-5)).toBe("0 B");
  });

  it("按 1024 进制换算", () => {
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(200 * 1024)).toBe("200 KB");
  });
});

describe("formatSpeed", () => {
  it("没有耗时时不显示速度", () => {
    expect(formatSpeed(1024, 0)).toBe("—");
  });

  it("换算成每秒字节数", () => {
    expect(formatSpeed(1024, 1000)).toBe("1.0 KB/s");
  });
});

describe("formatDuration", () => {
  it("不足一分钟只显示秒", () => {
    expect(formatDuration(5000)).toBe("5 秒");
  });

  it("超过一分钟拆成分与秒", () => {
    expect(formatDuration(65000)).toBe("1 分 5 秒");
  });
});

describe("parseLanPortFromLog", () => {
  it("解析简中与英文局域网提示", () => {
    expect(parseLanPortFromLog("[CHAT] 本地游戏已在端口 61259 上开启")).toBe(61259);
    expect(parseLanPortFromLog("Local game hosted on port 54321")).toBe(54321);
    expect(parseLanPortFromLog("Started on port 25566")).toBe(25566);
  });

  it("忽略无关日志与越界端口", () => {
    expect(parseLanPortFromLog("Joined world")).toBeNull();
    expect(parseLanPortFromLog("本地游戏已在端口 70000 上开启")).toBeNull();
    expect(parseLanPortFromLog("Local game hosted on port 0")).toBeNull();
  });
});

describe("sortGameVersionsNewestFirst", () => {
  it("数字版本按新到旧排序", () => {
    expect(sortGameVersionsNewestFirst(["1.20.1", "1.21.1", "1.8.9", "1.20.10", "1.21"])).toEqual([
      "1.21.1",
      "1.21",
      "1.20.10",
      "1.20.1",
      "1.8.9",
    ]);
  });

  it("预览版与正式版前缀相同时正式版更新", () => {
    expect(compareGameVersions("1.21", "1.21-pre1")).toBeGreaterThan(0);
    expect(sortGameVersionsNewestFirst(["1.21-pre1", "1.21"])).toEqual(["1.21", "1.21-pre1"]);
  });

  it("快照排在正式版本之后", () => {
    expect(compareGameVersions("1.21.1", "24w14a")).toBeGreaterThan(0);
  });
});

describe("matchVersionFilter", () => {
  it("愚人节版本不混进快照", () => {
    expect(matchVersionFilter("snapshot", "25w14craftmine", "snapshot")).toBe(false);
    expect(matchVersionFilter("snapshot", "25w14craftmine", "april")).toBe(true);
    expect(matchVersionFilter("snapshot", "15w14a", "snapshot")).toBe(false);
    expect(matchVersionFilter("snapshot", "15w14a", "april")).toBe(true);
  });

  it("远古版本按 alpha/beta 归类", () => {
    expect(matchVersionFilter("old_beta", "b1.7.3", "legacy")).toBe(true);
    expect(matchVersionFilter("release", "1.21.1", "legacy")).toBe(false);
  });
});

describe("isHttpUrl", () => {
  it("只允许 http(s) 链接", () => {
    expect(isHttpUrl("https://modrinth.com/mod/sodium")).toBe(true);
    expect(isHttpUrl("  http://example.com/a.png ")).toBe(true);
    expect(isHttpUrl("javascript:alert(1)")).toBe(false);
    expect(isHttpUrl("file:///C:/Windows/win.ini")).toBe(false);
    expect(isHttpUrl("data:image/png;base64,AAAA")).toBe(false);
    expect(isHttpUrl("")).toBe(false);
    expect(isHttpUrl(null)).toBe(false);
  });
});

describe("loaderLabel", () => {
  it("原版与常见加载器", () => {
    expect(loaderLabel(undefined)).toBe("原版");
    expect(loaderLabel("vanilla")).toBe("原版");
    expect(loaderLabel("forge")).toBe("Forge");
    expect(loaderLabel("neoforge")).toBe("NeoForge");
  });

  it("装不了的加载器带「暂不支持」，不能显示成原版", () => {
    expect(loaderLabel("cleanroom")).toBe("Cleanroom");
    expect(loaderLabel("liteloader")).toBe("LiteLoader");
    expect(loaderLabel("unknown")).toBe("未知加载器（暂不支持）");
  });
});

describe("isSupportedLoader", () => {
  it("只有能自动安装的才算支持", () => {
    expect(isSupportedLoader("forge")).toBe(true);
    expect(isSupportedLoader("fabric")).toBe(true);
    expect(isSupportedLoader("cleanroom")).toBe(true);
    expect(isSupportedLoader("liteloader")).toBe(true);
    expect(isSupportedLoader("unknown")).toBe(false);
  });
});

describe("Java 运行时版本筛选", () => {
  it("只把 8、11 与 17 之后的 LTS 当成长版本", () => {
    expect(isLtsJavaMajor(8)).toBe(true);
    expect(isLtsJavaMajor(11)).toBe(true);
    expect(isLtsJavaMajor(16)).toBe(false);
    expect(isLtsJavaMajor(17)).toBe(true);
    expect(isLtsJavaMajor(21)).toBe(true);
    expect(isLtsJavaMajor(25)).toBe(true);
    expect(isLtsJavaMajor(29)).toBe(true);
  });

  it("只显示 LTS 时隐藏非 LTS 版本，关闭后恢复全部版本", () => {
    const all = [8, 16, 17, 21, 25];
    expect(filterJavaRuntimeMajors(all, true)).toEqual([8, 17, 21, 25]);
    expect(filterJavaRuntimeMajors(all, false)).toEqual(all);
  });
});
