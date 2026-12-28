<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { api, openExternal, saveSkinDialog, type AuthlibProfile } from "../api";
import AppIcon from "../components/AppIcon.vue";
import IconButton from "../components/IconButton.vue";
import PlayerAvatar from "../components/PlayerAvatar.vue";
import SkinModel from "../components/SkinModel.vue";
import WoodButton from "../components/WoodButton.vue";
import WoodInput from "../components/WoodInput.vue";
import WoodModal from "../components/WoodModal.vue";
import SkinEditorView from "./SkinEditorView.vue";
import {
  beginMsLogin,
  createOffline,
  installCfFile,
  invalidateAvatarSkin,
  loadSelectedSkin,
  notify,
  refreshAccounts,
  refreshConfig,
  removeAccount,
  selectAccount,
  selectedAccount,
  store,
} from "../store";

const name = ref("");
const confirmId = ref<string | null>(null);
/// CustomSkinLoader 导出/安装进行中
const cslBusy = ref(false);
/// 添加账户弹窗：type 选择 → 离线表单，正版直接走微软登录
const addOpen = ref(false);
const offlineOpen = ref(false);

/// 第三方皮肤站（authlib-injector）登录
const thirdOpen = ref(false);
const thirdRoot = ref("https://littleskin.cn/api/yggdrasil");
const thirdUser = ref("");
const thirdPass = ref("");
const thirdBusy = ref(false);
const thirdServerName = ref("");

/// 多角色账号：登录后或已保存账号里选择要使用的角色
const thirdPickOpen = ref(false);
const thirdPickProfiles = ref<AuthlibProfile[]>([]);
const thirdPickSelected = ref("");
const thirdPickBusy = ref(false);
/// 非空表示在已保存的账号里切换角色，为空表示登录后首次选择
const thirdPickAccount = ref("");
/// 皮肤站把令牌绑在当前角色上时，直接刷新会被拒绝；这里要求重新输入邮箱密码
const reloginOpen = ref(false);
const reloginAccountId = ref("");
const reloginProfile = ref<AuthlibProfile | null>(null);
const reloginUser = ref("");
const reloginPass = ref("");
const reloginBusy = ref(false);

/// 常用皮肤站预设，点一下填入地址
const thirdPresets = [
  { label: "LittleSkin", root: "https://littleskin.cn/api/yggdrasil" },
];

async function checkThirdServer() {
  if (!thirdRoot.value.trim()) {
    notify("请填写认证服务器地址", "err");
    return;
  }
  try {
    const meta = await api.authlibMeta(thirdRoot.value.trim());
    thirdRoot.value = meta.root;
    thirdServerName.value = meta.name;
    notify(`已连接：${meta.name}`);
  } catch (err) {
    thirdServerName.value = "";
    notify(String(err), "err");
  }
}

async function loginThird() {
  if (thirdBusy.value) return;
  if (!thirdRoot.value.trim() || !thirdUser.value.trim() || !thirdPass.value) {
    notify("请填写服务器地址、邮箱与密码", "err");
    return;
  }
  thirdBusy.value = true;
  try {
    const result = await api.authlibLogin(
      thirdRoot.value.trim(),
      thirdUser.value.trim(),
      thirdPass.value
    );
    if (result.needs_selection) {
      // 多个角色：先让用户选，选完再落账号
      thirdPickProfiles.value = result.profiles;
      thirdPickSelected.value = result.selected?.id ?? result.profiles[0]?.id ?? "";
      thirdPickAccount.value = "";
      thirdPickOpen.value = true;
      thirdOpen.value = false;
      thirdPass.value = "";
      return;
    }
    await finishThirdLogin(result.account?.name ?? "");
  } catch (err) {
    notify(String(err), "err");
  } finally {
    thirdBusy.value = false;
  }
}

async function finishThirdLogin(accountName: string) {
  await refreshAccounts();
  await refreshConfig();
  thirdOpen.value = false;
  thirdPass.value = "";
  thirdPickOpen.value = false;
  notify(`已登录 ${accountName}`);
}

/// 在已保存的第三方账号里切换角色
function openSwitchProfile() {
  const account = selectedAccount.value;
  if (!account || account.kind !== "authlib" || account.profiles.length < 2) return;
  thirdPickProfiles.value = account.profiles;
  thirdPickSelected.value =
    account.profiles.find((item) => item.id === account.uuid)?.id ??
    account.profiles[0].id;
  thirdPickAccount.value = account.id;
  thirdPickOpen.value = true;
}

