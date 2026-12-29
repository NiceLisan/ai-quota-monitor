#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use quota_core::{
    classify_pool_state, format_menu_bar_title, AnchorAuditRecord, AnchorOrchestrator,
    AnchorOutcome, AppConfig, DashboardState, DataPaths, JitterRange, PoolLifecycleState,
    ProviderCircuitBreaker, ProviderId, ProviderSnapshot, QuotaPoolSnapshot, RefreshGate,
    SourceTier, StateStore, TaskbarSummary, TokioSleeper,
};
use quota_providers::{
    AntigravityProvider, CodexAnchorExecutor, CodexProvider, CursorProvider, ProbeError,
    ProviderRegistry, SystemAntigravityDiscoverer, DEFAULT_PROBE_TIMEOUT,
};
#[cfg(windows)]
use quota_win_surface::SurfaceEvent;
use quota_win_surface::{
    compute_popup_position, is_autostart_enabled, self_check_direct2d, set_autostart, show_toast,
    Rect, SurfaceCommand, SurfaceConfig, SurfaceHandle,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, RunEvent, State, WebviewUrl,
    WebviewWindowBuilder,
};
use tokio::sync::{Notify, RwLock};

const POPUP_LABEL: &str = "main-popup";
const TRAY_ID: &str = "main-tray";
const POPUP_WIDTH: f64 = 348.0;
const POPUP_HEIGHT: f64 = 580.0;
const BLUR_DEBOUNCE_MS: u64 = 200;

struct PopupTracker {
    last_blur_at: Option<Instant>,
    idle_gen: u64,
    last_anchor_rect: Option<Rect>,
    pinned: bool,
    custom_pos: Option<(i32, i32)>,
}

struct AppRuntime {
    paths: DataPaths,
    config: RwLock<AppConfig>,
    store: Arc<StateStore>,
    registry: Arc<ProviderRegistry>,
    antigravity: Arc<AntigravityProvider>,
    codex: Arc<CodexProvider>,
    cursor: Arc<CursorProvider>,
    codex_executor: Arc<CodexAnchorExecutor>,
    circuits: HashMap<ProviderId, Arc<tokio::sync::Mutex<ProviderCircuitBreaker>>>,
    refresh_gate: Arc<RefreshGate>,
    state: RwLock<DashboardState>,
    refresh_notify: Arc<Notify>,
    config_notify: Arc<Notify>,
    surface: Mutex<Option<SurfaceHandle>>,
    popup: Mutex<PopupTracker>,
    allow_exit: AtomicBool,
    focused_provider: RwLock<Option<ProviderId>>,
    next_anchor_at: AtomicU64,
}

impl AppRuntime {
    fn surface_config_from(cfg: &AppConfig) -> SurfaceConfig {
        let dark_theme = match cfg.general.theme {
            quota_core::ThemeMode::Dark => true,
            quota_core::ThemeMode::Light => false,
            quota_core::ThemeMode::System => true,
        };
        SurfaceConfig {
            taskbar_enabled: cfg.ui.taskbar_enabled,
            taskbar_layout: cfg.ui.taskbar_layout,
            taskbar_offset_x: cfg.ui.taskbar_offset_x,
            taskbar_multi_monitor: cfg.ui.taskbar_multi_monitor,
            floating_bar_enabled: cfg.ui.floating_bar_enabled,
            floating_bar_locked: cfg.ui.floating_bar_locked,
            floating_bar_hide_on_fullscreen: cfg.ui.floating_bar_hide_on_fullscreen,
            floating_bar_norm_x: cfg.ui.floating_bar_norm_x,
            floating_bar_norm_y: cfg.ui.floating_bar_norm_y,
            warn_remaining_percent: cfg.ui.alert_thresholds.warn_remaining_percent,
            danger_remaining_percent: cfg.ui.alert_thresholds.danger_remaining_percent,
            focus_aware_priority: cfg.ui.focus_aware_priority,
            dark_theme,
            kill_switch_active: cfg.auto_anchor.kill_switch,
        }
    }

