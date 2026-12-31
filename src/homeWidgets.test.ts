import { describe, expect, it } from "vitest";
import {
  DEFAULT_HOME_WIDGETS,
  defaultHomeWidgetLayout,
  HOME_WIDGETS,
  moveHomeWidget,
  normalizeHomeWidgetLayout,
  normalizeHomeWidgetSize,
  normalizeHomeWidgets,
  reorderHomeWidget,
  resolveHomeWidgetLayout,
  widgetDefinition,
  type HomeWidgetEntry,
  type HomeWidgetId,
} from "./homeWidgets";

describe("normalizeHomeWidgets", () => {
  it("缺字段时回退到默认组件", () => {
    expect(normalizeHomeWidgets(undefined)).toEqual(DEFAULT_HOME_WIDGETS);
    expect(normalizeHomeWidgets(null)).toEqual(DEFAULT_HOME_WIDGETS);
  });

  it("过滤未知 ID 并去重，保留原顺序", () => {
    expect(normalizeHomeWidgets(["notes", "unknown", "news", "notes"])).toEqual([
      "notes",
      "news",
    ]);
  });

  it("空数组表示玩家主动关闭全部组件，不回退默认值", () => {
    expect(normalizeHomeWidgets([])).toEqual([]);
  });
});

describe("moveHomeWidget", () => {
  it("上下移动组件并返回新数组", () => {
    const source: HomeWidgetId[] = ["news", "downloads", "notes"];
    expect(moveHomeWidget(source, 0, 1)).toEqual(["downloads", "news", "notes"]);
    expect(moveHomeWidget(source, 2, -1)).toEqual(["news", "notes", "downloads"]);
    expect(source).toEqual(["news", "downloads", "notes"]);
  });

  it("越界时保持原顺序", () => {
    const source: HomeWidgetId[] = ["news", "notes"];
    expect(moveHomeWidget(source, 0, -1)).toEqual(source);
    expect(moveHomeWidget(source, 1, 1)).toEqual(source);
  });
});

describe("widgetDefinition", () => {
  it("包含基础组件、联机组件与阶段 C 新组件，不再提供组件栏管理组件", () => {
    const ids = HOME_WIDGETS.map((item) => item.id);
    expect(ids).toEqual([
      "news",
      "downloads",
      "account",
      "notes",
      "terracotta",
      "sakura",
      "servers",
      "playtime",
      "favorites",
      "instances",
      "runtime",
      "logs",
    ]);
    expect(widgetDefinition("notes")?.name).toBe("便签");
    expect(widgetDefinition("news")?.allowedSizes).toEqual(["tall", "large", "full"]);
    expect(widgetDefinition("terracotta")?.name).toBe("陶瓦联机");
    expect(widgetDefinition("sakura")?.name).toBe("樱花联机");
    expect(widgetDefinition("sakura")?.defaultSize).toBe("tall");
    expect(normalizeHomeWidgetSize("sakura", "wide")).toBe("tall");
    expect(normalizeHomeWidgetSize("sakura", "large")).toBe("large");
    expect(widgetDefinition("favorites")?.name).toBe("收藏夹");
    expect(widgetDefinition("runtime")?.name).toBe("运行环境");
    expect(widgetDefinition("manage" as HomeWidgetId)).toBeUndefined();
    // 旧配置里的 manage 作为未知组件被过滤，不再显示
    expect(normalizeHomeWidgets(["news", "manage"])).toEqual(["news"]);
    expect(normalizeHomeWidgetLayout([{ id: "manage", size: "wide" }])).toEqual([]);
  });
});