async function confirmThirdProfile() {
  if (thirdPickBusy.value || !thirdPickSelected.value) return;
  thirdPickBusy.value = true;
  try {
    if (thirdPickAccount.value) {
      const account = await api.authlibSwitchProfile(
        thirdPickAccount.value,
        thirdPickSelected.value
      );
      await refreshAccounts();
      await refreshConfig();
      invalidateAvatarSkin(account.id);
      thirdPickOpen.value = false;
      notify(`已切换到角色 ${account.name}`);
    } else {
      const result = await api.authlibLoginSelect(thirdPickSelected.value);
      if (!result.account) {
        notify("登录未完成，请重试", "err");
        return;
      }
      await finishThirdLogin(result.account.name);
    }
  } catch (err) {
    const text = String(err);
    // 令牌已经绑定到当前角色：皮肤站不允许直接改绑，转为重新登录再选择
    if (
      thirdPickAccount.value &&
      /已被分配|already has a profile/i.test(text)
    ) {
      reloginAccountId.value = thirdPickAccount.value;
      reloginProfile.value =
        thirdPickProfiles.value.find((item) => item.id === thirdPickSelected.value) ?? null;
      reloginUser.value = "";
      reloginPass.value = "";
      thirdPickOpen.value = false;
      reloginOpen.value = true;
      return;
    }
    notify(text, "err");
  } finally {
    thirdPickBusy.value = false;
  }
}

function closeRelogin() {
  if (reloginBusy.value) return;
  reloginOpen.value = false;
  reloginPass.value = "";
}

/// 重新登录并把账号绑定到目标角色；账号 id 与皮肤缓存保持不变
async function submitRelogin() {
  if (reloginBusy.value || !reloginAccountId.value) return;
  if (!reloginProfile.value) {
    notify("目标角色已失效，请关闭后重新选择", "err");
    reloginOpen.value = false;
    return;
  }
  if (!reloginUser.value.trim() || !reloginPass.value) {
    notify("请填写皮肤站邮箱与密码", "err");
    return;
  }
  reloginBusy.value = true;
  try {
    const account = await api.authlibSwitchProfilePassword(
      reloginAccountId.value,
      reloginProfile.value.id,
      reloginUser.value.trim(),
      reloginPass.value
    );
    // refreshAccounts 内部会重新加载选中账号的皮肤与披风
    await refreshAccounts();
    await refreshConfig();
    invalidateAvatarSkin(account.id);
    reloginOpen.value = false;
    reloginPass.value = "";
    notify(`已切换到角色 ${account.name}`);
  } catch (err) {
    notify(String(err), "err");
  } finally {
    reloginBusy.value = false;
  }
}

const loginVisible = computed(() => store.msLogin !== null);
const code = computed(() => store.msLogin?.code ?? null);
const status = computed(() => store.msLogin?.status ?? "loading");

const skinSource = computed(() => store.accountSkin?.data_url ?? "");
const skinModel = computed(
  () => store.accountSkin?.model ?? selectedAccount.value?.skin_model ?? "classic"
);
/// 账号页披风预览开关，记住用户选择
const showCape = ref(localStorage.getItem("docl.account.capePreview") !== "0");

function toggleCapePreview() {
  showCape.value = !showCape.value;
  localStorage.setItem("docl.account.capePreview", showCape.value ? "1" : "0");
}

const skinSourceLabel = computed(() => {  switch (store.accountSkin?.source) {
    case "local":
      return "本地自定义";
    case "official":
      return "Mojang 官方";
    case "authlib":
      return "皮肤站";
    case "cache":
      return "本地缓存";
    default:
      return "默认皮肤";
  }
});

/// 截图/录屏时把 UUID 换成圆点，避免公开真实账号标识
const privacy = computed(() => import.meta.env.DEV && store.maskIds);

function shortUuid(uuid: string) {
  return privacy.value ? "••••••••" : uuid.slice(0, 8);
}

function fullUuid(uuid: string) {
  return privacy.value ? "••••••••••••••••••••••••••••••••" : uuid;
}

async function addOffline() {
  const value = name.value.trim();
  if (!value) {
    notify("请输入离线用户名", "err");
    return;
  }
  const added = await createOffline(value);
  if (!added) return;
  name.value = "";
  offlineOpen.value = false;
}

function pickAccountType(kind: "offline" | "microsoft" | "authlib") {
  addOpen.value = false;
  if (kind === "offline") {
    offlineOpen.value = true;
  } else if (kind === "authlib") {
    thirdOpen.value = true;
  } else {
    beginMsLogin();
  }
}

function requestDelete(id: string) {
  if (confirmId.value === id) {
    confirmId.value = null;
    removeAccount(id);
  } else {
    confirmId.value = id;
    window.setTimeout(() => {
      if (confirmId.value === id) confirmId.value = null;
    }, 3000);
  }
}

async function pickAccount(id: string) {
  if (id === selectedAccount.value?.id) return;
  await selectAccount(id);
}

async function copyCode() {
  if (!code.value) return;
  try {
    await navigator.clipboard.writeText(code.value.user_code);
    notify("验证码已复制");
  } catch {
    notify("复制失败，请手动选中复制", "err");
  }
}

function openLink() {
  if (code.value) openExternal(code.value.verification_uri);
}

function closeLogin() {
  store.msLogin = null;
}

async function refreshOfficial() {
  await loadSelectedSkin();
  notify("已重新获取皮肤");
}

