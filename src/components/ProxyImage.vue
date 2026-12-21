<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import type { ComponentPublicInstance } from "vue";
import { loadProxiedImage } from "../imageCache";

defineOptions({ inheritAttrs: false });

const props = withDefaults(
  defineProps<{
    src?: string | null;
    alt?: string;
    /// 默认等元素进入视口附近再请求，避免图库 / 长页面一次发起大量图片请求
    lazy?: boolean;
  }>(),
  { src: "", alt: "", lazy: true }
);

const dataUrl = ref("");
const failed = ref(false);
const host = ref<HTMLElement | null>(null);

let token = 0;
let observer: IntersectionObserver | null = null;

function disconnectObserver() {
  observer?.disconnect();
  observer = null;
}

async function load() {
  const current = ++token;
  const target = (props.src ?? "").trim();
  dataUrl.value = "";
  failed.value = false;
  if (!/^https?:\/\//i.test(target)) {
    failed.value = true;
    return;
  }
  try {
    const result = await loadProxiedImage(target);
    if (current !== token) return;
    dataUrl.value = result;
  } catch {
    if (current !== token) return;
    failed.value = true;
  }
}

function observeAndLoad() {
  disconnectObserver();
  if (!host.value || typeof IntersectionObserver === "undefined") {
    void load();
    return;
  }
  observer = new IntersectionObserver(
    (entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        disconnectObserver();
        void load();
      }
    },
    { rootMargin: "240px" }
  );
  observer.observe(host.value);
}

async function reset() {
  const current = ++token;
  dataUrl.value = "";
  failed.value = false;
  disconnectObserver();
  const target = (props.src ?? "").trim();
  if (!target) {
    failed.value = true;
    return;
  }
  if (!props.lazy) {
    void load();
    return;
  }
  // 等元素从 img 切回占位节点后再观察，避免把旧节点交给 IntersectionObserver
  await nextTick();
  if (current !== token) return;
  if (host.value) observeAndLoad();
}

function setHost(el: Element | ComponentPublicInstance | null) {
  host.value = el instanceof HTMLElement ? el : null;
}

function onImageError() {
  if (!dataUrl.value) return;
  dataUrl.value = "";
  failed.value = true;
}

onMounted(() => {
  reset();
});

onBeforeUnmount(() => {
  token += 1;
  disconnectObserver();
});

watch(
  () => [props.src, props.lazy],
  () => {
    reset();
  }
);

const stateClass = computed(() =>
  dataUrl.value ? "proxy-img--ready" : failed.value ? "proxy-img--error" : "proxy-img--loading"
);
</script>

<template>
  <component
    :is="dataUrl ? 'img' : 'span'"
    :ref="setHost"
    v-bind="dataUrl ? { ...$attrs, src: dataUrl, alt } : $attrs"
    class="proxy-img"
    :class="stateClass"
    :aria-label="dataUrl ? undefined : failed ? '图片加载失败' : '图片加载中'"
    @error="onImageError"
  />
</template>

<style scoped>
.proxy-img {
  object-fit: cover;
}

.proxy-img--loading,
.proxy-img--error {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  text-align: center;
  font-size: 11px;
  line-height: 1.3;
  color: var(--muted);
  background: var(--paper-2);
}

.proxy-img--loading::after {
  content: "…";
}

.proxy-img--error::after {
  content: "图片加载失败";
  padding: 2px 4px;
}
</style>
