<script setup lang="ts">
import { computed, ref } from "vue";
import type { AccountView } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { notify, selectAccount, selectedAccount, store } from "../../store";
import AppIcon from "../AppIcon.vue";
import PlayerAvatar from "../PlayerAvatar.vue";
import WidgetCard from "./WidgetCard.vue";

const props = withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "square" });
const switching = ref(false);

const visibleAccounts = computed(() => {
  const accounts = store.accounts;
  const active = selectedAccount.value;
  if (props.size === "square") {
    if (!active) return accounts.slice(0, 2);
    return [active, ...accounts.filter((item) => item.id !== active.id).slice(0, 1)];
  }
  if (props.size === "wide") {
    const list = accounts.slice(0, 2);
    if (active && !list.some((item) => item.id === active.id)) list.splice(0, 1, active);
    return list;
  }
  return accounts;
});

function accountType(account: AccountView) {
  if (account.kind === "microsoft") return "微软账号";
  if (account.kind === "authlib") return "第三方账号";
  return "离线账号";
}

async function choose(id: string) {
  if (switching.value || selectedAccount.value?.id === id) return;
  switching.value = true;
  try {
    await selectAccount(id);
  } catch (err) {
    notify(`切换账号失败：${String(err)}`, "err");
  } finally {
    switching.value = false;
  }
}
</script>

<template>
  <WidgetCard title="当前账号" :size="size">
    <div v-if="store.accounts.length" class="acc">
      <button
        v-for="account in visibleAccounts"
        :key="account.id"
        class="acc__item"
        :class="{ 'acc__item--active': account.id === selectedAccount?.id }"
        :disabled="switching"
        @click="choose(account.id)"
      >
        <PlayerAvatar :account="account" :size="28" :radius="7" />
        <span class="acc__text">
          <strong>{{ account.name }}</strong>
          <span>{{ accountType(account) }}</span>
        </span>
        <AppIcon
          v-if="account.id === selectedAccount?.id"
          name="check"
          :size="14"
          class="acc__check"
        />
      </button>
    </div>
    <div v-else class="acc__empty">
      <span>还没有账号，可在账号页添加</span>
    </div>
  </WidgetCard>
</template>

<style scoped>
.acc {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.acc__item {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 6px 8px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  background: transparent;
  text-align: left;
  cursor: pointer;
  transition:
    background var(--dur-1) ease,
    border-color var(--dur-1) ease;
}

.acc__item:hover:not(:disabled) {
  border-color: var(--line);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.55));
}

.acc__item--active {
  border-color: color-mix(in srgb, var(--moss) 36%, var(--line));
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.62));
}

.acc__item:disabled {
  opacity: 0.6;
  cursor: default;
}

.acc__text {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  flex: 1;
}

.acc__text strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.acc__text span {
  color: var(--muted);
  font-size: var(--text-xs);
}

.acc__check {
  flex-shrink: 0;
  color: var(--moss-bright);
}

.acc__empty {
  color: var(--muted);
  font-size: var(--text-xs);
}
</style>
