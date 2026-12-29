use crate::geometry::{
    compute_floating_rect_from_norm, compute_taskbar_capsule_rect, detect_taskbar_orientation,
    dpi_scale_px, is_rect_covering_monitor, normalize_floating_pos, snap_to_edges, Rect,
};
use crate::renderer::SurfaceRenderer;
use crate::{SurfaceCommand, SurfaceConfig, SurfaceEvent};
use quota_core::{MultiMonitorMode, ProviderId, TaskbarSummary};
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_MENU,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TrackPopupMenu, TranslateMessage, CREATESTRUCTW, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, MA_NOACTIVATE, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SW_HIDE, SW_SHOWNA, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_POWERBROADCAST, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_APP_SYNC: u32 = WM_APP + 42;
const TIMER_HOUSEKEEPING_ID: usize = 1;
const HOUSEKEEPING_INTERVAL_MS: u32 = 1000;

const MENU_REFRESH: usize = 1001;
const MENU_OPEN_PANEL: usize = 1002;
const MENU_TOGGLE_FLOATING: usize = 1003;
const MENU_TOGGLE_KILL_SWITCH: usize = 1004;
const MENU_QUIT: usize = 1005;

const CLASS_TASKBAR: PCWSTR = w!("AIQuotaMonitorTaskbarCapsule");
const CLASS_FLOATING: PCWSTR = w!("AIQuotaMonitorFloatingBar");
const CLASS_HOST: PCWSTR = w!("AIQuotaMonitorSystemHost");

pub struct SurfaceHandle {
    cmd_tx: Sender<SurfaceCommand>,
    host_hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl SurfaceHandle {
    pub fn spawn<F>(
        initial_cfg: SurfaceConfig,
        initial_summary: TaskbarSummary,
        on_event: F,
    ) -> Result<Self, String>
    where
        F: Fn(SurfaceEvent) + Send + Sync + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SurfaceCommand>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
        let cb: Arc<dyn Fn(SurfaceEvent) + Send + Sync> = Arc::new(on_event);

        let thread = thread::Builder::new()
            .name("ai-quota-win-surface".to_string())
            .spawn(move || run_surface_thread(initial_cfg, initial_summary, cmd_rx, ready_tx, cb))
            .map_err(|e| format!("failed to spawn surface thread: {e}"))?;

        let host_hwnd = ready_rx
            .recv()
            .map_err(|_| "surface thread exited before ready".to_string())??;

        Ok(Self {
            cmd_tx,
            host_hwnd,
            thread: Some(thread),
        })
    }

