<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  HOME_WIDGETS,
  resolveHomeWidgetLayout,
  widgetDefinition,
  type HomeWidgetEntry,
  type HomeWidgetId,
  type HomeWidgetSize,
} from "../../homeWidgets";
import {
  addWidget,
  beginEdit,
  cancelEdit,
  homeWidgetsEdit,
  moveWidget,
  reorderWidget,
  removeWidget,
  setWidgetSize,
} from "../../homeWidgetsEdit";
import { store } from "../../store";
import AppIcon from "../AppIcon.vue";
import WoodButton from "../WoodButton.vue";

const SIZE_LABELS: Record<HomeWidgetSize, string> = {
  square: "方形",
  wide: "横向长方形",
  tall: "纵向长方形",
  large: "大号",
  full: "占满整栏",
};
const SIZE_SHORT: Record<HomeWidgetSize, string> = {
  square: "方",
  wide: "横",
  tall: "竖",
  large: "大",
  full: "满",
};

const editing = computed(() => homeWidgetsEdit.editing);

const entries = computed(() => {
  if (!store.config) return [];
  const layout = editing.value ? homeWidgetsEdit.draft : resolveHomeWidgetLayout(store.config);
  return layout.flatMap((entry) => {
    const def = widgetDefinition(entry.id);
    return def ? [{ entry, def }] : [];
  });
});

const availableWidgets = computed(() =>
  HOME_WIDGETS.filter((def) => !entries.value.some((item) => item.entry.id === def.id))
);

function cellClass(entry: HomeWidgetEntry) {
  return `widget-cell--${entry.size}`;
}

/* ---------- 占满整栏：按组件栏实际高度计算行数与行高 ---------- */
const hasFull = computed(() => entries.value.some((item) => item.entry.size === "full"));
const fullRows = ref(3);
const fullRowHeight = ref(168);
const listStyle = computed<Record<string, string>>(() => ({
  "--widget-row-h": `${fullRowHeight.value}px`,
  "--full-rows": String(fullRows.value),
}));

/* ---------- 拖拽排序 ---------- */
const listEl = ref<HTMLElement | null>(null);
const draggingId = ref<HomeWidgetId | null>(null);
const dragOverId = ref<HomeWidgetId | null>(null);
let pointerX = 0;
let pointerY = 0;
let scrollDir = 0;
let scrollFrame: number | null = null;
let dragPointerId: number | null = null;
let dragHandle: HTMLElement | null = null;

function stopAutoScroll() {
  scrollDir = 0;
  if (scrollFrame !== null) {
    cancelAnimationFrame(scrollFrame);
    scrollFrame = null;
  }
}

function cellIdAt(clientX: number, clientY: number): HomeWidgetId | null {
  const el = document.elementFromPoint(clientX, clientY);
  const cell = el?.closest<HTMLElement>(".widget-cell");
  const id = cell?.dataset.widgetId;
  return id ? (id as HomeWidgetId) : null;
}

function updateDragOver() {
  const targetId = cellIdAt(pointerX, pointerY);
  dragOverId.value = targetId && targetId !== draggingId.value ? targetId : null;
}

function autoScrollStep() {
  scrollFrame = null;
  if (!draggingId.value || scrollDir === 0) return;
  const host = scrollHost();
  if (!host) return;
  host.scrollTop += scrollDir * 12;
  updateDragOver();
  if (scrollDir !== 0) scrollFrame = requestAnimationFrame(autoScrollStep);
}

function scrollHost(): HTMLElement | null {
  const el = listEl.value;
  if (!el) return null;
  // 宽屏时列表自身滚动；窄屏上下排列后列表不再滚动，改由页面容器滚动
  if (el.scrollHeight > el.clientHeight + 1) return el;
  return (el.closest(".home") as HTMLElement | null) ?? el;
}