    async fn sync_surface_and_ui(&self, app: &AppHandle) {
        let cfg = self.config.read().await.clone();
        let mut st = self.state.read().await.clone();
        st.manual_refresh_cooldown_secs = self
            .refresh_gate
            .manual_cooldown_remaining_secs(Instant::now());

        if let Ok(guard) = self.surface.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.send(SurfaceCommand::UpdateConfig(Self::surface_config_from(
                    &cfg,
                )));
                handle.send(SurfaceCommand::UpdateSummary(st.taskbar_summary.clone()));
            }
        }
        sync_tray_status(
            app,
            &st.taskbar_summary,
            cfg.ui.taskbar_enabled,
            chrono::Utc::now().timestamp(),
        );
        if let Some(win) = app.get_webview_window(POPUP_LABEL) {
            if win.is_visible().unwrap_or(false) {
                let _ = win.emit("state-updated", &st);
            }
        }
    }

    async fn apply_config(
        &self,
        app: &AppHandle,
        mut next: AppConfig,
    ) -> Result<AppConfig, String> {
        next.sanitize();
        let _ = set_autostart(next.general.auto_start);
        next.save_atomic(&self.paths.config_file)
            .map_err(|e| e.to_string())?;

        self.antigravity.update_settings(
            next.providers.antigravity.enabled,
            next.providers.antigravity.loopback_probe_enabled,
            next.providers.antigravity.preferred_host,
        );
        self.codex.set_enabled(next.providers.codex.enabled);
        self.codex_executor.set_custom_exe_path(
            next.providers
                .codex
                .custom_exe_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from),
        );
        self.cursor.update_settings(
            next.providers.cursor.enabled,
            next.providers.cursor.show_as_backup,
        );

        *self.config.write().await = next.clone();
        {
            let mut st = self.state.write().await;
            st.kill_switch_active = next.auto_anchor.kill_switch;
            let now = chrono::Utc::now().timestamp();
            st.taskbar_summary = TaskbarSummary::from_providers(
                &st.providers,
                now,
                next.auto_anchor.kill_switch,
                st.focused_provider,
                next.ui.focus_aware_priority,
            );
        }

        self.sync_surface_and_ui(app).await;
        self.config_notify.notify_waiters();
        Ok(next)
    }

    async fn run_refresh(&self, app: &AppHandle, is_manual: bool) -> DashboardState {
        let Some(_flight) = self.refresh_gate.try_begin(is_manual, Instant::now()) else {
            let mut st = self.state.read().await.clone();
            st.manual_refresh_cooldown_secs = self
                .refresh_gate
                .manual_cooldown_remaining_secs(Instant::now());
            return st;
        };

        {
            self.state.write().await.is_refreshing = true;
        }
        self.sync_surface_and_ui(app).await;

        let now_utc = chrono::Utc::now().timestamp();
        let cfg = self.config.read().await.clone();
        let results = self
            .registry
            .probe_all(now_utc, DEFAULT_PROBE_TIMEOUT)
            .await;

        let mut snapshots = Vec::new();
        for pid in [
            ProviderId::Antigravity,
            ProviderId::Codex,
            ProviderId::Cursor,
        ] {
            let enabled = match pid {
                ProviderId::Antigravity => cfg.providers.antigravity.enabled,
                ProviderId::Codex => cfg.providers.codex.enabled,
                ProviderId::Cursor => cfg.providers.cursor.enabled,
            };
            if !enabled {
                continue;
            }
            let circuit = self.circuits.get(&pid).cloned();
            let mut snap = match results.get(&pid) {
                Some(Ok(fresh)) => {
                    if let Some(cb) = &circuit {
                        let mut guard = cb.lock().await;
                        if is_manual {
                            guard.reset();
                        }
                        if !guard.is_open() {
                            guard.record_success();
                        }
                    }
                    // Preserve a newer ephemeral Codex AnchorReceipt snapshot so subsequent
                    // refreshes don't revert to a stale pre-anchor session JSONL file.
                    let chosen = if pid == ProviderId::Codex
                        && fresh.source_tier == SourceTier::LocalJsonl
                    {
                        if let Ok(Some(mut receipt)) = self
                            .store
                            .load_latest_anchor_receipt_snapshot(ProviderId::Codex)
                        {
                            let receipt_has_future_reset = receipt
                                .pools
                                .iter()
                                .any(|p| p.resets_at_utc.is_some_and(|ts| ts > now_utc));
                            if receipt.captured_at_utc > fresh.captured_at_utc
                                && receipt_has_future_reset
                            {
                                for p in &mut receipt.pools {
                                    p.state = classify_pool_state(
                                        p.remaining_percent,
                                        p.resets_at_utc,
                                        now_utc,
                                        false,
                                    );
                                }
                                if receipt.plan_badge.is_none() {
                                    receipt.plan_badge = fresh.plan_badge.clone();
                                }
                                receipt
                            } else {
                                let _ = self.store.save_provider_snapshot(fresh);
                                fresh.clone()
                            }
                        } else {
                            let _ = self.store.save_provider_snapshot(fresh);
                            fresh.clone()
                        }
                    } else {
                        let _ = self.store.save_provider_snapshot(fresh);
                        fresh.clone()
                    };
                    chosen
                }
                Some(Err(ProbeError::Disabled)) => continue,
                Some(Err(ProbeError::AuthExpired)) => {
                    if let Some(cb) = &circuit {
                        cb.lock().await.trip_immediately("auth_expired");
                    }
                    let mut cached = self
                        .store
                        .load_latest_provider_snapshot(pid, pid == ProviderId::Cursor)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| empty_provider_snapshot(pid, now_utc));
                    cached.auth_expired = true;
                    cached.circuit_open = true;
                    cached.source_label = "登录过期".to_string();
                    cached.status_message = Some("登录态已过期，请在原客户端重新登录".to_string());
                    for p in &mut cached.pools {
                        p.state = PoolLifecycleState::AuthExpired;
                    }
                    cached
                }
                Some(Err(err)) => {
                    let mut cached = self
                        .store
                        .load_latest_provider_snapshot(pid, pid == ProviderId::Cursor)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| empty_provider_snapshot(pid, now_utc));
                    cached.degraded = true;
                    cached.client_offline = matches!(err, ProbeError::ClientOffline(_));
                    cached.status_message = Some(err.to_string());
                    if cached.pools.is_empty() {
                        cached.source_label = "未检测到".to_string();
                    }
                    cached
                }
                None => self
                    .store
                    .load_latest_provider_snapshot(pid, pid == ProviderId::Cursor)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| empty_provider_snapshot(pid, now_utc)),
            };

            if let Some(cb) = &circuit {
                snap.circuit_open = cb.lock().await.is_open();
            }
            if pid == ProviderId::Codex {
                if let Ok(Some((ts, outcome))) = self.store.latest_anchor_summary(ProviderId::Codex)
                {
                    snap.last_anchor_at_utc = Some(ts);
                    snap.last_anchor_outcome = Some(outcome);
                }
            }
            snapshots.push(snap);
        }

        // Schedule Codex anchor deadline when auto-anchor is enabled.
        self.update_codex_anchor_deadline(&cfg, &snapshots, now_utc)
            .await;

        let focused = *self.focused_provider.read().await;
        let summary = TaskbarSummary::from_providers(
            &snapshots,
            now_utc,
            cfg.auto_anchor.kill_switch,
            focused,
            cfg.ui.focus_aware_priority,
        );
        let new_state = DashboardState {
            providers: snapshots,
            taskbar_summary: summary,
            last_refresh_at_utc: Some(now_utc),
            manual_refresh_cooldown_secs: self
                .refresh_gate
                .manual_cooldown_remaining_secs(Instant::now()),
            is_refreshing: false,
            is_offline: false,
            kill_switch_active: cfg.auto_anchor.kill_switch,
            focused_provider: focused,
        };

        *self.state.write().await = new_state.clone();
        self.sync_surface_and_ui(app).await;
        let _ = self.store.prune_old_snapshots(now_utc, 30);
        new_state
    }

    async fn update_codex_anchor_deadline(
        &self,
        cfg: &AppConfig,
        snapshots: &[ProviderSnapshot],
        now_utc: i64,
    ) {
        if cfg.auto_anchor.kill_switch || !cfg.auto_anchor.codex.enabled {
            self.next_anchor_at.store(0, Ordering::SeqCst);
            return;
        }
        let Some(codex) = snapshots
            .iter()
            .find(|p| p.provider_id == ProviderId::Codex)
        else {
            return;
        };
        let jitter = JitterRange {
            min_secs: cfg.auto_anchor.codex.jitter_min_seconds,
            max_secs: cfg.auto_anchor.codex.jitter_max_seconds,
        };
        let mut soonest: Option<i64> = None;
        for pool in &codex.pools {
            if !cfg
                .auto_anchor
                .codex
                .target_pools
                .iter()
                .any(|t| t == &pool.pool_id)
            {
                continue;
            }
            let target = match pool.state {
                PoolLifecycleState::ActiveCountdown => pool.resets_at_utc.map(|ts| {
                    ts + jitter.compute_guard_secs(cfg.auto_anchor.codex.guard_buffer_seconds)
                        as i64
                }),
                PoolLifecycleState::WindowExpiredPending | PoolLifecycleState::FullStandby => {
                    Some(now_utc + 5)
                }
                _ => None,
            };
            if let Some(t) = target {
                if soonest.is_none_or(|cur| t < cur) {
                    soonest = Some(t);
                }
            }
        }
        self.next_anchor_at
            .store(soonest.unwrap_or(0).max(0) as u64, Ordering::SeqCst);
    }

    async fn maybe_run_due_codex_anchor(&self, app: &AppHandle) {
        let now_utc = chrono::Utc::now().timestamp();
        let cfg = self.config.read().await.clone();
        if cfg.auto_anchor.kill_switch || !cfg.auto_anchor.codex.enabled {
            return;
        }
        let codex_snap = self
            .state
            .read()
            .await
            .providers
            .iter()
            .find(|p| p.provider_id == ProviderId::Codex)
            .cloned();
        let Some(codex) = codex_snap else {
            return;
        };
        let Some(circuit) = self.circuits.get(&ProviderId::Codex).cloned() else {
            return;
        };

        let orch =
            AnchorOrchestrator::new(Arc::clone(&self.store), circuit, Arc::new(TokioSleeper));

        let mut triggered_any = false;
        for pool in &codex.pools {
            if !cfg
                .auto_anchor
                .codex
                .target_pools
                .iter()
                .any(|t| t == &pool.pool_id)
            {
                continue;
            }
            let due = matches!(
                pool.state,
                PoolLifecycleState::WindowExpiredPending | PoolLifecycleState::FullStandby
            ) || pool.resets_at_utc.is_some_and(|ts| ts <= now_utc);
            if !due {
                continue;
            }
            let expected_reset = pool.resets_at_utc.unwrap_or(now_utc);
            let res = orch
                .maybe_anchor_codex(
                    self.codex_executor.as_ref(),
                    &cfg.auto_anchor.codex,
                    cfg.auto_anchor.kill_switch,
                    codex.client_offline,
                    &pool.pool_id,
                    expected_reset,
                    now_utc,
                )
                .await;
            if res.outcome == AnchorOutcome::Succeeded {
                let mut updated_pools = if !res.updated_pools.is_empty() {
                    res.updated_pools
                } else if let Some(new_reset) = res.new_resets_at_utc {
                    let mut p = pool.clone();
                    p.remaining_percent = 100.0;
                    p.used_percent = Some(0.0);
                    p.resets_at_utc = Some(new_reset);
                    p.state = classify_pool_state(100.0, Some(new_reset), now_utc, false);
                    vec![p]
                } else {
                    vec![]
                };
                for p in &mut updated_pools {
                    p.state =
                        classify_pool_state(p.remaining_percent, p.resets_at_utc, now_utc, false);
                }
                if !updated_pools.is_empty() {
                    let anchor_snap = ProviderSnapshot {
                        provider_id: ProviderId::Codex,
                        display_name: "Codex".to_string(),
                        plan_badge: codex.plan_badge.clone(),
                        is_backup: false,
                        source_tier: SourceTier::AnchorReceipt,
                        source_label: SourceTier::AnchorReceipt.display_label_zh().to_string(),
                        pools: updated_pools,
                        captured_at_utc: now_utc,
                        status_message: None,
                        degraded: false,
                        auth_expired: false,
                        client_offline: false,
                        circuit_open: false,
                        last_anchor_at_utc: Some(now_utc),
                        last_anchor_outcome: Some("succeeded".to_string()),
                    };
                    let _ = self.store.save_provider_snapshot(&anchor_snap);
                }
            }
            if let Some(notif) = res.notification {
                show_toast(&notif.title, &notif.body);
            }
            triggered_any = true;
        }

        if triggered_any {
            self.next_anchor_at.store(0, Ordering::SeqCst);
            let _ = self.run_refresh(app, false).await;
        }
    }
}