async function exportSkin() {
  const account = selectedAccount.value;
  if (!account) return;
  if (!store.accountSkin?.data_url) {
    notify("当前没有可导出的皮肤", "err");
    return;
  }
  const path = await saveSkinDialog(`${account.name}-skin.png`);
  if (!path) return;
  try {
    await api.saveAccountSkin(account.id, store.accountSkin.data_url, skinModel.value);
    await api.exportAccountSkin(account.id, path);
    await refreshAccounts();
    await loadSelectedSkin();
    notify("皮肤已导出");
  } catch (err) {
    notify(`导出失败：${String(err)}`, "err");
  }
}

async function clearLocalSkin() {
  const account = selectedAccount.value;
  if (!account) return;
  try {
    await api.clearAccountSkin(account.id);
    await refreshAccounts();
    await loadSelectedSkin();
    notify("已清除本地皮肤覆盖");
  } catch (err) {
    notify(`清除失败：${String(err)}`, "err");
  }
}

/// CustomSkinLoader 的目标实例：手动选择优先，否则跟随启动台选中的版本
const cslTargetId = ref<string | null>(null);
const cslPickerOpen = ref(false);

const cslInstances = computed(() => store.installed.filter((item) => !item.dependency));

const cslTarget = computed(() => {
  const picked = cslTargetId.value;
  if (picked && cslInstances.value.some((item) => item.id === picked)) return picked;
  const selected = store.config?.selected_version;
  if (selected && cslInstances.value.some((item) => item.id === selected)) return selected;
  return cslInstances.value[0]?.id ?? null;
});

function pickCslInstance(id: string) {
  cslTargetId.value = id;
  cslPickerOpen.value = false;
}

/// 把当前皮肤写到目标实例的 CustomSkinLoader/LocalSkin/skins/<用户名>.png
async function exportToCsl() {
  const account = selectedAccount.value;
  if (!account) return;
  const versionId = cslTarget.value;
  if (!versionId) {
    notify("还没有已安装的实例，请先在下载页安装一个版本", "err");
    return;
  }
  if (cslBusy.value) return;
  cslBusy.value = true;
  try {
    const dataUrl = store.accountSkin?.data_url;
    const png = dataUrl?.startsWith("data:") ? dataUrl : null;
    const result = await api.exportSkinToCsl(account.id, versionId, png);
    notify(`已写入 CustomSkinLoader 本地皮肤：${result.path}`);
  } catch (err) {
    notify(`导出到 CustomSkinLoader 失败：${String(err)}`, "err");
  } finally {
    cslBusy.value = false;
  }
}

/// 从 Modrinth 安装与当前实例版本、加载器匹配的 CustomSkinLoader
async function installCustomSkinLoader() {
  const versionId = cslTarget.value;
  if (!versionId) {
    notify("还没有已安装的实例，请先在下载页安装一个版本", "err");
    return;
  }
  if (cslBusy.value) return;
  cslBusy.value = true;
  try {
    const mods = await api.instanceFiles(versionId, "mods");
    const existed = mods.find(
      (item) => !item.is_dir && item.name.toLowerCase().includes("customskinloader")
    );
    if (existed) {
      notify(`当前实例已有 ${existed.name}，如需更新请先在版本页禁用或删除旧文件`, "err");
      return;
    }

    const context = await api.instanceContext(versionId);
    if (!["fabric", "quilt", "forge", "neoforge"].includes(context.loader)) {
      notify(
        "当前实例是原版（没有 Mod 加载器），请先安装 Fabric / Forge / NeoForge / Quilt",
        "err"
      );
      return;
    }
    const files = await api.modrinthFiles("idMHQ4n2", context.game_version, context.loader);
    const file = files.find((item) => item.download_url);
    if (!file?.download_url) {
      notify(
        `没有找到适配 ${context.game_version} · ${context.loader} 的 CustomSkinLoader`,
        "err"
      );
      return;
    }
    void installCfFile(
      versionId,
      "mods",
      file.download_url,
      file.file_name,
      `CustomSkinLoader ${file.name}`
    );
    notify("已加入下载任务，安装完成后重启游戏生效");
  } catch (err) {
    notify(`安装 CustomSkinLoader 失败：${String(err)}`, "err");
  } finally {
    cslBusy.value = false;
  }
}

function editSkin() {
  if (!selectedAccount.value) return;
  store.skinEditorOpen = true;
}

function closeEditor() {
  store.skinEditorOpen = false;
  void loadSelectedSkin();
}

watch(
  () => selectedAccount.value?.id,
  () => {
    void loadSelectedSkin();
  }
);

watch(
  () => store.msLogin?.status,
  (value) => {
    if (value === "ok") {
      window.setTimeout(() => {
        store.msLogin = null;
      }, 1400);
    }
  }
);

onMounted(() => {
  // 每次进账号页都重新取一次皮肤与披风，披风可能在皮肤库里刚切换过
  if (selectedAccount.value) void loadSelectedSkin();
});
</script>

