<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import AppIcon from "./AppIcon.vue";
import { notify, openCrashDialog, store } from "../store";

type Filter = "all" | "stdout" | "stderr" | "system";

const filters: { value: Filter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "stdout", label: "输出" },
  { value: "stderr", label: "错误" },
  { value: "system", label: "系统" },
];

const filter = ref<Filter>("all");
const keyword = ref("");
const follow = ref(true);
const view = ref<HTMLElement | null>(null);

const counts = computed(() => {
  const result = { all: store.log.length, stdout: 0, stderr: 0, system: 0 };
  for (const item of store.log) {
    if (item.stream === "stderr") result.stderr += 1;
    else if (item.stream === "system") result.system += 1;
    else result.stdout += 1;
  }
  return result;
});

const lines = computed(() => {
  const word = keyword.value.trim().toLowerCase();
  return store.log
    .map((item, index) => ({ ...item, index: index + 1 }))
    .filter((item) => filter.value === "all" || item.stream === filter.value)
    .filter((item) => !word || item.line.toLowerCase().includes(word));
});

async function stick() {
  if (!follow.value) return;
  await nextTick();
  const element = view.value;
  if (element) element.scrollTop = element.scrollHeight;
}

function onScroll() {
  const element = view.value;
  if (!element) return;
  follow.value = element.scrollHeight - element.scrollTop - element.clientHeight < 40;
}

function close() {
  store.logPanel = false;
}

function clear() {
  store.log = [];
  notify("已清空运行日志");
}

async function copyAll() {
  if (!store.log.length) return;
  try {
    await navigator.clipboard.writeText(store.log.map((item) => item.line).join("\n"));
    notify(`已复制 ${store.log.length} 行日志`);
  } catch (err) {
    notify(`复制失败：${String(err)}`, "err");
  }
}

function onKey(event: KeyboardEvent) {
  if (event.key === "Escape" && store.logPanel) close();
}

watch(() => store.log.length, stick);
watch([filter, keyword], stick);
watch(
  () => store.logPanel,
  (open) => {
    if (open) void stick();
  }
);

onMounted(() => window.addEventListener("keydown", onKey));
onBeforeUnmount(() => window.removeEventListener("keydown", onKey));
</script>

<template>
  <teleport to="body">
    <transition name="log-fade">
      <div v-if="store.logPanel" class="log-overlay" @mousedown.self="close">
        <section class="log-panel" role="dialog" aria-label="运行日志">
          <header class="log-head">
            <span class="log-head__mark">
              <AppIcon name="list" :size="15" />
            </span>
            <div class="log-head__text">
              <span class="log-head__title">运行日志</span>
              <span class="log-head__count mono">{{ store.log.length }} 行</span>
            </div>
            <span class="log-head__spacer" />
            <button class="log-tool" @click="openCrashDialog()">
              <AppIcon name="warning" :size="13" />
              崩溃分析
            </button>
            <span class="log-head__divider" />
            <button class="log-icon" title="复制全部日志" aria-label="复制全部日志" @click="copyAll">
              <AppIcon name="copy" :size="15" />
            </button>
            <button class="log-icon" title="清空日志" aria-label="清空日志" @click="clear">
              <AppIcon name="trash" :size="15" />
            </button>
            <button class="log-icon" title="关闭" aria-label="关闭日志" @click="close">
              <AppIcon name="close" :size="15" />
            </button>
          </header>

          <div class="log-bar">
            <div class="log-tabs">
              <button
                v-for="item in filters"
                :key="item.value"
                class="log-tab"
                :class="{ 'log-tab--active': filter === item.value }"
                @click="filter = item.value"
              >
                {{ item.label }}
                <em>{{ counts[item.value] }}</em>
              </button>
            </div>

            <label class="log-search">
              <AppIcon name="search" :size="14" />
              <input
                v-model="keyword"
                type="text"
                placeholder="过滤关键字"
                spellcheck="false"
              />
            </label>

            <button
              class="log-follow"
              :class="{ 'log-follow--on': follow }"
              @click="follow = !follow"
            >
              <span class="log-follow__dot" />
              自动跟随
            </button>
          </div>

          <div ref="view" class="log-view mono" @scroll="onScroll">
            <div v-if="!lines.length" class="log-empty">
              <span class="log-empty__icon">
                <AppIcon name="list" :size="20" />
              </span>
              <span class="log-empty__title">
                {{ store.log.length ? "没有匹配的日志行" : "还没有日志" }}
              </span>
              <span class="log-empty__hint">
                {{
                  store.log.length
                    ? "换个关键字或切回「全部」试试"
                    : "启动游戏或安装版本后，这里会实时显示进程输出"
                }}
              </span>
            </div>

            <div
              v-for="item in lines"
              :key="item.index"
              class="log-line"
              :class="`log-line--${item.stream}`"
            >
              <span class="log-line__no">{{ String(item.index).padStart(4, "0") }}</span>
              <span class="log-line__mark">{{
                item.stream === "stderr" ? "!" : item.stream === "system" ? "›" : "·"
              }}</span>
              <span class="log-line__text">{{ item.line }}</span>
            </div>
          </div>

          <footer class="log-foot">
            <span>{{ lines.length }} / {{ store.log.length }} 行</span>
            <span class="log-foot__state" :class="{ 'log-foot__state--live': store.gameRunning }">
              <span class="log-foot__dot" />
              {{ store.gameRunning ? "游戏运行中" : "进程未运行" }}
            </span>
          </footer>
        </section>
      </div>
    </transition>
  </teleport>
