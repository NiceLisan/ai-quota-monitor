<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import {
  getAuditLogs,
  getConfig,
  getPopupPinned,
  getState,
  onStateUpdated,
  quitApp,
  resetCircuitBreaker,
  saveConfig,
  setAutoStart,
  setKillSwitch,
  setPopupPinned,
  setRefreshInterval,
  toggleFloatingBar,
  toggleTaskbar,
  triggerManualRefresh,
} from "./lib/api";
import type { AnchorAuditRecord, AppConfig, DashboardState } from "./lib/types";
import type { UnlistenFn } from "@tauri-apps/api/event";
import AnchorAuditDrawer from "./components/AnchorAuditDrawer.vue";
import FooterControls from "./components/FooterControls.vue";
import HeaderBar from "./components/HeaderBar.vue";
import ProviderCard from "./components/ProviderCard.vue";
import SettingsDrawer from "./components/SettingsDrawer.vue";

const state = ref<DashboardState | null>(null);
const config = ref<AppConfig | null>(null);
const showSettings = ref(false);
const showAudit = ref(false);
const pinned = ref(false);
const auditLogs = ref<AnchorAuditRecord[]>([]);
const nowSecs = ref(Math.floor(Date.now() / 1000));

let tickTimer: number | undefined;
let unlisten: UnlistenFn | undefined;

function applyTheme(theme: string) {
  let effective = theme;
  if (theme === "system") {
    effective = window.matchMedia?.("(prefers-color-scheme: light)").matches ? "light" : "dark";
  }
  document.documentElement.setAttribute("data-theme", effective);
}

const subtitle = computed(() => {
  if (!state.value || state.value.providers.length === 0) return "Gemini · Codex";
  return state.value.providers
    .map((p) => (p.provider_id === "antigravity" ? "Gemini" : p.display_name))
    .join(" · ");
});

const warnThreshold = computed(() => config.value?.ui.alert_thresholds.warn_remaining_percent ?? 20);
const dangerThreshold = computed(() => config.value?.ui.alert_thresholds.danger_remaining_percent ?? 5);

async function handleRefresh() {
  state.value = await triggerManualRefresh();
}

async function handleToggleTaskbar() {
  if (!config.value) return;
  config.value = await toggleTaskbar(!config.value.ui.taskbar_enabled);
}

async function handleToggleFloating() {
  if (!config.value) return;
  config.value = await toggleFloatingBar(!config.value.ui.floating_bar_enabled);
}

async function handleTogglePin() {
  pinned.value = await setPopupPinned(!pinned.value);
}

async function handleAutoStart(enabled: boolean) {
  config.value = await setAutoStart(enabled);
}

async function handleInterval(minutes: number) {
  config.value = await setRefreshInterval(minutes);
}

async function handleSaveConfig(next: AppConfig) {
  config.value = await saveConfig(next);
  applyTheme(config.value.general.theme);
  showSettings.value = false;
}

async function handleOpenAudit() {
  auditLogs.value = await getAuditLogs(30);
  showAudit.value = true;
}

async function handleResetCircuit(providerId: string) {
  await resetCircuitBreaker(providerId);
  state.value = await getState();
}

async function handleDisableKillSwitch() {
  config.value = await setKillSwitch(false);
  state.value = await getState();
}

async function handleQuit() {
  await quitApp();
}

onMounted(async () => {
  const [st, cfg, isPinned] = await Promise.all([getState(), getConfig(), getPopupPinned()]);
  state.value = st;
  config.value = cfg;
  pinned.value = isPinned;
  applyTheme(cfg.general.theme);

  unlisten = await onStateUpdated((next) => {
    state.value = next;
  });

  // Only ticks while popup WebView2 is mounted (zero background CPU when hidden/destroyed)
  tickTimer = window.setInterval(() => {
    nowSecs.value = Math.floor(Date.now() / 1000);
    if (state.value && state.value.manual_refresh_cooldown_secs > 0) {
      state.value.manual_refresh_cooldown_secs -= 1;
    }
  }, 1000);
});

onUnmounted(() => {
  if (tickTimer !== undefined) window.clearInterval(tickTimer);
  if (unlisten) unlisten();
});
</script>

<template>
  <main
    class="relative flex h-full w-full flex-col overflow-hidden rounded-[14px] border border-[var(--border-panel)] bg-[var(--bg-panel)]"
  >
    <HeaderBar
      :subtitle="subtitle"
      :taskbar-enabled="config?.ui.taskbar_enabled ?? true"
      :floating-enabled="config?.ui.floating_bar_enabled ?? false"
      :pinned="pinned"
      :refresh-cooldown-secs="state?.manual_refresh_cooldown_secs ?? 0"
      :is-refreshing="state?.is_refreshing ?? false"
      @refresh="handleRefresh"
      @toggle-taskbar="handleToggleTaskbar"
      @toggle-floating="handleToggleFloating"
      @toggle-pin="handleTogglePin"
      @open-settings="showSettings = true"
    />

    <div
      v-if="state?.kill_switch_active"
      class="mx-3.5 mb-2 flex items-center justify-between rounded-md px-2.5 py-1 text-[10.5px]"
      :style="{ backgroundColor: 'var(--status-warn-bg)', color: 'var(--status-warn)' }"
    >
      <span>自动锚定已全局暂停（熔断开关）</span>
      <button type="button" class="underline" @click="handleDisableKillSwitch">解除</button>
    </div>

    <div class="slim-scroll flex-1 space-y-2.5 overflow-y-auto px-3.5 pb-3">
      <ProviderCard
        v-for="provider in state?.providers ?? []"
        :key="provider.provider_id"
        :snapshot="provider"
        :now-secs="nowSecs"
        :warn-threshold="warnThreshold"
        :danger-threshold="dangerThreshold"
        :codex-anchor-enabled="config?.auto_anchor.codex.enabled ?? false"
        :kill-switch-active="state?.kill_switch_active ?? false"
        @open-audit="handleOpenAudit"
        @reset-circuit="handleResetCircuit(provider.provider_id)"
      />
    </div>

    <FooterControls
      :auto-start="config?.general.auto_start ?? true"
      :refresh-interval-minutes="config?.general.refresh_interval_minutes ?? 15"
      @toggle-auto-start="handleAutoStart"
      @change-interval="handleInterval"
      @quit="handleQuit"
    />

    <SettingsDrawer
      v-if="showSettings && config"
      :config="config"
      @close="showSettings = false"
      @save="handleSaveConfig"
    />

    <AnchorAuditDrawer
      v-if="showAudit"
      :logs="auditLogs"
      @close="showAudit = false"
    />
  </main>
</template>
