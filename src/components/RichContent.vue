<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import MarkdownIt from "markdown-it";
import DOMPurify from "dompurify";
import { openExternal } from "../api";
import { loadProxiedImage } from "../imageCache";

const props = withDefaults(
  defineProps<{
    body: string;
    format?: string;
  }>(),
  { format: "markdown" }
);

const markdown = new MarkdownIt({
  html: true,
  linkify: true,
  breaks: true,
});

const host = ref<HTMLElement | null>(null);
let renderToken = 0;

function sanitize(html: string): string {
  return DOMPurify.sanitize(html, {
    FORBID_TAGS: [
      "script",
      "style",
      "iframe",
      "object",
      "embed",
      "form",
      "input",
      "button",
      "textarea",
      "select",
      "option",
      "link",
      "meta",
      "base",
      "svg",
      "math",
    ],
    FORBID_ATTR: ["style", "id", "class", "srcset", "formaction", "xlink:href"],
  });
}

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

const html = computed(() => {
  const source = (props.body ?? "").trim();
  if (!source) return "";
  if (props.format === "html") return sanitize(source);
  if (props.format === "text") {
    return sanitize(`<p>${escapeHtml(source).replace(/\n/g, "<br>")}</p>`);
  }
  return sanitize(markdown.render(source));
});

async function loadOneImage(img: HTMLImageElement, token: number) {
  const url = img.dataset.proxySrc ?? "";
  if (!url) return;
  try {
    const data = await loadProxiedImage(url);
    if (token !== renderToken) return;
    img.src = data;
    img.classList.remove("rich-content__img--loading");
    img.classList.add("rich-content__img--ready");
  } catch {
    if (token !== renderToken) return;
    img.classList.remove("rich-content__img--loading");
    img.classList.add("rich-content__img--error");
    img.title = "图片加载失败（可能受网络环境影响），点击可在浏览器中打开原图";
  }
}

/// 渲染后把正文里的外链图片改为走后端代理，限制 4 路并发避免一次性打满。
/// 允许重复调用：已分配 proxySrc 的图片沿用原地址重试，不能因为 src 已被清空而误判为非法。
async function hydrateImages() {
  const token = ++renderToken;
  const root = host.value;
  if (!root) return;
  const images = Array.from(root.querySelectorAll<HTMLImageElement>("img"));
  const jobs: HTMLImageElement[] = [];
  for (const img of images) {
    const original = (img.dataset.proxySrc ?? img.getAttribute("src") ?? "").trim();
    img.removeAttribute("src");
    if (!/^https?:\/\//i.test(original)) {
      img.classList.remove("rich-content__img--loading");
      img.classList.add("rich-content__img--error");
      img.title = "图片地址无效";
      continue;
    }
    img.dataset.proxySrc = original;
    img.classList.remove("rich-content__img--error");
    img.classList.add("rich-content__img--loading");
    img.removeAttribute("title");
    jobs.push(img);
  }
  let cursor = 0;
  const worker = async () => {
    while (cursor < jobs.length) {
      const img = jobs[cursor];
      cursor += 1;
      await loadOneImage(img, token);
    }
  };
  await Promise.all(
    Array.from({ length: Math.min(4, jobs.length) }, () => worker())
  );
}

watch(
  html,
  async () => {
    await nextTick();
    void hydrateImages();
  },
  { flush: "post" }
);

onMounted(async () => {
  await nextTick();
  void hydrateImages();
});

onBeforeUnmount(() => {
  renderToken += 1;
});

function handleClick(event: MouseEvent) {
  const target = event.target as HTMLElement | null;
  if (!target) return;
  // 任何情况下都阻止 WebView 跟随链接跳转，外链统一交给系统浏览器
  event.preventDefault();
  if (
    target instanceof HTMLImageElement &&
    target.classList.contains("rich-content__img--error")
  ) {
    const url = target.dataset.proxySrc;
    if (url) void openExternal(url);
    return;
  }
  const anchor = target.closest("a");
  if (!anchor) return;
  const href = (anchor.getAttribute("href") ?? "").trim();
  if (/^https?:\/\//i.test(href)) void openExternal(href);
}
</script>

<template>
  <div ref="host" class="rich-content" @click="handleClick" v-html="html" />
</template>

<style scoped>
.rich-content {
  color: var(--ink-soft);
  font-size: var(--text-base);
  line-height: 1.75;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.rich-content :deep(h1),
.rich-content :deep(h2),
.rich-content :deep(h3),
.rich-content :deep(h4) {
  font-family: var(--font-display);
  color: var(--walnut-deep);
  line-height: 1.3;
  margin: 18px 0 8px;
}

.rich-content :deep(h1) {
  font-size: 22px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--line);
}

.rich-content :deep(h2) {
  font-size: 18px;
}

.rich-content :deep(h3) {
  font-size: 16px;
}

.rich-content :deep(h4) {
  font-size: 14px;
}

.rich-content :deep(p) {
  margin: 8px 0;
}

.rich-content :deep(a) {
  color: var(--moss);
  text-decoration: underline;
  text-underline-offset: 2px;
  cursor: pointer;
}

.rich-content :deep(ul),
.rich-content :deep(ol) {
  margin: 8px 0;
  padding-left: 1.5em;
}

.rich-content :deep(li) {
  margin: 3px 0;
}

.rich-content :deep(code) {
  font-family: var(--font-mono);
  font-size: 0.9em;
  padding: 1px 4px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.rich-content :deep(pre) {
  margin: 10px 0;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
  overflow-x: auto;
}

.rich-content :deep(pre code) {
  padding: 0;
  border: none;
  background: transparent;
}

.rich-content :deep(blockquote) {
  margin: 10px 0;
  padding: 4px 12px;
  border-left: 3px solid var(--moss);
  background: var(--paper-2);
  color: var(--muted);
}

.rich-content :deep(img) {
  display: block;
  max-width: 100%;
  height: auto;
  margin: 10px 0;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--paper-2);
}

.rich-content :deep(img.rich-content__img--loading) {
  min-width: 140px;
  min-height: 84px;
}

/* 加载失败的图片（常见于失效徽章或抽风 CDN）直接隐藏，不显示大块错误占位 */
.rich-content :deep(img.rich-content__img--error) {
  display: none;
}

.rich-content :deep(table) {
  width: 100%;
  margin: 10px 0;
  border-collapse: collapse;
  font-size: var(--text-sm);
}

.rich-content :deep(th),
.rich-content :deep(td) {
  padding: 5px 8px;
  border: 1px solid var(--line);
  text-align: left;
  vertical-align: top;
}

.rich-content :deep(th) {
  background: var(--paper-2);
  color: var(--walnut-deep);
}

.rich-content :deep(hr) {
  margin: 16px 0;
  border: none;
  border-top: 1px solid var(--line);
}
</style>