describe("normalizeHomeWidgetSize", () => {
  it("非法尺寸或组件不支持的尺寸回退默认尺寸", () => {
    expect(normalizeHomeWidgetSize("notes", "tall")).toBe("tall");
    expect(normalizeHomeWidgetSize("notes", "large")).toBe("large");
    expect(normalizeHomeWidgetSize("notes", "wide")).toBe("square");
    expect(normalizeHomeWidgetSize("news", "square")).toBe("large");
    expect(normalizeHomeWidgetSize("news", "wide")).toBe("large");
    expect(normalizeHomeWidgetSize("news", "bad")).toBe("large");
    expect(normalizeHomeWidgetSize("servers", "wide")).toBe("tall");
    expect(normalizeHomeWidgetSize("servers", "tall")).toBe("tall");
    // 陶瓦联机内置创建 / 加入房间表单，过扁的尺寸回退到大号
    expect(normalizeHomeWidgetSize("terracotta", "wide")).toBe("large");
    expect(normalizeHomeWidgetSize("terracotta", "tall")).toBe("tall");
    // 动态组件三档尺寸：纵向瘦高 / 大号长方形 / 占满整栏
    expect(normalizeHomeWidgetSize("news", "tall")).toBe("tall");
    expect(normalizeHomeWidgetSize("news", "large")).toBe("large");
    expect(normalizeHomeWidgetSize("news", "full")).toBe("full");
    expect(normalizeHomeWidgetSize("notes", "full")).toBe("square");
  });
});

describe("normalizeHomeWidgetLayout", () => {
  it("规范化对象数组，过滤未知项并去重", () => {
    expect(
      normalizeHomeWidgetLayout([
        { id: "notes", size: "tall" },
        { id: "unknown", size: "wide" },
        { id: "news", size: "bad" },
        { id: "notes", size: "wide" },
      ])
    ).toEqual([
      { id: "notes", size: "tall" },
      { id: "news", size: "large" },
    ]);
  });

  it("兼容字符串项并按默认尺寸处理", () => {
    expect(normalizeHomeWidgetLayout(["downloads", "account"])).toEqual([
      { id: "downloads", size: "tall" },
      { id: "account", size: "square" },
    ]);
  });
});

describe("resolveHomeWidgetLayout", () => {
  it("优先使用第三版 layout", () => {
    const layout = resolveHomeWidgetLayout({
      home_widgets: ["news"],
      home_widget_layout: [{ id: "notes", size: "tall" }],
    });
    expect(layout).toEqual([{ id: "notes", size: "tall" }]);
  });

  it("layout 为空时从旧 home_widgets 迁移默认尺寸", () => {
    expect(
      resolveHomeWidgetLayout({
        home_widgets: ["terracotta", "playtime"],
        home_widget_layout: [],
      })
    ).toEqual([
      { id: "terracotta", size: "large" },
      { id: "playtime", size: "square" },
    ]);
  });

  it("双字段都为空时保持空组件栏", () => {
    expect(resolveHomeWidgetLayout({ home_widgets: [], home_widget_layout: [] })).toEqual([]);
  });

  it("缺字段时使用默认布局", () => {
    expect(resolveHomeWidgetLayout(undefined)).toEqual(defaultHomeWidgetLayout());
    expect(resolveHomeWidgetLayout({})).toEqual(defaultHomeWidgetLayout());
  });
});

describe("moveHomeWidget with layout entries", () => {
  it("支持拖拽 / 上下移动布局项", () => {
    const source: HomeWidgetEntry[] = [
      { id: "news", size: "large" },
      { id: "notes", size: "tall" },
    ];
    expect(moveHomeWidget(source, 1, -1)).toEqual([
      { id: "notes", size: "tall" },
      { id: "news", size: "large" },
    ]);
  });
});

describe("reorderHomeWidget", () => {
  const source: HomeWidgetEntry[] = [
    { id: "news", size: "large" },
    { id: "notes", size: "tall" },
    { id: "account", size: "square" },
  ];

  it("拖到后面与拖到前面都保持原尺寸", () => {
    expect(reorderHomeWidget(source, "news", "account")).toEqual([
      { id: "notes", size: "tall" },
      { id: "account", size: "square" },
      { id: "news", size: "large" },
    ]);
    expect(reorderHomeWidget(source, "account", "news")).toEqual([
      { id: "account", size: "square" },
      { id: "news", size: "large" },
      { id: "notes", size: "tall" },
    ]);
  });

  it("相同位置或未知 ID 返回原顺序副本", () => {
    expect(reorderHomeWidget(source, "news", "news")).toEqual(source);
    expect(reorderHomeWidget(source, "unknown", "news")).toEqual(source);
  });
});