fn empty_provider_snapshot(pid: ProviderId, now_utc: i64) -> ProviderSnapshot {
    ProviderSnapshot {
        provider_id: pid,
        display_name: pid.display_name().to_string(),
        plan_badge: None,
        is_backup: pid == ProviderId::Cursor,
        source_tier: SourceTier::FallbackCache,
        source_label: "未检测到".to_string(),
        pools: vec![],
        captured_at_utc: now_utc,
        status_message: None,
        degraded: true,
        auth_expired: false,
        client_offline: true,
        circuit_open: false,
        last_anchor_at_utc: None,
        last_anchor_outcome: None,
    }
}

fn toggle_or_open_popup(app: &AppHandle, anchor: Option<Rect>, force_open: bool) {
    let rt = app.state::<Arc<AppRuntime>>();

    if let Some(win) = app.get_webview_window(POPUP_LABEL) {
        let visible = win.is_visible().unwrap_or(false);
        if visible && !force_open {
            hide_popup(app, &rt);
            return;
        }
        // Pitfall F2: Debounce blur-induced hide vs immediate taskbar click reopen.
        if !visible && !force_open {
            let blurred_recently = rt
                .popup
                .lock()
                .ok()
                .and_then(|p| p.last_blur_at)
                .is_some_and(|t| t.elapsed() < Duration::from_millis(BLUR_DEBOUNCE_MS));
            if blurred_recently {
                return;
            }
        }
        let custom_pos = rt
            .popup
            .lock()
            .ok()
            .and_then(|p| if p.pinned { p.custom_pos } else { None });
        if let Some((x, y)) = custom_pos {
            let _ = win.set_position(PhysicalPosition::new(x, y));
        } else {
            position_popup_window(&win, anchor);
        }
        if let Ok(mut p) = rt.popup.lock() {
            p.idle_gen = p.idle_gen.wrapping_add(1);
            if anchor.is_some() {
                p.last_anchor_rect = anchor;
            }
        }
        let _ = win.show();
        let _ = win.set_focus();
        let app_clone = app.clone();
        tauri::async_runtime::spawn(async move {
            let rt_c = app_clone.state::<Arc<AppRuntime>>();
            let now = chrono::Utc::now().timestamp();
            let last_refresh = rt_c.state.read().await.last_refresh_at_utc;
            if last_refresh.is_none_or(|ts| now.saturating_sub(ts) >= 15) {
                let _ = rt_c.run_refresh(&app_clone, false).await;
            } else {
                rt_c.sync_surface_and_ui(&app_clone).await;
            }
        });
        return;
    }

    // Check debounce even if destroyed quickly.
    if !force_open {
        let blurred_recently = rt
            .popup
            .lock()
            .ok()
            .and_then(|p| p.last_blur_at)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(BLUR_DEBOUNCE_MS));
        if blurred_recently {
            return;
        }
    }

    // Lazy creation of WebView2 popup window (keeps idle RAM < 25MB).
    let builder = WebviewWindowBuilder::new(app, POPUP_LABEL, WebviewUrl::App("index.html".into()))
        .title("AI 额度监控")
        .inner_size(POPUP_WIDTH, POPUP_HEIGHT)
        .decorations(false)
        .transparent(true)
        .background_color(tauri::window::Color(15, 21, 35, 255))
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false);

    let Ok(win) = builder.build() else {
        return;
    };

    apply_win11_rounded_corners(&win);
    let custom_pos = rt
        .popup
        .lock()
        .ok()
        .and_then(|p| if p.pinned { p.custom_pos } else { None });
    if let Some((x, y)) = custom_pos {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    } else {
        position_popup_window(&win, anchor);
    }

    let app_for_ev = app.clone();
    win.on_window_event(move |event| match event {
        tauri::WindowEvent::Focused(false) => {
            let rt = app_for_ev.state::<Arc<AppRuntime>>();
            let pinned = rt.popup.lock().ok().is_some_and(|p| p.pinned);
            if !pinned {
                hide_popup(&app_for_ev, &rt);
            }
        }
        tauri::WindowEvent::Moved(pos) => {
            let rt = app_for_ev.state::<Arc<AppRuntime>>();
            if let Ok(mut p) = rt.popup.lock() {
                p.custom_pos = Some((pos.x, pos.y));
            };
        }
        _ => {}
    });

    if let Ok(mut p) = rt.popup.lock() {
        p.idle_gen = p.idle_gen.wrapping_add(1);
        if anchor.is_some() {
            p.last_anchor_rect = anchor;
        }
    }
    let _ = win.show();
    let _ = win.set_focus();
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let rt_c = app_clone.state::<Arc<AppRuntime>>();
        let now = chrono::Utc::now().timestamp();
        let last_refresh = rt_c.state.read().await.last_refresh_at_utc;
        if last_refresh.is_none_or(|ts| now.saturating_sub(ts) >= 15) {
            let _ = rt_c.run_refresh(&app_clone, false).await;
        }
    });
}

