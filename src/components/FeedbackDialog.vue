/// 统一反馈弹窗：自动整理环境信息与崩溃摘要，生成 Markdown，
/// 用户确认后再复制并打开对应 GitHub 表单。
<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { api, openExternal, type FeedbackPrepared } from "../api";
import { notify, store, type FeedbackKind } from "../store";
import AppIcon from "./AppIcon.vue";
import WoodButton from "./WoodButton.vue";
import WoodModal from "./WoodModal.vue";

interface Channel {
  label: string;
  /// GitHub Issue 表单文件名；Discussions 开启后这里可改为分类
  template: string;
}

/// F6 开启 Discussions 前统一走 Issue 表单，避免打开 404 分类
const CHANNELS: Record<FeedbackKind, Channel> = {
  "bug-crash": { label: "崩溃 / 启动失败", template: "bug-crash.yml" },
  "bug-download": { label: "下载失败", template: "bug-download.yml" },
  "bug-other": { label: "问题反馈", template: "bug-other.yml" },
  feature: { label: "功能建议", template: "feature.yml" },
  optimization: { label: "优化建议", template: "optimization.yml" },
  question: { label: "提问求助", template: "question.yml" },
  discussion: { label: "使用讨论", template: "question.yml" },
};

const REPO = "https://github.com/dawo4/DOCL";

const prompt = computed(() => store.feedbackPrompt);
const channel = computed(() => (prompt.value ? CHANNELS[prompt.value.kind] : null));

const prepared = ref<FeedbackPrepared | null>(null);
const loading = ref(false);
const error = ref("");
const includeLog = ref(true);
const exporting = ref(false);
const exportedPath = ref("");

async function exportDiagnostic() {
  if (exporting.value) return;
  const target = prompt.value?.versionId ?? null;
  const date = new Date().toISOString().slice(0, 10);
  let path: string | null = null;
  try {
    path = await saveDialog({
      title: "导出诊断包",
      defaultPath: `DOCL-诊断包-${date}.zip`,
      filters: [{ name: "诊断包 ZIP", extensions: ["zip"] }],
    });
  } catch (err) {
    notify(`选择保存位置失败：${String(err)}`, "err");
    return;
  }
  if (!path) return;
  exporting.value = true;
  try {
    const result = await api.diagnosticExport(target, path, includeLog.value);
    exportedPath.value = result.path;
    notify("诊断包已导出，可拖入 GitHub Issue");
  } catch (err) {
    notify(`导出诊断包失败：${String(err)}`, "err");
  } finally {
    exporting.value = false;
  }
}

/// 请求序号：快速切换反馈类型时只采用最后一次结果，避免旧响应覆盖新内容
let loadSeq = 0;

async function load() {
  const target = prompt.value;
  if (!target) return;
  const seq = ++loadSeq;
  loading.value = true;
  error.value = "";
  exportedPath.value = "";
  prepared.value = null;
  try {
    const result = await api.feedbackPrepare(target.versionId, target.kind, target.logUrl);
    if (seq !== loadSeq) return;
    prepared.value = result;
  } catch (err) {
    if (seq !== loadSeq) return;
    error.value = String(err);
  } finally {
    if (seq === loadSeq) loading.value = false;
  }
}

onMounted(load);

/// 弹窗已经打开时又触发了另一条反馈，需要重新收集环境信息
watch(prompt, (value) => {
  if (value) void load();
});

function close() {
  store.feedbackPrompt = null;
}

function issueUrl(template: string, title?: string) {
  const base = `${REPO}/issues/new?template=${encodeURIComponent(template)}`;
  return title ? `${base}&title=${encodeURIComponent(title)}` : base;
}

async function copyText() {
  const text = prepared.value?.markdown ?? "";
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    notify("反馈内容已复制，粘贴到表单即可");
    return;
  } catch {
    // 剪贴板不可用时退回 textarea + execCommand
  }
  try {
    const area = document.createElement("textarea");
    area.value = text;
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    const copied = document.execCommand("copy");
    document.body.removeChild(area);
    if (!copied) throw new Error("execCommand 复制失败");
    notify("反馈内容已复制，粘贴到表单即可");
  } catch {
    notify("复制失败，请手动选中预览框里的文本复制", "err");
  }
}

function openForm() {
  const current = prompt.value;
  if (!current || !channel.value) return;
  openExternal(issueUrl(channel.value.template, current.title));
}

function searchExisting() {
  openExternal(`${REPO}/issues?q=${encodeURIComponent("is:issue")}`);
}
</script>

