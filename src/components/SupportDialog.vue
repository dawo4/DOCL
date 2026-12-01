<script setup lang="ts">
import { computed } from "vue";
import { openExternal } from "../api";
import { confirmSupportPrompt, dismissSupportPrompt, store } from "../store";
import afdianLogo from "../assets/icons/afdian.png";
import WoodButton from "./WoodButton.vue";
import WoodModal from "./WoodModal.vue";

const AFDIAN_URL = "https://afdian.com/a/dawo4RyOKnmjj";

const launches = computed(() => store.supportPrompt?.launches ?? 0);

/// 「我这就去」：记下已支持，跳转爱发电主页给作者
function goSupport() {
  void confirmSupportPrompt();
  void openExternal(AFDIAN_URL);
}
</script>

<template>
  <WoodModal title="支持 DOCL" :width="430" :z-index="130" @close="dismissSupportPrompt">
    <div class="support">
      <div class="support__hero">
        <img :src="afdianLogo" alt="爱发电" class="support__logo" />
      </div>
      <p class="support__text">
        DOCL 由个人维护，免费、开源、没有广告。你已经启动
        <strong>{{ launches }}</strong> 次了，如果它帮到了你，可以请我喝杯咖啡。
      </p>
      <p class="support__hint">
        赞助完全自愿，所有功能对所有人免费开放，不会因为没赞助而限制速度或体验。
      </p>
    </div>
    <template #footer>
      <div class="support__actions">
        <WoodButton variant="ghost" size="sm" @click="dismissSupportPrompt">下次一定</WoodButton>
        <WoodButton variant="primary" size="sm" @click="goSupport">我这就去</WoodButton>
      </div>
    </template>
  </WoodModal>
</template>

<style scoped>
.support {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.support__hero {
  display: grid;
  place-items: center;
  padding: 14px 0 4px;
}

.support__logo {
  display: block;
  width: 56px;
  height: 56px;
}

.support__text {
  margin: 0;
  font-size: var(--text-base);
  color: var(--ink-soft);
  line-height: 1.7;
}

.support__text strong {
  color: var(--walnut-deep);
}

.support__hint {
  margin: 0;
  font-size: var(--text-sm);
  color: var(--muted);
  line-height: 1.6;
}

.support__actions {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  margin-left: auto;
}
</style>