<template>
  <div class="accounts-root">
    <SkinEditorView
      v-if="store.skinEditorOpen && selectedAccount"
      :account="selectedAccount"
      @close="closeEditor"
    />

    <div v-else class="page">
    <div class="accounts-frame card">
      <section class="acc-list">
        <div class="acc-list__head">
          <span class="acc-list__title">账号</span>
          <span class="acc-list__count mono">{{ store.accounts.length }}</span>
        </div>

        <div v-if="!store.accounts.length" class="acc-empty">
          还没有账号，先在下方创建或登录
        </div>

        <div v-else class="acc-rows">
          <button
            v-for="(account, index) in store.accounts"
            :key="account.id"
            class="acc-row"
            :class="{ 'acc-row--active': account.id === selectedAccount?.id }"
            :style="{ '--i': index }"
            @click="pickAccount(account.id)"
          >
            <PlayerAvatar :account="account" :size="34" :radius="2" />
            <span class="acc-row__body">
              <span class="acc-row__name">{{ account.name }}</span>
              <span class="acc-row__meta mono">
                {{
                  account.kind === "microsoft"
                    ? "MSA"
                    : account.kind === "authlib"
                      ? "SKIN"
                      : "OFFLINE"
                }} ·
                {{ shortUuid(account.uuid) }}
              </span>
            </span>
            <IconButton
              icon="trash"
              class="acc-del"
              :label="confirmId === account.id ? '确认移除账号' : '移除账号'"
              variant="ghost"
              :size="26"
              @click.stop="requestDelete(account.id)"
            />
          </button>
        </div>

        <div class="acc-add">
          <WoodButton variant="primary" block sheen @click="addOpen = true">
            <AppIcon name="plus" :size="15" />
            添加账户
          </WoodButton>
        </div>
      </section>

      <section v-if="selectedAccount" class="acc-detail">
        <header class="acc-detail__head">
          <div class="acc-detail__id">
            <span class="acc-detail__label mono">当前账号</span>
            <div class="acc-detail__name-row">
              <h2 class="acc-detail__name">{{ selectedAccount.name }}</h2>
              <span class="tag" :class="{ 'tag--grass': selectedAccount.kind === 'microsoft' }">
                {{
                  selectedAccount.kind === "microsoft"
                    ? "微软账号"
                    : selectedAccount.kind === "authlib"
                      ? "第三方账号"
                      : "离线账号"
                }}
              </span>
              <span class="tag">{{ skinSourceLabel }}</span>
            </div>
          </div>
        </header>

        <div class="acc-detail__uuid mono">{{ fullUuid(selectedAccount.uuid) }}</div>

        <div class="acc-model">
          <div v-if="store.skinLoading" class="acc-model__loading">
            <span class="skeleton" />
            <span class="muted small">正在获取皮肤…</span>
          </div>
          <SkinModel
            v-else
            :skin="skinSource"
            :cape="showCape ? store.accountCape : ''"
            :seed="selectedAccount.uuid"
            :model="skinModel"
            :view="showCape && store.accountCape ? 'back' : 'front'"
            :height="360"
          />
        </div>

        <div class="acc-actions">
          <WoodButton variant="primary" size="sm" sheen @click="editSkin">
            <AppIcon name="image" :size="14" />
            编辑皮肤
          </WoodButton>
          <WoodButton variant="soft" size="sm" @click="exportSkin">
            <AppIcon name="download" :size="14" />
            导出 PNG
          </WoodButton>
          <WoodButton
            v-if="store.accountCape"
            variant="ghost"
            size="sm"
            @click="toggleCapePreview"
          >
            <AppIcon name="layers" :size="14" />
            {{ showCape ? "隐藏披风" : "显示披风" }}
          </WoodButton>
          <WoodButton
            v-if="selectedAccount.kind !== 'offline'"
            variant="soft"
            size="sm"
            @click="refreshOfficial"
          >
            <AppIcon name="refresh" :size="14" />
            刷新皮肤
          </WoodButton>
          <WoodButton
            v-if="selectedAccount.kind === 'authlib' && selectedAccount.profiles.length > 1"
            variant="soft"
            size="sm"
            @click="openSwitchProfile"
          >
            <AppIcon name="user" :size="14" />
            切换角色
          </WoodButton>
          <WoodButton
            v-if="selectedAccount.kind !== 'offline' && store.accountSkin?.source === 'local'"
            variant="ghost"
            size="sm"
            class="acc-actions__danger"
            @click="clearLocalSkin"
          >
            <AppIcon name="trash" :size="13" />
            清除覆盖
          </WoodButton>
        </div>

        <section class="acc-csl">
          <div class="acc-csl__head">
            <span class="acc-csl__title">游戏内皮肤</span>
            <span class="acc-csl__badge mono">CustomSkinLoader</span>
          </div>
          <div class="acc-csl__row">
            <button
              class="acc-csl__target"
              title="选择要写入的实例"
              @click="cslPickerOpen = true"
            >
              <span class="acc-csl__label">目标实例</span>
              <span v-if="cslTarget" class="acc-csl__id mono">{{ cslTarget }}</span>
              <span v-else class="muted">未安装版本</span>
              <AppIcon name="chevron-down" :size="12" />
            </button>
            <div class="acc-csl__buttons">
              <WoodButton
                variant="soft"
                size="sm"
                :disabled="cslBusy"
                title="把当前皮肤写入目标实例的 CustomSkinLoader/LocalSkin/skins 目录"
                @click="exportToCsl"
              >
                写入皮肤
              </WoodButton>
              <WoodButton
                variant="ghost"
                size="sm"
                :disabled="cslBusy"
                title="从 Modrinth 安装与目标实例版本、加载器匹配的 CustomSkinLoader"
                @click="installCustomSkinLoader"
              >
                安装 Mod
              </WoodButton>
            </div>
          </div>
        </section>

        <p class="acc-note">
          离线皮肤默认只在启动器内预览，写入 CustomSkinLoader 后游戏内可见；第三方账号自动读取皮肤站皮肤。
        </p>
      </section>

      <section v-else class="acc-detail acc-detail--empty">
        选择或创建一个账号后，这里会显示 3D 皮肤
      </section>
    </div>

    <WoodModal
      v-if="cslPickerOpen"
      title="CustomSkinLoader 目标实例"
      :width="440"
      @close="cslPickerOpen = false"
    >
      <p class="muted small">皮肤和 Mod 会写入所选实例；默认跟随启动台当前版本。</p>
      <div class="csl-pick-list">
        <button
          v-for="item in cslInstances"
          :key="item.id"
          class="csl-pick"
          :class="{ 'csl-pick--active': item.id === cslTarget }"
          @click="pickCslInstance(item.id)"
        >
          <span class="csl-pick__text">
            <b>{{ item.id }}</b>
            <span class="csl-pick__meta mono">{{ item.game_version }} · {{ item.loader }}</span>
          </span>
          <AppIcon v-if="item.id === cslTarget" name="check" :size="14" />
        </button>
        <p v-if="!cslInstances.length" class="muted small">还没有已安装的版本。</p>
      </div>
    </WoodModal>

    <WoodModal v-if="addOpen" title="添加账户" :width="440" @close="addOpen = false">
      <p class="add-type__hint muted">选择要添加的账户类型。</p>
      <button class="add-type" @click="pickAccountType('offline')">
        <AppIcon name="user" :size="22" />
        <span class="add-type__body">
          <b>离线账户</b>
          <span>使用本地用户名进入游戏。</span>
        </span>
      </button>
      <button class="add-type" @click="pickAccountType('microsoft')">
        <AppIcon name="star" :size="22" />
        <span class="add-type__body">
          <b>正版账户</b>
          <span>通过 Microsoft 账户登录并获取皮肤头像。</span>
        </span>
      </button>
      <button class="add-type" @click="pickAccountType('authlib')">
        <AppIcon name="globe" :size="22" />
        <span class="add-type__body">
          <b>第三方账号</b>
          <span>LittleSkin 等皮肤站，用邮箱密码登录。</span>
        </span>
      </button>
    </WoodModal>

    <WoodModal v-if="thirdOpen" title="第三方账号" :width="460" @close="thirdOpen = false">
      <p class="offline-hint muted">
        通过 authlib-injector 接入皮肤站，登录后启动游戏会自动带上认证参数。
      </p>
      <div class="third-presets">
        <button
          v-for="preset in thirdPresets"
          :key="preset.root"
          class="third-preset"
          :class="{ 'third-preset--active': thirdRoot === preset.root }"
          @click="thirdRoot = preset.root"
        >
          {{ preset.label }}
        </button>
      </div>
      <label class="offline-field">
        <span class="offline-field__label">认证服务器</span>
        <div class="third-server">
          <WoodInput v-model="thirdRoot" mono placeholder="https://example.com/api/yggdrasil" />
          <WoodButton variant="ghost" @click="checkThirdServer">校验</WoodButton>
        </div>
        <span v-if="thirdServerName" class="offline-field__hint muted small">
          已连接 {{ thirdServerName }}
        </span>
      </label>
      <label class="offline-field">
        <span class="offline-field__label">邮箱</span>
        <WoodInput v-model="thirdUser" placeholder="登录皮肤站用的邮箱" />
      </label>
      <label class="offline-field">
        <span class="offline-field__label">密码</span>
        <WoodInput v-model="thirdPass" type="password" placeholder="皮肤站密码" @keyup.enter="loginThird" />
      </label>
      <div class="offline-actions">
        <WoodButton variant="ghost" @click="thirdOpen = false">取消</WoodButton>
        <WoodButton variant="primary" sheen :disabled="thirdBusy" @click="loginThird">
          {{ thirdBusy ? "登录中…" : "登录" }}
        </WoodButton>
      </div>
    </WoodModal>

    <WoodModal
      v-if="thirdPickOpen"
      :title="thirdPickAccount ? '切换角色' : '选择角色'"
      :width="420"
      @close="thirdPickOpen = false"
    >
      <p class="offline-hint muted">
        这个皮肤站账号下有多个角色，选一个用于启动游戏；之后可以在账号页随时切换。
      </p>
      <div class="third-role-list">
        <button
          v-for="profile in thirdPickProfiles"
          :key="profile.id"
          class="third-role"
          :class="{ 'third-role--active': thirdPickSelected === profile.id }"
          @click="thirdPickSelected = profile.id"
        >
          <span class="third-role__name">{{ profile.name }}</span>
          <span class="third-role__uuid mono">{{ profile.id.slice(0, 8) }}</span>
          <span v-if="thirdPickSelected === profile.id" class="tag tag--grass">已选</span>
        </button>
      </div>
      <div class="offline-actions">
        <WoodButton variant="ghost" @click="thirdPickOpen = false">取消</WoodButton>
        <WoodButton
          variant="primary"
          sheen
          :disabled="thirdPickBusy"
          @click="confirmThirdProfile"
        >
          {{ thirdPickBusy ? "处理中…" : "使用这个角色" }}
        </WoodButton>
      </div>
    </WoodModal>

    <WoodModal
      v-if="reloginOpen"
      title="重新登录并切换角色"
      :width="440"
      @close="closeRelogin"
    >
      <p class="offline-hint muted">
        皮肤站不允许把当前令牌直接改绑到角色「{{ reloginProfile?.name || "" }}」。
        请输入该皮肤站的邮箱与密码，重新登录后会绑定到目标角色。
      </p>
      <label class="offline-field">
        <span class="offline-field__label">邮箱</span>
        <WoodInput v-model="reloginUser" placeholder="皮肤站登录邮箱" />
      </label>
      <label class="offline-field">
        <span class="offline-field__label">密码</span>
        <WoodInput
          v-model="reloginPass"
          type="password"
          placeholder="皮肤站密码"
          @keyup.enter="submitRelogin"
        />
      </label>
      <div class="offline-actions">
        <WoodButton variant="ghost" :disabled="reloginBusy" @click="closeRelogin">
          取消
        </WoodButton>
        <WoodButton variant="primary" sheen :disabled="reloginBusy" @click="submitRelogin">
          {{ reloginBusy ? "登录中…" : "登录并切换" }}
        </WoodButton>
      </div>
    </WoodModal>

    <WoodModal v-if="offlineOpen" title="离线账户" :width="440" @close="offlineOpen = false">
      <p class="offline-hint muted">
        如果您尚未拥有正版 Minecraft，请始终优先考虑购入正版
        <a class="offline-hint__link" href="#" @click.prevent="openExternal('https://www.minecraft.net/zh-hans/store/minecraft-java-bedrock-edition-pc')">Minecraft</a>。
      </p>
      <label class="offline-field">
        <span class="offline-field__label">用户名</span>
        <WoodInput v-model="name" placeholder="例如 Steve" @keyup.enter="addOffline" />
      </label>
      <div class="offline-actions">
        <WoodButton variant="ghost" @click="offlineOpen = false">取消</WoodButton>
        <WoodButton variant="primary" sheen @click="addOffline">确定</WoodButton>
      </div>
    </WoodModal>

    <WoodModal v-if="loginVisible" title="微软账号登录" :width="470" @close="closeLogin">
      <div v-if="status === 'loading'" class="login-state">正在向微软申请登录码…</div>

      <div v-else-if="status === 'err'" class="login-state login-state--err">
        <p>{{ store.msLogin?.message }}</p>
        <WoodButton variant="soft" @click="beginMsLogin">重试</WoodButton>
      </div>

      <div v-else-if="status === 'ok'" class="login-state login-state--ok">
        登录成功，正在同步账号信息…
      </div>

      <div v-else class="login-code">
        <p class="muted">在浏览器中打开下面的地址，输入验证码：</p>
        <div class="login-code__row">
          <code class="login-code__code display">{{ code?.user_code }}</code>
          <IconButton icon="copy" label="复制验证码" variant="soft" :size="36" @click="copyCode" />
        </div>
        <p class="login-code__url mono">{{ code?.verification_uri }}</p>
        <WoodButton variant="primary" block sheen @click="openLink">
          <AppIcon name="external" :size="15" />
          打开登录页面
        </WoodButton>
        <p class="muted small">完成后请保持此窗口打开，启动器会自动完成登录。</p>
      </div>
    </WoodModal>
    </div>
  </div>
