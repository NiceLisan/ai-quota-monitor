use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const APP_DIR_NAME: &str = "AIQuotaMonitor";
pub const DEFAULT_ANCHOR_PROMPT: &str = "嗨，今天是什么时间？";
pub const MIN_REFRESH_INTERVAL_MINUTES: u32 = 5;
pub const MIN_GUARD_BUFFER_SECONDS: u64 = 10;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error accessing config: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Invalid config: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarLayout {
    #[serde(rename = "compact_2x2")]
    Compact2x2,
    SingleLine,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiMonitorMode {
    PrimaryOnly,
    AllMonitors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferredHost {
    Auto,
    DesktopApp,
    Ide,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub auto_start: bool,
    pub language: String,
    pub theme: ThemeMode,
    /// `0` means manual refresh only; otherwise clamped to >= 5 minutes.
    pub refresh_interval_minutes: u32,
    /// `0` keeps WebView2 warm; default `60` destroys hidden popup WebView2 to keep RAM < 25MB.
    pub webview_idle_teardown_seconds: u64,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            auto_start: true,
            language: "zh-CN".to_string(),
            theme: ThemeMode::Dark,
            refresh_interval_minutes: 15,
            webview_idle_teardown_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertThresholds {
    pub warn_remaining_percent: f32,
    pub danger_remaining_percent: f32,
}

impl Default for AlertThresholds {
    fn default() -> Self {
        Self {
            warn_remaining_percent: 20.0,
            danger_remaining_percent: 5.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub taskbar_enabled: bool,
    pub taskbar_layout: TaskbarLayout,
    pub taskbar_offset_x: i32,
    pub taskbar_multi_monitor: MultiMonitorMode,
    pub floating_bar_enabled: bool,
    pub floating_bar_locked: bool,
    pub floating_bar_hide_on_fullscreen: bool,
    /// Normalized [0.0..=1.0] position across primary monitor work area.
    pub floating_bar_norm_x: f32,
    pub floating_bar_norm_y: f32,
    pub focus_aware_priority: bool,
    pub alert_thresholds: AlertThresholds,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            taskbar_enabled: true,
            taskbar_layout: TaskbarLayout::Compact2x2,
            taskbar_offset_x: 0,
            taskbar_multi_monitor: MultiMonitorMode::PrimaryOnly,
            floating_bar_enabled: false,
            floating_bar_locked: false,
            floating_bar_hide_on_fullscreen: true,
            floating_bar_norm_x: 0.78,
            floating_bar_norm_y: 0.88,
            focus_aware_priority: false,
            alert_thresholds: AlertThresholds::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AntigravityConfig {
    pub enabled: bool,
    pub loopback_probe_enabled: bool,
    pub preferred_host: PreferredHost,
    pub show_pools: Vec<String>,
}

impl Default for AntigravityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            loopback_probe_enabled: true,
            preferred_host: PreferredHost::Auto,
            show_pools: vec![
                "gemini_5h".to_string(),
                "gemini_weekly".to_string(),
                "claude_gpt_5h".to_string(),
                "claude_gpt_weekly".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexConfig {
    pub enabled: bool,
    pub custom_exe_path: Option<String>,
    pub show_pools: Vec<String>,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            custom_exe_path: None,
            show_pools: vec!["codex_weekly".to_string(), "codex_5h".to_string()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CursorConfig {
    pub enabled: bool,
    pub show_as_backup: bool,
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            show_as_backup: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProvidersConfig {
    pub antigravity: AntigravityConfig,
    pub codex: CodexConfig,
    pub cursor: CursorConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuietHoursConfig {
    pub enabled: bool,
    pub start: String,
    pub end: String,
}

impl Default for QuietHoursConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            start: "00:00".to_string(),
            end: "07:00".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexAnchorConfig {
    pub enabled: bool,
    pub target_pools: Vec<String>,
    pub prompt: String,
    /// Confirmed product decision: always `--ephemeral` by default (no history clutter).
    pub ephemeral_session: bool,
    pub guard_buffer_seconds: u64,
    pub jitter_min_seconds: u64,
    pub jitter_max_seconds: u64,
    pub human_activity_suppress_seconds: u64,
    pub quiet_hours: QuietHoursConfig,
    pub notify_toast: bool,
}

impl Default for CodexAnchorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_pools: vec!["codex_5h".to_string(), "codex_weekly".to_string()],
            prompt: DEFAULT_ANCHOR_PROMPT.to_string(),
            ephemeral_session: true,
            guard_buffer_seconds: 15,
            jitter_min_seconds: 5,
            jitter_max_seconds: 25,
            human_activity_suppress_seconds: 120,
            quiet_hours: QuietHoursConfig::default(),
            notify_toast: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AntigravityAnchorConfig {
    pub enabled: bool,
    pub supported: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AutoAnchorConfig {
    pub kill_switch: bool,
    pub codex: CodexAnchorConfig,
    pub antigravity: AntigravityAnchorConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub general: GeneralConfig,
    pub ui: UiConfig,
    pub providers: ProvidersConfig,
    pub auto_anchor: AutoAnchorConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            general: GeneralConfig::default(),
            ui: UiConfig::default(),
            providers: ProvidersConfig::default(),
            auto_anchor: AutoAnchorConfig::default(),
        }
    }
}

impl AppConfig {
    /// Enforce hard safety invariants regardless of hand-edited JSON values.
    pub fn sanitize(&mut self) {
        if self.schema_version == 0 {
            self.schema_version = 1;
        }
        if self.general.refresh_interval_minutes != 0
            && self.general.refresh_interval_minutes < MIN_REFRESH_INTERVAL_MINUTES
        {
            self.general.refresh_interval_minutes = MIN_REFRESH_INTERVAL_MINUTES;
        }
        self.ui.alert_thresholds.warn_remaining_percent = self
            .ui
            .alert_thresholds
            .warn_remaining_percent
            .clamp(1.0, 95.0);
        self.ui.alert_thresholds.danger_remaining_percent = self
            .ui
            .alert_thresholds
            .danger_remaining_percent
            .clamp(0.0, self.ui.alert_thresholds.warn_remaining_percent);
        self.ui.floating_bar_norm_x = self.ui.floating_bar_norm_x.clamp(0.0, 1.0);
        self.ui.floating_bar_norm_y = self.ui.floating_bar_norm_y.clamp(0.0, 1.0);

        // Confirmed decision: Gemini/Antigravity never supports auto-anchor.
        self.auto_anchor.antigravity.supported = false;
        self.auto_anchor.antigravity.enabled = false;

        let codex = &mut self.auto_anchor.codex;
        if codex.prompt.trim().is_empty() {
            codex.prompt = DEFAULT_ANCHOR_PROMPT.to_string();
        }
        codex.guard_buffer_seconds = codex.guard_buffer_seconds.max(MIN_GUARD_BUFFER_SECONDS);
        codex.jitter_max_seconds = codex.jitter_max_seconds.max(codex.jitter_min_seconds);
        if codex.jitter_max_seconds > 180 {
            codex.jitter_max_seconds = 180;
            codex.jitter_min_seconds = codex.jitter_min_seconds.min(180);
        }
        codex.human_activity_suppress_seconds = codex.human_activity_suppress_seconds.max(30);
    }

    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            let mut cfg = Self::default();
            cfg.sanitize();
            return Ok(cfg);
        }
        let raw = fs::read_to_string(path)?;
        let mut cfg: Self = serde_json::from_str(&raw)?;
        cfg.sanitize();
        Ok(cfg)
    }

    /// Atomic write: write temp file -> sync_all -> rotate up to 3 `.bak` files -> rename.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        let mut clean = self.clone();
        clean.sanitize();

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let payload = serde_json::to_vec_pretty(&clean)?;
        let tmp_path = path.with_extension("json.tmp");
        {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }

        rotate_backups(path, 3)?;

        // On Windows, `fs::rename` replaces existing destination on Rust std >= 1.67?
        // To be safe across all Windows filesystems, remove target only after backup succeeded.
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

fn rotate_backups(path: &Path, keep: usize) -> Result<(), ConfigError> {
    if !path.exists() || keep == 0 {
        return Ok(());
    }
    for i in (1..keep).rev() {
        let src = path.with_extension(format!("json.bak.{i}"));
        let dst = path.with_extension(format!("json.bak.{}", i + 1));
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
    let bak1 = path.with_extension("json.bak.1");
    fs::copy(path, bak1)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DataPaths {
    pub is_portable: bool,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_file: PathBuf,
    pub anchor_cwd: PathBuf,
    pub log_dir: PathBuf,
}

impl DataPaths {
    pub fn resolve() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        if let Some(dir) = exe_dir {
            if dir.join("portable.flag").exists() {
                return Self::portable_in(dir.join("data"));
            }
        }
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(APP_DIR_NAME);
        let data_dir = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(APP_DIR_NAME);
        Self::standard_in(config_dir, data_dir)
    }

    pub fn resolve_from_exe_dir(
        exe_dir: &Path,
        fallback_cfg: PathBuf,
        fallback_data: PathBuf,
    ) -> Self {
        if exe_dir.join("portable.flag").exists() {
            Self::portable_in(exe_dir.join("data"))
        } else {
            Self::standard_in(fallback_cfg, fallback_data)
        }
    }

    pub fn portable_in(base: PathBuf) -> Self {
        Self {
            is_portable: true,
            config_file: base.join("config.json"),
            db_file: base.join("state.db"),
            anchor_cwd: base.join("anchor-cwd"),
            log_dir: base.join("logs"),
            config_dir: base.clone(),
            data_dir: base,
        }
    }

    pub fn standard_in(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            is_portable: false,
            config_file: config_dir.join("config.json"),
            db_file: data_dir.join("state.db"),
            anchor_cwd: data_dir.join("anchor-cwd"),
            log_dir: data_dir.join("logs"),
            config_dir,
            data_dir,
        }
    }

    pub fn ensure_dirs(&self) -> Result<(), ConfigError> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.anchor_cwd)?;
        fs::create_dir_all(&self.log_dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sanitize_enforces_safety_invariants() {
        let mut cfg = AppConfig::default();
        cfg.general.refresh_interval_minutes = 1;
        cfg.auto_anchor.codex.guard_buffer_seconds = 1;
        cfg.auto_anchor.codex.jitter_min_seconds = 40;
        cfg.auto_anchor.codex.jitter_max_seconds = 10;
        cfg.auto_anchor.codex.prompt = "   ".into();
        cfg.auto_anchor.antigravity.supported = true;
        cfg.auto_anchor.antigravity.enabled = true;

        cfg.sanitize();

        assert_eq!(cfg.general.refresh_interval_minutes, 5);
        assert_eq!(cfg.auto_anchor.codex.guard_buffer_seconds, 10);
        assert_eq!(cfg.auto_anchor.codex.jitter_max_seconds, 40);
        assert_eq!(cfg.auto_anchor.codex.prompt, DEFAULT_ANCHOR_PROMPT);
        assert!(!cfg.auto_anchor.antigravity.supported);
        assert!(!cfg.auto_anchor.antigravity.enabled);
    }

    #[test]
    fn atomic_save_rotates_backups() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut cfg = AppConfig::default();

        for mins in [10, 15, 20, 30] {
            cfg.general.refresh_interval_minutes = mins;
            cfg.save_atomic(&path).unwrap();
        }

        let loaded = AppConfig::load_or_default(&path).unwrap();
        assert_eq!(loaded.general.refresh_interval_minutes, 30);
        assert!(path.with_extension("json.bak.1").exists());
        assert!(path.with_extension("json.bak.2").exists());
        assert!(path.with_extension("json.bak.3").exists());
    }

    #[test]
    fn portable_flag_switches_paths() {
        let dir = tempdir().unwrap();
        let exe_dir = dir.path().join("app");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::write(exe_dir.join("portable.flag"), "1").unwrap();

        let paths = DataPaths::resolve_from_exe_dir(
            &exe_dir,
            dir.path().join("roaming"),
            dir.path().join("local"),
        );
        assert!(paths.is_portable);
        assert_eq!(paths.config_file, exe_dir.join("data").join("config.json"));
    }
}
