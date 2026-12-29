import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { AnchorAuditRecord, AppConfig, DashboardState } from "./types";

function hasTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function getState(): Promise<DashboardState> {
  if (!hasTauriRuntime()) {
    return buildPreviewState();
  }
  return invoke<DashboardState>("get_dashboard_state");
}

export async function getConfig(): Promise<AppConfig> {
  if (!hasTauriRuntime()) {
    return buildPreviewConfig();
  }
  return invoke<AppConfig>("get_app_config");
}

export async function saveConfig(config: AppConfig): Promise<AppConfig> {
  if (!hasTauriRuntime()) return config;
  return invoke<AppConfig>("save_app_config", { config });
}

export async function triggerManualRefresh(): Promise<DashboardState> {
  if (!hasTauriRuntime()) return buildPreviewState();
  return invoke<DashboardState>("trigger_manual_refresh");
}

export async function toggleTaskbar(enabled: boolean): Promise<AppConfig> {
  if (!hasTauriRuntime()) return buildPreviewConfig();
  return invoke<AppConfig>("toggle_taskbar", { enabled });
}

export async function toggleFloatingBar(enabled: boolean): Promise<AppConfig> {
  if (!hasTauriRuntime()) return buildPreviewConfig();
  return invoke<AppConfig>("toggle_floating_bar", { enabled });
}

export async function setAutoStart(enabled: boolean): Promise<AppConfig> {
  if (!hasTauriRuntime()) return buildPreviewConfig();
  return invoke<AppConfig>("set_auto_start", { enabled });
}

export async function setRefreshInterval(minutes: number): Promise<AppConfig> {
  if (!hasTauriRuntime()) return buildPreviewConfig();
  return invoke<AppConfig>("set_refresh_interval", { minutes });
}

export async function setKillSwitch(active: boolean): Promise<AppConfig> {
  if (!hasTauriRuntime()) return buildPreviewConfig();
  return invoke<AppConfig>("set_kill_switch", { active });
}

export async function resetCircuitBreaker(providerId: string): Promise<void> {
  if (!hasTauriRuntime()) return;
  return invoke("reset_circuit_breaker", { providerId });
}

export async function getAuditLogs(limit = 30): Promise<AnchorAuditRecord[]> {
  if (!hasTauriRuntime()) return [];
  return invoke<AnchorAuditRecord[]>("get_anchor_audit_logs", { limit });
}

export async function getPopupPinned(): Promise<boolean> {
  if (!hasTauriRuntime()) return false;
  return invoke<boolean>("get_popup_pinned");
}

export async function setPopupPinned(pinned: boolean): Promise<boolean> {
  if (!hasTauriRuntime()) return pinned;
  return invoke<boolean>("set_popup_pinned", { pinned });
}

export async function startPopupDragging(): Promise<void> {
  if (!hasTauriRuntime()) return;
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  await getCurrentWindow().startDragging();
}

export async function quitApp(): Promise<void> {
  if (!hasTauriRuntime()) return;
  return invoke("quit_app");
}

export async function onStateUpdated(cb: (state: DashboardState) => void): Promise<UnlistenFn> {
  if (!hasTauriRuntime()) {
    return () => {};
  }
  return listen<DashboardState>("state-updated", (ev) => cb(ev.payload));
}

