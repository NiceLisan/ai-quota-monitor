pub use quota_core::geometry;

#[cfg(windows)]
pub mod autostart;
pub mod macos;
#[cfg(windows)]
pub mod manager;
#[cfg(windows)]
pub mod renderer;
#[cfg(windows)]
pub mod toast;

pub use quota_core::geometry::{
    compute_floating_rect_from_norm, compute_popup_position, compute_taskbar_capsule_rect,
    detect_taskbar_orientation, dpi_scale_px, is_rect_covering_monitor, snap_to_edges, Rect,
    TaskbarOrientation,
};

use quota_core::{MultiMonitorMode, ProviderId, TaskbarLayout, TaskbarSummary};

#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceConfig {
    pub taskbar_enabled: bool,
    pub taskbar_layout: TaskbarLayout,
    pub taskbar_offset_x: i32,
    pub taskbar_multi_monitor: MultiMonitorMode,
    pub floating_bar_enabled: bool,
    pub floating_bar_locked: bool,
    pub floating_bar_hide_on_fullscreen: bool,
    pub floating_bar_norm_x: f32,
    pub floating_bar_norm_y: f32,
    pub warn_remaining_percent: f32,
    pub danger_remaining_percent: f32,
    pub focus_aware_priority: bool,
    pub dark_theme: bool,
    pub kill_switch_active: bool,
}

#[derive(Debug, Clone)]
pub enum SurfaceEvent {
    TogglePopup { anchor_rect: Rect },
    OpenPopup { anchor_rect: Rect },
    RefreshRequested,
    ToggleFloatingBar,
    ToggleKillSwitch,
    FloatingPositionChanged { norm_x: f32, norm_y: f32 },
    ForegroundProviderChanged(Option<ProviderId>),
    PowerResumed,
    ThemeChanged,
    QuitRequested,
}

#[derive(Debug, Clone)]
pub enum SurfaceCommand {
    UpdateSummary(TaskbarSummary),
    UpdateConfig(SurfaceConfig),
    Shutdown,
}

#[cfg(windows)]
pub use autostart::{is_autostart_enabled, set_autostart};
#[cfg(windows)]
pub use manager::SurfaceHandle;
#[cfg(windows)]
pub use renderer::self_check_direct2d;
#[cfg(windows)]
pub use toast::show_toast;

#[cfg(target_os = "macos")]
pub use macos::{is_autostart_enabled, set_autostart, show_toast};

#[cfg(not(windows))]
pub struct SurfaceHandle;

#[cfg(not(windows))]
impl SurfaceHandle {
    pub fn send(&self, _cmd: SurfaceCommand) {}
}

#[cfg(not(windows))]
pub fn self_check_direct2d() -> Result<String, String> {
    Ok("skipped-non-windows".to_string())
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn is_autostart_enabled() -> bool {
    false
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn set_autostart(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn show_toast(_title: &str, _body: &str) {}