function updateAutoScroll() {
  const el = scrollHost();
  if (!el) {
    stopAutoScroll();
    return;
  }
  const rect = el.getBoundingClientRect();
  const edge = 48;
  const nextDir = pointerY < rect.top + edge ? -1 : pointerY > rect.bottom - edge ? 1 : 0;
  scrollDir = nextDir;
  if (scrollDir !== 0 && scrollFrame === null) {
    scrollFrame = requestAnimationFrame(autoScrollStep);
  } else if (scrollDir === 0) {
    stopAutoScroll();
  }
}

function onPointerMove(event: PointerEvent) {
  if (!draggingId.value) return;
  event.preventDefault();
  pointerX = event.clientX;
  pointerY = event.clientY;
  updateAutoScroll();
  updateDragOver();
}

function onDragKeyDown(event: KeyboardEvent) {
  if (event.key === "Escape" && draggingId.value) {
    event.preventDefault();
    stopDrag(false);
  }
}

function onWindowBlur() {
  stopDrag(false);
}

function stopDrag(commit: boolean) {
  const fromId = draggingId.value;
  const toId = dragOverId.value;
  window.removeEventListener("pointermove", onPointerMove);
  window.removeEventListener("pointerup", onPointerUp);
  window.removeEventListener("pointercancel", onPointerCancel);
  window.removeEventListener("keydown", onDragKeyDown);
  window.removeEventListener("blur", onWindowBlur);
  if (dragHandle && dragPointerId !== null) {
    try {
      dragHandle.releasePointerCapture(dragPointerId);
    } catch {
      // 指针已释放时忽略
    }
  }
  dragHandle = null;
  dragPointerId = null;
  stopAutoScroll();
  draggingId.value = null;
  dragOverId.value = null;
  if (commit && fromId && toId && fromId !== toId) {
    reorderWidget(fromId, toId);
  }
}

function onPointerUp() {
  stopDrag(true);
}

function onPointerCancel() {
  stopDrag(false);
}

function startDrag(event: PointerEvent, id: HomeWidgetId) {
  if (!editing.value || draggingId.value) return;
  if (event.pointerType === "mouse" && event.button !== 0) return;
  event.preventDefault();
  draggingId.value = id;
  dragOverId.value = null;
  pointerX = event.clientX;
  pointerY = event.clientY;
  dragPointerId = event.pointerId;
  dragHandle = event.currentTarget as HTMLElement | null;
  try {
    dragHandle?.setPointerCapture(event.pointerId);
  } catch {
    // 某些环境不支持 pointer capture 时仍由 window 监听兜底
  }
  window.addEventListener("pointermove", onPointerMove, { passive: false });
  window.addEventListener("pointerup", onPointerUp);
  window.addEventListener("pointercancel", onPointerCancel);
  window.addEventListener("keydown", onDragKeyDown);
  window.addEventListener("blur", onWindowBlur);
}

function onHandleKeydown(event: KeyboardEvent, id: HomeWidgetId) {
  if (!event.altKey) return;
  if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
    event.preventDefault();
    moveWidget(id, -1);
  } else if (event.key === "ArrowDown" || event.key === "ArrowRight") {
    event.preventDefault();
    moveWidget(id, 1);
  }
}

watch(
  () => homeWidgetsEdit.editing,
  (value) => {
    if (!value) stopDrag(false);
  }
);

/// 让「占满整栏」的卡片高度刚好等于组件栏可视高度：
/// 按容器高度算出应占几行，再反推每行高度，避免固定行数在底部留下空隙或溢出滚动
function updateFullMetrics() {
  const el = listEl.value;
  if (!el) return;
  const style = getComputedStyle(el);
  const gap = parseFloat(style.rowGap) || 16;
  if (style.overflowY === "visible") {
    // 窄窗口上下排列时由页面滚动，占满方案按固定 3 行展示
    fullRows.value = 3;
    fullRowHeight.value = 168;
    return;
  }
  const height = el.clientHeight;
  if (!height) return;
  const rows = Math.max(2, Math.round((height + gap) / (168 + gap)));
  fullRows.value = rows;
  fullRowHeight.value = Math.max(120, (height - (rows - 1) * gap) / rows);
}