fn hide_popup(app: &AppHandle, rt: &Arc<AppRuntime>) {
    if let Some(win) = app.get_webview_window(POPUP_LABEL) {
        let _ = win.hide();
    }
    let gen = {
        let Ok(mut p) = rt.popup.lock() else {
            return;
        };
        p.last_blur_at = Some(Instant::now());
        if !p.pinned {
            p.custom_pos = None;
        }
        p.idle_gen = p.idle_gen.wrapping_add(1);
        p.idle_gen
    };

    let teardown_secs = rt
        .config
        .try_read()
        .map(|c| c.general.webview_idle_teardown_seconds)
        .unwrap_or(60);
    if teardown_secs == 0 {
        return;
    }

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(teardown_secs)).await;
        let rt = app_clone.state::<Arc<AppRuntime>>();
        let should_destroy = rt.popup.lock().ok().is_some_and(|p| p.idle_gen == gen);
        if should_destroy {
            if let Some(win) = app_clone.get_webview_window(POPUP_LABEL) {
                if !win.is_visible().unwrap_or(false) {
                    let _ = win.destroy();
                }
            }
        }
    });
}

#[cfg(windows)]
fn apply_win11_rounded_corners(win: &tauri::WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    if let Ok(hwnd) = win.hwnd() {
        unsafe {
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                HWND(hwnd.0),
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of_val(&pref) as u32,
            );
        }
    }
}

#[cfg(not(windows))]
fn apply_win11_rounded_corners(_win: &tauri::WebviewWindow) {}

