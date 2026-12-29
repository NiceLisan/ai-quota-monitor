use crate::{ProbeContext, ProbeError, ProviderCapabilities, QuotaProvider};
use async_trait::async_trait;
use quota_core::{PoolLifecycleState, ProviderId, ProviderSnapshot, QuotaPoolSnapshot, SourceTier};
use std::path::PathBuf;
use std::sync::RwLock;

/// Extensible plugin adapter slot for Cursor (read-only local marker detection).
pub struct CursorProvider {
    enabled: RwLock<bool>,
    show_as_backup: RwLock<bool>,
    marker_dir: PathBuf,
}

impl CursorProvider {
    pub fn new(enabled: bool, show_as_backup: bool) -> Self {
        let marker_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Cursor");
        Self {
            enabled: RwLock::new(enabled),
            show_as_backup: RwLock::new(show_as_backup),
            marker_dir,
        }
    }

    pub fn update_settings(&self, enabled: bool, show_as_backup: bool) {
        if let Ok(mut g) = self.enabled.write() {
            *g = enabled;
        }
        if let Ok(mut g) = self.show_as_backup.write() {
            *g = show_as_backup;
        }
    }
}

#[async_trait]
impl QuotaProvider for CursorProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Cursor
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_auto_anchor: false,
            supports_local_log_replay: false,
            supports_loopback_ipc: false,
        }
    }

    async fn probe(&self, ctx: &ProbeContext) -> Result<ProviderSnapshot, ProbeError> {
        let enabled = self.enabled.read().map(|g| *g).unwrap_or(false);
        if !enabled {
            return Err(ProbeError::Disabled);
        }
        let is_backup = self.show_as_backup.read().map(|g| *g).unwrap_or(true);
        let detected = self.marker_dir.exists();
        if !detected {
            return Err(ProbeError::ClientOffline(
                "未检测到本机 Cursor 配置目录".into(),
            ));
        }

        Ok(ProviderSnapshot {
            provider_id: ProviderId::Cursor,
            display_name: "Cursor".to_string(),
            plan_badge: Some("PRO".to_string()),
            is_backup,
            source_tier: SourceTier::LocalMarker,
            source_label: SourceTier::LocalMarker.display_label_zh().to_string(),
            pools: vec![
                QuotaPoolSnapshot {
                    pool_id: "cursor_api".to_string(),
                    display_name: "API额度".to_string(),
                    remaining_percent: 100.0,
                    used_percent: Some(0.0),
                    window_minutes: None,
                    resets_at_utc: None,
                    state: PoolLifecycleState::Unknown,
                    show_used_percent: true,
                },
                QuotaPoolSnapshot {
                    pool_id: "cursor_auto".to_string(),
                    display_name: "Auto额度".to_string(),
                    remaining_percent: 100.0,
                    used_percent: Some(0.0),
                    window_minutes: None,
                    resets_at_utc: None,
                    state: PoolLifecycleState::Unknown,
                    show_used_percent: true,
                },
            ],
            captured_at_utc: ctx.now_utc,
            status_message: Some("插件扩展槽已就绪（待接入官方 API）".to_string()),
            degraded: true,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        })
    }
}