</template>

<style scoped>
.log-overlay {
  position: fixed;
  inset: 0;
  z-index: 96;
  display: grid;
  place-items: center;
  background: rgba(20, 16, 12, 0.45);
  backdrop-filter: blur(4px);
}

/* 面板材质跟随当前主题：浅色主题是纸张，深色主题自动变暗 */
.log-panel {
  position: relative;
  width: min(900px, calc(92vw / var(--ui-scale, 1)));
  height: min(620px, calc(80vh / var(--ui-scale, 1)));
  display: flex;
  flex-direction: column;
  border-style: solid;
  border-width: 2px;
  border-top-color: color-mix(in srgb, var(--frame) 68%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 68%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 76%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 76%, #000);
  border-radius: 2px;
  background: var(--panel);
  box-shadow: var(--shadow-3);
  overflow: hidden;
  animation: log-pop var(--dur-2) var(--ease-out-expo) both;
}

/* 顶部一道苔绿细线，和下载中心面板保持同一套标识 */
.log-panel::before {
  content: "";
  position: absolute;
  inset: 0 0 auto;
  z-index: 1;
  height: 2px;
  background: linear-gradient(90deg, var(--moss), var(--moss-bright));
}

.log-head {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  flex-shrink: 0;
  height: 54px;
  padding: 0 12px 0 14px;
  border-bottom: 1px solid var(--line);
  background: var(--panel-2);
}

.log-head__mark {
  display: grid;
  place-items: center;
  width: 27px;
  height: 27px;
  flex-shrink: 0;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--moss-soft);
  color: var(--moss);
}

.log-head__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.log-head__title {
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.log-head__count {
  font-size: var(--text-xs);
  color: var(--muted);
}

.log-head__spacer {
  flex: 1;
}

.log-head__divider {
  width: 1px;
  height: 18px;
  background: var(--line);
}

.log-tool {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 10px;
  border-radius: 0;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--frame) 60%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 60%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 70%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 70%, #000);
  background: var(--panel);
  color: var(--ink-soft);
  font-size: var(--text-sm);
  transition: border-color var(--dur-1) ease, color var(--dur-1) ease,
    transform var(--dur-1) ease;
}

.log-tool:hover {
  color: var(--walnut-deep);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 72%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 72%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 80%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 80%, #000);
}

.log-tool:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--frame) 80%, #000);
  border-left-color: color-mix(in srgb, var(--frame) 80%, #000);
  border-right-color: color-mix(in srgb, var(--frame) 72%, #fff);
  border-bottom-width: 1px;
  border-bottom-color: color-mix(in srgb, var(--frame) 72%, #fff);
  box-shadow: var(--shadow-inset-soft);
}

.log-icon {
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: 0;
  color: var(--muted);
  transition: background var(--dur-1) ease, color var(--dur-1) ease;
}

.log-icon:hover {
  background: var(--hover);
  color: var(--walnut-deep);
}

.log-bar {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  flex-shrink: 0;
  height: 52px;
  padding: 0 14px;
  border-bottom: 1px solid var(--line);
  background: var(--panel);
}

.log-tabs {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
  padding: 3px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.log-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding: 0 9px;
  border-radius: 1px;
  color: var(--muted);
  font-size: var(--text-sm);
  font-weight: 600;
  transition: color var(--dur-1) ease, background var(--dur-1) ease,
    box-shadow var(--dur-1) ease;
}

.log-tab:hover {
  color: var(--ink);
}

.log-tab em {
  font-style: normal;
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  color: var(--muted);
}

.log-tab--active {
  color: var(--walnut-deep);
  background: var(--panel);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--line-strong) 52%, transparent),
    0 1px 2px rgba(40, 28, 16, 0.08);
}

.log-tab--active em {
  color: var(--moss);
}

