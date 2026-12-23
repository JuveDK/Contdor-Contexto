//! Ventana flotante Win32 (`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`),
//! bandeja del sistema, alertas de 180K y coordinación de estado en vivo.

pub mod renderer;

use crate::autocompact::{
    begin_compact_bypass, clear_compact_state,
    sync_enabled as sync_auto_compact_enabled, user_idle_ms, UiaSession,
    COMPACT_BYPASS_TTL_MS,
};
use crate::config::{AutoFollowMode, HudConfig};
use crate::ipc::{
    load_chat_models, load_chat_workspaces, load_last_hook_state, spawn_pipe_server,
};
use crate::model::{
    compact_k, format_thousands, now_epoch_ms, workspace_display_name, ChatMetrics, CompactPhase,
    HookIpcMessage, PressureLevel,
};
use crate::transcript::{
    find_transcript_for_conv, load_recent_annotations, load_recent_transcripts,
    normalize_transcript_path, TranscriptCursor,
};
use crate::watcher::{spawn_transcript_watcher, TranscriptWatchHandle, WatchEvent};
use renderer::{
    hit_test_dip, pressure_color, pressure_colorref_bgr, D2dRenderer, HitZone, RenderSnapshot,
    HUD_COLLAPSED_HEIGHT_DIP, HUD_EXPANDED_HEIGHT_DIP, HUD_HEADER_NUMS_X_DIP, HUD_WIDTH_DIP,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject,
    GetDC, GetMonitorInfoW, InvalidateRect, MonitorFromWindow, ReleaseDC, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW,
    GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TrackPopupMenu, TranslateMessage, CREATESTRUCTW, CS_DBLCLKS,
    CS_HREDRAW, CS_VREDRAW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GA_ROOTOWNER, GWLP_USERDATA, GWL_EXSTYLE, GW_HWNDPREV, HICON,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, ICONINFO, IDC_ARROW, IDC_HAND, LWA_ALPHA,
    MB_ICONEXCLAMATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CREATE,
    WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONUP, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

const WM_APP_STATE_DIRTY: u32 = WM_APP + 1;
const WM_APP_TRAY: u32 = WM_APP + 2;
const WM_APP_SHOW_HUD: u32 = WM_APP + 3;
const WM_APP_FOREGROUND: u32 = WM_APP + 4;
const WM_MOUSEHOVER: u32 = 0x02A1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TOOLTIP_HOVER_MS: u32 = 260;
const TIMER_PULSE_ID: usize = 1;
const TIMER_ANCHOR_ID: usize = 2;
const TRAY_ICON_ID: u32 = 1001;

const FAST_POLL_MS: u64 = 100;
const SLOW_UNFOCUSED_POLL_MS: u64 = 1_500;
/// Ventana (ms) en que un chat se considera ACTIVO para avisos de límite (2 h).
const ACTIVE_CHAT_WINDOW_MS: u64 = 2 * 60 * 60 * 1_000;
const PAUSED_POLL_MS: u64 = 400;
const PULSE_FAST_MS: u32 = 500;
const PULSE_SLOW_MS: u32 = 1_500;

const IDM_AUTO_WINDOW: u32 = 2001;
const IDM_RESET_ANCHOR: u32 = 2002;
const IDM_ALERT_180K: u32 = 2003;
const IDM_TOPMOST: u32 = 2004;
const IDM_TOGGLE_VISIBLE: u32 = 2005;
const IDM_EXIT: u32 = 2006;
const IDM_ONLY_FOREGROUND: u32 = 2007;
const IDM_AUTO_ACTIVITY: u32 = 2008;
const IDM_PIN_CURRENT: u32 = 2009;
const IDM_COMPACT_NOW: u32 = 2010;
const IDM_AUTO_COMPACT_180K: u32 = 2011;

static HUD_HWND_ATOMIC: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time_ms: u32,
) {
    if matches!(
        event,
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND
    ) {
        let raw = HUD_HWND_ATOMIC.load(Ordering::Acquire);
        if raw != 0 {
            let _ = unsafe {
                PostMessageW(
                    HWND(raw as *mut c_void),
                    WM_APP_FOREGROUND,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_INFO: u32 = 0x0000_0010;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;
const NIIF_WARNING: u32 = 0x0000_0002;
const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;

#[repr(C)]
struct NOTIFYICONDATAW {
    cb_size: u32,
    hwnd: HWND,
    uid: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: HICON,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: windows::core::GUID,
    h_balloon_icon: HICON,
}

impl Default for NOTIFYICONDATAW {
    fn default() -> Self {
        // SAFETY: Todos los campos escalares/arreglos de NOTIFYICONDATAW aceptan cero inicial.
        unsafe { std::mem::zeroed() }
    }
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NOTIFYICONDATAW) -> BOOL;
}

/// Señales compartidas sin contención para coordinar velocidad de sensado y despertar inmediato.
struct SensingSignals {
    enabled: Arc<AtomicBool>,
    slow_unfocused: AtomicBool,
    deferred_dirty: AtomicBool,
    drawer_expanded: AtomicBool,
    wakeup_lock: Mutex<()>,
    wakeup_cv: Condvar,
}

impl SensingSignals {
    fn new(enabled_init: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled_init)),
            slow_unfocused: AtomicBool::new(false),
            deferred_dirty: AtomicBool::new(false),
            drawer_expanded: AtomicBool::new(false),
            wakeup_lock: Mutex::new(()),
            wakeup_cv: Condvar::new(),
        }
    }

    fn wake_poller(&self) {
        let _g = self.wakeup_lock.lock().unwrap();
        self.wakeup_cv.notify_all();
    }
}

/// Estado compartido thread-safe entre hilo UI, watcher de archivos y servidor Named Pipe.
pub struct SharedState {
    pub cursors: HashMap<String, TranscriptCursor>,
    pub chat_models: HashMap<String, String>,
    pub chat_workspaces: HashMap<String, String>,
    pub active_conv_id: Option<String>,
    pub config: HudConfig,
    pub last_user_view_ms: u64,
    pub last_switch_epoch_ms: u64,
    pub last_fg_antigravity_hwnd: isize,
    pub last_fg_matched_workspace: Option<String>,
    pub compact_phase: CompactPhase,
    pub compact_notice: Option<(String, String)>,
    pub compact_job_active: Arc<AtomicBool>,
    pub compact_cancel: Arc<AtomicBool>,
}

struct WindowCtx {
    hwnd: HWND,
    tooltip_hwnd: HWND,
    shared: Arc<Mutex<SharedState>>,
    renderer: D2dRenderer,
    expanded: bool,
    visible: bool,
    user_hidden: bool,
    fg_active: bool,
    effective_topmost: bool,
    timers_running: bool,
    pulse_interval_ms: u32,
    grace_until_ms: u64,
    signals: Arc<SensingSignals>,
    pulse_on: bool,
    hover_expand: bool,
    hover_pin: bool,
    hover_compact_now: bool,
    hover_auto_compact: bool,
    hover_topmost: bool,
    hover_row: Option<usize>,
    last_hover_dip: (f32, f32),
    tooltip_visible: bool,
    tooltip_key: String,
    tooltip_title: String,
    tooltip_body: String,
    tooltip_level: PressureLevel,
    dragging: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    tray_icon: Option<HICON>,
    last_tray_level: Option<PressureLevel>,
    last_tray_tooltip: String,
    last_tray_update_ms: u64,
    last_border_bgr: u32,
    last_bounds: (i32, i32, i32, i32, bool),
    /// (workspace, título) del chat del último globo de aviso; se abre al hacer clic en él.
    balloon_target: Option<(String, String)>,
}

/// Punto de entrada principal del HUD gráfico.
pub fn run_hud_app() {
    // SAFETY: Inicialización Win32 DPI-Aware y mutex de instancia única.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mutex_name = w!("Local\\AntigravityContextHud_SingleInstance_v1");
        let _mutex = CreateMutexW(None, false, mutex_name);
        if windows::Win32::Foundation::GetLastError()
            == windows::Win32::Foundation::ERROR_ALREADY_EXISTS
        {
            let mut existing = FindWindowW(w!("AntigravityContextHudClass"), None).unwrap_or_default();
            if existing.0.is_null() {
                std::thread::sleep(std::time::Duration::from_millis(80));
                existing = FindWindowW(w!("AntigravityContextHudClass"), None).unwrap_or_default();
            }
            if !existing.0.is_null() {
                let _ = PostMessageW(existing, WM_APP_SHOW_HUD, WPARAM(0), LPARAM(0));
                return;
            }
        }
    }

    let config = HudConfig::load();
    sync_auto_compact_enabled(config.auto_compact_180k);
    let mut cursors = load_recent_transcripts(15);
    let mut chat_models = load_chat_models();
    let mut chat_workspaces = load_chat_workspaces();
    for (conv_id, cursor) in cursors.iter_mut() {
        if cursor.metrics.model.is_empty()
            && let Some(model_name) = chat_models.get(conv_id)
        {
            cursor.metrics.model = model_name.clone();
        }
        if cursor.metrics.workspace.is_empty()
            && let Some(ws) = chat_workspaces.get(conv_id)
        {
            cursor.metrics.workspace = ws.clone();
        }
    }

    let mut active_conv_id = None;
    let mut last_user_view_ms = 0u64;
    let mut best_ts = 0u64;

    if let Some(last_hook) = load_last_hook_state() {
        best_ts = last_hook.timestamp_ms;
        apply_hook_to_map(&mut cursors, &mut chat_models, &mut chat_workspaces, &last_hook);
        if config.auto_mode == AutoFollowMode::Activity {
            active_conv_id = Some(last_hook.conversation_id);
        } else if active_conv_id.is_none() {
            active_conv_id = Some(last_hook.conversation_id);
        }
    }

    if let Some(latest_ann) = load_recent_annotations(1).into_iter().next() {
        last_user_view_ms = latest_ann.last_view_ms;
        if let Some(cursor) = ensure_cursor_entry(
            &mut cursors,
            &chat_models,
            &chat_workspaces,
            &latest_ann.conv_id,
        ) {
            if !latest_ann.title.is_empty() {
                cursor.metrics.title = latest_ann.title.clone();
            }
            if latest_ann.last_view_ms > cursor.metrics.last_view_ms {
                cursor.metrics.last_view_ms = latest_ann.last_view_ms;
            }
        }
        if config.auto_mode == AutoFollowMode::ActiveWindow || latest_ann.last_view_ms >= best_ts {
            active_conv_id = Some(latest_ann.conv_id);
        }
    }

    if active_conv_id.is_none() {
        active_conv_id = cursors
            .values()
            .max_by_key(|c| (c.metrics.last_view_ms, c.metrics.last_activity_ms))
            .map(|c| c.metrics.conversation_id.clone());
    }

    let only_fg_init = config.only_when_foreground;
    let always_on_top_init = config.always_on_top;
    let signals = Arc::new(SensingSignals::new(!only_fg_init));
    let shared = Arc::new(Mutex::new(SharedState {
        cursors,
        chat_models,
        chat_workspaces,
        active_conv_id,
        config,
        last_user_view_ms,
        last_switch_epoch_ms: 0,
        last_fg_antigravity_hwnd: 0,
        last_fg_matched_workspace: None,
        compact_phase: CompactPhase::Idle,
        compact_notice: None,
        compact_job_active: Arc::new(AtomicBool::new(false)),
        compact_cancel: Arc::new(AtomicBool::new(false)),
    }));

    let renderer = match D2dRenderer::new() {
        Ok(r) => r,
        Err(_) => return,
    };

    // SAFETY: Registro de clase, creación de ventana flotante y loop Win32 estándar.
    unsafe {
        let h_inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("AntigravityContextHudClass");
        let bg_brush: HBRUSH = CreateSolidBrush(COLORREF(0x0017_110D));

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: h_inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let tip_class = w!("AntigravityContextTooltipClass");
        let tip_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(tooltip_wnd_proc),
            hInstance: h_inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: tip_class,
            ..Default::default()
        };
        RegisterClassExW(&tip_wc);

        let ctx = Box::new(WindowCtx {
            hwnd: HWND::default(),
            tooltip_hwnd: HWND::default(),
            shared: Arc::clone(&shared),
            renderer,
            expanded: false,
            visible: true,
            user_hidden: false,
            fg_active: !only_fg_init,
            effective_topmost: always_on_top_init,
            timers_running: false,
            pulse_interval_ms: PULSE_FAST_MS,
            grace_until_ms: now_epoch_ms().saturating_add(4_000),
            signals: Arc::clone(&signals),
            pulse_on: true,
            hover_expand: false,
            hover_pin: false,
            hover_compact_now: false,
            hover_auto_compact: false,
            hover_topmost: false,
            hover_row: None,
            last_hover_dip: (0.0, 0.0),
            tooltip_visible: false,
            tooltip_key: String::new(),
            tooltip_title: String::new(),
            tooltip_body: String::new(),
            tooltip_level: PressureLevel::Safe,
            dragging: false,
            drag_start_cursor: POINT::default(),
            drag_start_win: POINT::default(),
            tray_icon: None,
            last_tray_level: None,
            last_tray_tooltip: String::new(),
            last_tray_update_ms: 0,
            last_border_bgr: 0x0042_3026,
            last_bounds: (0, 0, 0, 0, always_on_top_init),
        balloon_target: None,
        });

        let mut ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        if always_on_top_init {
            ex_style |= WS_EX_TOPMOST;
        }
        let ctx_ptr = Box::into_raw(ctx);
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("Antigravity Context HUD"),
            WS_POPUP | WS_VISIBLE,
            100,
            20,
            HUD_WIDTH_DIP as i32,
            HUD_COLLAPSED_HEIGHT_DIP as i32,
            None,
            None,
            h_inst,
            Some(ctx_ptr as *const c_void),
        )
        .unwrap_or_default();

        if hwnd.0.is_null() {
            drop(Box::from_raw(ctx_ptr));
            return;
        }
        HUD_HWND_ATOMIC.store(hwnd.0 as isize, Ordering::Release);

        // Configurar transparencia sutil, esquinas redondeadas Win11 y tamaño exacto DPI.
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 245, LWA_ALPHA);
        let corner_pref: u32 = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );

        let tt_hwnd = CreateWindowExW(
            ex_style | WS_EX_TRANSPARENT,
            tip_class,
            w!("Context HUD Info"),
            WS_POPUP,
            0,
            0,
            280,
            80,
            hwnd,
            None,
            h_inst,
            Some(ctx_ptr as *const c_void),
        )
        .unwrap_or_default();
        if !tt_hwnd.0.is_null() {
            let _ = SetLayeredWindowAttributes(tt_hwnd, COLORREF(0), 248, LWA_ALPHA);
            let _ = DwmSetWindowAttribute(
                tt_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }

        let ctx_ref = &mut *ctx_ptr;
        ctx_ref.hwnd = hwnd;
        ctx_ref.tooltip_hwnd = tt_hwnd;
        add_or_update_tray(ctx_ref, None);
        evaluate_foreground_state(ctx_ref, false);
        sync_window_geometry(ctx_ref, true);
        refresh_visuals_and_alerts(ctx_ref);

        let hook_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let hook_min = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );

        // Iniciar watcher no recursivo, poller rápido en background (100 ms / 1500 ms sin foco) y servidor Named Pipe.
        let hwnd_raw = hwnd.0 as isize;
        let shared_w = Arc::clone(&shared);
        let signals_w = Arc::clone(&signals);
        let watch_handle = spawn_transcript_watcher(Arc::clone(&signals.enabled), move |event| {
            if signals_w.slow_unfocused.load(Ordering::Acquire)
                && matches!(event, WatchEvent::TranscriptChanged { .. })
            {
                signals_w.deferred_dirty.store(true, Ordering::Release);
                return;
            }
            let mut dirty = false;
            {
                let mut guard = shared_w.lock().unwrap();
                match event {
                    WatchEvent::TranscriptChanged {
                        product,
                        conv_id,
                        path,
                    } => {
                        let known_model = guard.chat_models.get(&conv_id).cloned();
                        let known_ws = guard.chat_workspaces.get(&conv_id).cloned();
                        let cursor = guard.cursors.entry(conv_id.clone()).or_insert_with(|| {
                            let mut c = TranscriptCursor::new(
                                conv_id.clone(),
                                path.to_string_lossy().into_owned(),
                                product,
                            );
                            if let Some(ref m) = known_model {
                                c.metrics.model = m.clone();
                            }
                            if let Some(ref ws) = known_ws {
                                c.metrics.workspace = ws.clone();
                            }
                            c
                        });
                        if cursor.metrics.model.is_empty()
                            && let Some(m) = known_model
                        {
                            cursor.metrics.model = m;
                        }
                        if cursor.metrics.workspace.is_empty()
                            && let Some(ws) = known_ws
                        {
                            cursor.metrics.workspace = ws;
                        }
                        if cursor.metrics.transcript_path.is_empty()
                            || cursor
                                .metrics
                                .transcript_path
                                .ends_with("transcript_full.jsonl")
                        {
                            cursor.metrics.transcript_path = path.to_string_lossy().into_owned();
                            cursor.byte_offset = 0;
                            cursor.trailing_bytes = 0;
                            cursor.baseline_tokens = 0;
                        }
                        if cursor.sync_incremental() {
                            let display_target = active_target_id_from_state(&guard);
                            let is_displayed = display_target.as_deref() == Some(&conv_id);
                            let is_current = guard.active_conv_id.as_deref() == Some(&conv_id);
                            let recently_switched =
                                now_epoch_ms().saturating_sub(guard.last_switch_epoch_ms) < 1_000;
                            let allow_activity_switch = guard.config.auto_follow
                                && guard.config.auto_mode == AutoFollowMode::Activity;
                            let mut switched = false;
                            if allow_activity_switch && !is_current && !recently_switched {
                                guard.last_switch_epoch_ms = now_epoch_ms();
                                guard.active_conv_id = Some(conv_id);
                                switched = true;
                            }
                            dirty = is_displayed
                                || switched
                                || signals_w.drawer_expanded.load(Ordering::Relaxed);
                        }
                    }
                    WatchEvent::AnnotationViewed(info) => {
                        let st = &mut *guard;
                        if let Some(cursor) = ensure_cursor_entry(
                            &mut st.cursors,
                            &st.chat_models,
                            &st.chat_workspaces,
                            &info.conv_id,
                        ) {
                            if !info.title.is_empty() && cursor.metrics.title != info.title {
                                cursor.metrics.title = info.title.clone();
                                dirty = true;
                            }
                            if info.last_view_ms > cursor.metrics.last_view_ms {
                                cursor.metrics.last_view_ms = info.last_view_ms;
                            }
                            if info.last_view_ms > cursor.metrics.last_activity_ms {
                                cursor.metrics.last_activity_ms = info.last_view_ms;
                            }
                        }
                        if guard.config.auto_follow && info.last_view_ms >= guard.last_user_view_ms
                        {
                            guard.last_user_view_ms = info.last_view_ms;
                            if guard.active_conv_id.as_deref() != Some(&info.conv_id) {
                                guard.last_switch_epoch_ms = now_epoch_ms();
                            }
                            guard.active_conv_id = Some(info.conv_id);
                            dirty = true;
                        }
                    }
                }
            }
            if dirty {
                if signals_w.slow_unfocused.load(Ordering::Acquire) {
                    signals_w.deferred_dirty.store(true, Ordering::Release);
                } else {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut c_void),
                        WM_APP_STATE_DIRTY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });

        spawn_fast_poller(
            hwnd_raw,
            Arc::clone(&shared),
            Arc::clone(&signals),
            watch_handle.clone(),
        );

        let shared_p = Arc::clone(&shared);
        let signals_p = Arc::clone(&signals);
        let watch_p = watch_handle;
        spawn_pipe_server(move |msg| {
            let is_ctrl =
                msg.kind == "pin" || msg.kind == "auto" || msg.kind == "autocompact_pause";
            if !is_ctrl && !signals_p.enabled.load(Ordering::Relaxed) {
                return;
            }
            if !msg.transcript_path.is_empty() {
                let norm = normalize_transcript_path(&msg.transcript_path);
                watch_p.watch_transcript_path(Path::new(&norm));
            } else if !msg.conversation_id.is_empty() {
                watch_p.watch_conv(&msg.conversation_id);
            }
            let slow_now = signals_p.slow_unfocused.load(Ordering::Acquire);
            let mut should_repaint = is_ctrl;
            let mut auto_compact_trigger: Option<(String, String, String, String, u64, u64, bool)> =
                None;
            {
                let mut guard = shared_p.lock().unwrap();
                match msg.kind.as_str() {
                    "autocompact_pause" if !msg.conversation_id.is_empty() => {
                        let st = &mut *guard;
                        apply_hook_to_map(
                            &mut st.cursors,
                            &mut st.chat_models,
                            &mut st.chat_workspaces,
                            &msg,
                        );
                        let (ws, title, tp, cp_count, tok) = guard
                            .cursors
                            .get(&msg.conversation_id)
                            .map(|c| {
                                (
                                    c.metrics.workspace.clone(),
                                    c.metrics.title.clone(),
                                    c.metrics.transcript_path.clone(),
                                    c.metrics.checkpoint_count,
                                    c.metrics.exact_context_tokens(),
                                )
                            })
                            .unwrap_or_default();
                        let is_manual = msg.termination_reason == "MANUAL";
                        auto_compact_trigger = Some((
                            msg.conversation_id.clone(),
                            ws,
                            title,
                            tp,
                            cp_count,
                            tok,
                            is_manual,
                        ));
                        signals_p.wake_poller();
                    }
                    "pin" if !msg.conversation_id.is_empty() => {
                        let st = &mut *guard;
                        apply_hook_to_map(
                            &mut st.cursors,
                            &mut st.chat_models,
                            &mut st.chat_workspaces,
                            &msg,
                        );
                        guard.config.auto_follow = false;
                        guard.config.pinned_conv = Some(msg.conversation_id.clone());
                        guard.config.save();
                        if guard.active_conv_id.as_deref() != Some(&msg.conversation_id) {
                            guard.last_switch_epoch_ms = now_epoch_ms();
                        }
                        guard.active_conv_id = Some(msg.conversation_id.clone());
                        signals_p.slow_unfocused.store(false, Ordering::Release);
                        signals_p.wake_poller();
                    }
                    "auto" => {
                        guard.config.auto_follow = true;
                        guard.config.pinned_conv = None;
                        if msg.hook_event_name.ends_with(":activity") {
                            guard.config.auto_mode = AutoFollowMode::Activity;
                        } else if msg.hook_event_name.ends_with(":window") {
                            guard.config.auto_mode = AutoFollowMode::ActiveWindow;
                        }
                        guard.config.save();
                        if !msg.conversation_id.is_empty() {
                            if guard.active_conv_id.as_deref() != Some(&msg.conversation_id) {
                                guard.last_switch_epoch_ms = now_epoch_ms();
                            }
                            guard.active_conv_id = Some(msg.conversation_id.clone());
                        } else if let Some(latest) = guard
                            .cursors
                            .values()
                            .max_by_key(|c| (c.metrics.last_view_ms, c.metrics.last_activity_ms))
                            .map(|c| c.metrics.conversation_id.clone())
                        {
                            guard.active_conv_id = Some(latest);
                        }
                        signals_p.wake_poller();
                    }
                    _ => {
                        let st = &mut *guard;
                        apply_hook_to_map(
                            &mut st.cursors,
                            &mut st.chat_models,
                            &mut st.chat_workspaces,
                            &msg,
                        );
                        let is_explicit_focus = msg.kind == "focus";
                        let allow_activity_switch = guard.config.auto_follow
                            && guard.config.auto_mode == AutoFollowMode::Activity;
                        let mut switched = false;
                        if !msg.conversation_id.is_empty()
                            && (is_explicit_focus || allow_activity_switch)
                        {
                            if is_explicit_focus {
                                guard.last_user_view_ms =
                                    guard.last_user_view_ms.max(msg.timestamp_ms);
                                if let Some(c) = guard.cursors.get_mut(&msg.conversation_id) {
                                    c.metrics.last_view_ms =
                                        c.metrics.last_view_ms.max(msg.timestamp_ms);
                                }
                            }
                            if guard.active_conv_id.as_deref() != Some(&msg.conversation_id) {
                                guard.last_switch_epoch_ms = now_epoch_ms();
                                switched = true;
                            }
                            guard.active_conv_id = Some(msg.conversation_id.clone());
                        }
                        let displayed = active_target_id_from_state(&guard);
                        let affected_displayed =
                            displayed.as_deref() == Some(msg.conversation_id.as_str());
                        should_repaint = is_explicit_focus
                            || switched
                            || affected_displayed
                            || signals_p.drawer_expanded.load(Ordering::Relaxed);
                    }
                }
            }
            if let Some((
                conv_id,
                workspace,
                title,
                transcript_path,
                baseline_checkpoint,
                baseline_tokens,
                manual,
            )) = auto_compact_trigger
            {
                spawn_compact_worker(CompactJobSpec {
                    hwnd_raw,
                    shared: Arc::clone(&shared_p),
                    signals: Arc::clone(&signals_p),
                    conv_id,
                    workspace,
                    title,
                    transcript_path,
                    baseline_checkpoint,
                    baseline_tokens,
                    manual,
                    known_running: true,
                    already_paused_by_hook: true,
                    queued_at_ms: 0,
                });
            }
            if !is_ctrl && slow_now {
                if should_repaint {
                    signals_p.deferred_dirty.store(true, Ordering::Release);
                }
                return;
            }
            if should_repaint {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut c_void),
                    WM_APP_STATE_DIRTY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !hook_fg.is_invalid() {
            let _ = UnhookWinEvent(hook_fg);
        }
        if !hook_min.is_invalid() {
            let _ = UnhookWinEvent(hook_min);
        }
        HUD_HWND_ATOMIC.store(0, Ordering::Release);
        let _ = DeleteObject(bg_brush);
    }
}

fn spawn_fast_poller(
    hwnd_raw: isize,
    shared: Arc<Mutex<SharedState>>,
    signals: Arc<SensingSignals>,
    watch_handle: TranscriptWatchHandle,
) {
    std::thread::spawn(move || {
        let mut tick: u64 = 0;
        loop {
            let sensing = signals.enabled.load(Ordering::Acquire);
            let slow = signals.slow_unfocused.load(Ordering::Acquire);
            let wait_ms = if !sensing {
                PAUSED_POLL_MS
            } else if slow {
                SLOW_UNFOCUSED_POLL_MS
            } else {
                FAST_POLL_MS
            };
            {
                let guard = signals.wakeup_lock.lock().unwrap();
                let _ = signals
                    .wakeup_cv
                    .wait_timeout(guard, std::time::Duration::from_millis(wait_ms));
            }
            if !signals.enabled.load(Ordering::Acquire) {
                continue;
            }
            let slow_now = signals.slow_unfocused.load(Ordering::Acquire);
            let had_deferred = signals.deferred_dirty.swap(false, Ordering::AcqRel);
            tick = tick.wrapping_add(1);
            let check_all_recent = slow_now || (tick % 5 == 0);

            let candidates: Vec<(String, String, u64)> = {
                let g = shared.lock().unwrap();
                let target_id = active_target_id_from_state(&g);
                let mut list = Vec::new();
                if let Some(ref tid) = target_id {
                    let (tp, off) = g
                        .cursors
                        .get(tid)
                        .map(|c| (c.metrics.transcript_path.clone(), c.byte_offset))
                        .unwrap_or_default();
                    list.push((tid.clone(), tp, off));
                }
                if check_all_recent {
                    let mut recent: Vec<_> = g
                        .cursors
                        .values()
                        .filter(|c| Some(&c.metrics.conversation_id) != target_id.as_ref())
                        .map(|c| {
                            (
                                c.metrics.last_activity_ms,
                                c.metrics.conversation_id.clone(),
                                c.metrics.transcript_path.clone(),
                                c.byte_offset,
                            )
                        })
                        .collect();
                    recent.sort_by(|a, b| b.0.cmp(&a.0));
                    for (_, cid, tp, off) in recent.into_iter().take(4) {
                        list.push((cid, tp, off));
                    }
                }
                list
            };

            let mut changed_convs: Vec<(String, Option<String>)> = Vec::new();
            for (conv_id, mut path_str, known_offset) in candidates {
                if path_str.is_empty()
                    && let Some((_, tp)) = find_transcript_for_conv(&conv_id)
                {
                    path_str = tp.to_string_lossy().into_owned();
                }
                if path_str.is_empty() {
                    continue;
                }
                if let Ok(meta) = std::fs::metadata(&path_str)
                    && meta.len() != known_offset
                {
                    watch_handle.watch_transcript_path(Path::new(&path_str));
                    changed_convs.push((conv_id, Some(path_str)));
                }
            }

            let mut any_dirty = had_deferred;
            if !changed_convs.is_empty() {
                let mut g = shared.lock().unwrap();
                let display_id = active_target_id_from_state(&g);
                let expanded = signals.drawer_expanded.load(Ordering::Relaxed);
                for (conv_id, path_opt) in changed_convs {
                    if let Some(cursor) = g.cursors.get_mut(&conv_id) {
                        if cursor.metrics.transcript_path.is_empty()
                            && let Some(p) = path_opt
                        {
                            cursor.metrics.transcript_path = p;
                        }
                        if cursor.sync_incremental()
                            && (expanded || display_id.as_deref() == Some(&conv_id))
                        {
                            any_dirty = true;
                        }
                    }
                }
            }
            if any_dirty {
                // SAFETY: `hwnd_raw` apunta a la ventana principal viva durante la vida del proceso.
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut c_void),
                        WM_APP_STATE_DIRTY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    });
}

fn ensure_cursor_entry<'a>(
    cursors: &'a mut HashMap<String, TranscriptCursor>,
    chat_models: &HashMap<String, String>,
    chat_workspaces: &HashMap<String, String>,
    conv_id: &str,
) -> Option<&'a mut TranscriptCursor> {
    if !cursors.contains_key(conv_id) {
        let (product, tp) = find_transcript_for_conv(conv_id)?;
        let mut cursor =
            TranscriptCursor::new(conv_id.to_string(), tp.to_string_lossy().into_owned(), product);
        if let Some(model_name) = chat_models.get(conv_id) {
            cursor.metrics.model = model_name.clone();
        }
        if let Some(ws) = chat_workspaces.get(conv_id) {
            cursor.metrics.workspace = ws.clone();
        }
        cursor.sync_incremental();
        cursors.insert(conv_id.to_string(), cursor);
    } else if let Some(cursor) = cursors.get_mut(conv_id) {
        if cursor.metrics.model.is_empty()
            && let Some(model_name) = chat_models.get(conv_id)
        {
            cursor.metrics.model = model_name.clone();
        }
        if cursor.metrics.workspace.is_empty()
            && let Some(ws) = chat_workspaces.get(conv_id)
        {
            cursor.metrics.workspace = ws.clone();
        }
    }
    cursors.get_mut(conv_id)
}