let listObserver: ResizeObserver | undefined;

function observeList() {
  listObserver?.disconnect();
  const el = listEl.value;
  if (!el) return;
  listObserver = new ResizeObserver(() => updateFullMetrics());
  listObserver.observe(el);
  updateFullMetrics();
}

watch(listEl, () => observeList(), { flush: "post" });
onMounted(() => observeList());

onBeforeUnmount(() => {
  listObserver?.disconnect();
  stopDrag(false);
  if (homeWidgetsEdit.editing) cancelEdit();
});
</script>

<template>
  <section
    class="home-widgets"
    :class="{
      'home-widgets--editing': editing,
      'home-widgets--dragging': !!draggingId,
      'home-widgets--saving': homeWidgetsEdit.saving,
    }"
    aria-label="启动台组件栏"
  >
    <div v-if="!store.config" class="home-widgets__loading card">正在读取组件栏…</div>

    <div
      v-else-if="entries.length"
      ref="listEl"
      class="home-widgets__list"
      :class="{ 'home-widgets__list--full': hasFull }"
      :style="listStyle"
    >
      <div
        v-for="item in entries"
        :key="item.entry.id"
        class="widget-cell"
        :class="[
          cellClass(item.entry),
          {
            'widget-cell--dragging': draggingId === item.entry.id,
            'widget-cell--drop': dragOverId === item.entry.id && draggingId !== item.entry.id,
          },
        ]"
        :data-widget-id="item.entry.id"
      >
        <div
          class="widget-cell__content"
          :class="{ 'widget-cell__content--locked': editing }"
          :inert="editing"
        >
          <component :is="item.def.component" :size="item.entry.size" />
        </div>

        <div v-if="editing" class="widget-edit">
          <div class="widget-edit__top">
            <button
              type="button"
              class="widget-edit__handle"
              :aria-label="`拖动 ${item.def.name} 排序，Alt 加方向键调整顺序`"
              title="拖动排序（Alt + 方向键）"
              @pointerdown="startDrag($event, item.entry.id)"
              @keydown="onHandleKeydown($event, item.entry.id)"
            >
              ⋮⋮
            </button>
            <button
              type="button"
              class="widget-edit__remove"
              :aria-label="`移除 ${item.def.name}`"
              title="移除组件"
              @click="removeWidget(item.entry.id)"
            >
              <AppIcon name="close" :size="14" />
            </button>
          </div>
          <div class="widget-edit__sizes" role="group" :aria-label="`${item.def.name} 尺寸`">
            <button
              v-for="size in item.def.allowedSizes"
              :key="size"
              type="button"
              class="size-chip"
              :class="{ 'size-chip--active': item.entry.size === size }"
              :title="SIZE_LABELS[size]"
              :aria-label="`${item.def.name} 设为${SIZE_LABELS[size]}`"
              :aria-pressed="item.entry.size === size"
              @click="setWidgetSize(item.entry.id, size)"
            >
              {{ SIZE_SHORT[size] }}
            </button>
          </div>
        </div>
      </div>
    </div>

    <div v-else-if="editing" class="home-widgets__empty home-widgets__empty--editing card">
      <strong>组件栏是空的</strong>
      <span>从下方组件库添加组件，或点击右上角「恢复默认」。</span>
    </div>

    <div v-else class="home-widgets__empty card">
      <strong>组件栏是空的</strong>
      <span>可以把新闻、下载任务、账号、便签等组件放进来。</span>
      <WoodButton variant="soft" size="sm" @click="beginEdit">添加组件</WoodButton>
    </div>

    <div v-if="editing" class="home-widgets__palette">
      <div class="home-widgets__palette-head">
        <span class="section-title">组件库</span>
        <span class="home-widgets__palette-hint">点击添加到组件栏</span>
      </div>
      <div v-if="availableWidgets.length" class="home-widgets__palette-list">
        <button
          v-for="def in availableWidgets"
          :key="def.id"
          type="button"
          class="palette-item"
          :title="def.description"
          @click="addWidget(def.id)"
        >
          <span class="palette-item__text">
            <strong>{{ def.name }}</strong>
            <span>{{ def.description }}</span>
          </span>
          <AppIcon name="plus" :size="14" />
        </button>
      </div>
      <span v-else class="home-widgets__palette-empty">全部组件都已添加</span>
    </div>
  </section>
