<script setup lang="ts">
import { computed, reactive, ref } from "vue";
import type { CustomTheme } from "../api";
import ColorPicker from "./ColorPicker.vue";
import WoodButton from "./WoodButton.vue";
import WoodInput from "./WoodInput.vue";
import WoodModal from "./WoodModal.vue";

const props = defineProps<{ theme: CustomTheme; editing: boolean }>();
const emit = defineEmits<{
  save: [theme: CustomTheme];
  close: [];
}>();

type ColorKey =
  | "paper"
  | "panel"
  | "primary"
  | "accent"
  | "title"
  | "text"
  | "muted"
  | "line";

const slots: { key: ColorKey; label: string; hint: string }[] = [
  { key: "paper", label: "页面底色", hint: "窗口与页面的大面积底色" },
  { key: "panel", label: "卡片底色", hint: "卡片、弹窗、输入框的底色" },
  { key: "primary", label: "主色", hint: "实体按钮、链接与主描边" },
  { key: "accent", label: "强调色", hint: "选中态、进度条、分区标记" },
  { key: "title", label: "标题文字", hint: "页面标题与卡片标题" },
  { key: "text", label: "正文文字", hint: "正文与常规内容" },
  { key: "muted", label: "次要文字", hint: "说明、提示与弱化文字" },
  { key: "line", label: "边框线", hint: "分隔线与卡片描边" },
];

const draft = reactive<CustomTheme>({ ...props.theme });
const openKey = ref<ColorKey | null>(null);

/// 和 applyCustomTheme 的判定一致：浅色主色上按钮用深色字
const buttonText = computed(() => {
  const clean = draft.primary.replace("#", "");
  if (!/^[0-9a-f]{6}$/i.test(clean)) return "#fff8ea";
  const num = Number.parseInt(clean, 16);
  const r = (num >> 16) & 255;
  const g = (num >> 8) & 255;
  const b = num & 255;
  return 0.2126 * r + 0.7152 * g + 0.0722 * b > 150 ? "#2b2118" : "#fff8ea";
});

/// 解析 #rgb / #rrggbb 为 RGB，供 WCAG 对比度检测使用
function parseHex(value: string): [number, number, number] | null {
  const clean = value.replace("#", "").trim();
  const full =
    clean.length === 3
      ? clean
          .split("")
          .map((ch) => ch + ch)
          .join("")
      : clean;
  if (!/^[0-9a-f]{6}$/i.test(full)) return null;
  const num = Number.parseInt(full, 16);
  return [(num >> 16) & 255, (num >> 8) & 255, num & 255];
}

