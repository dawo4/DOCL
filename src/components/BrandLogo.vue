<script setup lang="ts">
withDefaults(
  defineProps<{
    /// 方块标记边长（px）
    size?: number;
    /// 标记与文字的间距（px）
    gap?: number;
    /// DOCL 文字字号
    nameSize?: string;
  }>(),
  { size: 30, gap: 9, nameSize: "var(--text-xl)" }
);
</script>

<template>
  <div
    class="brand"
    :style="{
      '--mark-size': `${size}px`,
      '--mark-gap': `${gap}px`,
      '--name-size': nameSize,
    }"
  >
    <span class="brand__mark" aria-hidden="true">
      <span class="brand__letter">D</span>
    </span>
    <strong class="brand__name">DOCL</strong>
  </div>
</template>

<style scoped>
.brand {
  display: flex;
  align-items: center;
  gap: var(--mark-gap);
}

/* 品牌标记：苔藓绿到木色的一块铜牌，中间压一个 D，跟随主题变量变色 */
.brand__mark {
  width: var(--mark-size);
  height: var(--mark-size);
  display: grid;
  place-items: center;
  border-radius: 2px;
  background: linear-gradient(160deg, var(--moss) 0 46%, var(--walnut) 46% 100%);
  border: 1px solid var(--walnut-deep);
  box-shadow:
    0 2px 7px rgba(70, 48, 26, 0.26),
    0 1px 0 rgba(255, 255, 255, 0.35) inset;
  position: relative;
  flex-shrink: 0;
  transition: transform var(--dur-3) var(--ease-out-expo);
}

.brand__mark::after {
  content: "";
  position: absolute;
  inset: calc(var(--mark-size) * 0.13);
  border: 1px solid rgba(255, 253, 246, 0.26);
  border-radius: 4px;
}

.brand__letter {
  position: relative;
  z-index: 1;
  font-family: var(--font-display);
  font-size: calc(var(--mark-size) * 0.53);
  font-weight: 700;
  line-height: 1;
  color: #fff8ea;
  text-shadow: 0 1px 2px rgba(0, 0, 0, 0.38);
}

.brand:hover .brand__mark {
  transform: rotate(-3deg) scale(1.04);
}

.brand__name {
  font-family: var(--font-display);
  font-size: var(--name-size);
  letter-spacing: 0.08em;
  color: var(--walnut-deep);
}
</style>