</template>

<style scoped>
.home-widgets {
  /* 组件栏独立玻璃参数：覆盖后代的全局玻璃变量，内部条目也一起跟随 */
  --glass-blur: var(--widgets-glass-blur, 18px);
  --glass-alpha: var(--widgets-glass-alpha, 0.62);
  display: flex;
  flex-direction: column;
  gap: 10px;
  flex: 1;
  min-width: 0;
  min-height: 0;
  container-type: inline-size;
}

/* 卡片磨砂效果：模糊设为 0 时自然只保留半透明底色 */
.home-widgets :deep(.card) {
  backdrop-filter: blur(var(--widgets-glass-blur, 18px)) saturate(1.22);
  -webkit-backdrop-filter: blur(var(--widgets-glass-blur, 18px)) saturate(1.22);
}

.home-widgets--dragging {
  cursor: grabbing;
  user-select: none;
}

.home-widgets--saving .widget-edit,
.home-widgets--saving .home-widgets__palette {
  pointer-events: none;
  opacity: 0.65;
}

.home-widgets__list {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  grid-auto-rows: 168px;
  grid-auto-flow: row;
  align-content: start;
  gap: var(--space-4);
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding-right: 2px;
}

/* 含「占满整栏」组件时，行高按容器高度换算，保证占满卡片刚好贴合底部 */
.home-widgets__list--full {
  grid-auto-rows: var(--widget-row-h, 168px);
}

.widget-cell {
  position: relative;
  display: flex;
  min-width: 0;
  min-height: 0;
  transition:
    opacity var(--dur-1) ease,
    outline-color var(--dur-1) ease;
}

.widget-cell__content {
  display: flex;
  flex: 1;
  min-width: 0;
  min-height: 0;
  height: 100%;
  transition:
    opacity var(--dur-1) ease,
    transform var(--dur-1) ease,
    filter var(--dur-1) ease;
}

.widget-cell__content > :deep(*) {
  flex: 1;
  min-width: 0;
  min-height: 0;
  height: 100%;
}

.widget-cell__content--locked {
  pointer-events: none;
  opacity: 0.5;
  filter: saturate(0.75);
}

.widget-cell--dragging {
  opacity: 0.55;
}

.widget-cell--dragging .widget-cell__content {
  transform: scale(0.98);
}

.widget-cell--drop {
  outline: 2px dashed var(--moss-bright);
  outline-offset: 2px;
  border-radius: var(--radius);
}

.widget-cell--square {
  grid-column: span 1;
  grid-row: span 1;
}

.widget-cell--wide {
  grid-column: span 2;
  grid-row: span 1;
}

.widget-cell--tall {
  grid-column: span 1;
  grid-row: span 2;
}

.widget-cell--large {
  grid-column: span 2;
  grid-row: span 2;
}

/* 占满整栏：整栏宽并铺满组件栏可视高度，恢复原版动态面板的大区域 */
.widget-cell--full {
  grid-column: span 2;
  grid-row: span var(--full-rows, 3);
}

/* 编辑浮层：只让手柄、移除和尺寸按钮接收指针事件 */
.widget-edit {
  position: absolute;
  inset: 6px;
  z-index: 2;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 6px;
  pointer-events: none;
}

