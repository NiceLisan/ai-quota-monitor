export type ProviderId = "antigravity" | "codex" | "cursor";

export type PoolLifecycleState =
  | "active_countdown"
  | "full_standby"
  | "window_expired_pending"
  | "anchoring"
  | "degraded_cache"
  | "auth_expired"
  | "client_offline"
  | "circuit_open"
  | "unknown";

export type ThemeMode = "dark" | "light" | "system";
export type TaskbarLayout = "compact_2x2" | "single_line" | "vertical";
export type MultiMonitorMode = "primary_only" | "all_monitors";
export type PreferredHost = "auto" | "desktop_app" | "ide";

export interface QuotaPoolSnapshot {
  pool_id: string;
  display_name: string;
  remaining_percent: number;
  used_percent: number | null;
  window_minutes: number | null;
  resets_at_utc: number | null;
  state: PoolLifecycleState;
  show_used_percent: boolean;
}

export interface ProviderSnapshot {
  provider_id: ProviderId;
  display_name: string;
  plan_badge: string | null;
  is_backup: boolean;
  source_tier: string;
  source_label: string;
  pools: QuotaPoolSnapshot[];
  captured_at_utc: number;
  status_message: string | null;
  degraded: boolean;
  auth_expired: boolean;
  client_offline: boolean;
  circuit_open: boolean;
  last_anchor_at_utc: number | null;
  last_anchor_outcome: string | null;
}

export interface TaskbarSummary {
  items: {
    provider_id: ProviderId;
    short_label: string;
    remaining_percent: number | null;
    degraded: boolean;
    auth_expired: boolean;
    is_focused: boolean;
  }[];
  soonest_reset_at_utc: number | null;
  soonest_reset_pool_label: string | null;
  kill_switch_active: boolean;
  focused_provider: ProviderId | null;
  generated_at_utc: number;
}

export interface DashboardState {
  providers: ProviderSnapshot[];
  taskbar_summary: TaskbarSummary;
  last_refresh_at_utc: number | null;
  manual_refresh_cooldown_secs: number;
  is_refreshing: boolean;
  is_offline: boolean;
  kill_switch_active: boolean;
  focused_provider: ProviderId | null;
}

export interface AppConfig {
  schema_version: number;
  general: {
    auto_start: boolean;
    language: string;
    theme: ThemeMode;
    refresh_interval_minutes: number;
    webview_idle_teardown_seconds: number;
  };
  ui: {
    taskbar_enabled: boolean;
    taskbar_layout: TaskbarLayout;
    taskbar_offset_x: number;
    taskbar_multi_monitor: MultiMonitorMode;
    floating_bar_enabled: boolean;
    floating_bar_locked: boolean;
    floating_bar_hide_on_fullscreen: boolean;
    floating_bar_norm_x: number;
    floating_bar_norm_y: number;
    focus_aware_priority: boolean;
    alert_thresholds: {
      warn_remaining_percent: number;
      danger_remaining_percent: number;
    };
  };
  providers: {
    antigravity: {
      enabled: boolean;
      loopback_probe_enabled: boolean;
      preferred_host: PreferredHost;
      show_pools: string[];
    };
    codex: {
      enabled: boolean;
      custom_exe_path: string | null;
      show_pools: string[];
    };
    cursor: {
      enabled: boolean;
      show_as_backup: boolean;
    };
  };
  auto_anchor: {
    kill_switch: boolean;
    codex: {
      enabled: boolean;
      target_pools: string[];
      prompt: string;
      ephemeral_session: boolean;
      guard_buffer_seconds: number;
      jitter_min_seconds: number;
      jitter_max_seconds: number;
      human_activity_suppress_seconds: number;
      quiet_hours: {
        enabled: boolean;
        start: string;
        end: string;
      };
      notify_toast: boolean;
    };
    antigravity: {
      enabled: boolean;
      supported: boolean;
    };
  };
}

export interface AnchorAuditRecord {
  id: number;
  lease_key: string;
  provider_id: string;
  triggered_at_utc: number;
  old_resets_at_utc: number | null;
  new_resets_at_utc: number | null;
  duration_ms: number;
  reply_preview: string | null;
  exit_code: number | null;
  outcome: string;
  error_code: string | null;
}