#[cfg(windows)]
fn position_popup_window(win: &tauri::WebviewWindow, anchor: Option<Rect>) {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let scale = win.scale_factor().unwrap_or(1.0);
    let pw = (POPUP_WIDTH * scale).round() as i32;
    let ph = (POPUP_HEIGHT * scale).round() as i32;

    let anchor_rect = anchor.unwrap_or_else(|| unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        Rect::from_xywh(pt.x - 16, pt.y - 16, 32, 32)
    });

    let center_pt = POINT {
        x: anchor_rect.left + anchor_rect.width() / 2,
        y: anchor_rect.top + anchor_rect.height() / 2,
    };
    let work_area = unsafe {
        let hmon = MonitorFromPoint(center_pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let r: RECT = info.rcWork;
            Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            }
        } else {
            Rect::from_xywh(0, 0, 1920, 1032)
        }
    };

    let (x, y) =
        compute_popup_position(anchor_rect, work_area, pw, ph, (8.0 * scale).round() as i32);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[cfg(target_os = "macos")]
fn position_popup_window(win: &tauri::WebviewWindow, anchor: Option<Rect>) {
    let scale = win.scale_factor().unwrap_or(1.0);
    let pw = (POPUP_WIDTH * scale).round() as i32;
    let ph = (POPUP_HEIGHT * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let menu_bar_h = (28.0 * scale).round() as i32;

    let mon = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten());
    let (mon_x, mon_y, mon_w, mon_h) = if let Some(m) = mon {
        let p = m.position();
        let s = m.size();
        (p.x, p.y, s.width as i32, s.height as i32)
    } else {
        (0, 0, 1440, 900)
    };

    let work_area = Rect::from_xywh(
        mon_x,
        mon_y + menu_bar_h,
        mon_w,
        (mon_h - menu_bar_h).max(100),
    );
    let anchor_rect = anchor.unwrap_or_else(|| {
        let w = (28.0 * scale).round() as i32;
        Rect::from_xywh(mon_x + mon_w - w - gap, mon_y, w, menu_bar_h)
    });
    let (x, y) = compute_popup_position(anchor_rect, work_area, pw, ph, gap);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn position_popup_window(_win: &tauri::WebviewWindow, _anchor: Option<Rect>) {}

fn tauri_rect_to_physical_rect(app: &AppHandle, rect: tauri::Rect) -> Option<Rect> {
    let scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let pos = rect.position.to_physical::<i32>(scale);
    let size = rect.size.to_physical::<i32>(scale);
    if size.width <= 0 && size.height <= 0 {
        return None;
    }
    Some(Rect::from_xywh(pos.x, pos.y, size.width, size.height))
}

fn sync_tray_status(app: &AppHandle, summary: &TaskbarSummary, show_title: bool, now_utc: i64) {
    let title = format_menu_bar_title(summary, now_utc);
    let tooltip = format!("AI Quota Monitor · {title}");
    let app_c = app.clone();
    let _ = show_title;
    let _ = app.run_on_main_thread(move || {
        if let Some(tray) = app_c.tray_by_id(TRAY_ID) {
            let _ = tray.set_tooltip(Some(&tooltip));
            #[cfg(target_os = "macos")]
            {
                let _ = tray.set_title(if show_title {
                    Some(title.as_str())
                } else {
                    None::<&str>
                });
            }
        }
    });
}

#[cfg(unix)]
fn acquire_single_instance_lock(data_dir: &std::path::Path) -> Option<std::fs::File> {
    let lock_path = data_dir.join("instance.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

#[tauri::command]
async fn get_dashboard_state(rt: State<'_, Arc<AppRuntime>>) -> Result<DashboardState, String> {
    let mut st = rt.state.read().await.clone();
    st.manual_refresh_cooldown_secs = rt
        .refresh_gate
        .manual_cooldown_remaining_secs(Instant::now());
    Ok(st)
}

#[tauri::command]
async fn get_app_config(rt: State<'_, Arc<AppRuntime>>) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.general.auto_start = is_autostart_enabled();
    Ok(cfg)
}

#[tauri::command]
async fn save_app_config(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    config: AppConfig,
) -> Result<AppConfig, String> {
    rt.apply_config(&app, config).await
}

#[tauri::command]
async fn trigger_manual_refresh(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
) -> Result<DashboardState, String> {
    Ok(rt.run_refresh(&app, true).await)
}

#[tauri::command]
async fn toggle_taskbar(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    enabled: bool,
) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.ui.taskbar_enabled = enabled;
    rt.apply_config(&app, cfg).await
}

#[tauri::command]
async fn toggle_floating_bar(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    enabled: bool,
) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.ui.floating_bar_enabled = enabled;
    rt.apply_config(&app, cfg).await
}

#[tauri::command]
async fn set_auto_start(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    enabled: bool,
) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.general.auto_start = enabled;
    rt.apply_config(&app, cfg).await
}

#[tauri::command]
async fn set_refresh_interval(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    minutes: u32,
) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.general.refresh_interval_minutes = minutes;
    rt.apply_config(&app, cfg).await
}

#[tauri::command]
async fn set_kill_switch(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    active: bool,
) -> Result<AppConfig, String> {
    let mut cfg = rt.config.read().await.clone();
    cfg.auto_anchor.kill_switch = active;
    rt.apply_config(&app, cfg).await
}

#[tauri::command]
async fn reset_circuit_breaker(
    app: AppHandle,
    rt: State<'_, Arc<AppRuntime>>,
    provider_id: String,
) -> Result<(), String> {
    if let Some(pid) = ProviderId::parse(&provider_id) {
        if let Some(cb) = rt.circuits.get(&pid) {
            cb.lock().await.reset();
        }
        let _ = rt.run_refresh(&app, false).await;
    }
    Ok(())
}