function buildPreviewConfig(): AppConfig {
  return {
    schema_version: 1,
    general: {
      auto_start: true,
      language: "zh-CN",
      theme: "dark",
      refresh_interval_minutes: 15,
      webview_idle_teardown_seconds: 60,
    },
    ui: {
      taskbar_enabled: true,
      taskbar_layout: "compact_2x2",
      taskbar_offset_x: 0,
      taskbar_multi_monitor: "primary_only",
      floating_bar_enabled: false,
      floating_bar_locked: false,
      floating_bar_hide_on_fullscreen: true,
      floating_bar_norm_x: 0.78,
      floating_bar_norm_y: 0.88,
      focus_aware_priority: false,
      alert_thresholds: { warn_remaining_percent: 20, danger_remaining_percent: 5 },
    },
    providers: {
      antigravity: {
        enabled: true,
        loopback_probe_enabled: true,
        preferred_host: "auto",
        show_pools: ["gemini_5h", "gemini_weekly", "claude_gpt_5h", "claude_gpt_weekly"],
      },
      codex: { enabled: true, custom_exe_path: null, show_pools: ["codex_weekly", "codex_5h"] },
      cursor: { enabled: true, show_as_backup: true },
    },
    auto_anchor: {
      kill_switch: false,
      codex: {
        enabled: false,
        target_pools: ["codex_5h", "codex_weekly"],
        prompt: "嗨，今天是什么时间？",
        ephemeral_session: true,
        guard_buffer_seconds: 15,
        jitter_min_seconds: 5,
        jitter_max_seconds: 25,
        human_activity_suppress_seconds: 120,
        quiet_hours: { enabled: false, start: "00:00", end: "07:00" },
        notify_toast: true,
      },
      antigravity: { enabled: false, supported: false },
    },
  };
}

function buildPreviewState(): DashboardState {
  const now = Math.floor(Date.now() / 1000);
  return {
    providers: [
      {
        provider_id: "antigravity",
        display_name: "Gemini (Antigravity)",
        plan_badge: null,
        is_backup: false,
        source_tier: "loopback_ipc",
        source_label: "本机回环",
        captured_at_utc: now - 540,
        status_message: null,
        degraded: false,
        auth_expired: false,
        client_offline: false,
        circuit_open: false,
        last_anchor_at_utc: null,
        last_anchor_outcome: null,
        pools: [
          {
            pool_id: "gemini_5h",
            display_name: "Gemini · 5h额度",
            remaining_percent: 100,
            used_percent: 0,
            window_minutes: 300,
            resets_at_utc: now + 17400,
            state: "active_countdown",
            show_used_percent: false,
          },
          {
            pool_id: "gemini_weekly",
            display_name: "Gemini · 周额度",
            remaining_percent: 100,
            used_percent: 0,
            window_minutes: 10080,
            resets_at_utc: now + 24660,
            state: "active_countdown",
            show_used_percent: false,
          },
          {
            pool_id: "claude_gpt_5h",
            display_name: "Claude/GPT · 5h额度",
            remaining_percent: 100,
            used_percent: 0,
            window_minutes: 300,
            resets_at_utc: null,
            state: "full_standby",
            show_used_percent: false,
          },
          {
            pool_id: "claude_gpt_weekly",
            display_name: "Claude/GPT · 周额度",
            remaining_percent: 100,
            used_percent: 0,
            window_minutes: 10080,
            resets_at_utc: null,
            state: "full_standby",
            show_used_percent: false,
          },
        ],
      },
      {
        provider_id: "codex",
        display_name: "Codex",
        plan_badge: "PROLITE",
        is_backup: false,
        source_tier: "local_jsonl",
        source_label: "本地日志",
        captured_at_utc: now - 540,
        status_message: null,
        degraded: false,
        auth_expired: false,
        client_offline: false,
        circuit_open: false,
        last_anchor_at_utc: null,
        last_anchor_outcome: null,
        pools: [
          {
            pool_id: "codex_weekly",
            display_name: "周额度",
            remaining_percent: 93,
            used_percent: 7,
            window_minutes: 10080,
            resets_at_utc: now + 518400,
            state: "active_countdown",
            show_used_percent: true,
          },
        ],
      },
    ],
    taskbar_summary: {
      items: [
        {
          provider_id: "antigravity",
          short_label: "G",
          remaining_percent: 100,
          degraded: false,
          auth_expired: false,
          is_focused: false,
        },
        {
          provider_id: "codex",
          short_label: "C",
          remaining_percent: 93,
          degraded: false,
          auth_expired: false,
          is_focused: false,
        },
      ],
      soonest_reset_at_utc: now + 17400,
      soonest_reset_pool_label: "Gemini · 5h额度",
      kill_switch_active: false,
      focused_provider: null,
      generated_at_utc: now,
    },
    last_refresh_at_utc: now - 540,
    manual_refresh_cooldown_secs: 0,
    is_refreshing: false,
    is_offline: false,
    kill_switch_active: false,
    focused_provider: null,
  };
}