.widget-edit__top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.widget-edit__handle,
.widget-edit__remove {
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: 1px solid var(--line-strong);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), 0.9);
  color: var(--ink-soft);
  box-shadow:
    inset 0 1px 0 rgba(255, 255, 255, 0.55),
    0 1px 0 rgba(0, 0, 0, 0.14);
  cursor: pointer;
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease,
    color var(--dur-1) ease;
}

.widget-edit__handle {
  width: 32px;
  height: 28px;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: -2px;
  cursor: grab;
  touch-action: none;
}

.widget-edit__handle:active {
  cursor: grabbing;
}

.widget-edit__remove {
  width: 28px;
  height: 28px;
}

.widget-edit__handle:hover,
.widget-edit__remove:hover {
  border-color: var(--line-strong);
  color: var(--walnut-deep);
  background: rgba(var(--glass-rgb), 0.98);
}

.widget-edit__remove:hover {
  color: var(--danger);
}

.widget-edit__sizes {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  pointer-events: auto;
}

.size-chip {
  height: 24px;
  padding: 0 8px;
  border: 1px solid var(--line-strong);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), 0.86);
  color: var(--ink-soft);
  font-size: var(--text-xs);
  font-weight: 700;
  cursor: pointer;
  box-shadow:
    inset 0 1px 0 rgba(255, 255, 255, 0.5),
    0 1px 0 rgba(0, 0, 0, 0.12);
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease,
    color var(--dur-1) ease;
}

.size-chip:hover {
  color: var(--walnut-deep);
  background: rgba(var(--glass-rgb), 0.98);
}

.size-chip--active {
  color: var(--panel);
  border-color: var(--moss);
  background: var(--moss-bright);
}

/* 新闻卡片沿用内部滚动：标题栏固定，只有动态内容区滚动 */
.home-widgets__list :deep(.news) {
  height: 100%;
  min-height: 0;
  max-height: 100%;
  overflow: hidden;
}

.widget-cell--tall :deep(.news) {
  padding: 14px 14px 12px;
}

.home-widgets__list :deep(.news__head) {
  flex-shrink: 0;
}

.home-widgets__list :deep(.news__body) {
  min-height: 0;
}

.home-widgets__empty,
.home-widgets__loading {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 22px 18px;
  border-style: dashed;
  color: var(--muted);
  text-align: center;
  font-size: var(--text-xs);
}

.home-widgets__empty strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.home-widgets__empty--editing {
  padding: 16px;
}

.home-widgets__palette {
  display: flex;
  flex-direction: column;
  gap: 8px;
  flex-shrink: 0;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: var(--radius);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.55));
}

.home-widgets__palette-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.home-widgets__palette-hint,
.home-widgets__palette-empty {
  color: var(--muted);
  font-size: var(--text-xs);
}

.home-widgets__palette-list {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px;
  max-height: 136px;
  overflow-y: auto;
}

.palette-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.62));
  color: var(--ink-soft);
  text-align: left;
  cursor: pointer;
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease;
}

.palette-item:hover {
  border-color: var(--line-strong);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.82));
}

.palette-item__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.palette-item__text strong {
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.palette-item__text span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: var(--text-xs);
}

/* 窄栏宽时退化为单列，保留配置里的尺寸信息，只改变展示 */
@container (max-width: 480px) {
  .home-widgets__list {
    grid-template-columns: minmax(0, 1fr);
    grid-auto-rows: auto;
  }

  .widget-cell {
    grid-column: auto !important;
    grid-row: auto !important;
    min-height: 132px;
  }

  .widget-cell--full {
    min-height: 420px !important;
  }

  .widget-cell__content > :deep(*) {
    height: auto;
  }

  .home-widgets__list :deep(.news) {
    height: auto;
    max-height: 420px;
  }

  .home-widgets__palette-list {
    grid-template-columns: minmax(0, 1fr);
  }
}

/* 窄窗口上下排列时由页面滚动，组件列表不再单独出现滚动条 */
@media (max-width: 760px) {
  .home-widgets__list {
    flex: none;
    overflow-y: visible;
  }
}
</style>