function relativeLuminance(value: string): number | null {
  const rgb = parseHex(value);
  if (!rgb) return null;
  const [r, g, b] = rgb.map((channel) => {
    const s = channel / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/// 任一颜色格式非法时返回 null，不能按黑色（亮度 0）误判
function contrastRatio(a: string, b: string): number | null {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  if (la === null || lb === null) return null;
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

const contrastChecks = computed(() => {
  const pairs = [
    { label: "标题 / 卡片", a: draft.title, b: draft.panel, min: 3 },
    { label: "正文 / 卡片", a: draft.text, b: draft.panel, min: 4.5 },
    { label: "正文 / 页面", a: draft.text, b: draft.paper, min: 4.5 },
    { label: "次要文字 / 卡片", a: draft.muted, b: draft.panel, min: 4.5 },
  ];
  return pairs.map(({ a, b, ...item }) => {
    const ratio = contrastRatio(a, b);
    if (ratio === null) {
      return { ...item, ratio: null, ok: true, invalid: true };
    }
    return {
      ...item,
      ratio: Math.round(ratio * 10) / 10,
      ok: ratio >= item.min,
      invalid: false,
    };
  });
});

const lowContrast = computed(() =>
  contrastChecks.value.filter((item) => !item.ok).map((item) => item.label)
);

function toggle(key: ColorKey) {
  openKey.value = openKey.value === key ? null : key;
}

function save() {
  emit("save", { ...draft });
}
</script>

<template>
  <WoodModal
    :title="editing ? '编辑主题' : '添加主题'"
    :width="560"
    :z-index="95"
    @close="emit('close')"
  >
    <div class="editor">
      <div class="editor__preview" :style="{
        '--pv-paper': draft.paper,
        '--pv-panel': draft.panel,
        '--pv-primary': draft.primary,
        '--pv-accent': draft.accent,
        '--pv-title': draft.title,
        '--pv-text': draft.text,
        '--pv-muted': draft.muted,
        '--pv-line': draft.line,
      }">
        <span class="editor__preview-side">
          <i />
          <i />
          <i />
        </span>
        <span class="editor__preview-main">
          <strong>Aa 主题预览</strong>
          <span class="editor__preview-text">正文文字效果</span>
          <span class="editor__preview-row">
            <span class="editor__preview-btn" :style="{ color: buttonText }">按钮</span>
            <span class="editor__preview-tag">选中</span>
          </span>
        </span>
      </div>

      <label class="editor__name">
        <span class="editor__name-label">主题名称</span>
        <WoodInput v-model="draft.name" placeholder="例如：下界要塞" />
      </label>

      <div class="editor__slots">
        <div
          v-for="slot in slots"
          :key="slot.key"
          class="slot"
          :class="{ 'slot--open': openKey === slot.key }"
        >
          <button class="slot__row" @click="toggle(slot.key)">
            <span class="slot__label">{{ slot.label }}</span>
            <span class="slot__chip" :style="{ background: draft[slot.key] }" />
            <span class="slot__hex mono">{{ draft[slot.key] }}</span>
            <span class="slot__hint">{{ slot.hint }}</span>
          </button>
          <div v-if="openKey === slot.key" class="slot__pop">
            <ColorPicker
              :model-value="draft[slot.key]"
              @update:model-value="draft[slot.key] = $event"
            />
          </div>
        </div>
      </div>

      <div class="editor__contrast" :class="{ 'editor__contrast--warn': lowContrast.length > 0 }">
        <div class="editor__contrast-head">
          <strong>对比度检测</strong>
          <span v-if="lowContrast.length === 0">文字与底色对比度良好</span>
          <span v-else>偏低：{{ lowContrast.join("、") }}</span>
        </div>
        <div class="editor__contrast-grid">
          <span
            v-for="item in contrastChecks"
            :key="item.label"
            class="editor__contrast-item"
            :class="{ 'editor__contrast-item--bad': !item.ok }"
          >
            {{ item.label }}
            {{ item.ratio === null ? "颜色格式无效" : `${item.ratio.toFixed(1)}:1` }}
          </span>
        </div>
      </div>

      <p class="editor__note">
        保存后会立即应用并写入设置；其余颜色会按这几个关键色自动派生。
      </p>
    </div>

    <template #footer>
      <WoodButton variant="ghost" size="sm" @click="emit('close')">取消</WoodButton>
      <WoodButton variant="primary" size="sm" @click="save">
        {{ editing ? "保存修改" : "保存主题" }}
      </WoodButton>
    </template>
  </WoodModal>
</template>

<style scoped>
.editor {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

/* 预览：直接把草稿色套进一块迷你界面 */
.editor__preview {
  display: flex;
  height: 92px;
  border-radius: 2px;
  overflow: hidden;
  background: var(--pv-paper);
  border: 1px solid var(--pv-line);
}

.editor__preview-side {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  width: 26%;
  padding: 10px 8px;
  background: color-mix(in srgb, var(--pv-panel) 86%, var(--pv-paper));
  border-right: 1px solid var(--pv-line);
}

.editor__preview-side i {
  height: 6px;
  border-radius: 1px;
  background: color-mix(in srgb, var(--pv-text) 26%, transparent);
}

.editor__preview-side i:first-child {
  background: var(--pv-accent);
}

.editor__preview-main {
  flex: 1;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 7px;
  padding: 0 14px;
  background: var(--pv-panel);
}

.editor__preview-main strong {
  color: var(--pv-title);
  font-size: 15px;
  line-height: 1.2;
}

.editor__preview-text {
  color: var(--pv-text);
  font-size: var(--text-sm);
}

.editor__preview-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-top: 2px;
}

.editor__preview-btn {
  padding: 3px 10px;
  border-radius: 2px;
  background: var(--pv-primary);
  font-size: var(--text-xs);
  font-weight: 700;
  border-bottom: 2px solid color-mix(in srgb, var(--pv-primary) 60%, #000);
}

.editor__preview-tag {
  padding: 2px 8px;
  border-radius: 2px;
  border: 1px solid var(--pv-accent);
  color: var(--pv-accent);
  font-size: var(--text-xs);
  font-weight: 700;
}

.editor__contrast {
  display: grid;
  gap: 6px;
  padding: 8px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.editor__contrast--warn {
  border-color: var(--amber);
  background: color-mix(in srgb, var(--amber) 12%, var(--paper-2));
}

.editor__contrast-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  font-size: var(--text-xs);
  color: var(--ink-soft);
}

.editor__contrast-head strong {
  color: var(--ink);
}

.editor__contrast-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 6px;
}

.editor__contrast-item {
  padding: 2px 6px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel);
  color: var(--moss);
  font-size: 10px;
  font-weight: 700;
}

.editor__contrast-item--bad {
  border-color: var(--amber);
  color: var(--danger);
}

.editor__name {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.editor__name-label {
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--ink-soft);
}

.editor__slots {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

/* 每个色槽一行：点击整行展开调色盘 */
.slot {
  border-radius: 2px;
  border: 1px solid var(--line);
  background: var(--panel-2);
  overflow: hidden;
}

.slot--open {
  border-color: var(--moss);
}

.slot__row {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  width: 100%;
  padding: 7px 10px;
  text-align: left;
}

.slot__label {
  width: 64px;
  flex-shrink: 0;
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--ink-soft);
}

.slot__chip {
  width: 24px;
  height: 24px;
  flex-shrink: 0;
  border-radius: 2px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: rgba(255, 255, 255, 0.55);
  border-left-color: rgba(255, 255, 255, 0.55);
  border-right-color: rgba(0, 0, 0, 0.35);
  border-bottom-color: rgba(0, 0, 0, 0.35);
}

.slot__hex {
  width: 70px;
  flex-shrink: 0;
  font-size: var(--text-sm);
  color: var(--muted);
}

.slot__hint {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-sm);
  color: var(--muted);
}

.slot__pop {
  padding: var(--space-4);
  border-top: 1px dashed var(--line);
  background: var(--paper-2);
}

.editor__note {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
}
</style>