</template>

<style scoped>
.accounts-frame {
  display: grid;
  grid-template-columns: 300px minmax(0, 1fr);
  /* 固定为视口剩余高度，避免内容把整页撑出滚动条；密度切换时跟着留白变化 */
  height: calc(
    100vh / var(--ui-scale, 1) - var(--topbar-h) - var(--space-page-y) -
      var(--space-page-bottom) - 8px
  );
  min-height: 420px;
  border-radius: 0;
  overflow: hidden;
}

.acc-list {
  display: flex;
  flex-direction: column;
  min-height: 0;
  border-right: 1px solid var(--line);
}

.acc-list__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-shrink: 0;
  height: 42px;
  padding: 0 14px;
  border-bottom: 1px solid var(--line);
}

.acc-list__title {
  font-size: var(--text-lg);
  font-weight: 700;
  color: var(--walnut-deep);
}

.acc-list__count {
  font-size: var(--text-sm);
  color: var(--muted);
}

.acc-empty {
  padding: 28px 14px;
  color: var(--muted);
  font-size: var(--text-base);
}

.acc-rows {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.acc-row {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  width: 100%;
  padding: 9px 12px;
  border-bottom: 1px solid var(--line);
  text-align: left;
  transition: background var(--dur-1) ease;
}

.acc-row:hover {
  background: rgba(var(--accent-rgb), 0.05);
}

.acc-row--active {
  background: rgba(var(--accent-rgb), 0.08);
  box-shadow: inset 2px 0 0 var(--moss);
}

.acc-row__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.acc-row__name {
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.acc-row__meta {
  font-size: 9.5px;
  letter-spacing: 0.04em;
  color: var(--muted);
}

.acc-add {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  flex-shrink: 0;
  padding: var(--space-5);
  border-top: 1px solid var(--line);
}

/* 删除按钮平时完全隐形，悬停行时才浮现红色 */
.acc-del {
  opacity: 0;
  color: var(--muted);
  transition: opacity var(--dur-1) ease, color var(--dur-1) ease, background var(--dur-1) ease;
}

.acc-row:hover .acc-del,
.acc-del:focus-visible {
  opacity: 1;
}

.acc-del:hover:not(:disabled) {
  color: var(--danger);
  background: rgba(190, 92, 70, 0.12);
}

/* ---------- 添加账户弹窗 ---------- */

.add-type__hint {
  margin-bottom: 10px;
  font-size: var(--text-base);
}

.add-type {
  display: flex;
  align-items: center;
  gap: var(--space-5);
  width: 100%;
  --face: var(--panel-2);
  padding: 13px 14px;
  margin-bottom: 8px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 72%, #000);
  border-radius: 2px;
  background: var(--face);
  color: var(--ink);
  text-align: left;
  transition: border-color var(--dur-1) ease, background var(--dur-1) ease,
    transform var(--dur-1) ease, box-shadow var(--dur-1) ease;
}

.add-type:hover {
  --face: var(--hover);
  background: var(--face);
  transform: translateY(-1px);
}

.add-type:active {
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--face) 72%, #000);
  border-left-color: color-mix(in srgb, var(--face) 72%, #000);
  border-right-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.add-type > svg {
  color: var(--walnut);
  flex-shrink: 0;
}

.add-type__body {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.add-type__body b {
  font-size: var(--text-lg);
  color: var(--walnut-deep);
}

.add-type__body span {
  font-size: var(--text-sm);
  color: var(--muted);
}

/* ---------- 离线账户表单 ---------- */

.offline-hint {
  margin-bottom: 14px;
  font-size: var(--text-base);
  line-height: 1.7;
}

.offline-hint__link {
  color: var(--moss);
  text-decoration: underline;
}

.offline-field {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.offline-field__label {
  font-size: var(--text-base);
  font-weight: 600;
  color: var(--ink-soft);
}

.offline-actions {
  display: flex;
  justify-content: flex-end;
  gap: var(--space-3);
  margin-top: 18px;
}

/* ---------- 第三方皮肤站 ---------- */

.offline-field + .offline-field {
  margin-top: 12px;
}

.offline-field__hint {
  font-size: var(--text-sm);
}

.third-presets {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-3);
  margin-bottom: 14px;
}

/* 多角色选择列表 */
.third-role-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  max-height: 320px;
  overflow-y: auto;
  margin-bottom: 14px;
}

.third-role {
  display: flex;
  align-items: center;
  gap: var(--space-4);
  padding: 9px 12px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  text-align: left;
  transition: background var(--dur-1) ease, border-color var(--dur-1) ease;
}

.third-role:hover {
  background: var(--hover);
}

.third-role--active {
  border-color: var(--moss);
  background: var(--moss-soft);
  box-shadow: inset 3px 0 0 var(--moss);
}

.third-role__name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--text-lg);
  font-weight: 600;
  color: var(--ink);
}

.third-role__uuid {
  color: var(--muted);
  font-size: var(--text-sm);
}

.third-preset {
  --face: var(--panel-2);
  padding: 5px 12px;
  border-style: solid;
  border-width: 1px 1px 2px;
  border-top-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-left-color: color-mix(in srgb, var(--face) 52%, #fff);
  border-right-color: color-mix(in srgb, var(--face) 72%, #000);
  border-bottom-color: color-mix(in srgb, var(--face) 72%, #000);
  border-radius: 2px;
  background: var(--face);
  color: var(--walnut);
  font-size: var(--text-base);
  font-weight: 700;
  transition: border-color var(--dur-1) ease, background var(--dur-1) ease,
    transform var(--dur-1) ease, box-shadow var(--dur-1) ease;
}

.third-preset:hover {
  --face: var(--hover);
  background: var(--face);
  transform: translateY(-1px);
}

.third-preset--active,
.third-preset--active:hover {
  background: var(--moss-soft);
  color: var(--moss);
  transform: translateY(1px);
  border-top-color: color-mix(in srgb, var(--moss) 42%, #000);
  border-left-color: color-mix(in srgb, var(--moss) 42%, #000);
  border-right-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-color: color-mix(in srgb, var(--moss) 34%, #fff);
  border-bottom-width: 1px;
  box-shadow: var(--shadow-inset-soft);
}

.third-server {
  display: flex;
  align-items: center;
  gap: var(--space-3);
}

.third-server > :first-child {
  flex: 1;
  min-width: 0;
}

.acc-detail {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  min-width: 0;
  padding: 14px 18px;
  /* 窗口过矮时只让详情列自己滚，整页不再出现滚动条 */
  overflow-y: auto;
}

.acc-detail--empty {
  display: grid;
  place-items: center;
  color: var(--muted);
  font-size: var(--text-base);
}

.acc-detail__head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--space-6);
}

.acc-detail__id {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}

.acc-detail__label {
  font-size: 9.5px;
  letter-spacing: 0.14em;
  color: var(--muted);
}

.acc-detail__name {
  min-width: 0;
  font-size: 26px;
  font-weight: 800;
  line-height: 1.1;
  letter-spacing: -0.02em;
  color: var(--walnut-deep);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.acc-detail__name-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
  min-width: 0;
}

.acc-detail__uuid {
  padding-bottom: 8px;
  border-bottom: 1px solid var(--line);
  color: var(--muted);
  font-size: var(--text-xs);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.acc-model {
  display: flex;
  align-items: center;
  justify-content: center;
  flex: 1 1 auto;
  min-height: 180px;
}

/* BlockHelm 式：预览浮在页面上，不套框不铺底 */
.acc-model :deep(.skin-model) {
  border: none;
  border-radius: 0;
  background: transparent;
  /* 高度交给剩余空间，窗口变矮时模型跟着缩小而不是把页面撑高 */
  height: 100% !important;
  width: 100%;
}

.acc-model__loading {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--space-4);
  width: 100%;
  height: 100%;
  min-height: 180px;
  border: 1px solid var(--line);
  background: rgba(var(--glass-rgb), 0.3);
}

.acc-model__loading .skeleton {
  width: 120px;
  height: 160px;
}

.acc-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-3);
  padding-top: 10px;
  border-top: 1px solid var(--line);
}

/* 破坏性操作推到最右，平时和普通按钮一样轻，悬停才变红 */
.acc-actions__danger {
  margin-left: auto;
}

.acc-actions__danger:hover {
  color: var(--danger);
}

/* CustomSkinLoader 目标实例：默认跟随启动台，可手动改 */
.acc-csl {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
  padding: 10px 11px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
}

.acc-csl__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: var(--space-4);
}

.acc-csl__title {
  font-size: var(--text-base);
  font-weight: 700;
  color: var(--ink);
}

.acc-csl__badge {
  font-size: 9.5px;
  letter-spacing: 0.06em;
  color: var(--muted);
}

.acc-csl__row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--space-3);
}

