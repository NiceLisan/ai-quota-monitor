use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Antigravity,
    Codex,
    Cursor,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Gemini (Antigravity)",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Antigravity => "G",
            Self::Codex => "C",
            Self::Cursor => "Cu",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "antigravity" => Some(Self::Antigravity),
            "codex" => Some(Self::Codex),
            "cursor" => Some(Self::Cursor),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolLifecycleState {
    ActiveCountdown,
    FullStandby,
    WindowExpiredPending,
    Anchoring,
    DegradedCache,
    AuthExpired,
    ClientOffline,
    CircuitOpen,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTier {
    LocalJsonl,
    LoopbackIpc,
    FallbackCache,
    AnchorReceipt,
    LocalMarker,
}

impl SourceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalJsonl => "local_jsonl",
            Self::LoopbackIpc => "loopback_ipc",
            Self::FallbackCache => "fallback_cache",
            Self::AnchorReceipt => "anchor_receipt",
            Self::LocalMarker => "local_marker",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "local_jsonl" => Self::LocalJsonl,
            "loopback_ipc" => Self::LoopbackIpc,
            "anchor_receipt" => Self::AnchorReceipt,
            "local_marker" => Self::LocalMarker,
            _ => Self::FallbackCache,
        }
    }

    pub fn display_label_zh(self) -> &'static str {
        match self {
            Self::LocalJsonl => "本地日志",
            Self::LoopbackIpc => "本机回环",
            Self::FallbackCache => "缓存",
            Self::AnchorReceipt => "锚定回执",
            Self::LocalMarker => "本机登录",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaPoolSnapshot {
    pub pool_id: String,
    pub display_name: String,
    pub remaining_percent: f32,
    pub used_percent: Option<f32>,
    pub window_minutes: Option<u32>,
    pub resets_at_utc: Option<i64>,
    pub state: PoolLifecycleState,
    pub show_used_percent: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderSnapshot {
    pub provider_id: ProviderId,
    pub display_name: String,
    pub plan_badge: Option<String>,
    pub is_backup: bool,
    pub source_tier: SourceTier,
    pub source_label: String,
    pub pools: Vec<QuotaPoolSnapshot>,
    pub captured_at_utc: i64,
    pub status_message: Option<String>,
    pub degraded: bool,
    pub auth_expired: bool,
    pub client_offline: bool,
    pub circuit_open: bool,
    pub last_anchor_at_utc: Option<i64>,
    pub last_anchor_outcome: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskbarProviderItem {
    pub provider_id: ProviderId,
    pub short_label: String,
    pub remaining_percent: Option<f32>,
    pub degraded: bool,
    pub auth_expired: bool,
    pub is_focused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskbarSummary {
    pub items: Vec<TaskbarProviderItem>,
    pub soonest_reset_at_utc: Option<i64>,
    pub soonest_reset_pool_label: Option<String>,
    pub kill_switch_active: bool,
    pub focused_provider: Option<ProviderId>,
    pub generated_at_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardState {
    pub providers: Vec<ProviderSnapshot>,
    pub taskbar_summary: TaskbarSummary,
    pub last_refresh_at_utc: Option<i64>,
    pub manual_refresh_cooldown_secs: u64,
    pub is_refreshing: bool,
    pub is_offline: bool,
    pub kill_switch_active: bool,
    pub focused_provider: Option<ProviderId>,
}

/// Authoritative lifecycle classification rule:
/// NEVER treat `remaining_percent == 100.0` as FullStandby!
/// A pool at 100% with `resets_at_utc > now_utc` is actively counting down.
pub fn classify_pool_state(
    remaining_percent: f32,
    resets_at_utc: Option<i64>,
    now_utc: i64,
    window_unstarted: bool,
) -> PoolLifecycleState {
    if window_unstarted {
        if remaining_percent >= 99.9 {
            return PoolLifecycleState::FullStandby;
        }
        return PoolLifecycleState::Unknown;
    }

    match resets_at_utc {
        Some(ts) if ts > now_utc => PoolLifecycleState::ActiveCountdown,
        Some(_) => PoolLifecycleState::WindowExpiredPending,
        None if remaining_percent >= 99.9 => PoolLifecycleState::FullStandby,
        None => PoolLifecycleState::Unknown,
    }
}

impl TaskbarSummary {
    pub fn from_providers(
        providers: &[ProviderSnapshot],
        now_utc: i64,
        kill_switch_active: bool,
        focused_provider: Option<ProviderId>,
        focus_aware_priority: bool,
    ) -> Self {
        let mut items: Vec<TaskbarProviderItem> = providers
            .iter()
            .map(|p| {
                let remaining = primary_remaining_for_summary(p);
                TaskbarProviderItem {
                    provider_id: p.provider_id,
                    short_label: p.provider_id.short_label().to_string(),
                    remaining_percent: remaining,
                    degraded: p.degraded || p.client_offline,
                    auth_expired: p.auth_expired,
                    is_focused: focused_provider == Some(p.provider_id),
                }
            })
            .collect();

        if focus_aware_priority {
            if let Some(fp) = focused_provider {
                items.sort_by_key(|item| if item.provider_id == fp { 0 } else { 1 });
            }
        }

        let mut soonest: Option<(i64, String)> = None;
        for provider in providers {
            if provider.is_backup {
                continue;
            }
            for pool in &provider.pools {
                if pool.state == PoolLifecycleState::ActiveCountdown {
                    if let Some(ts) = pool.resets_at_utc {
                        if ts > now_utc {
                            match &soonest {
                                Some((cur, _)) if ts >= *cur => {}
                                _ => soonest = Some((ts, pool.display_name.clone())),
                            }
                        }
                    }
                }
            }
        }

        Self {
            items,
            soonest_reset_at_utc: soonest.as_ref().map(|(t, _)| *t),
            soonest_reset_pool_label: soonest.map(|(_, l)| l),
            kill_switch_active,
            focused_provider,
            generated_at_utc: now_utc,
        }
    }
}

fn primary_remaining_for_summary(provider: &ProviderSnapshot) -> Option<f32> {
    match provider.provider_id {
        ProviderId::Antigravity => provider
            .pools
            .iter()
            .find(|p| p.pool_id == "gemini_5h")
            .or_else(|| provider.pools.first())
            .map(|p| p.remaining_percent),
        ProviderId::Codex => provider
            .pools
            .iter()
            .find(|p| p.pool_id == "codex_weekly")
            .or_else(|| provider.pools.first())
            .map(|p| p.remaining_percent),
        ProviderId::Cursor => provider.pools.first().map(|p| p.remaining_percent),
    }
}

/// Formats compact live status for the macOS menu bar and tray tooltip
/// (e.g. `G 81% · C 99% · 2h04m`).
pub fn format_menu_bar_title(summary: &TaskbarSummary, now_utc: i64) -> String {
    if summary.items.is_empty() {
        return "AI 额度".to_string();
    }

    let mut parts: Vec<String> = summary
        .items
        .iter()
        .map(|item| {
            if item.auth_expired {
                format!("{} !", item.short_label)
            } else if let Some(pct) = item.remaining_percent {
                format!("{} {:.0}%", item.short_label, pct.clamp(0.0, 100.0))
            } else {
                format!("{} --", item.short_label)
            }
        })
        .collect();

    if let Some(reset_ts) = summary.soonest_reset_at_utc {
        let diff = reset_ts.saturating_sub(now_utc);
        if diff > 0 {
            parts.push(format_countdown_compact(diff));
        }
    }

    if summary.kill_switch_active {
        parts.push("⏸".to_string());
    }

    parts.join(" · ")
}

/// Formats compact duration matching the reference UI (`4h50m`, `6天0h`, `12m`, `<1m`).
pub fn format_countdown_compact(remaining_secs: i64) -> String {
    if remaining_secs <= 0 {
        return "0m".to_string();
    }
    if remaining_secs < 60 {
        return "<1m".to_string();
    }
    let total_mins = remaining_secs / 60;
    let days = total_mins / (24 * 60);
    let rem_hours = (total_mins % (24 * 60)) / 60;
    let rem_mins = total_mins % 60;
    if days > 0 {
        format!("{days}天{rem_hours}h")
    } else if rem_hours > 0 {
        format!("{rem_hours}h{rem_mins:02}m")
    } else {
        format!("{rem_mins}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_countdown_at_100_percent_is_not_full_standby() {
        let now = 1_798_500_000;
        let state = classify_pool_state(100.0, Some(now + 17_400), now, false);
        assert_eq!(state, PoolLifecycleState::ActiveCountdown);
    }

    #[test]
    fn full_standby_when_reset_missing_or_unstarted() {
        let now = 1_798_500_000;
        assert_eq!(
            classify_pool_state(100.0, None, now, false),
            PoolLifecycleState::FullStandby
        );
        assert_eq!(
            classify_pool_state(100.0, Some(now + 3600), now, true),
            PoolLifecycleState::FullStandby
        );
    }

    #[test]
    fn expired_when_reset_in_past_or_now() {
        let now = 1_798_500_000;
        assert_eq!(
            classify_pool_state(100.0, Some(now), now, false),
            PoolLifecycleState::WindowExpiredPending
        );
        assert_eq!(
            classify_pool_state(93.0, Some(now - 10), now, false),
            PoolLifecycleState::WindowExpiredPending
        );
    }

    #[test]
    fn taskbar_summary_picks_soonest_active_non_backup_window() {
        let now = 1_798_500_000;
        let agy = ProviderSnapshot {
            provider_id: ProviderId::Antigravity,
            display_name: "Gemini (Antigravity)".into(),
            plan_badge: None,
            is_backup: false,
            source_tier: SourceTier::LoopbackIpc,
            source_label: "本机回环".into(),
            pools: vec![
                QuotaPoolSnapshot {
                    pool_id: "gemini_5h".into(),
                    display_name: "Gemini · 5h额度".into(),
                    remaining_percent: 100.0,
                    used_percent: Some(0.0),
                    window_minutes: Some(300),
                    resets_at_utc: Some(now + 17_400),
                    state: PoolLifecycleState::ActiveCountdown,
                    show_used_percent: false,
                },
                QuotaPoolSnapshot {
                    pool_id: "claude_gpt_5h".into(),
                    display_name: "Claude/GPT · 5h额度".into(),
                    remaining_percent: 100.0,
                    used_percent: Some(0.0),
                    window_minutes: Some(300),
                    resets_at_utc: None,
                    state: PoolLifecycleState::FullStandby,
                    show_used_percent: false,
                },
            ],
            captured_at_utc: now,
            status_message: None,
            degraded: false,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        };
        let codex = ProviderSnapshot {
            provider_id: ProviderId::Codex,
            display_name: "Codex".into(),
            plan_badge: Some("PROLITE".into()),
            is_backup: false,
            source_tier: SourceTier::LocalJsonl,
            source_label: "本地日志".into(),
            pools: vec![QuotaPoolSnapshot {
                pool_id: "codex_weekly".into(),
                display_name: "周额度".into(),
                remaining_percent: 93.0,
                used_percent: Some(7.0),
                window_minutes: Some(10_080),
                resets_at_utc: Some(now + 518_400),
                state: PoolLifecycleState::ActiveCountdown,
                show_used_percent: true,
            }],
            captured_at_utc: now,
            status_message: None,
            degraded: false,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        };

        let summary = TaskbarSummary::from_providers(
            &[agy, codex],
            now,
            false,
            Some(ProviderId::Codex),
            true,
        );
        assert_eq!(summary.items[0].provider_id, ProviderId::Codex);
        assert_eq!(summary.soonest_reset_at_utc, Some(now + 17_400));
        assert_eq!(
            summary.soonest_reset_pool_label.as_deref(),
            Some("Gemini · 5h额度")
        );
    }

    #[test]
    fn countdown_formatting_matches_ui_spec() {
        assert_eq!(format_countdown_compact(17_400), "4h50m");
        assert_eq!(format_countdown_compact(518_400), "6天0h");
        assert_eq!(format_countdown_compact(720), "12m");
        assert_eq!(format_countdown_compact(30), "<1m");
        assert_eq!(format_countdown_compact(0), "0m");
    }

    #[test]
    fn menu_bar_title_formats_items_countdown_kill_switch_and_auth() {
        let now = 1_798_500_000;
        let empty = TaskbarSummary {
            items: vec![],
            soonest_reset_at_utc: None,
            soonest_reset_pool_label: None,
            kill_switch_active: false,
            focused_provider: None,
            generated_at_utc: now,
        };
        assert_eq!(format_menu_bar_title(&empty, now), "AI 额度");

        let normal = TaskbarSummary {
            items: vec![
                TaskbarProviderItem {
                    provider_id: ProviderId::Antigravity,
                    short_label: "G".into(),
                    remaining_percent: Some(81.2),
                    degraded: false,
                    auth_expired: false,
                    is_focused: false,
                },
                TaskbarProviderItem {
                    provider_id: ProviderId::Codex,
                    short_label: "C".into(),
                    remaining_percent: Some(99.0),
                    degraded: false,
                    auth_expired: false,
                    is_focused: false,
                },
            ],
            soonest_reset_at_utc: Some(now + 7_440),
            soonest_reset_pool_label: Some("Gemini · 5h额度".into()),
            kill_switch_active: false,
            focused_provider: None,
            generated_at_utc: now,
        };
        assert_eq!(format_menu_bar_title(&normal, now), "G 81% · C 99% · 2h04m");

        let paused_auth = TaskbarSummary {
            items: vec![
                TaskbarProviderItem {
                    provider_id: ProviderId::Antigravity,
                    short_label: "G".into(),
                    remaining_percent: Some(100.0),
                    degraded: false,
                    auth_expired: true,
                    is_focused: false,
                },
                TaskbarProviderItem {
                    provider_id: ProviderId::Codex,
                    short_label: "C".into(),
                    remaining_percent: None,
                    degraded: true,
                    auth_expired: false,
                    is_focused: false,
                },
            ],
            soonest_reset_at_utc: Some(now - 5),
            soonest_reset_pool_label: None,
            kill_switch_active: true,
            focused_provider: None,
            generated_at_utc: now,
        };
        assert_eq!(format_menu_bar_title(&paused_auth, now), "G ! · C -- · ⏸");
    }
}