.log-search {
  display: flex;
  align-items: center;
  gap: 7px;
  flex: 1;
  min-width: 120px;
  height: 30px;
  padding: 0 10px;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px;
  border-top-color: color-mix(in srgb, var(--line-strong) 66%, #000);
  border-left-color: color-mix(in srgb, var(--line-strong) 66%, #000);
  border-right-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 38%, #fff);
  background: var(--panel-2);
  box-shadow: inset 0 1px 2px rgba(60, 40, 20, 0.1);
  color: var(--muted);
}

.log-search:focus-within {
  border-top-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
}

.log-search input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: none;
  font-size: var(--text-base);
  color: var(--ink);
}

.log-search input::placeholder {
  color: var(--muted);
}

/* 输入框本身去掉了 outline，焦点视觉交给外层容器 */
.log-search:focus-within {
  border-color: color-mix(in srgb, var(--moss) 52%, var(--line-strong));
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--moss) 20%, transparent);
}

.log-follow {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  height: 30px;
  padding: 0 10px;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--frame) 58%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 58%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 68%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 68%, #000);
  background: var(--panel);
  color: var(--muted);
  font-size: var(--text-sm);
  font-weight: 600;
  transition: border-color var(--dur-1) ease, color var(--dur-1) ease,
    transform var(--dur-1) ease, box-shadow var(--dur-1) ease;
}

.log-follow:hover {
  color: var(--ink);
  transform: translateY(-1px);
  border-top-color: color-mix(in srgb, var(--frame) 70%, #fff);
  border-left-color: color-mix(in srgb, var(--frame) 70%, #fff);
  border-right-color: color-mix(in srgb, var(--frame) 78%, #000);
  border-bottom-color: color-mix(in srgb, var(--frame) 78%, #000);
}

.log-follow__dot {
  width: 6px;
  height: 6px;
  border-radius: 0;
  background: var(--line-strong);
}

/* 开启时按进槽里：苔藓底 + 内阴影，和分段切换的选中态一致 */
.log-follow--on,
.log-follow--on:hover {
  background: var(--moss-soft);
  border-top-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 52%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  color: var(--moss);
  transform: translateY(1px);
  box-shadow: var(--shadow-inset-soft);
}

.log-follow--on .log-follow__dot {
  background: var(--moss);
}

.log-view {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 8px 0 12px;
  background: var(--paper-2);
  box-shadow: inset 0 8px 12px -10px rgba(40, 28, 16, 0.22);
  font-size: 11.8px;
  line-height: 1.8;
  color: var(--ink-soft);
}

.log-line {
  display: flex;
  gap: var(--space-3);
  padding: 0 16px 0 14px;
  border-left: 2px solid transparent;
  transition: background var(--dur-1) ease;
}

.log-line:hover {
  background: rgba(var(--accent-rgb), 0.06);
}

.log-line--stderr {
  border-left-color: color-mix(in srgb, var(--danger) 45%, transparent);
}

.log-line--system {
  border-left-color: color-mix(in srgb, var(--moss) 45%, transparent);
}

.log-line__no {
  flex-shrink: 0;
  width: 34px;
  text-align: right;
  color: var(--line-strong);
  user-select: none;
}

.log-line__mark {
  flex-shrink: 0;
  width: 8px;
  text-align: center;
  color: var(--line-strong);
  user-select: none;
}

.log-line__text {
  flex: 1;
  min-width: 0;
  white-space: pre-wrap;
  word-break: break-all;
  user-select: text;
}

.log-line--stderr .log-line__text,
.log-line--stderr .log-line__mark {
  color: var(--danger);
}

.log-line--system .log-line__text,
.log-line--system .log-line__mark {
  color: var(--moss);
  font-weight: 700;
}

.log-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--space-2);
  padding: 60px 20px;
  text-align: center;
}

.log-empty__icon {
  display: grid;
  place-items: center;
  width: 46px;
  height: 46px;
  margin-bottom: 4px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--line-strong) 48%, #fff);
  border-left-color: color-mix(in srgb, var(--line-strong) 48%, #fff);
  border-right-color: color-mix(in srgb, var(--line-strong) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--line-strong) 72%, #000);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--moss);
  box-shadow: 0 4px 10px rgba(40, 28, 16, 0.1);
}

.log-empty__title {
  color: var(--ink-soft);
  font-size: var(--text-lg);
  font-weight: 700;
}

.log-empty__hint {
  color: var(--muted);
  font-size: var(--text-sm);
}

.log-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-shrink: 0;
  height: 32px;
  padding: 0 16px;
  border-top: 1px solid var(--line);
  background: var(--panel);
  color: var(--muted);
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  letter-spacing: 0.04em;
}

.log-foot__state {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
}

.log-foot__dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: var(--line-strong);
}

.log-foot__state--live .log-foot__dot {
  background: var(--moss);
  box-shadow: 0 0 6px rgba(var(--accent-rgb), 0.55);
}

.log-fade-enter-active,
.log-fade-leave-active {
  transition: opacity var(--dur-1) ease;
}

.log-fade-enter-from,
.log-fade-leave-to {
  opacity: 0;
}

@keyframes log-pop {
  from {
    opacity: 0;
    transform: translateY(12px) scale(0.985);
  }
}
</style>