fn apply_hook_to_map(
    cursors: &mut HashMap<String, TranscriptCursor>,
    chat_models: &mut HashMap<String, String>,
    chat_workspaces: &mut HashMap<String, String>,
    msg: &HookIpcMessage,
) {
    let conv_id = msg.conversation_id.clone();
    let normalized_tp = normalize_transcript_path(&msg.transcript_path);
    let entry = cursors.entry(conv_id.clone()).or_insert_with(|| {
        let (product, tp) = if !normalized_tp.is_empty() {
            ("Antigravity".to_string(), normalized_tp.clone())
        } else {
            find_transcript_for_conv(&conv_id)
                .map(|(pr, p)| (pr, p.to_string_lossy().into_owned()))
                .unwrap_or_else(|| ("Antigravity".to_string(), String::new()))
        };
        TranscriptCursor::new(conv_id.clone(), tp, product)
    });

    if !normalized_tp.is_empty() && entry.metrics.transcript_path.is_empty() {
        entry.metrics.transcript_path = normalized_tp;
    }
    if let Some(first_ws) = msg.workspace_paths.first() {
        let name = workspace_display_name(first_ws);
        if !name.is_empty() {
            entry.metrics.workspace = name.clone();
            if !conv_id.is_empty() {
                chat_workspaces.insert(conv_id.clone(), name);
            }
        }
    } else if entry.metrics.workspace.is_empty()
        && let Some(known_ws) = chat_workspaces.get(&conv_id)
    {
        entry.metrics.workspace = known_ws.clone();
    }
    if !msg.model_name.is_empty() {
        entry.metrics.model = msg.model_name.clone();
        if !conv_id.is_empty() {
            chat_models.insert(conv_id.clone(), msg.model_name.clone());
        }
    } else if entry.metrics.model.is_empty()
        && let Some(known) = chat_models.get(&conv_id)
    {
        entry.metrics.model = known.clone();
    }

    entry.sync_incremental();

    let hook_is_recent = now_epoch_ms().saturating_sub(msg.timestamp_ms) <= 20_000;
    match msg.hook_event_name.as_str() {
        "SessionStart" | "PreInvocation" if hook_is_recent => {
            entry.metrics.is_running = true;
            entry.metrics.active_tool = None;
        }
        "PreToolUse" if hook_is_recent => {
            entry.metrics.is_running = true;
            entry.metrics.active_tool =
                (!msg.tool_name.is_empty()).then(|| msg.tool_name.clone());
        }
        "PostToolUse" if hook_is_recent => {
            entry.metrics.is_running = true;
            entry.metrics.active_tool = None;
        }
        "PostInvocation" | "Stop" => {
            entry.metrics.is_running = false;
            entry.metrics.active_tool = None;
        }
        _ => {}
    }

    entry.metrics.last_activity_ms = msg.timestamp_ms.max(entry.metrics.last_activity_ms);
}