<template>
  <WoodModal
    v-if="prompt"
    title="提交反馈"
    :width="720"
    :z-index="140"
    @close="close"
  >
    <div class="feedback">
      <p class="feedback__hint">
        {{ channel?.label }} · 环境信息会自动整理，可先预览再复制；打开 GitHub 表单后粘贴即可。
      </p>

      <div v-if="loading" class="feedback__loading">
        <span class="skeleton" />
        <span class="muted small">正在收集环境信息…</span>
      </div>

      <div v-else-if="error" class="feedback__error">
        <strong>环境信息生成失败</strong>
        <span>{{ error }}</span>
        <label class="feedback__log-option">
          <input v-model="includeLog" type="checkbox" />
          <span>诊断包附带最新日志尾部（最多 200 KB，已脱敏）</span>
        </label>
        <div class="feedback__actions">
          <WoodButton variant="soft" size="sm" @click="load">重试</WoodButton>
          <WoodButton
            variant="ghost"
            size="sm"
            :disabled="exporting"
            @click="exportDiagnostic"
          >
            <AppIcon name="download" :size="14" />
            {{ exporting ? "导出中…" : "导出诊断包" }}
          </WoodButton>
        </div>
        <p v-if="exportedPath" class="feedback__exported mono small">
          已导出：{{ exportedPath }}
        </p>
      </div>

      <template v-else-if="prepared">
        <div class="feedback__env">
          <div class="feedback__row">
            <span>启动器</span>
            <strong>
              DOCL {{ prepared.context.launcher_version }}
              {{ prepared.context.portable ? "· 便携版" : "· 安装版" }}
            </strong>
          </div>
          <div class="feedback__row">
            <span>系统</span>
            <strong>{{ prepared.context.os }} · {{ prepared.context.arch }}</strong>
          </div>
          <div class="feedback__row">
            <span>游戏目录</span>
            <strong class="mono">{{ prepared.context.game_dir }}</strong>
          </div>
          <div class="feedback__row">
            <span>内存 / Java</span>
            <strong>
              {{ prepared.context.total_memory_mb }} MB ·
              {{ prepared.context.java.length ? `${prepared.context.java[0].major}` : "未检测到" }}
            </strong>
          </div>
          <div v-if="prepared.context.crash" class="feedback__row">
            <span>崩溃摘要</span>
            <strong>{{ prepared.context.crash.headline }}</strong>
          </div>
        </div>

        <textarea
          class="feedback__text mono"
          readonly
          spellcheck="false"
          :value="prepared.markdown"
        />

        <div class="feedback__actions">
          <WoodButton variant="primary" size="sm" sheen @click="copyText">
            <AppIcon name="copy" :size="14" />
            复制反馈信息
          </WoodButton>
          <WoodButton variant="soft" size="sm" @click="openForm">
            <AppIcon name="external" :size="14" />
            打开 GitHub 表单
          </WoodButton>
          <WoodButton variant="ghost" size="sm" @click="searchExisting">
            <AppIcon name="search" :size="14" />
            先搜索相似问题
          </WoodButton>
          <WoodButton
            variant="ghost"
            size="sm"
            :disabled="exporting"
            @click="exportDiagnostic"
          >
            <AppIcon name="download" :size="14" />
            {{ exporting ? "导出中…" : "导出诊断包" }}
          </WoodButton>
        </div>
        <label class="feedback__log-option">
          <input v-model="includeLog" type="checkbox" />
          <span>诊断包附带最新日志尾部（最多 200 KB，已脱敏）</span>
        </label>
        <p v-if="exportedPath" class="feedback__exported mono small">
          已导出：{{ exportedPath }}
        </p>

        <p class="feedback__privacy">
          表单与日志链接都是公开的。预览里已隐藏用户目录，请不要再粘贴账号令牌、密码或真实姓名。
        </p>
      </template>
    </div>
  </WoodModal>
</template>

<style scoped>
.feedback {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.feedback__hint {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

.feedback__loading {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 24px 0;
}

.feedback__error {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 16px;
  border: 1px solid var(--line-strong);
  background: var(--panel);
  color: var(--ink-soft);
  font-size: var(--text-sm);
}

.feedback__log-option {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: var(--text-sm);
  color: var(--ink-soft);
  cursor: pointer;
}

.feedback__log-option input {
  accent-color: var(--moss);
}

.feedback__exported {
  margin: 0;
  overflow-wrap: anywhere;
  color: var(--muted);
}

.feedback__env {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  background: var(--panel);
}

.feedback__row {
  display: flex;
  justify-content: space-between;
  gap: 16px;
  font-size: var(--text-sm);
}

.feedback__row > span {
  flex-shrink: 0;
  color: var(--muted);
}

.feedback__row > strong {
  min-width: 0;
  overflow-wrap: anywhere;
  text-align: right;
  color: var(--ink-soft);
  font-weight: 600;
}

.feedback__text {
  width: 100%;
  height: 260px;
  padding: 12px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--paper);
  color: var(--ink);
  font-size: 12.5px;
  line-height: 1.65;
  resize: vertical;
  box-shadow: inset 0 1px 3px rgba(40, 28, 16, 0.12);
}

.feedback__actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}

.feedback__privacy {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}
</style>