    pub fn send(&self, cmd: SurfaceCommand) {
        let _ = self.cmd_tx.send(cmd);
        unsafe {
            let _ = PostMessageW(
                HWND(self.host_hwnd as *mut _),
                WM_APP_SYNC,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

impl Drop for SurfaceHandle {
    fn drop(&mut self) {
        self.send(SurfaceCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct ThreadState {
    renderer: SurfaceRenderer,
    cfg: SurfaceConfig,
    summary: TaskbarSummary,
    cmd_rx: Receiver<SurfaceCommand>,
    host_hwnd: HWND,
    taskbar_hwnd: HWND,
    secondary_hwnds: Vec<HWND>,
    floating_hwnd: HWND,
    taskbar_created_msg: u32,
    last_render_minute: i64,
    last_taskbar_rect: Rect,
    last_floating_rect: Rect,
    taskbar_visible: bool,
    floating_visible: bool,
    taskbar_lbutton_down: bool,
    dragging: bool,
    drag_start_cursor: POINT,
    drag_start_rect: Rect,
    last_fg_provider: Option<ProviderId>,
    dirty: bool,
}

type SurfaceEventCb = Arc<dyn Fn(SurfaceEvent) + Send + Sync>;

thread_local! {
    static TLS_STATE: RefCell<Option<ThreadState>> = const { RefCell::new(None) };
    static TLS_ON_EVENT: RefCell<Option<SurfaceEventCb>> = const { RefCell::new(None) };
}

fn emit_event(ev: SurfaceEvent) {
    let cb = TLS_ON_EVENT.with(|slot| slot.try_borrow().ok().and_then(|g| g.clone()));
    if let Some(cb) = cb {
        cb(ev);
    }
}

fn request_async_sync(host_hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(host_hwnd, WM_APP_SYNC, WPARAM(0), LPARAM(0));
    }
}

fn run_surface_thread(
    initial_cfg: SurfaceConfig,
    initial_summary: TaskbarSummary,
    cmd_rx: Receiver<SurfaceCommand>,
    ready_tx: Sender<Result<isize, String>>,
    on_event: SurfaceEventCb,
) {
    let renderer = match SurfaceRenderer::new() {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let hand_cursor = LoadCursorW(None, IDC_HAND).ok();
        let arrow_cursor = LoadCursorW(None, IDC_ARROW).ok();
        register_class(hinst.into(), CLASS_HOST, host_wnd_proc, None);
        register_class(hinst.into(), CLASS_TASKBAR, taskbar_wnd_proc, hand_cursor);
        register_class(
            hinst.into(),
            CLASS_FLOATING,
            floating_wnd_proc,
            arrow_cursor,
        );

        let host_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_HOST,
            w!("AIQuotaMonitorHost"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();
        if host_hwnd.is_invalid() {
            let _ = ready_tx.send(Err("CreateWindowExW(host) failed".into()));
            return;
        }

        let taskbar_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST,
            CLASS_TASKBAR,
            w!("AIQuotaMonitorTaskbar"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();

        let floating_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST,
            CLASS_FLOATING,
            w!("AIQuotaMonitorFloating"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();

        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        TLS_ON_EVENT.with(|slot| *slot.borrow_mut() = Some(on_event));

        let hook: HWINEVENTHOOK = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );

        let _ = SetTimer(
            host_hwnd,
            TIMER_HOUSEKEEPING_ID,
            HOUSEKEEPING_INTERVAL_MS,
            None,
        );

        TLS_STATE.with(|slot| {
            *slot.borrow_mut() = Some(ThreadState {
                renderer,
                cfg: initial_cfg,
                summary: initial_summary,
                cmd_rx,
                host_hwnd,
                taskbar_hwnd,
                secondary_hwnds: Vec::new(),
                floating_hwnd,
                taskbar_created_msg,
                last_render_minute: -1,
                last_taskbar_rect: Rect::from_xywh(0, 0, 0, 0),
                last_floating_rect: Rect::from_xywh(0, 0, 0, 0),
                taskbar_visible: false,
                floating_visible: false,
                taskbar_lbutton_down: false,
                dragging: false,
                drag_start_cursor: POINT::default(),
                drag_start_rect: Rect::from_xywh(0, 0, 0, 0),
                last_fg_provider: None,
                dirty: true,
            });
        });

        TLS_STATE.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(st) = guard.as_mut() {
                    refresh_all_surfaces(st, true);
                }
            }
        });

        let _ = ready_tx.send(Ok(host_hwnd.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        let _ = KillTimer(host_hwnd, TIMER_HOUSEKEEPING_ID);
        TLS_ON_EVENT.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
        TLS_STATE.with(|slot| {
            if let Some(st) = slot.borrow_mut().take() {
                for hwnd in st.secondary_hwnds {
                    let _ = DestroyWindow(hwnd);
                }
                if !st.taskbar_hwnd.is_invalid() {
                    let _ = DestroyWindow(st.taskbar_hwnd);
                }
                if !st.floating_hwnd.is_invalid() {
                    let _ = DestroyWindow(st.floating_hwnd);
                }
                let _ = DestroyWindow(st.host_hwnd);
            }
        });
    }
}

unsafe fn register_class(
    hinst: windows::Win32::Foundation::HINSTANCE,
    name: PCWSTR,
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    cursor: Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR>,
) {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        hCursor: cursor.unwrap_or_default(),
        lpszClassName: name,
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);
}

unsafe extern "system" fn foreground_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if hwnd.is_invalid() {
        return;
    }
    let provider = detect_provider_from_hwnd(hwnd);
    let changed = TLS_STATE.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            if let Some(st) = guard.as_mut() {
                if st.last_fg_provider != provider {
                    st.last_fg_provider = provider;
                    return true;
                }
            }
        }
        false
    });
    if changed {
        emit_event(SurfaceEvent::ForegroundProviderChanged(provider));
    }
}

unsafe fn detect_provider_from_hwnd(hwnd: HWND) -> Option<ProviderId> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = windows::Win32::Foundation::CloseHandle(handle);
    if !ok {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
    if path.contains("antigravity") {
        Some(ProviderId::Antigravity)
    } else if path.contains("codex") || path.contains("chatgpt") {
        Some(ProviderId::Codex)
    } else if path.contains("cursor") {
        Some(ProviderId::Cursor)
    } else {
        None
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_SYNC {
        let mut should_quit = false;
        TLS_STATE.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(st) = guard.as_mut() {
                    while let Ok(cmd) = st.cmd_rx.try_recv() {
                        match cmd {
                            SurfaceCommand::UpdateSummary(s) => {
                                st.summary = s;
                                st.dirty = true;
                            }
                            SurfaceCommand::UpdateConfig(c) => {
                                st.cfg = c;
                                st.dirty = true;
                            }
                            SurfaceCommand::Shutdown => {
                                should_quit = true;
                            }
                        }
                    }
                    if !should_quit {
                        refresh_all_surfaces(st, false);
                    }
                }
            }
        });
        if should_quit {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }

    if msg == WM_TIMER && wparam.0 == TIMER_HOUSEKEEPING_ID {
        TLS_STATE.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(st) = guard.as_mut() {
                    refresh_all_surfaces(st, false);
                }
            }
        });
        return LRESULT(0);
    }

    if msg == WM_POWERBROADCAST {
        let code = wparam.0 as u32;
        if code == PBT_APMRESUMEAUTOMATIC || code == PBT_APMRESUMESUSPEND {
            emit_event(SurfaceEvent::PowerResumed);
        }
        return LRESULT(1);
    }

    if msg == WM_SETTINGCHANGE {
        emit_event(SurfaceEvent::ThemeChanged);
        let host = TLS_STATE.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(st) = guard.as_mut() {
                    st.dirty = true;
                    return Some(st.host_hwnd);
                }
            }
            None
        });
        if let Some(h) = host {
            request_async_sync(h);
        }
        return LRESULT(0);
    }

    let created_host = TLS_STATE.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            if let Some(st) = guard.as_mut() {
                if st.taskbar_created_msg != 0 && msg == st.taskbar_created_msg {
                    st.dirty = true;
                    st.taskbar_visible = false;
                    return Some(st.host_hwnd);
                }
            }
        }
        None
    });
    if let Some(h) = created_host {
        request_async_sync(h);
        return LRESULT(0);
    }

    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn taskbar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let _ = &*(lparam.0 as *const CREATESTRUCTW);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                let _ = SetCursor(cur);
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        st.taskbar_lbutton_down = true;
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let should_toggle = TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        let was_down = st.taskbar_lbutton_down;
                        st.taskbar_lbutton_down = false;
                        return was_down;
                    }
                }
                false
            });
            if should_toggle {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                emit_event(SurfaceEvent::TogglePopup {
                    anchor_rect: Rect {
                        left: r.left,
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    },
                });
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_context_menu(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let host = TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        st.dirty = true;
                        return Some(st.host_hwnd);
                    }
                }
                None
            });
            if let Some(h) = host {
                request_async_sync(h);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn floating_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let (dragging, locked) = TLS_STATE.with(|slot| {
                slot.try_borrow()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .map(|st| (st.dragging, st.cfg.floating_bar_locked))
                    })
                    .unwrap_or((false, false))
            });
            let cursor_id = if dragging {
                IDC_SIZEALL
            } else if locked {
                IDC_ARROW
            } else {
                IDC_HAND
            };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                let _ = SetCursor(cur);
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                        if !st.cfg.floating_bar_locked || alt_down {
                            st.dragging = true;
                            st.drag_start_cursor = pt;
                            st.drag_start_rect = Rect {
                                left: r.left,
                                top: r.top,
                                right: r.right,
                                bottom: r.bottom,
                            };
                            SetCapture(hwnd);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        if st.dragging {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let dx = pt.x - st.drag_start_cursor.x;
                            let dy = pt.y - st.drag_start_cursor.y;
                            let _ = SetWindowPos(
                                hwnd,
                                HWND_TOPMOST,
                                st.drag_start_rect.left + dx,
                                st.drag_start_rect.top + dy,
                                0,
                                0,
                                SWP_NOACTIVATE | SWP_NOSIZE,
                            );
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut snapped_norm = None;
            TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        if st.dragging {
                            st.dragging = false;
                            let _ = ReleaseCapture();
                            let mut r = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut r);
                            let cur = Rect {
                                left: r.left,
                                top: r.top,
                                right: r.right,
                                bottom: r.bottom,
                            };
                            let wa = monitor_work_area(hwnd);
                            let snapped = snap_to_edges(cur, wa, 12, 8);
                            let _ = SetWindowPos(
                                hwnd,
                                HWND_TOPMOST,
                                snapped.left,
                                snapped.top,
                                0,
                                0,
                                SWP_NOACTIVATE | SWP_NOSIZE,
                            );
                            let (nx, ny) = normalize_floating_pos(snapped, wa);
                            st.cfg.floating_bar_norm_x = nx;
                            st.cfg.floating_bar_norm_y = ny;
                            st.last_floating_rect = snapped;
                            snapped_norm = Some((nx, ny));
                        }
                    }
                }
            });
            if let Some((norm_x, norm_y)) = snapped_norm {
                emit_event(SurfaceEvent::FloatingPositionChanged { norm_x, norm_y });
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            emit_event(SurfaceEvent::OpenPopup {
                anchor_rect: Rect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                },
            });
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_context_menu(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let host = TLS_STATE.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(st) = guard.as_mut() {
                        st.dirty = true;
                        return Some(st.host_hwnd);
                    }
                }
                None
            });
            if let Some(h) = host {
                request_async_sync(h);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let (floating_on, kill_on) = TLS_STATE.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|st| (st.cfg.floating_bar_enabled, st.cfg.kill_switch_active))
            })
            .unwrap_or((false, false))
    });

    let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_PANEL, w!("打开主面板"));
    let _ = AppendMenuW(menu, MF_STRING, MENU_REFRESH, w!("立即刷新额度"));
    let floating_flags = if floating_on {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(
        menu,
        floating_flags,
        MENU_TOGGLE_FLOATING,
        w!("显示置顶悬浮条"),
    );
    let kill_flags = if kill_on {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(
        menu,
        kill_flags,
        MENU_TOGGLE_KILL_SWITCH,
        w!("紧急熔断（暂停自动锚定）"),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出 AI Quota Monitor"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);

    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    let anchor = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };

    match cmd.0 as usize {
        MENU_OPEN_PANEL => emit_event(SurfaceEvent::OpenPopup {
            anchor_rect: anchor,
        }),
        MENU_REFRESH => emit_event(SurfaceEvent::RefreshRequested),
        MENU_TOGGLE_FLOATING => emit_event(SurfaceEvent::ToggleFloatingBar),
        MENU_TOGGLE_KILL_SWITCH => emit_event(SurfaceEvent::ToggleKillSwitch),
        MENU_QUIT => emit_event(SurfaceEvent::QuitRequested),
        _ => {}
    }
}

unsafe fn refresh_all_surfaces(st: &mut ThreadState, force_redraw: bool) {
    let now_utc = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cur_min = now_utc / 60;
    let fullscreen = is_fullscreen_active();

    let need_redraw = force_redraw || st.dirty || cur_min != st.last_render_minute;

    // 1. Primary Taskbar Capsule
    if st.cfg.taskbar_enabled && !fullscreen {
        if let Ok(shell_tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !shell_tray.is_invalid() {
                let mut tb_rect_win = RECT::default();
                let _ = GetWindowRect(shell_tray, &mut tb_rect_win);
                let tb_rect = Rect {
                    left: tb_rect_win.left,
                    top: tb_rect_win.top,
                    right: tb_rect_win.right,
                    bottom: tb_rect_win.bottom,
                };
                let tray_rect = FindWindowExW(shell_tray, None, w!("TrayNotifyWnd"), None)
                    .ok()
                    .and_then(|tray| {
                        let mut r = RECT::default();
                        GetWindowRect(tray, &mut r).ok().map(|_| Rect {
                            left: r.left,
                            top: r.top,
                            right: r.right,
                            bottom: r.bottom,
                        })
                    });
                let mon_rect = monitor_full_rect(shell_tray);
                let dpi = GetDpiForWindow(shell_tray).max(96);
                let orient = detect_taskbar_orientation(tb_rect, mon_rect);
                let (cw, ch) =
                    st.renderer
                        .measure_taskbar_capsule(&st.summary, st.cfg.taskbar_layout, dpi);
                let offset_px = dpi_scale_px(st.cfg.taskbar_offset_x as f32, dpi);
                let target = compute_taskbar_capsule_rect(
                    tb_rect,
                    tray_rect,
                    orient,
                    cw,
                    ch,
                    offset_px,
                    dpi_scale_px(8.0, dpi),
                );
                let moved = target != st.last_taskbar_rect;
                let became_visible = !st.taskbar_visible;
                if need_redraw || moved || became_visible {
                    let _ = st.renderer.render_layered(
                        st.taskbar_hwnd,
                        target.left,
                        target.top,
                        target.width(),
                        target.height(),
                        dpi,
                        false,
                        &st.summary,
                        &st.cfg,
                        now_utc,
                    );
                    st.last_taskbar_rect = target;
                    let _ = SetWindowPos(
                        st.taskbar_hwnd,
                        HWND_TOPMOST,
                        target.left,
                        target.top,
                        target.width(),
                        target.height(),
                        SWP_NOACTIVATE,
                    );
                }
                if became_visible {
                    let _ = ShowWindow(st.taskbar_hwnd, SW_SHOWNA);
                    st.taskbar_visible = true;
                } else if GetForegroundWindow() == shell_tray {
                    let _ = SetWindowPos(
                        st.taskbar_hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    } else if st.taskbar_visible {
        let _ = ShowWindow(st.taskbar_hwnd, SW_HIDE);
        st.taskbar_visible = false;
    }

    // 2. Optional secondary monitor taskbars
    sync_secondary_taskbars(st, fullscreen, need_redraw, now_utc);

    // 3. Floating Bar Pill
    if st.cfg.floating_bar_enabled && (!fullscreen || !st.cfg.floating_bar_hide_on_fullscreen) {
        if !st.dragging {
            let ex_style = GetWindowLongPtrW(st.floating_hwnd, GWL_EXSTYLE);
            let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
            let want_transparent = st.cfg.floating_bar_locked && !alt_down;
            let target_ex = if want_transparent {
                ex_style | WS_EX_TRANSPARENT.0 as isize
            } else {
                ex_style & !(WS_EX_TRANSPARENT.0 as isize)
            };
            if target_ex != ex_style {
                SetWindowLongPtrW(st.floating_hwnd, GWL_EXSTYLE, target_ex);
            }

            let wa = monitor_work_area(st.floating_hwnd);
            let dpi = GetDpiForWindow(st.floating_hwnd).max(96);
            let (fw, fh) = st.renderer.measure_floating_pill(&st.summary, dpi);
            let target = compute_floating_rect_from_norm(
                wa,
                st.cfg.floating_bar_norm_x,
                st.cfg.floating_bar_norm_y,
                fw,
                fh,
            );
            let moved = target != st.last_floating_rect;
            let became_visible = !st.floating_visible;
            if need_redraw || moved || became_visible {
                let _ = st.renderer.render_layered(
                    st.floating_hwnd,
                    target.left,
                    target.top,
                    target.width(),
                    target.height(),
                    dpi,
                    true,
                    &st.summary,
                    &st.cfg,
                    now_utc,
                );
                st.last_floating_rect = target;
                let _ = SetWindowPos(
                    st.floating_hwnd,
                    HWND_TOPMOST,
                    target.left,
                    target.top,
                    target.width(),
                    target.height(),
                    SWP_NOACTIVATE,
                );
            }
            if became_visible {
                let _ = ShowWindow(st.floating_hwnd, SW_SHOWNA);
                st.floating_visible = true;
            }
        }
    } else if st.floating_visible {
        let _ = ShowWindow(st.floating_hwnd, SW_HIDE);
        st.floating_visible = false;
    }

    if need_redraw {
        st.dirty = false;
        st.last_render_minute = cur_min;
    }
}

unsafe fn sync_secondary_taskbars(
    st: &mut ThreadState,
    fullscreen: bool,
    need_redraw: bool,
    now_utc: i64,
) {
    if !st.cfg.taskbar_enabled
        || fullscreen
        || st.cfg.taskbar_multi_monitor != MultiMonitorMode::AllMonitors
    {
        for hwnd in st.secondary_hwnds.drain(..) {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }

    let sec_trays = find_secondary_taskbars();
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    while st.secondary_hwnds.len() < sec_trays.len() {
        if let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST,
            CLASS_TASKBAR,
            w!("AIQuotaMonitorTaskbarSec"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinst,
            None,
        ) {
            st.secondary_hwnds.push(hwnd);
        } else {
            break;
        }
    }
    while st.secondary_hwnds.len() > sec_trays.len() {
        if let Some(hwnd) = st.secondary_hwnds.pop() {
            let _ = DestroyWindow(hwnd);
        }
    }

    for (hwnd, tray_hwnd) in st.secondary_hwnds.iter().copied().zip(sec_trays) {
        let mut r = RECT::default();
        if GetWindowRect(tray_hwnd, &mut r).is_err() {
            continue;
        }
        let tb = Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        let mon = monitor_full_rect(tray_hwnd);
        let dpi = GetDpiForWindow(tray_hwnd).max(96);
        let orient = detect_taskbar_orientation(tb, mon);
        let (cw, ch) = st
            .renderer
            .measure_taskbar_capsule(&st.summary, st.cfg.taskbar_layout, dpi);
        let target = compute_taskbar_capsule_rect(
            tb,
            None,
            orient,
            cw,
            ch,
            dpi_scale_px(st.cfg.taskbar_offset_x as f32, dpi),
            dpi_scale_px(8.0, dpi),
        );
        if need_redraw {
            let _ = st.renderer.render_layered(
                hwnd,
                target.left,
                target.top,
                target.width(),
                target.height(),
                dpi,
                false,
                &st.summary,
                &st.cfg,
                now_utc,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                target.left,
                target.top,
                target.width(),
                target.height(),
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
}

unsafe fn find_secondary_taskbars() -> Vec<HWND> {
    unsafe extern "system" fn enum_proc(
        hwnd: HWND,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::BOOL {
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut buf);
        if len > 0 {
            let cls = String::from_utf16_lossy(&buf[..len as usize]);
            if cls == "Shell_SecondaryTrayWnd" {
                let out = &mut *(lparam.0 as *mut Vec<HWND>);
                out.push(hwnd);
            }
        }
        true.into()
    }

    let mut out = Vec::new();
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut out as *mut _ as isize));
    out
}

unsafe fn monitor_work_area(hwnd: HWND) -> Rect {
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut info).as_bool() {
        Rect {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        }
    } else {
        Rect::from_xywh(0, 0, 1920, 1032)
    }
}

unsafe fn monitor_full_rect(hwnd: HWND) -> Rect {
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut info).as_bool() {
        Rect {
            left: info.rcMonitor.left,
            top: info.rcMonitor.top,
            right: info.rcMonitor.right,
            bottom: info.rcMonitor.bottom,
        }
    } else {
        Rect::from_xywh(0, 0, 1920, 1080)
    }
}

unsafe fn is_fullscreen_active() -> bool {
    if let Ok(state) = SHQueryUserNotificationState() {
        if state == QUNS_RUNNING_D3D_FULL_SCREEN
            || state == QUNS_BUSY
            || state == QUNS_PRESENTATION_MODE
        {
            return true;
        }
    }
    let fg = GetForegroundWindow();
    if fg.is_invalid() {
        return false;
    }
    let mut cls_buf = [0u16; 64];
    let len = GetClassNameW(fg, &mut cls_buf);
    if len > 0 {
        let cls = String::from_utf16_lossy(&cls_buf[..len as usize]);
        if cls == "Progman" || cls == "WorkerW" || cls == "Shell_TrayWnd" {
            return false;
        }
    }
    let mut r = RECT::default();
    if GetWindowRect(fg, &mut r).is_err() {
        return false;
    }
    let fg_rect = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    let mon = monitor_full_rect(fg);
    is_rect_covering_monitor(fg_rect, mon)
}