unsafe fn dpi_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

unsafe fn sync_window_geometry(ctx: &mut WindowCtx, force_pos: bool) {
    let scale = unsafe { dpi_scale(ctx.hwnd) };
    let w = (HUD_WIDTH_DIP * scale).round() as i32;
    let h_dip = if ctx.expanded {
        HUD_EXPANDED_HEIGHT_DIP
    } else {
        HUD_COLLAPSED_HEIGHT_DIP
    };
    let h = (h_dip * scale).round() as i32;

    let (x, y, has_custom) = {
        let guard = ctx.shared.lock().unwrap();
        let custom = guard.config.custom_x.zip(guard.config.custom_y);
        let (x, y) = custom.unwrap_or_else(|| compute_top_right_anchor(ctx.hwnd, w, scale));
        (x, y, custom.is_some())
    };
    let topmost = ctx.effective_topmost;

    let target_bounds = (x, y, w, h, topmost);
    if !force_pos && ctx.last_bounds == target_bounds {
        return;
    }
    let prev_topmost = ctx.last_bounds.4;
    let first_sync = ctx.last_bounds.2 == 0;
    ctx.last_bounds = target_bounds;

    let insert_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    let mut flags = SWP_NOACTIVATE;
    if has_custom && !force_pos {
        flags |= SWP_NOMOVE;
    }
    if !topmost && !prev_topmost && !first_sync && !force_pos {
        flags |= SWP_NOZORDER;
    }

    unsafe {
        let should_clear_tip_topmost =
            !topmost && !ctx.tooltip_hwnd.0.is_null() && (prev_topmost || first_sync);
        if should_clear_tip_topmost {
            let _ = SetWindowPos(
                ctx.tooltip_hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = SetWindowPos(ctx.hwnd, insert_after, x, y, w, h, flags);
        if should_clear_tip_topmost {
            // Repetir tras bajar el owner para garantizar que el tooltip owned libere WS_EX_TOPMOST.
            let _ = SetWindowPos(
                ctx.tooltip_hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        if topmost && !ctx.tooltip_hwnd.0.is_null() && (!prev_topmost || first_sync) {
            let _ = SetWindowPos(
                ctx.tooltip_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    ctx.renderer.resize(w as u32, h as u32);
}

/// Determina si existe una ventana visible real cubriendo el HUD en el orden Z actual.
unsafe fn is_hud_occluded(hud_hwnd: HWND, tooltip_hwnd: HWND) -> bool {
    let mut hud_rc = RECT::default();
    if unsafe { GetWindowRect(hud_hwnd, &mut hud_rc) }.is_err() {
        return false;
    }
    let mut prev = unsafe { GetWindow(hud_hwnd, GW_HWNDPREV) }.unwrap_or_default();
    while !prev.0.is_null() {
        if prev != tooltip_hwnd
            && unsafe { IsWindowVisible(prev).as_bool() }
            && !unsafe { IsIconic(prev).as_bool() }
        {
            let ex_style = unsafe { GetWindowLongPtrW(prev, GWL_EXSTYLE) } as u32;
            if (ex_style & WS_EX_TRANSPARENT.0) == 0 {
                let mut rc = RECT::default();
                if unsafe { GetWindowRect(prev, &mut rc) }.is_ok()
                    && (rc.right - rc.left) > 10
                    && (rc.bottom - rc.top) > 10
                    && rc.left < hud_rc.right
                    && rc.right > hud_rc.left
                    && rc.top < hud_rc.bottom
                    && rc.bottom > hud_rc.top
                {
                    let mut cloaked: u32 = 0;
                    let is_cloaked = unsafe {
                        DwmGetWindowAttribute(
                            prev,
                            DWMWA_CLOAKED,
                            &mut cloaked as *mut u32 as *mut c_void,
                            std::mem::size_of::<u32>() as u32,
                        )
                        .is_ok()
                            && cloaked != 0
                    };
                    if !is_cloaked {
                        return true;
                    }
                }
            }
        }
        prev = unsafe { GetWindow(prev, GW_HWNDPREV) }.unwrap_or_default();
    }
    false
}

/// Calcula si el HUD debe estar efectivamente en la banda TopMost:
/// - Con pincho activado (`always_on_top = true`): siempre encima de todas las apps.
/// - Con pincho desactivado (`always_on_top = false`): permanece encima de Antigravity cuando
///   Antigravity tiene el foco, conserva su estado si el propio HUD abre un menú contextual y
///   cede el primer plano cuando el usuario selecciona otra aplicación.
fn compute_effective_topmost(
    always_on_top: bool,
    prev_effective_topmost: bool,
    antigravity_focused: bool,
    self_focused: bool,
) -> bool {
    if always_on_top || antigravity_focused {
        true
    } else if self_focused {
        prev_effective_topmost
    } else {
        false
    }
}

/// Aplica el estado efectivo de TopMost sobre el HUD y su tooltip sin robar foco.
/// Cuando pasa de TopMost a libre por cambio de foco a otra aplicación (`place_behind_fg`),
/// posiciona el HUD justo detrás de esa ventana si esta no es TopMost.
unsafe fn apply_effective_topmost(
    ctx: &mut WindowCtx,
    desired_topmost: bool,
    place_behind_fg: Option<HWND>,
) {
    let changed = desired_topmost != ctx.effective_topmost;
    ctx.effective_topmost = desired_topmost;
    ctx.last_bounds.4 = desired_topmost;
    if !changed {
        return;
    }

    unsafe {
        if desired_topmost {
            let _ = SetWindowPos(
                ctx.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            if !ctx.tooltip_hwnd.0.is_null() {
                let _ = SetWindowPos(
                    ctx.tooltip_hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        } else {
            if place_behind_fg.is_some() {
                hide_tooltip(ctx);
            }
            if !ctx.tooltip_hwnd.0.is_null() {
                let _ = SetWindowPos(
                    ctx.tooltip_hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                ctx.hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            if !ctx.tooltip_hwnd.0.is_null() {
                // Repetir tras bajar el owner para garantizar que el tooltip owned libere WS_EX_TOPMOST.
                let _ = SetWindowPos(
                    ctx.tooltip_hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            if let Some(fg) = place_behind_fg
                && !fg.0.is_null()
                && fg != ctx.hwnd
                && fg != ctx.tooltip_hwnd
                && !IsIconic(fg).as_bool()
            {
                let fg_ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
                if (fg_ex & WS_EX_TOPMOST.0) == 0 {
                    let _ = SetWindowPos(
                        ctx.hwnd,
                        fg,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
}

/// Alterna el modo "Siempre en primer plano" (pincho / TopMost) y sincroniza Z-order + tooltip.
/// Con pincho desactivado, el HUD sigue acompañando a Antigravity encima suyo y solo pasa
/// detrás cuando el usuario selecciona otra aplicación.
unsafe fn toggle_always_on_top(ctx: &mut WindowCtx) {
    let always_on_top = {
        let mut g = ctx.shared.lock().unwrap();
        g.config.always_on_top = !g.config.always_on_top;
        g.config.save();
        g.config.always_on_top
    };
    let fg = unsafe { foreground_antigravity_info(ctx.hwnd) };
    let desired = compute_effective_topmost(
        always_on_top,
        false,
        fg.antigravity_hwnd.is_some(),
        false,
    );
    unsafe {
        apply_effective_topmost(ctx, desired, None);
        sync_window_geometry(ctx, false);
        let _ = InvalidateRect(ctx.hwnd, None, false);
        if ctx.tooltip_visible {
            let (hx, hy) = ctx.last_hover_dip;
            show_or_update_tooltip(ctx, hx, hy);
        }
    }
}

/// Alterna la auto-compactación en 180K (límite real del modelo), persiste en Registro y sincroniza con el hook.
unsafe fn toggle_auto_compact_180k(ctx: &mut WindowCtx) {
    let enabled = {
        let mut g = ctx.shared.lock().unwrap();
        g.config.auto_compact_180k = !g.config.auto_compact_180k;
        g.config.save();
        g.config.auto_compact_180k
    };
    sync_auto_compact_enabled(enabled);
    unsafe {
        let _ = InvalidateRect(ctx.hwnd, None, false);
        if ctx.tooltip_visible {
            let (hx, hy) = ctx.last_hover_dip;
            show_or_update_tooltip(ctx, hx, hy);
        }
    }
}

/// Ejecuta `/compact` en el chat activo (si está trabajando: pausa -> `/compact` -> `continúa`;
/// si está en espera: solo `/compact`). Si ya hay una compactación en curso, la cancela.
unsafe fn trigger_compact_now(ctx: &mut WindowCtx) {
    let (job_active, cancel_flag) = {
        let g = ctx.shared.lock().unwrap();
        (
            g.compact_job_active.load(Ordering::Acquire),
            Arc::clone(&g.compact_cancel),
        )
    };
    if job_active {
        COMPACT_QUEUE.lock().unwrap().clear();
        cancel_flag.store(true, Ordering::Release);
        let conv_opt = {
            let mut g = ctx.shared.lock().unwrap();
            g.compact_phase = CompactPhase::Idle;
            active_target_id_from_state(&g)
        };
        if let Some(cid) = conv_opt {
            clear_compact_state(&cid);
        }
        unsafe {
            let _ = InvalidateRect(ctx.hwnd, None, false);
        }
        return;
    }

    let spec = {
        let g = ctx.shared.lock().unwrap();
        let target_id = active_target_id_from_state(&g);
        let metrics = target_id
            .as_deref()
            .and_then(|id| g.cursors.get(id).map(|c| &c.metrics));
        let (conv_id, workspace, title, transcript_path, cp_count, tok, running) = match metrics {
            Some(m) => (
                m.conversation_id.clone(),
                m.workspace.clone(),
                m.title.clone(),
                m.transcript_path.clone(),
                m.checkpoint_count,
                m.exact_context_tokens(),
                m.is_running,
            ),
            None => (
                target_id.unwrap_or_default(),
                String::new(),
                String::new(),
                String::new(),
                0,
                0,
                false,
            ),
        };
        CompactJobSpec {
            hwnd_raw: ctx.hwnd.0 as isize,
            shared: Arc::clone(&ctx.shared),
            signals: Arc::clone(&ctx.signals),
            conv_id,
            workspace,
            title,
            transcript_path,
            baseline_checkpoint: cp_count,
            baseline_tokens: tok,
            manual: true,
            known_running: running,
            already_paused_by_hook: false,
            queued_at_ms: 0,
        }
    };

    spawn_compact_worker(spec);
}

#[derive(Clone)]
struct CompactJobSpec {
    queued_at_ms: u64,
    hwnd_raw: isize,
    shared: Arc<Mutex<SharedState>>,
    signals: Arc<SensingSignals>,
    conv_id: String,
    workspace: String,
    title: String,
    transcript_path: String,
    baseline_checkpoint: u64,
    baseline_tokens: u64,
    manual: bool,
    known_running: bool,
    already_paused_by_hook: bool,
}

fn post_hud_dirty(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    // SAFETY: `hwnd_raw` es el HWND principal del HUD mientras el proceso está activo.
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd_raw as *mut c_void),
            WM_APP_STATE_DIRTY,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn list_antigravity_windows() -> Vec<(HWND, String, bool)> {
    struct Search {
        self_pid: u32,
        wins: Vec<(HWND, String, bool)>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` apunta a `Search` en stack durante `EnumWindows`.
        unsafe {
            let s = &mut *(lparam.0 as *mut Search);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == s.self_pid {
                return BOOL(1);
            }
            if is_hwnd_antigravity_process(hwnd) {
                let iconic = IsIconic(hwnd).as_bool();
                let ok_size = iconic
                    || visible_window_rect(hwnd)
                        .is_some_and(|rc| (rc.right - rc.left) >= 500 && (rc.bottom - rc.top) >= 350);
                if ok_size {
                    let title = read_window_title_string(hwnd);
                    s.wins.push((hwnd, title, iconic));
                }
            }
            BOOL(1)
        }
    }
    let mut search = Search {
        self_pid: unsafe { GetCurrentProcessId() },
        wins: Vec::new(),
    };
    // SAFETY: Enumeración síncrona de ventanas top-level.
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut search as *mut Search as isize));
    }
    search.wins
}

fn window_title_matches_chat(win_title: &str, workspace: &str, chat_title: &str) -> bool {
    let low = win_title.to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    if !workspace.trim().is_empty() && low.contains(&workspace.trim().to_ascii_lowercase()) {
        return true;
    }
    let prefix: String = chat_title
        .trim()
        .chars()
        .take(18)
        .collect::<String>()
        .to_ascii_lowercase();
    prefix.len() >= 6 && low.contains(&prefix)
}

/// Trae al frente la ventana de Antigravity del proyecto/chat del aviso (restaura si está minimizada).
fn open_antigravity_for_chat(workspace: &str, title: &str) {
    let wins = list_antigravity_windows();
    let target = wins
        .iter()
        .find(|(_, t, _)| window_title_matches_chat(t, workspace, title))
        .or_else(|| wins.first())
        .map(|(h, _, iconic)| (*h, *iconic));
    if let Some((h, iconic)) = target {
        // SAFETY: h proviene de la enumeración de ventanas de Antigravity.
        unsafe {
            if iconic {
                let _ = ShowWindow(h, windows::Win32::UI::WindowsAndMessaging::SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
    }
}

fn resolve_target_antigravity_window(
    shared: &Arc<Mutex<SharedState>>,
    _conv_id: &str,
    workspace: &str,
    title: &str,
    manual: bool,
) -> Result<HWND, String> {
    let wins = list_antigravity_windows();
    if wins.is_empty() {
        return Err("No se encontró ninguna ventana abierta de Antigravity.".to_string());
    }

    let last_fg_raw = shared.lock().unwrap().last_fg_antigravity_hwnd;

    if manual {
        if last_fg_raw != 0
            && let Some((h, _, _)) = wins.iter().find(|(h, _, _)| h.0 as isize == last_fg_raw)
        {
            return Ok(*h);
        }
        if let Some((h, _, _)) = wins
            .iter()
            .find(|(_, t, iconic)| !iconic && window_title_matches_chat(t, workspace, title))
        {
            return Ok(*h);
        }
        if let Some((h, _, _)) = wins.iter().find(|(_, _, iconic)| !iconic) {
            return Ok(*h);
        }
        return Ok(wins[0].0);
    }

    if let Some((h, _, iconic)) = wins
        .iter()
        .find(|(_, t, _)| window_title_matches_chat(t, workspace, title))
    {
        if *iconic {
            return Err(
                "Antigravity está minimizado tras pausar en 180K. Ábrelo y pulsa Compactar."
                    .to_string(),
            );
        }
        return Ok(*h);
    }

    if wins.len() == 1 {
        let (h, _, iconic) = wins[0];
        if iconic {
            return Err(
                "Antigravity está minimizado tras pausar en 180K. Ábrelo y pulsa Compactar."
                    .to_string(),
            );
        }
        return Ok(h);
    }

    if last_fg_raw != 0
        && let Some((h, _, iconic)) = wins.iter().find(|(h, _, _)| h.0 as isize == last_fg_raw)
        && !iconic
    {
        return Ok(*h);
    }

    Err(
        "Hay varias ventanas de Antigravity y no se pudo confirmar cuál muestra el chat pausado."
            .to_string(),
    )
}

/// Cola de compactaciones pendientes (chats que alcanzaron el límite mientras había otro trabajo
/// o mientras no eran el chat visible). Se procesan una a una en cuanto es seguro.
static COMPACT_QUEUE: Mutex<Vec<CompactJobSpec>> = Mutex::new(Vec::new());
const QUEUE_MAX_WAIT_MS: u64 = 30 * 60 * 1000;

fn enqueue_compact(spec: CompactJobSpec) {
    let mut q = COMPACT_QUEUE.lock().unwrap();
    if !spec.conv_id.is_empty() && q.iter().any(|s| s.conv_id == spec.conv_id) {
        return;
    }
    q.push(spec);
}

/// Chat que el usuario está viendo en el workspace dado (última vista registrada).
fn best_viewed_conv(shared: &Arc<Mutex<SharedState>>, workspace: &str, conv_id: &str) -> String {
    let g = shared.lock().unwrap();
    let ws = if workspace.trim().is_empty() {
        g.cursors.get(conv_id).map(|c| c.metrics.workspace.clone()).unwrap_or_default()
    } else {
        workspace.to_string()
    };
    if ws.trim().is_empty() {
        return active_target_id_from_state(&g).unwrap_or_default();
    }
    select_best_conv_for_workspace(&g.cursors, &ws).unwrap_or_default()
}

fn spawn_compact_worker(spec: CompactJobSpec) {
    let (job_active, cancel_flag) = {
        let g = spec.shared.lock().unwrap();
        (Arc::clone(&g.compact_job_active), Arc::clone(&g.compact_cancel))
    };
    if job_active.swap(true, Ordering::AcqRel) {
        enqueue_compact(spec);
        return;
    }
    cancel_flag.store(false, Ordering::Release);

    std::thread::spawn(move || {
        struct JobGuard {
            hwnd_raw: isize,
            shared: Arc<Mutex<SharedState>>,
            conv_id: String,
            job_active: Arc<AtomicBool>,
            requeued: bool,
        }
        impl Drop for JobGuard {
            fn drop(&mut self) {
                if !self.requeued && !self.conv_id.is_empty() {
                    clear_compact_state(&self.conv_id);
                }
                {
                    let mut g = self.shared.lock().unwrap();
                    g.compact_phase = CompactPhase::Idle;
                }
                self.job_active.store(false, Ordering::Release);
                post_hud_dirty(self.hwnd_raw);
                let next = {
                    let mut q = COMPACT_QUEUE.lock().unwrap();
                    if q.is_empty() { None } else { Some(q.remove(0)) }
                };
                if let Some(n) = next {
                    spawn_compact_worker(n);
                }
            }
        }

        let mut _guard = JobGuard {
            hwnd_raw: spec.hwnd_raw,
            shared: Arc::clone(&spec.shared),
            conv_id: spec.conv_id.clone(),
            job_active: Arc::clone(&job_active),
            requeued: false,
        };

        let set_phase = |phase: CompactPhase| {
            {
                let mut g = spec.shared.lock().unwrap();
                g.compact_phase = phase;
            }
            post_hud_dirty(spec.hwnd_raw);
        };
        let set_notice = |title: &str, body: String| {
            {
                let mut g = spec.shared.lock().unwrap();
                g.compact_notice = Some((title.to_string(), body));
            }
            post_hud_dirty(spec.hwnd_raw);
        };
        let is_cancelled = || cancel_flag.load(Ordering::Acquire);

        // Solo se escribe en el chat correcto: un chat en 2.º plano espera en cola hasta que se vea.
        let initial_best = best_viewed_conv(&spec.shared, &spec.workspace, &spec.conv_id);
        if !spec.manual && !spec.conv_id.is_empty() && initial_best != spec.conv_id {
            let now = now_epoch_ms();
            let mut again = spec.clone();
            if again.queued_at_ms == 0 {
                again.queued_at_ms = now;
                set_notice(
                    "Compactación pendiente",
                    format!(
                        "«{}» alcanzó el límite. Ábrelo y se compactará solo.",
                        if spec.title.is_empty() { spec.conv_id.clone() } else { spec.title.clone() }
                    ),
                );
            }
            if now.saturating_sub(again.queued_at_ms) > QUEUE_MAX_WAIT_MS {
                set_notice("Compactación cancelada", "El chat no se abrió en 30 min; pulsa Compactar al volver.".to_string());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1_500));
            _guard.requeued = true;
            enqueue_compact(again);
            return;
        }
        let guard_shared = Arc::clone(&spec.shared);
        let guard_ws = spec.workspace.clone();
        let guard_conv = spec.conv_id.clone();
        let guard_initial = initial_best.clone();
        let still_target = move || {
            if guard_conv.is_empty() {
                return true;
            }
            let b = best_viewed_conv(&guard_shared, &guard_ws, &guard_conv);
            b == guard_conv || b == guard_initial
        };

        let uia = match UiaSession::new() {
            Ok(u) => u,
            Err(e) => {
                set_notice("Compactación no disponible", e);
                return;
            }
        };

        let ag_hwnd = match resolve_target_antigravity_window(
            &spec.shared,
            &spec.conv_id,
            &spec.workspace,
            &spec.title,
            spec.manual,
        ) {
            Ok(h) => h,
            Err(reason) => {
                set_notice("Compactación pausada", reason);
                return;
            }
        };

        // Si el agente estaba trabajando (pausado por PreInvocation, en ejecución o con Cancel activo),
        // detenerlo limpiamente y reanudar automáticamente al terminar `/compact`.
        let cancel_present_initial = uia.is_cancel_button_present(ag_hwnd);
        let was_busy = spec.already_paused_by_hook || spec.known_running || cancel_present_initial;
        let mut resume_after_compact = was_busy;

        if was_busy {
            set_phase(CompactPhase::WaitingStop);
            let max_stop_wait = if spec.already_paused_by_hook {
                std::time::Duration::from_secs(8)
            } else {
                std::time::Duration::from_secs(10)
            };
            if uia.is_cancel_button_present(ag_hwnd)
                && let Err(e) = uia.stop_running_agent(
                    ag_hwnd,
                    spec.manual,
                    max_stop_wait,
                    &is_cancelled,
                )
            {
                if is_cancelled() {
                    return;
                }
                set_notice("No se pudo detener al agente", e);
                return;
            }
            if is_cancelled() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(280));
        }

        // 2. Ejecutar el motor de compactación LIN en Rust (`lin_compact_rs --compact <transcript>`)
        // y sincronizar el resumen denso LIN v4.0 a `Local\MEMORIAx_SHM` (0 tokens, <15 ms).
        if is_cancelled() {
            return;
        }

        // 3. Activar bypass para que `PreInvocation` jamás bloquee el propio turno de `/compact`.
        if !spec.conv_id.is_empty() {
            begin_compact_bypass(&spec.conv_id, COMPACT_BYPASS_TTL_MS);
        }

        // 4. En modo automático, esperar brevemente si el usuario estuvo tecleando hace <1 s.
        if !spec.manual {
            let idle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            while std::time::Instant::now() < idle_deadline {
                if is_cancelled() {
                    return;
                }
                if user_idle_ms() >= 1_000 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
        if is_cancelled() {
            return;
        }

        // Si mientras tanto el botón `Cancel (Ctrl+D)` reapareció, detenerlo antes de escribir.
        if uia.is_cancel_button_present(ag_hwnd) {
            resume_after_compact = true;
            set_phase(CompactPhase::WaitingStop);
            let _ = uia.stop_running_agent(
                ag_hwnd,
                spec.manual,
                std::time::Duration::from_secs(6),
                &is_cancelled,
            );
            std::thread::sleep(std::time::Duration::from_millis(220));
        }

        // 5. Enviar `/compact` + Enter verificado a `Message input`.
        let (baseline_cp, baseline_tok, baseline_steps, baseline_activity) = {
            let g = spec.shared.lock().unwrap();
            g.cursors
                .get(&spec.conv_id)
                .map(|c| {
                    (
                        c.metrics.checkpoint_count,
                        c.metrics.exact_context_tokens(),
                        c.metrics.step_count,
                        c.metrics.last_activity_ms,
                    )
                })
                .unwrap_or((spec.baseline_checkpoint, spec.baseline_tokens, 0, 0))
        };

        set_phase(CompactPhase::SendingCompact);
        let mut send_err: Option<String> = None;
        let max_attempts = if spec.manual { 2 } else { 4 };
        for attempt in 0..max_attempts {
            if is_cancelled() {
                return;
            }
            match uia.send_chat_command(ag_hwnd, "/compact", true, true, spec.manual, &still_target) {
                Ok(()) => {
                    send_err = None;
                    break;
                }
                Err(e) => {
                    send_err = Some(e);
                    if attempt + 1 < max_attempts {
                        std::thread::sleep(std::time::Duration::from_millis(700));
                    }
                }
            }
        }
        if let Some(err) = send_err {
            set_notice("No se pudo enviar /compact", err);
            return;
        }

        // 5b. Esperar únicamente mientras compacta el chat en cuestión y detener el parpadeo al concluir.
        set_phase(CompactPhase::WaitingCompactDone);
        spec.signals.wake_poller();
        let compact_start = std::time::Instant::now();
        let compact_timeout = std::time::Duration::from_secs(180);
        let mut saw_compact_done = false;
        let mut saw_turn_active = false;
        let mut idle_settled_ticks = 0u32;

        while compact_start.elapsed() < compact_timeout {
            if is_cancelled() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            let (cp_now, tok_now, steps_now, activity_now, running_now) = {
                let g = spec.shared.lock().unwrap();
                g.cursors
                    .get(&spec.conv_id)
                    .map(|c| {
                        (
                            c.metrics.checkpoint_count,
                            c.metrics.exact_context_tokens(),
                            c.metrics.step_count,
                            c.metrics.last_activity_ms,
                            c.metrics.is_running,
                        )
                    })
                    .unwrap_or((baseline_cp, baseline_tok, baseline_steps, baseline_activity, false))
            };
            let cancel_present = uia.is_cancel_button_present(ag_hwnd);
            let dropped = cp_now > baseline_cp
                || (baseline_tok >= 20_000
                    && tok_now > 0
                    && tok_now.saturating_mul(2) <= baseline_tok);
            let progressed =
                dropped || steps_now > baseline_steps || activity_now > baseline_activity;
            if running_now || cancel_present || progressed {
                saw_turn_active = true;
            }

            let idle_by_ui_and_quiet = !cancel_present
                && (!running_now || now_epoch_ms().saturating_sub(activity_now) >= 25_000);

            if idle_by_ui_and_quiet {
                if dropped
                    || (saw_turn_active
                        && compact_start.elapsed() >= std::time::Duration::from_millis(1_000))
                {
                    idle_settled_ticks += 1;
                    if idle_settled_ticks >= 2 {
                        saw_compact_done = true;
                        break;
                    }
                } else if !saw_turn_active
                    && compact_start.elapsed() >= std::time::Duration::from_secs(6)
                {
                    saw_compact_done = !resume_after_compact;
                    break;
                }
            } else {
                idle_settled_ticks = 0;
            }
        }

        if is_cancelled() {
            return;
        }
        if !saw_compact_done {
            if resume_after_compact {
                set_notice(
                    "Compactación en espera",
                    "No se confirmó el cierre de /compact en 180 s; envía 'continúa retomando donde quedaste' manualmente."
                        .to_string(),
                );
            }
            return;
        }

        // 6. Enviar señal de continuación SOLO si el agente estaba trabajando y fue interrumpido.
        if resume_after_compact {
            std::thread::sleep(std::time::Duration::from_millis(450));
            if is_cancelled() {
                return;
            }
            let wait_until = std::time::Instant::now() + std::time::Duration::from_secs(600);
            while !spec.conv_id.is_empty() && best_viewed_conv(&spec.shared, &spec.workspace, &spec.conv_id) != spec.conv_id {
                if is_cancelled() {
                    return;
                }
                if std::time::Instant::now() > wait_until {
                    set_notice("Compactación lista (sin reanudar)", "Abre el chat y envía 'continúa retomando donde quedaste'.".to_string());
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            if !spec.conv_id.is_empty() {
                clear_compact_state(&spec.conv_id);
            }
            set_phase(CompactPhase::SendingContinue);
            if let Err(err) = uia.send_chat_command(
                ag_hwnd,
                "continúa retomando donde quedaste",
                false,
                true,
                spec.manual,
                &still_target,
            ) {
                set_notice(
                    "Compactación lista (sin reanudar)",
                    format!("No se pudo enviar 'continúa retomando donde quedaste': {err}"),
                );
            }
        }
    });
}

const CAPTION_BUTTONS_RESERVE_DIP: f32 = 160.0;
const TITLEBAR_CLEARANCE_DIP: f32 = 48.0;

fn visible_window_rect(hwnd: HWND) -> Option<RECT> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut rc = RECT::default();
    // SAFETY: Consulta estándar de bounds visibles DWM o rectángulo Win32.
    unsafe {
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            || GetWindowRect(hwnd, &mut rc).is_ok()
        {
            return Some(rc);
        }
    }
    None
}

fn monitor_work_area_for(hwnd: HWND) -> RECT {
    // SAFETY: Estructuras Win32 inicializadas con cbSize válido.
    unsafe {
        if !hwnd.0.is_null() {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !hmon.0.is_null() {
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    return mi.rcWork;
                }
            }
        }
        let mut work_rc = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work_rc as *mut RECT as *mut c_void),
            Default::default(),
        );
        work_rc
    }
}

/// Calcula un anclaje arriba a la derecha que nunca tape los botones de minimizar/maximizar/cerrar.
fn compute_top_right_anchor_for_rects(
    work_rc: RECT,
    target_rc: Option<RECT>,
    win_w: i32,
    collapsed_h: i32,
    scale: f32,
) -> (i32, i32) {
    let caption_reserve = (CAPTION_BUTTONS_RESERVE_DIP * scale).round() as i32;
    let titlebar_clearance = (TITLEBAR_CLEARANCE_DIP * scale).round() as i32;
    let edge_pad = (8.0 * scale).round() as i32;
    let top_margin = (6.0 * scale).round() as i32;

    let min_x = work_rc.left + edge_pad;
    let max_x_any = (work_rc.right - win_w - edge_pad).max(min_x);
    let max_x_titlebar = (work_rc.right - win_w - caption_reserve).max(min_x);
    let min_y = work_rc.top + top_margin;
    let max_y = (work_rc.bottom - collapsed_h - edge_pad).max(min_y);

    if let Some(raw_rc) = target_rc {
        let vis = RECT {
            left: raw_rc.left.max(work_rc.left),
            top: raw_rc.top.max(work_rc.top),
            right: raw_rc.right.min(work_rc.right),
            bottom: raw_rc.bottom.min(work_rc.bottom),
        };
        let target_w = vis.right - vis.left;
        let fits_beside_buttons = target_w >= win_w + caption_reserve + edge_pad;

        let mut x = if fits_beside_buttons {
            (vis.right - win_w - caption_reserve).clamp(min_x, max_x_any)
        } else {
            (vis.right - win_w - edge_pad).clamp(min_x, max_x_any)
        };
        let desired_y = if fits_beside_buttons {
            vis.top + top_margin
        } else {
            vis.top + titlebar_clearance
        };
        let y = desired_y.clamp(min_y, max_y);

        // Incluso si la ventana objetivo está restaurada o es angosta, evita invadir la esquina
        // superior derecha del área de trabajo donde viven `[—][□][×]` de ventanas maximizadas.
        if y < work_rc.top + titlebar_clearance {
            x = x.min(max_x_titlebar);
        }
        return (x, y);
    }

    (max_x_titlebar, min_y)
}

fn compute_top_right_anchor(hud_hwnd: HWND, win_w: i32, scale: f32) -> (i32, i32) {
    let target = find_antigravity_window();
    let work_rc = target
        .map(|(hwnd, _)| monitor_work_area_for(hwnd))
        .unwrap_or_else(|| monitor_work_area_for(hud_hwnd));
    let collapsed_h = (HUD_COLLAPSED_HEIGHT_DIP * scale).round() as i32;
    compute_top_right_anchor_for_rects(
        work_rc,
        target.map(|(_, rc)| rc),
        win_w,
        collapsed_h,
        scale,
    )
}

fn is_hwnd_antigravity_process(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: Consulta de PID y nombre de ejecutable mediante API Win32 estándar.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(hproc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(hproc);
        if !ok || len == 0 {
            return false;
        }
        let path_str = String::from_utf16_lossy(&buf[..len as usize]);
        let exe = Path::new(&path_str)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        matches!(
            exe.as_str(),
            "antigravity.exe" | "antigravity-ide.exe" | "antigravity-cli.exe" | "antigravity_cli.exe"
        )
    }
}

fn read_window_title_string(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    // SAFETY: Lectura estándar de título de ventana Win32 hacia buffer UTF-16 dimensionado.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 || len > 512 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

struct ForegroundInfo {
    fg_hwnd: HWND,
    antigravity_hwnd: Option<HWND>,
    is_self: bool,
    is_antigravity_or_self: bool,
}

/// Detecta si el foco del SO está en Antigravity (o en el HUD) y devuelve el HWND real de Antigravity.
unsafe fn foreground_antigravity_info(hud_hwnd: HWND) -> ForegroundInfo {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return ForegroundInfo {
                fg_hwnd: HWND::default(),
                antigravity_hwnd: None,
                is_self: false,
                is_antigravity_or_self: false,
            };
        }
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        if fg == hud_hwnd || fg_pid == GetCurrentProcessId() {
            return ForegroundInfo {
                fg_hwnd: fg,
                antigravity_hwnd: None,
                is_self: true,
                is_antigravity_or_self: true,
            };
        }
        if IsIconic(fg).as_bool() {
            return ForegroundInfo {
                fg_hwnd: fg,
                antigravity_hwnd: None,
                is_self: false,
                is_antigravity_or_self: false,
            };
        }
        if is_hwnd_antigravity_process(fg) {
            return ForegroundInfo {
                fg_hwnd: fg,
                antigravity_hwnd: Some(fg),
                is_self: false,
                is_antigravity_or_self: true,
            };
        }
        let owner = GetAncestor(fg, GA_ROOTOWNER);
        if !owner.0.is_null()
            && owner != fg
            && !IsIconic(owner).as_bool()
            && is_hwnd_antigravity_process(owner)
        {
            return ForegroundInfo {
                fg_hwnd: fg,
                antigravity_hwnd: Some(owner),
                is_self: false,
                is_antigravity_or_self: true,
            };
        }
        ForegroundInfo {
            fg_hwnd: fg,
            antigravity_hwnd: None,
            is_self: false,
            is_antigravity_or_self: false,
        }
    }
}

/// Extrae el workspace correspondiente al título de una ventana activa de Antigravity.
fn match_workspace_in_window_title(title: &str, known_workspaces: &[&str]) -> Option<String> {
    let trimmed = title
        .trim()
        .trim_start_matches('●')
        .trim_start_matches('•')
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut segments: Vec<&str> = trimmed
        .split(" - ")
        .flat_map(|s| s.split(" — "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    while let Some(&last) = segments.last() {
        let low = last.to_ascii_lowercase();
        if matches!(low.as_str(), "antigravity" | "visual studio code" | "insider") {
            segments.pop();
        } else {
            break;
        }
    }
    if segments.is_empty() {
        return None;
    }

    let clean_ws_segment = |seg: &str| -> String {
        let s = seg.trim();
        let low = s.to_ascii_lowercase();
        for suffix in [" (workspace)", " (workspaces)"] {
            if low.ends_with(suffix) && s.len() > suffix.len() {
                return s[..s.len() - suffix.len()].trim().to_string();
            }
        }
        s.to_string()
    };

    for raw_seg in segments.iter().rev() {
        let seg = clean_ws_segment(raw_seg);
        if let Some(found) = known_workspaces
            .iter()
            .map(|w| w.trim())
            .find(|w| !w.is_empty() && w.eq_ignore_ascii_case(&seg))
        {
            return Some(found.to_string());
        }
    }

    let mut sorted_known: Vec<&str> = known_workspaces
        .iter()
        .map(|w| w.trim())
        .filter(|w| w.len() >= 2)
        .collect();
    sorted_known.sort_by(|a, b| b.len().cmp(&a.len()));
    for raw_seg in segments.iter().rev() {
        let seg_low = clean_ws_segment(raw_seg).to_ascii_lowercase();
        if let Some(found) = sorted_known
            .iter()
            .find(|w| seg_low.contains(&w.to_ascii_lowercase()))
        {
            return Some((*found).to_string());
        }
    }
    None
}

fn select_best_conv_for_workspace(
    cursors: &HashMap<String, TranscriptCursor>,
    ws: &str,
) -> Option<String> {
    cursors
        .values()
        .filter(|c| c.metrics.workspace.eq_ignore_ascii_case(ws))
        .max_by_key(|c| (c.metrics.last_view_ms, c.metrics.last_activity_ms))
        .map(|c| c.metrics.conversation_id.clone())
}

fn compute_slow_unfocused(should_sense: bool, auto_follow: bool, fg_now: bool) -> bool {
    should_sense && auto_follow && !fg_now
}

fn resync_on_resume(shared: &Arc<Mutex<SharedState>>) {
    let anns = load_recent_annotations(3);
    let last_hook = load_last_hook_state();
    let mut guard = shared.lock().unwrap();
    let st = &mut *guard;

    for info in &anns {
        if let Some(cursor) = ensure_cursor_entry(
            &mut st.cursors,
            &st.chat_models,
            &st.chat_workspaces,
            &info.conv_id,
        ) {
            if !info.title.is_empty() {
                cursor.metrics.title = info.title.clone();
            }
            if info.last_view_ms > cursor.metrics.last_view_ms {
                cursor.metrics.last_view_ms = info.last_view_ms;
            }
            if info.last_view_ms > cursor.metrics.last_activity_ms {
                cursor.metrics.last_activity_ms = info.last_view_ms;
            }
        }
    }
    if let Some(latest) = anns.first()
        && st.config.auto_follow
        && latest.last_view_ms >= st.last_user_view_ms
    {
        st.last_user_view_ms = latest.last_view_ms;
        st.last_switch_epoch_ms = now_epoch_ms();
        st.active_conv_id = Some(latest.conv_id.clone());
    }

    if let Some(hook) = last_hook {
        apply_hook_to_map(
            &mut st.cursors,
            &mut st.chat_models,
            &mut st.chat_workspaces,
            &hook,
        );
        if st.config.auto_follow
            && st.config.auto_mode == AutoFollowMode::Activity
            && hook.timestamp_ms > st.last_user_view_ms
            && !hook.conversation_id.is_empty()
        {
            st.last_switch_epoch_ms = now_epoch_ms();
            st.active_conv_id = Some(hook.conversation_id.clone());
        }
    }

    let target_id = active_target_id_from_state(st);
    if let Some(id) = target_id
        && let Some(cursor) = ensure_cursor_entry(
            &mut st.cursors,
            &st.chat_models,
            &st.chat_workspaces,
            &id,
        )
    {
        let _ = cursor.sync_incremental();
    }
}

unsafe fn sync_pulse_timer(ctx: &mut WindowCtx, want_timers: bool, slow_unfocused: bool) {
    let desired_pulse = if slow_unfocused {
        PULSE_SLOW_MS
    } else {
        PULSE_FAST_MS
    };
    if want_timers && (!ctx.timers_running || ctx.pulse_interval_ms != desired_pulse) {
        unsafe {
            let _ = SetTimer(ctx.hwnd, TIMER_PULSE_ID, desired_pulse, None);
            if !ctx.timers_running {
                let _ = SetTimer(ctx.hwnd, TIMER_ANCHOR_ID, 1500, None);
            }
        }
        ctx.timers_running = true;
        ctx.pulse_interval_ms = desired_pulse;
    } else if !want_timers && ctx.timers_running {
        unsafe {
            let _ = KillTimer(ctx.hwnd, TIMER_PULSE_ID);
            let _ = KillTimer(ctx.hwnd, TIMER_ANCHOR_ID);
        }
        ctx.timers_running = false;
    }
}

unsafe fn evaluate_foreground_state(ctx: &mut WindowCtx, force_resync: bool) {
    let (only_fg, always_on_top, has_custom, auto_follow, auto_mode) = {
        let g = ctx.shared.lock().unwrap();
        (
            g.config.only_when_foreground,
            g.config.always_on_top,
            g.config.custom_x.is_some(),
            g.config.auto_follow,
            g.config.auto_mode,
        )
    };
    let fg_info = unsafe { foreground_antigravity_info(ctx.hwnd) };
    let ag_fg_hwnd = fg_info.antigravity_hwnd;
    let real_fg_now = fg_info.is_antigravity_or_self;

    let alert_bg = ctx.shared.lock().unwrap().config.alert_180k;
    let should_sense = !only_fg || real_fg_now || alert_bg;
    let prev_sense = ctx.signals.enabled.swap(should_sense, Ordering::SeqCst);
    let prev_fg = ctx.fg_active;
    ctx.fg_active = real_fg_now;

    let slow_now = compute_slow_unfocused(should_sense, auto_follow, real_fg_now);
    let prev_slow = ctx.signals.slow_unfocused.swap(slow_now, Ordering::AcqRel);
    if (prev_slow && !slow_now) || (!prev_sense && should_sense) {
        ctx.signals.wake_poller();
    }

    let mut window_switched = false;
    let mut ag_hwnd_changed = false;
    if let Some(fg_hwnd) = ag_fg_hwnd {
        let fg_raw = fg_hwnd.0 as isize;
        let mut g = ctx.shared.lock().unwrap();
        ag_hwnd_changed = fg_raw != g.last_fg_antigravity_hwnd;
        if auto_follow && auto_mode == AutoFollowMode::ActiveWindow {
            let title = read_window_title_string(fg_hwnd);
            let known_ws: Vec<String> = g
                .cursors
                .values()
                .map(|c| c.metrics.workspace.clone())
                .filter(|w| !w.is_empty())
                .collect();
            let ws_refs: Vec<&str> = known_ws.iter().map(String::as_str).collect();
            let matched = match_workspace_in_window_title(&title, &ws_refs);
            if ag_hwnd_changed || matched != g.last_fg_matched_workspace {
                g.last_fg_antigravity_hwnd = fg_raw;
                g.last_fg_matched_workspace = matched.clone();
                if let Some(ref ws) = matched {
                    let already_same_ws = g
                        .active_conv_id
                        .as_ref()
                        .and_then(|id| g.cursors.get(id))
                        .is_some_and(|c| c.metrics.workspace.eq_ignore_ascii_case(ws));
                    if !already_same_ws
                        && let Some(best_conv) = select_best_conv_for_workspace(&g.cursors, ws)
                    {
                        g.last_switch_epoch_ms = now_epoch_ms();
                        g.active_conv_id = Some(best_conv);
                        window_switched = true;
                    }
                }
            }
        } else if ag_hwnd_changed {
            g.last_fg_antigravity_hwnd = fg_raw;
        }
    }

    let resumed_focus = should_sense && (!prev_sense || (!prev_fg && real_fg_now) || force_resync);
    if resumed_focus {
        resync_on_resume(&ctx.shared);
    }

    let in_grace = now_epoch_ms() < ctx.grace_until_ms;
    let want_timers = should_sense || (in_grace && !ctx.user_hidden);
    unsafe {
        sync_pulse_timer(ctx, want_timers, slow_now);
    }

    let want_visible = !ctx.user_hidden && (!only_fg || real_fg_now || in_grace);
    let visibility_changed = want_visible != ctx.visible;
    if visibility_changed {
        ctx.visible = want_visible;
        if !want_visible {
            unsafe {
                hide_tooltip(ctx);
            }
        }
        unsafe {
            let _ = ShowWindow(
                ctx.hwnd,
                if want_visible { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
        }
    }

    let desired_topmost = compute_effective_topmost(
        always_on_top,
        ctx.effective_topmost,
        ag_fg_hwnd.is_some(),
        fg_info.is_self,
    );

    if want_visible {
        let place_behind = (!desired_topmost && !fg_info.is_self && !fg_info.fg_hwnd.0.is_null())
            .then_some(fg_info.fg_hwnd);
        unsafe {
            apply_effective_topmost(ctx, desired_topmost, place_behind);
        }
        if !has_custom && (visibility_changed || !prev_sense || ag_hwnd_changed) {
            unsafe {
                sync_window_geometry(ctx, visibility_changed || !prev_sense);
            }
        }
        if visibility_changed || resumed_focus || window_switched {
            unsafe {
                refresh_visuals_and_alerts(ctx);
            }
        }
    } else {
        unsafe {
            apply_effective_topmost(ctx, false, None);
        }
        if visibility_changed || prev_sense != should_sense {
            unsafe {
                add_or_update_tray(ctx, None);
            }
        }
    }
}

fn find_antigravity_window() -> Option<(HWND, RECT)> {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.0.is_null()
            && !IsIconic(fg).as_bool()
            && is_hwnd_antigravity_process(fg)
            && let Some(rc) = visible_window_rect(fg)
            && (rc.right - rc.left) >= 500
            && (rc.bottom - rc.top) >= 350
        {
            return Some((fg, rc));
        }
    }

    struct Search {
        self_pid: u32,
        found: Option<(HWND, RECT)>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let s = &mut *(lparam.0 as *mut Search);
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == s.self_pid {
                return BOOL(1);
            }
            let by_proc = is_hwnd_antigravity_process(hwnd);
            let mut by_title = false;
            if !by_proc {
                let len = GetWindowTextLengthW(hwnd);
                if len > 0 && len <= 256 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = GetWindowTextW(hwnd, &mut buf);
                    if copied > 0 {
                        let title = String::from_utf16_lossy(&buf[..copied as usize]);
                        by_title = title.contains("Antigravity");
                    }
                }
            }
            if (by_proc || by_title)
                && let Some(rc) = visible_window_rect(hwnd)
                && (rc.right - rc.left) >= 500
                && (rc.bottom - rc.top) >= 350
            {
                s.found = Some((hwnd, rc));
                return BOOL(0);
            }
            BOOL(1)
        }
    }

    let mut search = Search {
        self_pid: unsafe { GetCurrentProcessId() },
        found: None,
    };
    // SAFETY: Callback síncrono de `EnumWindows` mientras `search` vive en stack.
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

unsafe fn refresh_visuals_and_alerts(ctx: &mut WindowCtx) {
    let mut new_target: Option<(String, String)> = None;
    let (alert_payload, compact_notice, extra_alert, auto_compact_specs) = {
        let mut guard = ctx.shared.lock().unwrap();
        let notice = guard.compact_notice.take();
        let target_id = if guard.config.auto_follow {
            guard.active_conv_id.clone()
        } else {
            guard
                .config
                .pinned_conv
                .clone()
                .or_else(|| guard.active_conv_id.clone())
        };

        let alert_enabled = guard.config.alert_180k;
        let payload = if let Some(id) = target_id
            && let Some(cursor) = guard.cursors.get_mut(&id)
        {
            let m = &mut cursor.metrics;
            let total = m.exact_context_tokens();
            let lvl = m.pressure();
            let limit = m.real_limit_tokens();
            let should_alert = alert_enabled && total >= limit && !m.alerted_180k;
            if should_alert {
                m.alerted_180k = true;
            }
            new_target = Some((m.workspace.clone(), m.title.clone()));
            Some((
                if !m.title.is_empty() { m.title.clone() } else if !m.workspace.is_empty() { m.workspace.clone() } else { format!("Chat {}", m.short_id()) },
                total,
                limit,
                m.display_model_name(),
                lvl,
                should_alert,
            ))
        } else {
            None
        };
        let auto_compact_on = guard.config.auto_compact_180k;
        let mut auto_compact_specs: Vec<CompactJobSpec> = Vec::new();
        // Avisos para TODOS los chats activos (no solo el seleccionado/sensado).
        let mut extra: Option<(String, String)> = None;
        if alert_enabled {
            let now = now_epoch_ms();
            for cursor in guard.cursors.values_mut() {
                let m = &mut cursor.metrics;
                if m.alerted_180k || now.saturating_sub(m.last_activity_ms) > ACTIVE_CHAT_WINDOW_MS {
                    continue;
                }
                let total = m.exact_context_tokens();
                let limit = m.real_limit_tokens();
                if total >= limit {
                    if auto_compact_on && !m.alerted_180k {
                        auto_compact_specs.push(CompactJobSpec {
                            hwnd_raw: ctx.hwnd.0 as isize,
                            shared: Arc::clone(&ctx.shared),
                            signals: Arc::clone(&ctx.signals),
                            conv_id: m.conversation_id.clone(),
                            workspace: m.workspace.clone(),
                            title: m.title.clone(),
                            transcript_path: m.transcript_path.clone(),
                            baseline_checkpoint: m.checkpoint_count,
                            baseline_tokens: total,
                            manual: false,
                            known_running: m.is_running,
                            already_paused_by_hook: false,
                            queued_at_ms: 0,
                        });
                    }
                    m.alerted_180k = true;
                    let name = if !m.title.is_empty() { m.title.clone() } else if !m.workspace.is_empty() { m.workspace.clone() } else { format!("Chat {}", m.short_id()) };
                    let model = m.display_model_name();
                    if extra.is_none() {
                        new_target = Some((m.workspace.clone(), m.title.clone()));
                        extra = Some((
                            format!("Límite real alcanzado ({} · {})", compact_k(limit), model),
                            format!(
                                "{name}: {} / {} tokens ({model}). Ejecuta /compact para mantener retención máxima.",
                                format_thousands(total),
                                format_thousands(limit)
                            ),
                        ));
                    }
                }
            }
        }
        (payload, notice, extra, auto_compact_specs)
    };
    for spec in auto_compact_specs {
        spawn_compact_worker(spec);
    }

    if (compact_notice.is_some() || extra_alert.is_some() || alert_payload.as_ref().is_some_and(|p| p.5)) && new_target.is_some() {
        ctx.balloon_target = new_target;
    }
    if let Some((short_id, total, limit, model_label, level, should_alert)) = alert_payload {
        let bgr = pressure_colorref_bgr(level);
        if bgr != ctx.last_border_bgr {
            ctx.last_border_bgr = bgr;
            unsafe {
                let _ = DwmSetWindowAttribute(
                    ctx.hwnd,
                    DWMWA_BORDER_COLOR,
                    &bgr as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
        let balloon = compact_notice
            .or_else(|| {
                should_alert.then(|| {
                    (
                        format!(
                            "Límite real alcanzado ({} · {})",
                            compact_k(limit),
                            model_label
                        ),
                        format!(
                            "{short_id}: {} / {} tokens ({model_label}). Ejecuta /compact para mantener retención máxima.",
                            format_thousands(total),
                            format_thousands(limit)
                        ),
                    )
                })
            })
            .or_else(|| extra_alert.clone());
        if should_alert || extra_alert.is_some() {
            unsafe {
                let _ = MessageBeep(MB_ICONEXCLAMATION);
            }
        }
        unsafe {
            let _ = InvalidateRect(ctx.hwnd, None, false);
            add_or_update_tray(ctx, balloon.as_ref());
        }
    } else {
        unsafe {
            let _ = InvalidateRect(ctx.hwnd, None, false);
            let balloon = compact_notice.or(extra_alert);
            if balloon.is_some() {
                let _ = MessageBeep(MB_ICONEXCLAMATION);
                add_or_update_tray(ctx, balloon.as_ref());
            }
        }
    }
}

unsafe fn add_or_update_tray(ctx: &mut WindowCtx, balloon: Option<&(String, String)>) {
    let sensing_now = ctx.signals.enabled.load(Ordering::Relaxed);
    let (level, tooltip) = {
        let guard = ctx.shared.lock().unwrap();
        let active = active_metrics_from_state(&guard);
        match active {
            Some(m) => {
                let prefix = if sensing_now { "Context HUD" } else { "Context HUD (En pausa)" };
                (
                    m.pressure(),
                    format!(
                        "{prefix} [{}]: {} / {} ({:.1}%)",
                        m.display_model_name(),
                        format_thousands(m.exact_context_tokens()),
                        compact_k(m.real_limit_tokens()),
                        m.retention_percent()
                    ),
                )
            }
            None => (
                PressureLevel::Safe,
                if sensing_now {
                    "Antigravity Context HUD: Esperando chat".to_string()
                } else {
                    "Antigravity Context HUD: Pausado (segundo plano)".to_string()
                },
            ),
        }
    };

    let first_time = ctx.tray_icon.is_none();
    let level_changed = ctx.last_tray_level != Some(level);
    let now = now_epoch_ms();
    if !first_time
        && balloon.is_none()
        && !level_changed
        && (tooltip == ctx.last_tray_tooltip || now.saturating_sub(ctx.last_tray_update_ms) < 1_000)
    {
        return;
    }
    if level_changed || first_time {
        let new_icon = unsafe { create_status_tray_icon(16, pressure_colorref_bgr(level)) };
        if let Some(old) = ctx.tray_icon.replace(new_icon) {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        ctx.last_tray_level = Some(level);
    }
    ctx.last_tray_tooltip = tooltip.clone();
    ctx.last_tray_update_ms = now;

    let mut nid = NOTIFYICONDATAW {
        cb_size: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hwnd: ctx.hwnd,
        uid: TRAY_ICON_ID,
        u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        u_callback_message: WM_APP_TRAY,
        h_icon: ctx.tray_icon.unwrap_or_default(),
        ..Default::default()
    };
    copy_utf16_fixed(&tooltip, &mut nid.sz_tip);

    if let Some((title, body)) = balloon {
        nid.u_flags |= NIF_INFO;
        nid.dw_info_flags = NIIF_WARNING;
        copy_utf16_fixed(title, &mut nid.sz_info_title);
        copy_utf16_fixed(body, &mut nid.sz_info);
    }

    unsafe {
        let _ = Shell_NotifyIconW(if first_time { NIM_ADD } else { NIM_MODIFY }, &nid);
    }
}

fn active_target_id_from_state(guard: &SharedState) -> Option<String> {
    if guard.config.auto_follow {
        guard.active_conv_id.clone()
    } else {
        guard
            .config
            .pinned_conv
            .clone()
            .or_else(|| guard.active_conv_id.clone())
    }
}

fn active_metrics_from_state<'a>(guard: &'a SharedState) -> Option<&'a ChatMetrics> {
    let id = if guard.config.auto_follow {
        guard.active_conv_id.as_ref()
    } else {
        guard
            .config
            .pinned_conv
            .as_ref()
            .or(guard.active_conv_id.as_ref())
    };
    id.and_then(|k| guard.cursors.get(k).map(|c| &c.metrics))
}

unsafe fn create_status_tray_icon(size: i32, bgr: u32) -> HICON {
    unsafe {
        let hdc_screen = GetDC(None);
        let mem_dc = CreateCompatibleDC(hdc_screen);
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = size;
        bi.bmiHeader.biHeight = -size;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let h_bmp = CreateDIBSection(mem_dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_default();
        if !h_bmp.0.is_null() && !bits.is_null() {
            let r = bgr & 0xFF;
            let g = (bgr >> 8) & 0xFF;
            let b = (bgr >> 16) & 0xFF;
            let argb = 0xFF00_0000 | (r << 16) | (g << 8) | b;
            let bg_ring = 0xFF1E_293Bu32;

            let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
            let center = (size as f32 - 1.0) / 2.0;
            for y in 0..size {
                for x in 0..size {
                    let dx = x as f32 - center;
                    let dy = y as f32 - center;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let px = if dist <= 4.3 {
                        argb
                    } else if dist <= 6.8 {
                        bg_ring
                    } else {
                        0
                    };
                    pixels[(y * size + x) as usize] = px;
                }
            }
        }

        let h_mask = CreateBitmap(size, size, 1, 1, None);
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: h_mask,
            hbmColor: h_bmp,
        };
        let icon = CreateIconIndirect(&ii).unwrap_or_default();
        let _ = DeleteObject(h_bmp);
        let _ = DeleteObject(h_mask);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, hdc_screen);
        icon
    }
}

fn copy_utf16_fixed<const N: usize>(text: &str, dest: &mut [u16; N]) {
    let mut i = 0;
    for unit in text.encode_utf16() {
        if i + 1 >= N {
            break;
        }
        dest[i] = unit;
        i += 1;
    }
    dest[i] = 0;
}

unsafe fn sync_speed_after_mode_change(ctx: &mut WindowCtx) {
    let (only_fg, auto_follow) = {
        let g = ctx.shared.lock().unwrap();
        (g.config.only_when_foreground, g.config.auto_follow)
    };
    let alert_bg = ctx.shared.lock().unwrap().config.alert_180k;
    let should_sense = !only_fg || ctx.fg_active || alert_bg;
    let slow_now = compute_slow_unfocused(should_sense, auto_follow, ctx.fg_active);
    let prev_slow = ctx.signals.slow_unfocused.swap(slow_now, Ordering::AcqRel);
    if prev_slow != slow_now {
        ctx.signals.wake_poller();
    }
    let in_grace = now_epoch_ms() < ctx.grace_until_ms;
    let want_timers = should_sense || (in_grace && !ctx.user_hidden);
    unsafe {
        sync_pulse_timer(ctx, want_timers, slow_now);
    }
}

unsafe fn apply_follow_selection(
    ctx: &mut WindowCtx,
    auto_follow: bool,
    auto_mode: Option<AutoFollowMode>,
    pinned_conv: Option<String>,
) {
    {
        let mut g = ctx.shared.lock().unwrap();
        g.config.auto_follow = auto_follow;
        if let Some(m) = auto_mode {
            g.config.auto_mode = m;
        }
        g.config.pinned_conv = if auto_follow {
            None
        } else {
            pinned_conv.or_else(|| g.config.pinned_conv.clone()).or_else(|| g.active_conv_id.clone())
        };
        g.config.save();
    }
    if auto_follow {
        resync_on_resume(&ctx.shared);
    }
    unsafe {
        sync_speed_after_mode_change(ctx);
        refresh_visuals_and_alerts(ctx);
        if ctx.tooltip_visible {
            let (hx, hy) = ctx.last_hover_dip;
            show_or_update_tooltip(ctx, hx, hy);
        }
    }
}

/// Construye `(clave, título, cuerpo)` explicativo para la zona actual del HUD.
#[allow(clippy::too_many_arguments)]
fn build_tooltip_content(
    x_dip: f32,
    zone: HitZone,
    expanded: bool,
    auto_follow: bool,
    auto_mode: AutoFollowMode,
    auto_compact_180k: bool,
    compact_phase: CompactPhase,
    always_on_top: bool,
    active: Option<&ChatMetrics>,
    recent: &[ChatMetrics],
) -> Option<(String, String, String)> {
    match zone {
        HitZone::CompactNow => {
            if let Some(lbl) = compact_phase.status_label() {
                Some((
                    format!("compact_now:{compact_phase:?}"),
                    format!("Compactación en curso · {lbl}"),
                    "Clic izquierdo: cancelar la secuencia de compactación actual.".to_string(),
                ))
            } else {
                let is_running = active.map(|m| m.is_running).unwrap_or(false);
                if is_running {
                    Some((
                        "compact_now:busy".to_string(),
                        "Compactar ahora (/compact + continuar)".to_string(),
                        "El agente está trabajando: pausará el turno, ejecutará /compact y enviará 'continúa' al terminar (0 tokens de vigilancia)."
                            .to_string(),
                    ))
                } else {
                    Some((
                        "compact_now:idle".to_string(),
                        "Compactar ahora (/compact)".to_string(),
                        "El agente está en espera: enviará /compact directamente al chat activo sin enviar 'continúa'."
                            .to_string(),
                    ))
                }
            }
        }
        HitZone::ToggleAutoCompact => {
            let limit_k = active
                .map(|m| compact_k(m.real_limit_tokens()))
                .unwrap_or_else(|| "180K".to_string());
            if auto_compact_180k {
                Some((
                    format!("autocompact:1:{limit_k}"),
                    format!("Auto-compactar al 100% ({limit_k}) · ACTIVADO"),
                    "Al alcanzar el límite real del modelo, el hook PreInvocation pausa el turno (0 tokens), ejecuta /compact y envía 'continúa' automáticamente.\nClic izquierdo: desactivar."
                        .to_string(),
                ))
            } else {
                Some((
                    format!("autocompact:0:{limit_k}"),
                    format!("Auto-compactar al 100% ({limit_k}) · DESACTIVADO"),
                    "No interrumpe el turno al llegar al límite real del modelo.\nClic izquierdo: activar pausa automática -> /compact -> continúa (0 tokens)."
                        .to_string(),
                ))
            }
        }
        HitZone::ToggleTopmost => {
            if always_on_top {
                Some((
                    "topmost:1".to_string(),
                    "Pincho · Siempre encima de todo (ACTIVADO)".to_string(),
                    "La barra se mantiene encima de todas las aplicaciones.\nClic izquierdo: ligar solo a Antigravity (otras apps podrán cubrirla)."
                        .to_string(),
                ))
            } else {
                Some((
                    "topmost:0".to_string(),
                    "Pincho · Ligado a Antigravity (DESACTIVADO)".to_string(),
                    "Acompaña a Antigravity en primer plano y queda detrás si seleccionas otra aplicación.\nClic izquierdo: volver a clavar encima de todo · Bandeja: traer al frente."
                        .to_string(),
                ))
            }
        }
        HitZone::ToggleAutoPin => {
            if !auto_follow {
                return Some((
                    "pin:P".to_string(),
                    "Modo P · Chat fijado manualmente".to_string(),
                    "Mantiene este chat bloqueado aunque cambies de ventana o trabajen otros agentes.\nVelocidad: siempre rápido (100 ms), con o sin foco.\nClic izq.: volver a Auto Ventana (AV) · Clic der.: menú"
                        .to_string(),
                ));
            }
            match auto_mode {
                AutoFollowMode::ActiveWindow => Some((
                    "pin:AV".to_string(),
                    "Modo AV · Auto: Ventana y vista activa".to_string(),
                    "Sigue el chat abierto en la ventana activa de Antigravity (sin saltar por agentes en 2.º plano).\nVelocidad: 100 ms con foco · 1500 ms sin foco.\nClic izq.: cambiar a AP · Clic der.: menú"
                        .to_string(),
                )),
                AutoFollowMode::Activity => Some((
                    "pin:AP".to_string(),
                    "Modo AP · Auto: Por procesamiento".to_string(),
                    "Salta automáticamente al agente o proyecto que está escribiendo o ejecutando herramientas.\nVelocidad: 100 ms con foco · 1500 ms sin foco.\nClic izq.: fijar chat actual (P) · Clic der.: menú"
                        .to_string(),
                )),
            }
        }
        HitZone::ToggleExpand => {
            let (key, title) = if expanded {
                ("expand:1", "Contraer panel de detalle (▲)")
            } else {
                ("expand:0", "Expandir detalle y chats recientes (▼)")
            };
            Some((
                key.to_string(),
                title.to_string(),
                "Muestra u oculta los límites del modelo (Real, AG, API), caché y los últimos 6 chats recientes."
                    .to_string(),
            ))
        }
        HitZone::DetailInfo => {
            let extra = active
                .map(|m| {
                    let p = m.profile();
                    format!(
                        "Modelo {}: límite real {} · checkpointer Antigravity {} · API {}.\n",
                        m.display_model_name(),
                        compact_k(p.real_retention_tokens),
                        compact_k(p.ag_cap_tokens),
                        if p.api_cap_tokens > 0 {
                            compact_k(p.api_cap_tokens)
                        } else {
                            "?".to_string()
                        }
                    )
                })
                .unwrap_or_default();
            Some((
                "detail".to_string(),
                "Desglose de límites y caché".to_string(),
                format!(
                    "{extra}Real = umbral donde la retención empieza a degradarse.\nAG = tope de compactación interna · API = ventana teórica."
                ),
            ))
        }
        HitZone::RecentRow(idx) => {
            let c = recent.get(idx)?;
            let name = if !c.title.is_empty() {
                c.title.clone()
            } else if !c.workspace.is_empty() {
                c.workspace.clone()
            } else {
                format!("Chat {}", c.short_id())
            };
            Some((
                format!("row:{}:{}", idx, c.conversation_id),
                format!("{} · {}", name, c.short_id()),
                format!(
                    "{} / {} reales ({:.1}%) · {}\nClic izquierdo: fijar este chat en modo P (100 ms siempre).",
                    format_thousands(c.exact_context_tokens()),
                    compact_k(c.real_limit_tokens()),
                    c.retention_percent(),
                    c.display_model_name()
                ),
            ))
        }
        HitZone::DragHeader => {
            if x_dip >= HUD_HEADER_NUMS_X_DIP {
                Some((
                    "header:nums".to_string(),
                    "Conteo real de tokens en vivo".to_string(),
                    "Entrada + caché leída del último turno frente al límite real de retención del modelo.\nTramo translúcido: estimación de pasos en curso antes de cerrarse.\nArrastrar: mover · Doble clic: volver arriba-derecha."
                        .to_string(),
                ))
            } else {
                Some((
                    "header:main".to_string(),
                    "Antigravity Context HUD".to_string(),
                    "Modos: AV = Auto Ventana | AP = Auto Procesamiento | P = Fijo.\nArrastrar: mover barra · Doble clic: anclar arriba-derecha · Clic derecho: menú."
                        .to_string(),
                ))
            }
        }
        HitZone::None => None,
    }
}

/// Calcula coordenadas `(x, y)` del globo dentro del área de trabajo visible.
fn compute_tooltip_bounds_for_rects(
    work: RECT,
    hud_rc: RECT,
    cursor_x: i32,
    tip_w: i32,
    tip_h: i32,
) -> (i32, i32) {
    let margin = 8;
    let gap = 6;
    let min_x = work.left + margin;
    let max_x = (work.right - margin - tip_w).max(min_x);
    let x = (cursor_x - tip_w / 2).clamp(min_x, max_x);

    let below_y = hud_rc.bottom + gap;
    let max_y = (work.bottom - margin - tip_h).max(work.top + margin);
    let y = if below_y + tip_h <= work.bottom - margin {
        below_y
    } else if hud_rc.top - gap - tip_h >= work.top + margin {
        hud_rc.top - gap - tip_h
    } else {
        below_y.min(max_y)
    };
    (x, y)
}

unsafe fn hide_tooltip(ctx: &mut WindowCtx) {
    if ctx.tooltip_visible && !ctx.tooltip_hwnd.0.is_null() {
        unsafe {
            let _ = ShowWindow(ctx.tooltip_hwnd, SW_HIDE);
        }
    }
    ctx.tooltip_visible = false;
    ctx.tooltip_key.clear();
}

unsafe fn tooltip_spec_at(
    ctx: &WindowCtx,
    x_dip: f32,
    y_dip: f32,
) -> Option<(String, String, String, PressureLevel)> {
    let g = ctx.shared.lock().unwrap();
    let active = active_metrics_from_state(&g).cloned();
    let mut recent: Vec<ChatMetrics> = g.cursors.values().map(|c| c.metrics.clone()).collect();
    recent.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));
    recent.truncate(6);
    let zone = hit_test_dip(x_dip, y_dip, ctx.expanded, recent.len());
    let (key, title, body) = build_tooltip_content(
        x_dip,
        zone,
        ctx.expanded,
        g.config.auto_follow,
        g.config.auto_mode,
        g.config.auto_compact_180k,
        g.compact_phase,
        g.config.always_on_top,
        active.as_ref(),
        &recent,
    )?;
    let level = match zone {
        HitZone::RecentRow(i) => recent
            .get(i)
            .map(ChatMetrics::pressure)
            .unwrap_or(PressureLevel::Safe),
        _ => active
            .as_ref()
            .map(ChatMetrics::pressure)
            .unwrap_or(PressureLevel::Safe),
    };
    Some((key, title, body, level))
}

unsafe fn show_or_update_tooltip(ctx: &mut WindowCtx, x_dip: f32, y_dip: f32) {
    if ctx.tooltip_hwnd.0.is_null() || ctx.dragging || !ctx.visible {
        unsafe {
            hide_tooltip(ctx);
        }
        return;
    }
    let Some((key, title, body, level)) = (unsafe { tooltip_spec_at(ctx, x_dip, y_dip) }) else {
        unsafe {
            hide_tooltip(ctx);
        }
        return;
    };

    ctx.tooltip_key = key;
    ctx.tooltip_title = title;
    ctx.tooltip_body = body;
    ctx.tooltip_level = level;

    let scale = unsafe { dpi_scale(ctx.hwnd) };
    let (w_dip, h_dip) = ctx
        .renderer
        .measure_tooltip_dip(&ctx.tooltip_title, &ctx.tooltip_body);
    let tip_w = (w_dip * scale).round() as i32;
    let tip_h = (h_dip * scale).round() as i32;

    let mut hud_rc = RECT::default();
    let mut pt = POINT::default();
    unsafe {
        let _ = GetWindowRect(ctx.hwnd, &mut hud_rc);
        let _ = GetCursorPos(&mut pt);
    }
    let work = monitor_work_area_for(ctx.hwnd);
    let (tx, ty) = compute_tooltip_bounds_for_rects(work, hud_rc, pt.x, tip_w, tip_h);

    let tip_insert_after = if ctx.effective_topmost {
        HWND_TOPMOST
    } else {
        HWND_TOP
    };
    unsafe {
        let _ = SetWindowPos(
            ctx.tooltip_hwnd,
            tip_insert_after,
            tx,
            ty,
            tip_w,
            tip_h,
            SWP_NOACTIVATE,
        );
        ctx.renderer.resize_tooltip(tip_w.max(1) as u32, tip_h.max(1) as u32);
        if !ctx.tooltip_visible {
            let _ = ShowWindow(ctx.tooltip_hwnd, SW_SHOWNOACTIVATE);
            ctx.tooltip_visible = true;
        }
        let _ = InvalidateRect(ctx.tooltip_hwnd, None, false);
    }
}

unsafe extern "system" fn tooltip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowCtx;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ctx = &mut *ptr;
        match msg {
            0x0084 => LRESULT(-1), // WM_NCHITTEST -> HTTRANSPARENT
            WM_SIZE => {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                ctx.renderer.resize_tooltip(w, h);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = std::mem::zeroed();
                let _ = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let accent = pressure_color(ctx.tooltip_level);
                ctx.renderer
                    .render_tooltip(hwnd, &ctx.tooltip_title, &ctx.tooltip_body, accent);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn show_context_menu(ctx: &mut WindowCtx) {
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        let (auto_follow, auto_mode, alert_180k, auto_compact_180k, topmost, only_fg) = {
            let g = ctx.shared.lock().unwrap();
            (
                g.config.auto_follow,
                g.config.auto_mode,
                g.config.alert_180k,
                g.config.auto_compact_180k,
                g.config.always_on_top,
                g.config.only_when_foreground,
            )
        };

        let _ = AppendMenuW(
            hmenu,
            MF_STRING
                | if auto_follow && auto_mode == AutoFollowMode::ActiveWindow {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            IDM_AUTO_WINDOW as usize,
            w!("Auto: Ventana y vista activa (AV)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING
                | if auto_follow && auto_mode == AutoFollowMode::Activity {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                },
            IDM_AUTO_ACTIVITY as usize,
            w!("Auto: Por procesamiento de agentes (AP)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | if !auto_follow { MF_CHECKED } else { MF_UNCHECKED },
            IDM_PIN_CURRENT as usize,
            w!("Fijo en chat actual (P)"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | if only_fg { MF_CHECKED } else { MF_UNCHECKED },
            IDM_ONLY_FOREGROUND as usize,
            w!("Solo con Antigravity en primer plano"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_RESET_ANCHOR as usize,
            w!("Anclar arriba a la derecha"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | if alert_180k { MF_CHECKED } else { MF_UNCHECKED },
            IDM_ALERT_180K as usize,
            w!("Alertar al alcanzar límite real del modelo"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | if auto_compact_180k { MF_CHECKED } else { MF_UNCHECKED },
            IDM_AUTO_COMPACT_180K as usize,
            w!("Auto-compactar al 100% (pausa -> /compact -> continúa)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_COMPACT_NOW as usize,
            w!("Compactar ahora (/compact)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | if topmost { MF_CHECKED } else { MF_UNCHECKED },
            IDM_TOPMOST as usize,
            w!("Siempre visible (TopMost)"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TOGGLE_VISIBLE as usize,
            if ctx.user_hidden {
                w!("Mostrar barra")
            } else {
                w!("Ocultar barra")
            },
        );
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_EXIT as usize, w!("Salir"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(ctx.hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            ctx.hwnd,
            None,
        );
        let _ = DestroyMenu(hmenu);

        match cmd.0 as u32 {
            IDM_AUTO_WINDOW => {
                apply_follow_selection(ctx, true, Some(AutoFollowMode::ActiveWindow), None);
            }
            IDM_AUTO_ACTIVITY => {
                apply_follow_selection(ctx, true, Some(AutoFollowMode::Activity), None);
            }
            IDM_PIN_CURRENT => {
                apply_follow_selection(ctx, false, None, None);
            }
            IDM_RESET_ANCHOR => {
                {
                    let mut g = ctx.shared.lock().unwrap();
                    g.config.custom_x = None;
                    g.config.custom_y = None;
                    g.config.save();
                }
                sync_window_geometry(ctx, true);
            }
            IDM_ALERT_180K => {
                let mut g = ctx.shared.lock().unwrap();
                g.config.alert_180k = !g.config.alert_180k;
                g.config.save();
            }
            IDM_AUTO_COMPACT_180K => {
                toggle_auto_compact_180k(ctx);
            }
            IDM_COMPACT_NOW => {
                trigger_compact_now(ctx);
            }
            IDM_TOPMOST => {
                toggle_always_on_top(ctx);
            }
            IDM_ONLY_FOREGROUND => {
                {
                    let mut g = ctx.shared.lock().unwrap();
                    g.config.only_when_foreground = !g.config.only_when_foreground;
                    g.config.save();
                }
                ctx.grace_until_ms = now_epoch_ms().saturating_add(3_000);
                evaluate_foreground_state(ctx, true);
            }
            IDM_TOGGLE_VISIBLE => {
                ctx.user_hidden = !ctx.user_hidden;
                if !ctx.user_hidden {
                    ctx.grace_until_ms = now_epoch_ms().saturating_add(4_000);
                }
                evaluate_foreground_state(ctx, !ctx.user_hidden);
            }
            IDM_EXIT => {
                let _ = DestroyWindow(ctx.hwnd);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowCtx;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ctx = &mut *ptr;

        match msg {
            WM_APP_STATE_DIRTY => {
                if ctx.signals.enabled.load(Ordering::Relaxed) {
                    sync_speed_after_mode_change(ctx);
                    refresh_visuals_and_alerts(ctx);
                }
                LRESULT(0)
            }
            WM_APP_FOREGROUND => {
                evaluate_foreground_state(ctx, false);
                LRESULT(0)
            }
            WM_APP_SHOW_HUD => {
                ctx.user_hidden = false;
                ctx.grace_until_ms = now_epoch_ms().saturating_add(4_000);
                evaluate_foreground_state(ctx, true);
                if !ctx.effective_topmost {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_PULSE_ID {
                    ctx.pulse_on = !ctx.pulse_on;
                    if ctx.visible {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if wparam.0 == TIMER_ANCHOR_ID {
                    evaluate_foreground_state(ctx, false);
                    if ctx.signals.enabled.load(Ordering::Relaxed) && !ctx.dragging && ctx.visible {
                        let has_custom = {
                            let g = ctx.shared.lock().unwrap();
                            g.config.custom_x.is_some()
                        };
                        if !has_custom {
                            sync_window_geometry(ctx, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                sync_window_geometry(ctx, false);
                LRESULT(0)
            }
            WM_SIZE => {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                ctx.renderer.resize(w, h);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = std::mem::zeroed();
                let _ = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let guard = ctx.shared.lock().unwrap();
                let active = active_metrics_from_state(&guard).cloned();
                let mut recent: Vec<ChatMetrics> =
                    guard.cursors.values().map(|c| c.metrics.clone()).collect();
                recent.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));
                recent.truncate(6);
                let auto_follow = guard.config.auto_follow;
                let auto_mode = guard.config.auto_mode;
                let auto_compact_180k = guard.config.auto_compact_180k;
                let compact_phase = guard.compact_phase;
                let always_on_top = guard.config.always_on_top;
                drop(guard);

                let recent_refs: Vec<&ChatMetrics> = recent.iter().collect();
                let snap = RenderSnapshot {
                    active: active.as_ref(),
                    recent: &recent_refs,
                    auto_follow,
                    auto_mode,
                    auto_compact_180k,
                    compact_phase,
                    always_on_top,
                    expanded: ctx.expanded,
                    hover_expand: ctx.hover_expand,
                    hover_pin: ctx.hover_pin,
                    hover_compact_now: ctx.hover_compact_now,
                    hover_auto_compact: ctx.hover_auto_compact,
                    hover_topmost: ctx.hover_topmost,
                    hover_row: ctx.hover_row,
                    pulse_on: ctx.pulse_on,
                    fg_paused: !ctx.signals.enabled.load(Ordering::Relaxed),
                };
                ctx.renderer.render(hwnd, &snap);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let scale = dpi_scale(hwnd);
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let x_dip = px / scale;
                let y_dip = py / scale;
                ctx.last_hover_dip = (x_dip, y_dip);

                if ctx.dragging {
                    hide_tooltip(ctx);
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let nx = ctx.drag_start_win.x + (pt.x - ctx.drag_start_cursor.x);
                    let ny = ctx.drag_start_win.y + (pt.y - ctx.drag_start_cursor.y);
                    let _ = SetWindowPos(hwnd, None, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                    return LRESULT(0);
                }

                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_HOVER,
                    hwndTrack: hwnd,
                    dwHoverTime: TOOLTIP_HOVER_MS,
                };
                let _ = TrackMouseEvent(&mut tme);

                let recent_len = ctx.shared.lock().unwrap().cursors.len().min(6);
                let zone = hit_test_dip(x_dip, y_dip, ctx.expanded, recent_len);
                let next_exp = zone == HitZone::ToggleExpand;
                let next_pin = zone == HitZone::ToggleAutoPin;
                let next_compact_now = zone == HitZone::CompactNow;
                let next_auto_compact = zone == HitZone::ToggleAutoCompact;
                let next_topmost = zone == HitZone::ToggleTopmost;
                let next_row = match zone {
                    HitZone::RecentRow(i) => Some(i),
                    _ => None,
                };
                if next_exp != ctx.hover_expand
                    || next_pin != ctx.hover_pin
                    || next_compact_now != ctx.hover_compact_now
                    || next_auto_compact != ctx.hover_auto_compact
                    || next_topmost != ctx.hover_topmost
                    || next_row != ctx.hover_row
                {
                    ctx.hover_expand = next_exp;
                    ctx.hover_pin = next_pin;
                    ctx.hover_compact_now = next_compact_now;
                    ctx.hover_auto_compact = next_auto_compact;
                    ctx.hover_topmost = next_topmost;
                    ctx.hover_row = next_row;
                    let _ = InvalidateRect(hwnd, None, false);
                }
                if ctx.tooltip_visible {
                    let next_key = tooltip_spec_at(ctx, x_dip, y_dip).map(|(k, _, _, _)| k);
                    if next_key.as_deref() != Some(ctx.tooltip_key.as_str()) {
                        show_or_update_tooltip(ctx, x_dip, y_dip);
                    }
                }
                let cursor_id = if next_exp
                    || next_pin
                    || next_compact_now
                    || next_auto_compact
                    || next_topmost
                    || next_row.is_some()
                {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                let _ = windows::Win32::UI::WindowsAndMessaging::SetCursor(
                    LoadCursorW(None, cursor_id).unwrap_or_default(),
                );
                LRESULT(0)
            }
            WM_MOUSEHOVER => {
                let scale = dpi_scale(hwnd);
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let x_dip = px / scale;
                let y_dip = py / scale;
                ctx.last_hover_dip = (x_dip, y_dip);
                show_or_update_tooltip(ctx, x_dip, y_dip);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                ctx.hover_expand = false;
                ctx.hover_pin = false;
                ctx.hover_compact_now = false;
                ctx.hover_auto_compact = false;
                ctx.hover_topmost = false;
                ctx.hover_row = None;
                hide_tooltip(ctx);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let scale = dpi_scale(hwnd);
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let x_dip = px / scale;
                let y_dip = py / scale;
                ctx.last_hover_dip = (x_dip, y_dip);
                let recent_len = ctx.shared.lock().unwrap().cursors.len().min(6);
                match hit_test_dip(x_dip, y_dip, ctx.expanded, recent_len) {
                    HitZone::ToggleExpand => {
                        ctx.expanded = !ctx.expanded;
                        ctx.signals
                            .drawer_expanded
                            .store(ctx.expanded, Ordering::Release);
                        sync_window_geometry(ctx, false);
                        let _ = InvalidateRect(hwnd, None, false);
                        if ctx.tooltip_visible {
                            show_or_update_tooltip(ctx, x_dip, y_dip);
                        }
                    }
                    HitZone::ToggleAutoPin => {
                        let (next_follow, next_mode) = {
                            let g = ctx.shared.lock().unwrap();
                            match (g.config.auto_follow, g.config.auto_mode) {
                                (true, AutoFollowMode::ActiveWindow) => {
                                    (true, Some(AutoFollowMode::Activity))
                                }
                                (true, AutoFollowMode::Activity) => {
                                    (false, Some(AutoFollowMode::ActiveWindow))
                                }
                                (false, _) => (true, Some(AutoFollowMode::ActiveWindow)),
                            }
                        };
                        apply_follow_selection(ctx, next_follow, next_mode, None);
                    }
                    HitZone::CompactNow => {
                        hide_tooltip(ctx);
                        trigger_compact_now(ctx);
                    }
                    HitZone::ToggleAutoCompact => {
                        toggle_auto_compact_180k(ctx);
                    }
                    HitZone::ToggleTopmost => {
                        toggle_always_on_top(ctx);
                    }
                    HitZone::RecentRow(idx) => {
                        let chosen_id = {
                            let g = ctx.shared.lock().unwrap();
                            let mut recent: Vec<ChatMetrics> =
                                g.cursors.values().map(|c| c.metrics.clone()).collect();
                            recent.sort_by(|a, b| b.last_activity_ms.cmp(&a.last_activity_ms));
                            recent.get(idx).map(|c| c.conversation_id.clone())
                        };
                        if let Some(cid) = chosen_id {
                            apply_follow_selection(ctx, false, None, Some(cid));
                        }
                    }
                    HitZone::DragHeader => {
                        hide_tooltip(ctx);
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        ctx.dragging = true;
                        ctx.drag_start_cursor = pt;
                        ctx.drag_start_win = POINT { x: rc.left, y: rc.top };
                        SetCapture(hwnd);
                    }
                    HitZone::DetailInfo | HitZone::None => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if ctx.dragging {
                    ctx.dragging = false;
                    let _ = ReleaseCapture();
                    let mut rc = RECT::default();
                    if GetWindowRect(hwnd, &mut rc).is_ok() {
                        let mut g = ctx.shared.lock().unwrap();
                        g.config.custom_x = Some(rc.left);
                        g.config.custom_y = Some(rc.top);
                        g.config.save();
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let scale = dpi_scale(hwnd);
                let px = (lparam.0 & 0xFFFF) as i16 as f32;
                let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let x_dip = px / scale;
                let y_dip = py / scale;
                ctx.last_hover_dip = (x_dip, y_dip);
                let recent_len = ctx.shared.lock().unwrap().cursors.len().min(6);
                match hit_test_dip(x_dip, y_dip, ctx.expanded, recent_len) {
                    HitZone::DragHeader => {
                        {
                            let mut g = ctx.shared.lock().unwrap();
                            g.config.custom_x = None;
                            g.config.custom_y = None;
                            g.config.save();
                        }
                        sync_window_geometry(ctx, true);
                    }
                    HitZone::ToggleExpand => {
                        ctx.expanded = !ctx.expanded;
                        ctx.signals
                            .drawer_expanded
                            .store(ctx.expanded, Ordering::Release);
                        sync_window_geometry(ctx, false);
                        let _ = InvalidateRect(hwnd, None, false);
                        if ctx.tooltip_visible {
                            show_or_update_tooltip(ctx, x_dip, y_dip);
                        }
                    }
                    HitZone::ToggleAutoPin => {
                        let (next_follow, next_mode) = {
                            let g = ctx.shared.lock().unwrap();
                            match (g.config.auto_follow, g.config.auto_mode) {
                                (true, AutoFollowMode::ActiveWindow) => {
                                    (true, Some(AutoFollowMode::Activity))
                                }
                                (true, AutoFollowMode::Activity) => {
                                    (false, Some(AutoFollowMode::ActiveWindow))
                                }
                                (false, _) => (true, Some(AutoFollowMode::ActiveWindow)),
                            }
                        };
                        apply_follow_selection(ctx, next_follow, next_mode, None);
                    }
                    HitZone::ToggleAutoCompact => {
                        toggle_auto_compact_180k(ctx);
                    }
                    HitZone::ToggleTopmost => {
                        toggle_always_on_top(ctx);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                hide_tooltip(ctx);
                show_context_menu(ctx);
                LRESULT(0)
            }
            WM_APP_TRAY => {
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == NIN_BALLOONUSERCLICK {
                    if let Some((ws, title)) = ctx.balloon_target.clone() {
                        open_antigravity_for_chat(&ws, &title);
                    }
                } else if event == WM_LBUTTONUP {
                    if !ctx.user_hidden
                        && ctx.visible
                        && !ctx.effective_topmost
                        && is_hud_occluded(ctx.hwnd, ctx.tooltip_hwnd)
                    {
                        let _ = SetWindowPos(
                            ctx.hwnd,
                            HWND_TOP,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        let _ = InvalidateRect(ctx.hwnd, None, false);
                    } else {
                        ctx.user_hidden = !ctx.user_hidden;
                        if !ctx.user_hidden {
                            ctx.grace_until_ms = now_epoch_ms().saturating_add(4_000);
                        }
                        evaluate_foreground_state(ctx, !ctx.user_hidden);
                        if !ctx.user_hidden && !ctx.effective_topmost {
                            let _ = SetWindowPos(
                                ctx.hwnd,
                                HWND_TOP,
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                } else if event == WM_RBUTTONUP {
                    show_context_menu(ctx);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                HUD_HWND_ATOMIC.store(0, Ordering::Release);
                if !ctx.tooltip_hwnd.0.is_null() {
                    let _ = DestroyWindow(ctx.tooltip_hwnd);
                    ctx.tooltip_hwnd = HWND::default();
                }
                if ctx.timers_running {
                    let _ = KillTimer(hwnd, TIMER_PULSE_ID);
                    let _ = KillTimer(hwnd, TIMER_ANCHOR_ID);
                    ctx.timers_running = false;
                }
                let nid = NOTIFYICONDATAW {
                    cb_size: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hwnd,
                    uid: TRAY_ICON_ID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                if let Some(icon) = ctx.tray_icon.take() {
                    let _ = DestroyIcon(icon);
                }
                drop(Box::from_raw(ptr));
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::compute_top_right_anchor_for_rects;
    use windows::Win32::Foundation::RECT;

    fn rects_overlap(a: RECT, b: RECT) -> bool {
        a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
    }

    #[test]
    fn anchor_never_overlaps_caption_buttons_on_maximized_or_fallback() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let caption_zone = RECT {
            left: 1920 - 150,
            top: 0,
            right: 1920,
            bottom: 46,
        };

        // Fallback (sin ventana detectada)
        let (fx, fy) = compute_top_right_anchor_for_rects(work, None, 416, 54, 1.0);
        let fallback_hud = RECT {
            left: fx,
            top: fy,
            right: fx + 416,
            bottom: fy + 54,
        };
        assert!(!rects_overlap(fallback_hud, caption_zone));

        // Ventana maximizada (incluyendo bordes extendidos negativos típicos de Win32)
        let maximized_raw = RECT {
            left: -8,
            top: -8,
            right: 1928,
            bottom: 1040,
        };
        let (mx, my) = compute_top_right_anchor_for_rects(work, Some(maximized_raw), 416, 54, 1.0);
        let max_hud = RECT {
            left: mx,
            top: my,
            right: mx + 416,
            bottom: my + 54,
        };
        assert!(!rects_overlap(max_hud, caption_zone));
    }

    #[test]
    fn anchor_drops_below_titlebar_for_narrow_window_and_respects_hidpi() {
        let scale: f32 = 1.25;
        let work = RECT {
            left: 0,
            top: 0,
            right: 2400,
            bottom: 1300,
        };
        let win_w = (416.0 * scale).round() as i32;
        let win_h = (54.0 * scale).round() as i32;
        let narrow = RECT {
            left: 100,
            top: 120,
            right: 640,
            bottom: 800,
        };
        let narrow_captions = RECT {
            left: narrow.right - (150.0 * scale).round() as i32,
            top: narrow.top,
            right: narrow.right,
            bottom: narrow.top + (46.0 * scale).round() as i32,
        };
        let (nx, ny) = compute_top_right_anchor_for_rects(work, Some(narrow), win_w, win_h, scale);
        let narrow_hud = RECT {
            left: nx,
            top: ny,
            right: nx + win_w,
            bottom: ny + win_h,
        };
        assert!(!rects_overlap(narrow_hud, narrow_captions));
    }

    #[test]
    fn slow_unfocused_applies_only_to_auto_when_sensing_and_unfocused() {
        use super::compute_slow_unfocused;
        assert!(compute_slow_unfocused(true, true, false));
        assert!(!compute_slow_unfocused(true, true, true));
        assert!(!compute_slow_unfocused(true, false, false));
        assert!(!compute_slow_unfocused(true, false, true));
        assert!(!compute_slow_unfocused(false, true, false));
    }

    #[test]
    fn matches_workspace_from_antigravity_window_titles() {
        use super::match_workspace_in_window_title;
        let known = ["Contdor-Contexto", "LLM-MATE", "LIMPIADOR GAMER"];
        assert_eq!(
            match_workspace_in_window_title("● mod.rs - Contdor-Contexto - Antigravity", &known),
            Some("Contdor-Contexto".to_string())
        );
        assert_eq!(
            match_workspace_in_window_title("LLM-MATE (Workspace) - Antigravity", &known),
            Some("LLM-MATE".to_string())
        );
        assert_eq!(
            match_workspace_in_window_title("LIMPIADOR GAMER — Antigravity", &known),
            Some("LIMPIADOR GAMER".to_string())
        );
        assert_eq!(
            match_workspace_in_window_title("Agent Manager - Antigravity", &known),
            None
        );
    }

    #[test]
    fn select_best_conv_for_workspace_prefers_latest_user_view() {
        use super::{select_best_conv_for_workspace, TranscriptCursor};
        use std::collections::HashMap;
        let mut cursors = HashMap::new();
        let mut c1 = TranscriptCursor::new("c1".into(), "".into(), "Antigravity".into());
        c1.metrics.workspace = "Contdor-Contexto".into();
        c1.metrics.last_view_ms = 100;
        c1.metrics.last_activity_ms = 9999;

        let mut c2 = TranscriptCursor::new("c2".into(), "".into(), "Antigravity".into());
        c2.metrics.workspace = "Contdor-Contexto".into();
        c2.metrics.last_view_ms = 200;
        c2.metrics.last_activity_ms = 500;

        cursors.insert("c1".into(), c1);
        cursors.insert("c2".into(), c2);

        assert_eq!(
            select_best_conv_for_workspace(&cursors, "Contdor-Contexto"),
            Some("c2".to_string())
        );
    }

    #[test]
    fn tooltip_content_covers_all_modes_and_zones() {
        use super::super::config::AutoFollowMode;
        use super::super::model::{ChatMetrics, CompactPhase};
        use super::{build_tooltip_content, HitZone};

        let (_, t_av, b_av) = build_tooltip_content(
            390.0,
            HitZone::ToggleAutoPin,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert!(t_av.contains("AV") && b_av.contains("1500 ms"));

        let (_, t_ap, _) = build_tooltip_content(
            390.0,
            HitZone::ToggleAutoPin,
            false,
            true,
            AutoFollowMode::Activity,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert!(t_ap.contains("AP"));

        let (_, t_p, b_p) = build_tooltip_content(
            390.0,
            HitZone::ToggleAutoPin,
            false,
            false,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert!(t_p.contains("Modo P") && b_p.contains("100 ms"));

        let (k_cn_idle, t_cn_idle, b_cn_idle) = build_tooltip_content(
            420.0,
            HitZone::CompactNow,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_cn_idle, "compact_now:idle");
        assert!(t_cn_idle.contains("/compact") && b_cn_idle.contains("sin enviar 'continúa'"));

        let mut busy_chat = ChatMetrics::new("conv-busy".into(), "".into(), "Antigravity".into());
        busy_chat.is_running = true;
        let (k_cn_busy, t_cn_busy, b_cn_busy) = build_tooltip_content(
            420.0,
            HitZone::CompactNow,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            Some(&busy_chat),
            &[],
        )
        .unwrap();
        assert_eq!(k_cn_busy, "compact_now:busy");
        assert!(t_cn_busy.contains("continuar") && b_cn_busy.contains("continúa"));

        let (k_ac_on, t_ac_on, _) = build_tooltip_content(
            448.0,
            HitZone::ToggleAutoCompact,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            true,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert!(k_ac_on.starts_with("autocompact:1"));
        assert!(t_ac_on.contains("ACTIVADO"));

        let (k_ac_off, t_ac_off, _) = build_tooltip_content(
            448.0,
            HitZone::ToggleAutoCompact,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert!(k_ac_off.starts_with("autocompact:0"));
        assert!(t_ac_off.contains("DESACTIVADO"));

        let (k_top_on, t_top_on, _) = build_tooltip_content(
            476.0,
            HitZone::ToggleTopmost,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_top_on, "topmost:1");
        assert!(t_top_on.contains("ACTIVADO"));

        let (k_top_off, t_top_off, _) = build_tooltip_content(
            476.0,
            HitZone::ToggleTopmost,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            false,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_top_off, "topmost:0");
        assert!(t_top_off.contains("DESACTIVADO"));

        let (k_exp, _, _) = build_tooltip_content(
            390.0,
            HitZone::ToggleExpand,
            true,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_exp, "expand:1");

        let (k_hdr, _, _) = build_tooltip_content(
            super::HUD_HEADER_NUMS_X_DIP + 20.0,
            HitZone::DragHeader,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_hdr, "header:nums");

        let (k_main, _, _) = build_tooltip_content(
            super::HUD_HEADER_NUMS_X_DIP - 20.0,
            HitZone::DragHeader,
            false,
            true,
            AutoFollowMode::ActiveWindow,
            false,
            CompactPhase::Idle,
            true,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(k_main, "header:main");
    }

    #[test]
    fn tooltip_bounds_stay_inside_work_area_and_flip_up_near_bottom() {
        use super::compute_tooltip_bounds_for_rects;
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let top_hud = RECT {
            left: 1490,
            top: 48,
            right: 1906,
            bottom: 102,
        };
        let (x1, y1) = compute_tooltip_bounds_for_rects(work, top_hud, 1890, 300, 90);
        assert!(x1 >= 8 && x1 + 300 <= 1920 - 8);
        assert_eq!(y1, top_hud.bottom + 6);

        let bottom_hud = RECT {
            left: 1490,
            top: 970,
            right: 1906,
            bottom: 1024,
        };
        let (_, y2) = compute_tooltip_bounds_for_rects(work, bottom_hud, 1600, 300, 90);
        assert_eq!(y2, bottom_hud.top - 6 - 90);
    }

    #[test]
    fn effective_topmost_stays_over_antigravity_and_yields_to_other_apps() {
        use super::compute_effective_topmost;
        // Pincho ON: siempre encima de todas las apps.
        assert!(compute_effective_topmost(true, false, false, false));
        assert!(compute_effective_topmost(true, true, true, false));

        // Pincho OFF + Antigravity en foco: siempre justo encima de Antigravity.
        assert!(compute_effective_topmost(false, false, true, false));
        assert!(compute_effective_topmost(false, true, true, false));

        // Pincho OFF + otra aplicación en foco: cede primer plano para que la otra app lo cubra.
        assert!(!compute_effective_topmost(false, true, false, false));
        assert!(!compute_effective_topmost(false, false, false, false));

        // Pincho OFF + foco momentáneo en el propio HUD (menú contextual): conserva estado previo.
        assert!(compute_effective_topmost(false, true, false, true));
        assert!(!compute_effective_topmost(false, false, false, true));
    }
}