.acc-csl__target {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
  height: 28px;
  padding: 0 9px;
  border: 1px solid var(--line-strong);
  border-radius: 2px;
  background: var(--panel);
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-weight: 600;
}

.acc-csl__target:hover {
  color: var(--moss);
  border-color: var(--moss);
}

.acc-csl__label {
  color: var(--muted);
  font-weight: 500;
}

.acc-csl__id {
  max-width: 170px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.acc-csl__buttons {
  display: flex;
  gap: var(--space-2);
  margin-left: auto;
}

.csl-pick-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  max-height: 320px;
  overflow-y: auto;
}

.csl-pick {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-4);
  padding: 9px 10px;
  border: 1px solid var(--line);
  border-radius: 2px;
  background: var(--panel-2);
  color: var(--ink);
  text-align: left;
}

.csl-pick:hover {
  border-color: var(--moss);
}

.csl-pick--active {
  border-color: var(--moss);
  background: var(--moss-soft);
}

.csl-pick__text {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.csl-pick__meta {
  font-size: var(--text-xs);
  color: var(--muted);
}

.acc-note {
  color: var(--muted);
  font-size: var(--text-sm);
  line-height: 1.6;
}

.login-state {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 14px;
  padding: 20px 6px;
  text-align: center;
  color: var(--ink-soft);
}

.login-state--err {
  color: var(--danger);
}

.login-state--ok {
  color: var(--moss);
  font-weight: 700;
}

.login-code {
  display: flex;
  flex-direction: column;
  gap: var(--space-5);
}

.login-code__row {
  display: flex;
  align-items: center;
  gap: var(--space-4);
}

.login-code__code {
  flex: 1;
  height: 54px;
  display: grid;
  place-items: center;
  border-radius: 0;
  background: var(--panel-2);
  border: 1px dashed var(--line-strong);
  font-size: 26px;
  letter-spacing: 0.24em;
  color: var(--walnut-deep);
  user-select: text;
}

.login-code__url {
  font-size: var(--text-base);
  color: var(--ink-soft);
  word-break: break-all;
  user-select: text;
}

@media (max-width: 1080px) {
  .accounts-frame {
    grid-template-columns: 264px minmax(0, 1fr);
  }
}
</style>
