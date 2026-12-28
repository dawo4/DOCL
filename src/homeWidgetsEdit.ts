import { reactive } from "vue";
import {
  defaultHomeWidgetLayout,
  moveHomeWidget,
  normalizeHomeWidgetSize,
  reorderHomeWidget,
  resolveHomeWidgetLayout,
  widgetDefinition,
  type HomeWidgetEntry,
  type HomeWidgetId,
  type HomeWidgetSize,
} from "./homeWidgets";
import { saveConfig, store } from "./store";

/// 组件栏内联编辑会话：draft 只在点「完成」后写回配置，取消直接丢弃
export const homeWidgetsEdit = reactive({
  editing: false,
  saving: false,
  draft: [] as HomeWidgetEntry[],
});

let editSession = 0;

export function beginEdit() {
  editSession += 1;
  homeWidgetsEdit.draft = resolveHomeWidgetLayout(store.config).map((entry) => ({ ...entry }));
  homeWidgetsEdit.saving = false;
  homeWidgetsEdit.editing = true;
}

export function cancelEdit() {
  editSession += 1;
  homeWidgetsEdit.editing = false;
  homeWidgetsEdit.saving = false;
  homeWidgetsEdit.draft = [];
}

export async function saveEdit() {
  if (homeWidgetsEdit.saving) return;
  const session = editSession;
  homeWidgetsEdit.saving = true;
  const next = homeWidgetsEdit.draft.map((entry) => ({ id: entry.id, size: entry.size }));
  const ok = await saveConfig(
    {
      home_widgets: next.map((entry) => entry.id),
      home_widget_layout: next,
    },
    false
  );
  // 保存期间用户已取消或重新进入编辑时，不用旧响应关闭新会话
  if (session !== editSession) return;
  homeWidgetsEdit.saving = false;
  if (ok) {
    homeWidgetsEdit.editing = false;
    homeWidgetsEdit.draft = [];
  }
}

export function resetDraft() {
  homeWidgetsEdit.draft = defaultHomeWidgetLayout();
}

export function addWidget(id: HomeWidgetId) {
  if (homeWidgetsEdit.draft.some((entry) => entry.id === id)) return;
  const def = widgetDefinition(id);
  homeWidgetsEdit.draft.push({ id, size: def?.defaultSize ?? "wide" });
}

export function removeWidget(id: HomeWidgetId) {
  homeWidgetsEdit.draft = homeWidgetsEdit.draft.filter((entry) => entry.id !== id);
}

export function setWidgetSize(id: HomeWidgetId, size: HomeWidgetSize) {
  const entry = homeWidgetsEdit.draft.find((item) => item.id === id);
  if (!entry) return;
  entry.size = normalizeHomeWidgetSize(id, size);
}

export function moveWidget(id: HomeWidgetId, delta: -1 | 1) {
  const index = homeWidgetsEdit.draft.findIndex((entry) => entry.id === id);
  if (index < 0) return;
  homeWidgetsEdit.draft = moveHomeWidget(homeWidgetsEdit.draft, index, delta);
}

export function reorderWidget(fromId: HomeWidgetId, toId: HomeWidgetId) {
  homeWidgetsEdit.draft = reorderHomeWidget(homeWidgetsEdit.draft, fromId, toId);
}
