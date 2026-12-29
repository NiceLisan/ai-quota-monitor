pub mod anchor;
pub mod config;
pub mod geometry;
pub mod model;
pub mod resilience;
pub mod storage;

pub use anchor::{
    AnchorError, AnchorExecutor, AnchorNotification, AnchorOrchestrator, AnchorOutcome,
    AnchorReceipt, AnchorRequest, AnchorSummary, JitterRange, Sleeper, TokioSleeper,
};
pub use config::{
    AlertThresholds, AntigravityConfig, AppConfig, AutoAnchorConfig, CodexAnchorConfig,
    CodexConfig, ConfigError, CursorConfig, DataPaths, GeneralConfig, MultiMonitorMode,
    PreferredHost, ProvidersConfig, QuietHoursConfig, TaskbarLayout, ThemeMode, UiConfig,
};
pub use geometry::{
    compute_floating_rect_from_norm, compute_popup_position, compute_taskbar_capsule_rect,
    detect_taskbar_orientation, dpi_scale_px, is_rect_covering_monitor, normalize_floating_pos,
    snap_to_edges, Rect, TaskbarOrientation,
};
pub use model::{
    classify_pool_state, format_countdown_compact, format_menu_bar_title, DashboardState,
    PoolLifecycleState, ProviderId, ProviderSnapshot, QuotaPoolSnapshot, SourceTier,
    TaskbarProviderItem, TaskbarSummary,
};
pub use resilience::{ClockSkewTracker, ProviderCircuitBreaker, QuietHoursChecker, RefreshGate};
pub use storage::{AnchorAuditRecord, LeaseStatus, ProviderHealthRecord, StateStore, StorageError};
