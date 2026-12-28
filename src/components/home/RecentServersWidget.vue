<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from "vue";
import { api, type ServerEntry, type ServerPingResult } from "../../api";
import type { HomeWidgetSize } from "../../homeWidgets";
import { launchServer, rememberServer, store } from "../../store";
import WoodButton from "../WoodButton.vue";
import WidgetCard from "./WidgetCard.vue";

interface PingState {
  loading: boolean;
  result?: ServerPingResult;
  error?: string;
}

withDefaults(defineProps<{ size?: HomeWidgetSize }>(), { size: "tall" });
const pings = reactive<Record<string, PingState>>({});
const pinging = ref(false);
const joining = ref("");

const servers = computed<ServerEntry[]>(() =>
  [...(store.config?.recent_servers ?? [])]
    .sort((a, b) => b.last_used - a.last_used)
    .slice(0, 3)
);
const serverKey = computed(() => servers.value.map((item) => item.address).join("|"));

function titleOf(server: ServerEntry) {
  const state = pings[server.address];
  if (state?.result?.motd) return state.result.motd;
  return server.address;
}

function lineOf(server: ServerEntry) {
  const state = pings[server.address];
  if (!state || state.loading) return `${server.address} · 查询中…`;
  if (state.error || !state.result) return `${server.address} · 离线或无法连接`;
  const info = state.result;
  const parts = [`${info.players_online}/${info.players_max} 人`, `${info.latency_ms}ms`];
  if (info.version_name) parts.push(info.version_name);
  return parts.join(" · ");
}

let pendingRefresh = false;

async function refresh() {
  if (!servers.value.length) return;
  if (pinging.value) {
    pendingRefresh = true;
    return;
  }
  pinging.value = true;
  try {
    const targets = servers.value.map((item) => item.address);
    for (const address of targets) pings[address] = { loading: true };
    await Promise.all(
      targets.map(async (address) => {
        try {
          pings[address] = { loading: false, result: await api.serverPing(address) };
        } catch (err) {
          pings[address] = { loading: false, error: String(err) };
        }
      })
    );
  } finally {
    pinging.value = false;
    if (pendingRefresh) {
      pendingRefresh = false;
      void refresh();
    }
  }
}

onMounted(() => void refresh());
watch(serverKey, () => void refresh());

async function join(address: string) {
  if (joining.value) return;
  joining.value = address;
  try {
    await rememberServer(address);
    await launchServer(address);
  } finally {
    joining.value = "";
  }
}
</script>

<template>
  <WidgetCard title="最近服务器" :size="size">
    <template #actions>
      <WoodButton variant="ghost" size="sm" :disabled="pinging" @click="refresh">
        {{ pinging ? "查询中…" : "刷新" }}
      </WoodButton>
    </template>

    <div v-if="servers.length" class="srv">
      <div v-for="server in servers" :key="server.address" class="srv__item">
        <div class="srv__text">
          <strong>{{ titleOf(server) }}</strong>
          <span class="mono">{{ lineOf(server) }}</span>
        </div>
        <WoodButton
          variant="soft"
          size="sm"
          :disabled="!!joining"
          @click="join(server.address)"
        >
          {{ joining === server.address ? "连接中…" : "加入" }}
        </WoodButton>
      </div>
    </div>
    <div v-else class="srv__empty">
      还没有服务器记录，可在联机页收藏服务器地址，或在直连加入后自动记录
    </div>
  </WidgetCard>
</template>

<style scoped>
.srv {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.srv__item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 9px;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: rgba(var(--glass-rgb), calc(var(--glass-alpha, 0.62) * 0.42));
}

.srv__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.srv__text strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--walnut-deep);
  font-size: var(--text-base);
}

.srv__text span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
  font-size: var(--text-xs);
}

.srv__empty {
  color: var(--muted);
  font-size: var(--text-xs);
  line-height: 1.5;
}
</style>