#[tauri::command]
async fn get_anchor_audit_logs(
    rt: State<'_, Arc<AppRuntime>>,
    limit: usize,
) -> Result<Vec<AnchorAuditRecord>, String> {
    rt.store
        .recent_audit_logs(limit.clamp(1, 200))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_popup_pinned(rt: State<'_, Arc<AppRuntime>>) -> Result<bool, String> {
    Ok(rt.popup.lock().ok().is_some_and(|p| p.pinned))
}

#[tauri::command]
async fn set_popup_pinned(rt: State<'_, Arc<AppRuntime>>, pinned: bool) -> Result<bool, String> {
    if let Ok(mut p) = rt.popup.lock() {
        p.pinned = pinned;
        if !pinned {
            p.custom_pos = None;
        }
    }
    Ok(pinned)
}

#[tauri::command]
async fn quit_app(app: AppHandle, rt: State<'_, Arc<AppRuntime>>) -> Result<(), String> {
    rt.allow_exit.store(true, Ordering::SeqCst);
    if let Ok(mut g) = rt.surface.lock() {
        g.take();
    }
    app.exit(0);
    Ok(())
}

#[cfg(windows)]
fn acquire_single_instance_mutex() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    unsafe {
        let handle =
            CreateMutexW(None, false, w!("Local\\AIQuotaMonitor_SingleInstance_v1")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(handle)
    }
}

fn run_self_check(out_file: Option<&str>) -> i32 {
    if !cfg!(debug_assertions) && tauri::is_dev() {
        emit_self_check(
            "{\"status\":\"error\",\"stage\":\"dev_mode_in_release\"}",
            out_file,
        );
        return 1;
    }
    let temp = std::env::temp_dir().join(format!("ai-quota-self-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    let paths = DataPaths::portable_in(temp.clone());
    if paths.ensure_dirs().is_err() {
        emit_self_check("{\"status\":\"error\",\"stage\":\"dirs\"}", out_file);
        return 1;
    }

    let mut cfg = AppConfig::default();
    cfg.sanitize();
    if cfg.save_atomic(&paths.config_file).is_err() {
        emit_self_check("{\"status\":\"error\",\"stage\":\"config_save\"}", out_file);
        return 1;
    }
    let store = match StateStore::open(&paths.db_file) {
        Ok(s) => s,
        Err(_) => {
            emit_self_check("{\"status\":\"error\",\"stage\":\"sqlite\"}", out_file);
            return 1;
        }
    };
    let now = chrono::Utc::now().timestamp();
    let active_100 = classify_pool_state(100.0, Some(now + 3600), now, false);
    let standby = classify_pool_state(100.0, None, now, false);
    if active_100 != PoolLifecycleState::ActiveCountdown
        || standby != PoolLifecycleState::FullStandby
    {
        emit_self_check(
            "{\"status\":\"error\",\"stage\":\"state_machine\"}",
            out_file,
        );
        return 1;
    }

    let test_snap = ProviderSnapshot {
        provider_id: ProviderId::Codex,
        display_name: "Codex".into(),
        plan_badge: Some("PLUS".into()),
        is_backup: false,
        source_tier: SourceTier::LocalJsonl,
        source_label: "本地日志".into(),
        pools: vec![QuotaPoolSnapshot {
            pool_id: "codex_5h".into(),
            display_name: "5h额度".into(),
            remaining_percent: 100.0,
            used_percent: Some(0.0),
            window_minutes: Some(300),
            resets_at_utc: Some(now + 3600),
            state: active_100,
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
    if store.save_provider_snapshot(&test_snap).is_err() {
        emit_self_check("{\"status\":\"error\",\"stage\":\"snapshot_rw\"}", out_file);
        return 1;
    }
    let lease = StateStore::make_lease_key(ProviderId::Codex, "codex_5h", now);
    if !matches!(
        store.try_acquire_lease(&lease, ProviderId::Codex, "codex_5h", now, now),
        Ok(true)
    ) {
        emit_self_check("{\"status\":\"error\",\"stage\":\"lease\"}", out_file);
        return 1;
    }

    let d2d_status = self_check_direct2d().unwrap_or_else(|e| format!("warn:{e}"));
    let _ = std::fs::remove_dir_all(&temp);

    let report = serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "is_dev": tauri::is_dev(),
        "direct2d": d2d_status,
        "codex_ephemeral_default": cfg.auto_anchor.codex.ephemeral_session,
        "codex_anchor_default_enabled": cfg.auto_anchor.codex.enabled,
        "gemini_anchor_supported": cfg.auto_anchor.antigravity.supported,
        "webview_idle_teardown_seconds": cfg.general.webview_idle_teardown_seconds
    });
    emit_self_check(&report.to_string(), out_file);
    0
}

fn emit_self_check(json: &str, out_file: Option<&str>) {
    if let Some(path) = out_file {
        let _ = std::fs::write(path, json);
    }
    println!("{json}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-check") {
        let out_file = args
            .windows(2)
            .find(|w| w[0] == "--self-check-out")
            .map(|w| w[1].as_str());
        let code = run_self_check(out_file);
        std::process::exit(code);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    #[cfg(windows)]
    let _single_instance = match acquire_single_instance_mutex() {
        Some(h) => h,
        None => return,
    };

    let paths = DataPaths::resolve();
    let _ = paths.ensure_dirs();
    #[cfg(unix)]
    let _single_instance = match acquire_single_instance_lock(&paths.data_dir) {
        Some(f) => f,
        None => return,
    };
    let config = AppConfig::load_or_default(&paths.config_file).unwrap_or_default();
    let store = Arc::new(StateStore::open(&paths.db_file).expect("open sqlite state.db"));

    let antigravity = Arc::new(
        AntigravityProvider::new(
            config.providers.antigravity.enabled,
            config.providers.antigravity.loopback_probe_enabled,
            config.providers.antigravity.preferred_host,
            Arc::new(SystemAntigravityDiscoverer),
        )
        .with_diag_log_path(paths.log_dir.join("antigravity-diag.json")),
    );
    let codex_sessions = CodexProvider::default_host_sessions_dir();
    let codex = Arc::new(CodexProvider::new(
        codex_sessions.clone(),
        config.providers.codex.enabled,
    ));
    let cursor = Arc::new(CursorProvider::new(
        config.providers.cursor.enabled,
        config.providers.cursor.show_as_backup,
    ));
    let codex_executor = Arc::new(CodexAnchorExecutor::new(
        codex_sessions,
        paths.anchor_cwd.clone(),
        config
            .providers
            .codex
            .custom_exe_path
            .as_deref()
            .map(std::path::PathBuf::from),
    ));

    let mut registry = ProviderRegistry::new();
    registry.register(antigravity.clone());
    registry.register(codex.clone());
    registry.register(cursor.clone());

    let mut circuits = HashMap::new();
    for pid in [
        ProviderId::Antigravity,
        ProviderId::Codex,
        ProviderId::Cursor,
    ] {
        circuits.insert(
            pid,
            Arc::new(tokio::sync::Mutex::new(ProviderCircuitBreaker::new(3))),
        );
    }

    let now_utc = chrono::Utc::now().timestamp();
    let initial_summary = TaskbarSummary::from_providers(
        &[],
        now_utc,
        config.auto_anchor.kill_switch,
        None,
        config.ui.focus_aware_priority,
    );
    let initial_state = DashboardState {
        providers: vec![],
        taskbar_summary: initial_summary.clone(),
        last_refresh_at_utc: None,
        manual_refresh_cooldown_secs: 0,
        is_refreshing: false,
        is_offline: false,
        kill_switch_active: config.auto_anchor.kill_switch,
        focused_provider: None,
    };

    let rt = Arc::new(AppRuntime {
        paths,
        config: RwLock::new(config.clone()),
        store,
        registry: Arc::new(registry),
        antigravity,
        codex,
        cursor,
        codex_executor,
        circuits,
        refresh_gate: Arc::new(RefreshGate::new(10)),
        state: RwLock::new(initial_state),
        refresh_notify: Arc::new(Notify::new()),
        config_notify: Arc::new(Notify::new()),
        surface: Mutex::new(None),
        popup: Mutex::new(PopupTracker {
            last_blur_at: None,
            idle_gen: 0,
            last_anchor_rect: None,
            pinned: false,
            custom_pos: None,
        }),
        allow_exit: AtomicBool::new(false),
        focused_provider: RwLock::new(None),
        next_anchor_at: AtomicU64::new(0),
    });

    let app = tauri::Builder::default()
        .manage(Arc::clone(&rt))
        .invoke_handler(tauri::generate_handler![
            get_dashboard_state,
            get_app_config,
            save_app_config,
            trigger_manual_refresh,
            toggle_taskbar,
            toggle_floating_bar,
            set_auto_start,
            set_refresh_interval,
            set_kill_switch,
            reset_circuit_breaker,
            get_anchor_audit_logs,
            get_popup_pinned,
            set_popup_pinned,
            quit_app,
        ])
        .setup({
            let rt = Arc::clone(&rt);
            move |app| {
                let handle = app.handle().clone();

                #[cfg(target_os = "macos")]
                {
                    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                    if config.general.auto_start {
                        let _ = set_autostart(true);
                    }
                }

                // Native System Tray Icon (lightweight fallback & context menu; primary menu bar surface on macOS)
                let open_item = MenuItemBuilder::with_id("open", "打开主面板").build(app)?;
                let refresh_item = MenuItemBuilder::with_id("refresh", "立即刷新").build(app)?;
                let kill_item =
                    MenuItemBuilder::with_id("kill", "切换紧急熔断（暂停自动锚定）").build(app)?;
                let quit_item = MenuItemBuilder::with_id("quit", "退出").build(app)?;
                let menu = MenuBuilder::new(app)
                    .items(&[&open_item, &refresh_item, &kill_item, &quit_item])
                    .build()?;

                let _tray = TrayIconBuilder::with_id(TRAY_ID)
                    .icon(app.default_window_icon().unwrap().clone())
                    .tooltip("AI Quota Monitor")
                    .show_menu_on_left_click(false)
                    .menu(&menu)
                    .on_menu_event({
                        let rt = Arc::clone(&rt);
                        move |app, ev| match ev.id().as_ref() {
                            "open" => toggle_or_open_popup(app, None, true),
                            "refresh" => rt.refresh_notify.notify_waiters(),
                            "kill" => {
                                let app_c = app.clone();
                                let rt_c = Arc::clone(&rt);
                                tauri::async_runtime::spawn(async move {
                                    let mut cfg = rt_c.config.read().await.clone();
                                    cfg.auto_anchor.kill_switch = !cfg.auto_anchor.kill_switch;
                                    let _ = rt_c.apply_config(&app_c, cfg).await;
                                });
                            }
                            "quit" => {
                                rt.allow_exit.store(true, Ordering::SeqCst);
                                if let Ok(mut g) = rt.surface.lock() {
                                    g.take();
                                }
                                app.exit(0);
                            }
                            _ => {}
                        }
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            rect,
                            ..
                        } = event
                        {
                            let app_h = tray.app_handle();
                            let anchor = tauri_rect_to_physical_rect(app_h, rect);
                            toggle_or_open_popup(app_h, anchor, false);
                        }
                    })
                    .build(app)?;

                sync_tray_status(
                    &handle,
                    &initial_summary,
                    config.ui.taskbar_enabled,
                    chrono::Utc::now().timestamp(),
                );

                #[cfg(target_os = "macos")]
                {
                    let rt_tray = Arc::clone(&rt);
                    let app_tray = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let mut ticker = tokio::time::interval(Duration::from_secs(30));
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            ticker.tick().await;
                            let show_title = rt_tray.config.read().await.ui.taskbar_enabled;
                            let summary = rt_tray.state.read().await.taskbar_summary.clone();
                            sync_tray_status(
                                &app_tray,
                                &summary,
                                show_title,
                                chrono::Utc::now().timestamp(),
                            );
                        }
                    });
                }

                // Native Win32 + Direct2D taskbar capsule & floating bar thread
                #[cfg(windows)]
                {
                    let initial_surface_cfg = AppRuntime::surface_config_from(&config);
                    let app_ev = handle.clone();
                    let rt_ev = Arc::clone(&rt);
                    if let Ok(surf) = SurfaceHandle::spawn(
                        initial_surface_cfg,
                        initial_summary.clone(),
                        move |ev| match ev {
                            SurfaceEvent::TogglePopup { anchor_rect } => {
                                let app_c = app_ev.clone();
                                let _ = app_ev.run_on_main_thread(move || {
                                    toggle_or_open_popup(&app_c, Some(anchor_rect), false);
                                });
                            }
                            SurfaceEvent::OpenPopup { anchor_rect } => {
                                let app_c = app_ev.clone();
                                let _ = app_ev.run_on_main_thread(move || {
                                    toggle_or_open_popup(&app_c, Some(anchor_rect), true);
                                });
                            }
                            SurfaceEvent::RefreshRequested => rt_ev.refresh_notify.notify_waiters(),
                            SurfaceEvent::ToggleFloatingBar => {
                                let app_c = app_ev.clone();
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    let mut c = rt_c.config.read().await.clone();
                                    c.ui.floating_bar_enabled = !c.ui.floating_bar_enabled;
                                    let _ = rt_c.apply_config(&app_c, c).await;
                                });
                            }
                            SurfaceEvent::ToggleKillSwitch => {
                                let app_c = app_ev.clone();
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    let mut c = rt_c.config.read().await.clone();
                                    c.auto_anchor.kill_switch = !c.auto_anchor.kill_switch;
                                    let _ = rt_c.apply_config(&app_c, c).await;
                                });
                            }
                            SurfaceEvent::FloatingPositionChanged { norm_x, norm_y } => {
                                let app_c = app_ev.clone();
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    let mut c = rt_c.config.read().await.clone();
                                    c.ui.floating_bar_norm_x = norm_x;
                                    c.ui.floating_bar_norm_y = norm_y;
                                    let _ = rt_c.apply_config(&app_c, c).await;
                                });
                            }
                            SurfaceEvent::ForegroundProviderChanged(pid) => {
                                let app_c = app_ev.clone();
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    *rt_c.focused_provider.write().await = pid;
                                    let cfg = rt_c.config.read().await.clone();
                                    if cfg.ui.focus_aware_priority {
                                        let now = chrono::Utc::now().timestamp();
                                        let mut st = rt_c.state.write().await;
                                        st.focused_provider = pid;
                                        st.taskbar_summary = TaskbarSummary::from_providers(
                                            &st.providers,
                                            now,
                                            cfg.auto_anchor.kill_switch,
                                            pid,
                                            true,
                                        );
                                        drop(st);
                                        rt_c.sync_surface_and_ui(&app_c).await;
                                    }
                                });
                            }
                            SurfaceEvent::PowerResumed => {
                                // Pitfall T1: Delay 3s after sleep/resume so network comes up cleanly.
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    tokio::time::sleep(Duration::from_secs(3)).await;
                                    rt_c.refresh_notify.notify_waiters();
                                });
                            }
                            SurfaceEvent::ThemeChanged => {
                                let app_c = app_ev.clone();
                                let rt_c = Arc::clone(&rt_ev);
                                tauri::async_runtime::spawn(async move {
                                    rt_c.sync_surface_and_ui(&app_c).await;
                                });
                            }
                            SurfaceEvent::QuitRequested => {
                                rt_ev.allow_exit.store(true, Ordering::SeqCst);
                                let app_c = app_ev.clone();
                                let _ = app_ev.run_on_main_thread(move || {
                                    app_c.exit(0);
                                });
                            }
                        },
                    ) {
                        if let Ok(mut g) = rt.surface.lock() {
                            *g = Some(surf);
                        }
                    }
                }

                // Dual-clock background scheduler loop
                let rt_bg = Arc::clone(&rt);
                let app_bg = handle.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = rt_bg.run_refresh(&app_bg, false).await;
                    loop {
                        let interval_mins =
                            rt_bg.config.read().await.general.refresh_interval_minutes;
                        let refresh_sleep = if interval_mins == 0 {
                            Duration::from_secs(3600)
                        } else {
                            Duration::from_secs(u64::from(interval_mins.max(5)) * 60)
                        };

                        let now_utc = chrono::Utc::now().timestamp() as u64;
                        let due_ts = rt_bg.next_anchor_at.load(Ordering::SeqCst);
                        let anchor_wait = if due_ts > 0 {
                            let diff = due_ts.saturating_sub(now_utc);
                            Duration::from_secs(diff.clamp(1, 3600))
                        } else {
                            Duration::from_secs(3600)
                        };

                        tokio::select! {
                            _ = rt_bg.refresh_notify.notified() => {
                                let _ = rt_bg.run_refresh(&app_bg, false).await;
                                rt_bg.maybe_run_due_codex_anchor(&app_bg).await;
                            }
                            _ = rt_bg.config_notify.notified() => {}
                            _ = tokio::time::sleep(refresh_sleep), if interval_mins > 0 => {
                                let _ = rt_bg.run_refresh(&app_bg, false).await;
                                rt_bg.maybe_run_due_codex_anchor(&app_bg).await;
                            }
                            _ = tokio::time::sleep(anchor_wait), if due_ts > 0 => {
                                let _ = rt_bg.run_refresh(&app_bg, false).await;
                                rt_bg.maybe_run_due_codex_anchor(&app_bg).await;
                            }
                        }
                    }
                });

                Ok(())
            }
        })
        .build(tauri::generate_context!())
        .expect("error building tauri application");

    app.run(move |_app, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            // Keep daemon alive when hidden WebView2 popup is destroyed for RAM savings.
            if !rt.allow_exit.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
    });
}
