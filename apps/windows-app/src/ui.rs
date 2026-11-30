//! Pure native High-DPI Win32 GUI for `TactInput.exe`.
//!
//! Zero Electron, zero WebView2, zero Flutter/React Native — built strictly on Win32 Common
//! Controls v6 (`SysTabControl32`, `SysListView32`, `msctls_progress32`, native buttons/edits/
//! comboboxes) with Per-Monitor-V2 DPI scaling (`WM_DPICHANGED`) and background worker threads
//! for network update checks and streaming downloads so the UI thread never stalls.

use crate::config::{
    default_app_settings_path, default_daemon_config_path, default_updates_dir,
    derive_room_id_preview, generate_room_secret, AppSettings, DaemonFileConfig, RelayAuthMode,
    RoutingMode,
};
use crate::ipc_client::PipeClient;
use crate::system::{
    copy_text_to_clipboard, current_install_dir, find_sibling_binary, is_autostart_enabled,
    query_tsf_status, register_tsf_ime, set_autostart_enabled, start_daemon, stop_daemon,
    unregister_tsf_ime, DAEMON_EXE_NAME, DAEMON_SHUTDOWN_EVENT_NAME, TSF_DLL_NAME,
};
use crate::updater::{
    check_for_update, download_and_verify, launch_installer_update, ReleaseManifest,
    UpdateCheckResult, UpdateSource,
};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState};
use thiserror::Error;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, InvalidateRect, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH,
    HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, EM_SETPASSWORDCHAR, ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMTEXTW,
    LVNI_SELECTED, LVN_ITEMCHANGED, LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, NMHDR, PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW,
    TCIF_TEXT, TCITEMW, TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL,
    TCN_SELCHANGE, WC_LISTVIEWW, WC_TABCONTROLW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsWindow, LoadCursorW, LoadIconW,
    MessageBoxW, MoveWindow, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage,
    UnregisterClassW, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_GROUPBOX, BS_PUSHBUTTON,
    CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD,
    ES_READONLY, GWLP_USERDATA, HMENU, IDC_ARROW, IDI_APPLICATION, IDYES, MB_ICONQUESTION,
    MB_YESNO, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_MINIMIZE, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED,
    WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const WM_APP_UPDATE_CHECK_DONE: u32 = WM_APP + 10;
const WM_APP_DOWNLOAD_PROGRESS: u32 = WM_APP + 11;
const WM_APP_DOWNLOAD_DONE: u32 = WM_APP + 12;

// Control IDs
const IDC_TAB_MAIN: usize = 1000;

// Overview controls
const IDC_BTN_START_DAEMON: usize = 1101;
const IDC_BTN_STOP_DAEMON: usize = 1102;
const IDC_BTN_REFRESH_OVERVIEW: usize = 1103;
const IDC_CHK_AUTOSTART: usize = 1104;
const IDC_BTN_REGISTER_IME: usize = 1105;
const IDC_BTN_UNREGISTER_IME: usize = 1106;

// Sync controls
const IDC_EDT_DEVICE_ID: usize = 1201;
const IDC_EDT_ROOM: usize = 1202;
const IDC_EDT_SECRET: usize = 1203;
const IDC_CHK_SHOW_SECRET: usize = 1204;
const IDC_BTN_GEN_SECRET: usize = 1205;
const IDC_EDT_RELAY_URL: usize = 1206;
const IDC_CMB_AUTH_MODE: usize = 1207;
const IDC_EDT_AUTH_SECRET: usize = 1208;
const IDC_CMB_ROUTING: usize = 1209;
const IDC_CHK_LAN_DISCOVERY: usize = 1210;
const IDC_EDT_LAN_PORT: usize = 1211;
const IDC_BTN_SAVE_SYNC: usize = 1212;

// History controls
const IDC_EDT_SEARCH: usize = 1301;
const IDC_BTN_REFRESH_HISTORY: usize = 1302;
const IDC_LV_HISTORY: usize = 1303;
const IDC_BTN_COPY_SELECTED: usize = 1304;
const IDC_BTN_DELETE_SELECTED: usize = 1305;
const IDC_BTN_CLEAR_HISTORY: usize = 1306;

// Updates controls
const IDC_EDT_GITHUB_REPO: usize = 1401;
const IDC_EDT_MANIFEST_URL: usize = 1402;
const IDC_CHK_AUTO_UPDATES: usize = 1403;
const IDC_BTN_SAVE_UPDATE_SETTINGS: usize = 1404;
const IDC_BTN_CHECK_UPDATES: usize = 1405;
const IDC_CHK_SILENT_UPDATE: usize = 1406;
const IDC_BTN_DOWNLOAD_INSTALL: usize = 1407;

const BST_CHECKED_VAL: usize = 1;
const BST_UNCHECKED_VAL: usize = 0;

static NEXT_WINDOW_CLASS_ID: AtomicU64 = AtomicU64::new(1);

/// Errors produced when initializing or running the native Win32 desktop UI.
#[derive(Debug, Error)]
pub enum UiError {
    #[error("Win32 UI initialization failed during {op}: {message}")]
    Win32 { op: &'static str, message: String },
}

/// Top-level navigation tabs in `TactInput.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabPage {
    #[default]
    Overview = 0,
    Sync = 1,
    History = 2,
    Updates = 3,
}

impl TabPage {
    /// Parse a CLI `--tab` value (`overview`, `sync`, `history`, `update`).
    pub fn parse_cli(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "overview" | "home" => Some(Self::Overview),
            "sync" | "settings" => Some(Self::Sync),
            "history" | "clipboard" => Some(Self::History),
            "update" | "updates" => Some(Self::Updates),
            _ => None,
        }
    }

    /// Convert a `SysTabControl32` index (`0..=3`) to [`TabPage`].
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Sync,
            2 => Self::History,
            3 => Self::Updates,
            _ => Self::Overview,
        }
    }

    /// Zero-based index inside `SysTabControl32`.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Configuration for creating the native `TactInput.exe` Win32 window.
#[derive(Debug, Clone)]
pub struct AppWindowConfig {
    pub initial_tab: TabPage,
    pub start_hidden: bool,
    pub start_minimized: bool,
    pub post_quit_on_destroy: bool,
    pub auto_check_update_on_open: bool,
    pub config_path: PathBuf,
    pub settings_path: PathBuf,
    pub updates_dir: PathBuf,
    pub current_version: String,
    pub update_url_override: Option<String>,
}

impl Default for AppWindowConfig {
    fn default() -> Self {
        Self {
            initial_tab: TabPage::Overview,
            start_hidden: false,
            start_minimized: false,
            post_quit_on_destroy: true,
            auto_check_update_on_open: false,
            config_path: default_daemon_config_path(),
            settings_path: default_app_settings_path(),
            updates_dir: default_updates_dir(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            update_url_override: None,
        }
    }
}

/// Diagnostic summary of created native Win32 child controls (used by headless UI tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlSummary {
    pub main_hwnd_valid: bool,
    pub tab_control_valid: bool,
    pub overview_controls_count: usize,
    pub sync_controls_count: usize,
    pub history_controls_count: usize,
    pub update_controls_count: usize,
    pub all_controls_non_null: bool,
}

/// Owned handle to a live native Win32 TactInput desktop window.
pub struct AppWindow {
    hwnd: HWND,
    class_name_w: Vec<u16>,
    hinstance: HINSTANCE,
    destroyed: bool,
}

impl AppWindow {
    /// Create the native Win32 window and all 4 tab pages on the calling thread.
    pub fn create(config: AppWindowConfig) -> Result<Self, UiError> {
        init_dpi_and_common_controls();

        // SAFETY: Querying current process module handle for window registration.
        let hmodule = unsafe { GetModuleHandleW(None) }.map_err(|e| UiError::Win32 {
            op: "GetModuleHandleW",
            message: e.to_string(),
        })?;
        let hinstance = HINSTANCE(hmodule.0);

        let class_id = NEXT_WINDOW_CLASS_ID.fetch_add(1, Ordering::Relaxed);
        let class_name = format!("TactInputDesktopWindow_{class_id}");
        let class_name_w = to_wide_null(&class_name);
        let title_w = to_wide_null(&format!("TactInput v{}", config.current_version));

        // SAFETY: Loading built-in standard Windows arrow cursor and application icon.
        let hcursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let hicon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinstance,
            hIcon: hicon,
            hCursor: hcursor,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut c_void),
            lpszClassName: PCWSTR(class_name_w.as_ptr()),
            ..Default::default()
        };

        // SAFETY: Registering our unique window class with valid callback and UTF-16 name.
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            return Err(UiError::Win32 {
                op: "RegisterClassW",
                message: windows::core::Error::from_thread().to_string(),
            });
        }

        // SAFETY: Creating the top-level main window (hidden initially until child controls are built).
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                860,
                640,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| {
            // SAFETY: Clean up registered class if window creation failed.
            unsafe {
                let _ = UnregisterClassW(PCWSTR(class_name_w.as_ptr()), Some(hinstance));
            }
            UiError::Win32 {
                op: "CreateWindowExW",
                message: e.to_string(),
            }
        })?;

        let dpi = window_dpi(hwnd);
        let mut state = Box::new(WindowState::build(hwnd, hinstance, dpi, config)?);
        state.populate_initial_data();
        state.layout();
        state.select_tab(state.active_tab);

        let auto_check = state.config.auto_check_update_on_open;
        let start_hidden = state.config.start_hidden;
        let start_minimized = state.config.start_minimized;

        let state_ptr = Box::into_raw(state);
        // SAFETY: Attaching owned `WindowState` pointer to `GWLP_USERDATA`; freed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }

        // Resize outer window to DPI-scaled default dimensions.
        let win_w = scale_dpi(860, dpi);
        let win_h = scale_dpi(650, dpi);
        // SAFETY: Resizing valid top-level window before optional show.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                win_w,
                win_h,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        if !start_hidden {
            let cmd = if start_minimized {
                SW_MINIMIZE
            } else {
                SW_SHOW
            };
            // SAFETY: Showing valid window.
            unsafe {
                let _ = ShowWindow(hwnd, cmd);
            }
        }

        if auto_check {
            // SAFETY: `state_ptr` is alive and owned by `hwnd` on this thread.
            unsafe {
                (*state_ptr).trigger_update_check();
            }
        }

        Ok(Self {
            hwnd,
            class_name_w,
            hinstance,
            destroyed: false,
        })
    }

    /// Raw Win32 `HWND` for advanced inspection.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Programmatically switch the active navigation tab.
    pub fn select_tab(&mut self, tab: TabPage) {
        if let Some(state) = self.state_mut() {
            state.select_tab(tab);
        }
    }

    /// Return the currently selected navigation tab.
    pub fn active_tab(&self) -> TabPage {
        self.state_ref()
            .map(|s| s.active_tab)
            .unwrap_or(TabPage::Overview)
    }

    /// Inspect all created child controls (for headless UI verification).
    pub fn control_summary(&self) -> ControlSummary {
        let Some(state) = self.state_ref() else {
            return ControlSummary {
                main_hwnd_valid: false,
                tab_control_valid: false,
                overview_controls_count: 0,
                sync_controls_count: 0,
                history_controls_count: 0,
                update_controls_count: 0,
                all_controls_non_null: false,
            };
        };

        let ov = state.overview.all_hwnds();
        let sy = state.sync.all_hwnds();
        let hi = state.history.all_hwnds();
        let up = state.updates.all_hwnds();

        let all_valid = is_valid_hwnd(self.hwnd)
            && is_valid_hwnd(state.tab_ctrl)
            && is_valid_hwnd(state.lbl_header_title)
            && is_valid_hwnd(state.lbl_status_bar)
            && ov.iter().all(|&h| is_valid_hwnd(h))
            && sy.iter().all(|&h| is_valid_hwnd(h))
            && hi.iter().all(|&h| is_valid_hwnd(h))
            && up.iter().all(|&h| is_valid_hwnd(h));

        ControlSummary {
            main_hwnd_valid: is_valid_hwnd(self.hwnd),
            tab_control_valid: is_valid_hwnd(state.tab_ctrl),
            overview_controls_count: ov.len(),
            sync_controls_count: sy.len(),
            history_controls_count: hi.len(),
            update_controls_count: up.len(),
            all_controls_non_null: all_valid,
        }
    }

    /// Drain all currently queued Win32 messages without blocking (ideal for headless tests).
    pub fn pump_pending_messages(&self) -> usize {
        let mut processed = 0usize;
        let mut msg = MSG::default();
        // SAFETY: Standard non-blocking Win32 message drain on this thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                processed += 1;
            }
        }
        processed
    }

    /// Run the standard blocking Win32 GUI event loop until the user closes the window.
    pub fn run_event_loop(&self) {
        let mut msg = MSG::default();
        // SAFETY: Standard Win32 `GetMessageW` event loop on the window's creating thread.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Destroy the window cleanly now (also called automatically on `Drop`).
    pub fn destroy(&mut self) {
        if !self.destroyed {
            self.destroyed = true;
            // SAFETY: Destroying our own window on the owning thread and unregistering class.
            unsafe {
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
                let _ = UnregisterClassW(PCWSTR(self.class_name_w.as_ptr()), Some(self.hinstance));
            }
        }
    }

    fn state_ref(&self) -> Option<&WindowState> {
        // SAFETY: Window was created on this thread and `GWLP_USERDATA` points to `WindowState`
        // until `WM_NCDESTROY` zeroes it.
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() {
                return None;
            }
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const WindowState;
            ptr.as_ref()
        }
    }

    fn state_mut(&mut self) -> Option<&mut WindowState> {
        // SAFETY: Exclusive `&mut self` guarantees no concurrent borrow of `WindowState` on this thread.
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() {
                return None;
            }
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut WindowState;
            ptr.as_mut()
        }
    }
}

impl Drop for AppWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Launch the interactive native Win32 desktop GUI and block until exit.
pub fn run_gui(config: AppWindowConfig) -> Result<(), UiError> {
    let mut window = AppWindow::create(config)?;
    window.run_event_loop();
    window.destroy();
    Ok(())
}

// ============================================================================
// Internal Window State & Control Groups
// ============================================================================

#[derive(Default)]
struct WorkerResults {
    check_result: Option<Result<UpdateCheckResult, String>>,
    download_result: Option<Result<PathBuf, String>>,
}

struct FontBundle {
    ui: HFONT,
    bold: HFONT,
    title: HFONT,
    mono: HFONT,
}

impl FontBundle {
    fn create(dpi: u32) -> Self {
        Self {
            ui: make_font("Segoe UI", scale_dpi(15, dpi), FW_NORMAL.0 as i32),
            bold: make_font("Segoe UI", scale_dpi(15, dpi), FW_SEMIBOLD.0 as i32),
            title: make_font("Segoe UI", scale_dpi(22, dpi), FW_SEMIBOLD.0 as i32),
            mono: make_font("Consolas", scale_dpi(14, dpi), FW_NORMAL.0 as i32),
        }
    }
}

impl Drop for FontBundle {
    fn drop(&mut self) {
        for f in [self.ui, self.bold, self.title, self.mono] {
            if !f.is_invalid() {
                // SAFETY: Each `HFONT` was created by `CreateFontW` and owned by `FontBundle`.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

struct OverviewControls {
    grp_daemon: HWND,
    lbl_daemon_status: HWND,
    lbl_transport_status: HWND,
    btn_start_daemon: HWND,
    btn_stop_daemon: HWND,
    btn_refresh_overview: HWND,
    chk_autostart: HWND,
    grp_ime: HWND,
    lbl_ime_status: HWND,
    lbl_zero_net_badge: HWND,
    btn_register_ime: HWND,
    btn_unregister_ime: HWND,
}

impl OverviewControls {
    fn all_hwnds(&self) -> [HWND; 12] {
        [
            self.grp_daemon,
            self.lbl_daemon_status,
            self.lbl_transport_status,
            self.btn_start_daemon,
            self.btn_stop_daemon,
            self.btn_refresh_overview,
            self.chk_autostart,
            self.grp_ime,
            self.lbl_ime_status,
            self.lbl_zero_net_badge,
            self.btn_register_ime,
            self.btn_unregister_ime,
        ]
    }
}

struct SyncControls {
    lbl_device_id: HWND,
    edt_device_id: HWND,
    lbl_room: HWND,
    edt_room: HWND,
    lbl_secret: HWND,
    edt_secret: HWND,
    chk_show_secret: HWND,
    btn_gen_secret: HWND,
    lbl_room_id_preview: HWND,
    lbl_relay_url: HWND,
    edt_relay_url: HWND,
    lbl_auth_mode: HWND,
    cmb_auth_mode: HWND,
    lbl_auth_secret: HWND,
    edt_auth_secret: HWND,
    lbl_routing: HWND,
    cmb_routing: HWND,
    chk_lan_discovery: HWND,
    lbl_lan_port: HWND,
    edt_lan_port: HWND,
    btn_save_sync: HWND,
}

impl SyncControls {
    fn all_hwnds(&self) -> [HWND; 21] {
        [
            self.lbl_device_id,
            self.edt_device_id,
            self.lbl_room,
            self.edt_room,
            self.lbl_secret,
            self.edt_secret,
            self.chk_show_secret,
            self.btn_gen_secret,
            self.lbl_room_id_preview,
            self.lbl_relay_url,
            self.edt_relay_url,
            self.lbl_auth_mode,
            self.cmb_auth_mode,
            self.lbl_auth_secret,
            self.edt_auth_secret,
            self.lbl_routing,
            self.cmb_routing,
            self.chk_lan_discovery,
            self.lbl_lan_port,
            self.edt_lan_port,
            self.btn_save_sync,
        ]
    }
}

struct HistoryControls {
    lbl_search: HWND,
    edt_search: HWND,
    btn_refresh_history: HWND,
    lv_history: HWND,
    edt_preview: HWND,
    btn_copy_selected: HWND,
    btn_delete_selected: HWND,
    btn_clear_history: HWND,
}

impl HistoryControls {
    fn all_hwnds(&self) -> [HWND; 8] {
        [
            self.lbl_search,
            self.edt_search,
            self.btn_refresh_history,
            self.lv_history,
            self.edt_preview,
            self.btn_copy_selected,
            self.btn_delete_selected,
            self.btn_clear_history,
        ]
    }
}

struct UpdateControls {
    lbl_current_version: HWND,
    lbl_github_repo: HWND,
    edt_github_repo: HWND,
    lbl_manifest_url: HWND,
    edt_manifest_url: HWND,
    chk_auto_updates: HWND,
    btn_save_update_settings: HWND,
    btn_check_updates: HWND,
    chk_silent_update: HWND,
    lbl_update_status: HWND,
    lbl_sha256_status: HWND,
    edt_release_notes: HWND,
    pb_download: HWND,
    btn_download_install: HWND,
}

impl UpdateControls {
    fn all_hwnds(&self) -> [HWND; 14] {
        [
            self.lbl_current_version,
            self.lbl_github_repo,
            self.edt_github_repo,
            self.lbl_manifest_url,
            self.edt_manifest_url,
            self.chk_auto_updates,
            self.btn_save_update_settings,
            self.btn_check_updates,
            self.chk_silent_update,
            self.lbl_update_status,
            self.lbl_sha256_status,
            self.edt_release_notes,
            self.pb_download,
            self.btn_download_install,
        ]
    }
}

struct WindowState {
    hwnd: HWND,
    dpi: u32,
    fonts: FontBundle,
    config: AppWindowConfig,
    active_tab: TabPage,
    daemon_cfg: DaemonFileConfig,
    app_settings: AppSettings,
    all_history: Vec<ClipboardHistoryEntry>,
    filtered_history: Vec<ClipboardHistoryEntry>,
    available_manifest: Option<ReleaseManifest>,
    worker_results: Arc<Mutex<WorkerResults>>,

    lbl_header_title: HWND,
    lbl_header_subtitle: HWND,
    tab_ctrl: HWND,
    lbl_status_bar: HWND,

    overview: OverviewControls,
    sync: SyncControls,
    history: HistoryControls,
    updates: UpdateControls,
}

impl WindowState {
    fn build(
        hwnd: HWND,
        hinstance: HINSTANCE,
        dpi: u32,
        config: AppWindowConfig,
    ) -> Result<Self, UiError> {
        let fonts = FontBundle::create(dpi);
        let daemon_cfg = DaemonFileConfig::load_or_default(&config.config_path).unwrap_or_default();
        let mut app_settings =
            AppSettings::load_or_default(&config.settings_path).unwrap_or_default();
        if let Some(ref override_url) = config.update_url_override {
            app_settings.update_manifest_url = Some(override_url.clone());
        }

        let lbl_header_title = create_static(hwnd, hinstance, "TactInput", 0)?;
        let lbl_header_subtitle = create_static(
            hwnd,
            hinstance,
            &format!(
                "Zero-Network Offline IME & E2EE Clipboard Sync  |  v{}",
                config.current_version
            ),
            0,
        )?;

        let tab_ctrl = create_control(
            hwnd,
            hinstance,
            WC_TABCONTROLW,
            "",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            WINDOW_EX_STYLE(0),
            IDC_TAB_MAIN,
        )?;
        for (idx, label) in ["Overview", "Sync Settings", "Clipboard History", "Updates"]
            .iter()
            .enumerate()
        {
            insert_tab_item(tab_ctrl, idx, label);
        }

        let lbl_status_bar = create_static(hwnd, hinstance, "Ready.", 0)?;

        // ---- Overview tab ----
        let overview = OverviewControls {
            grp_daemon: create_groupbox(hwnd, hinstance, "Sync Daemon & E2EE Transport")?,
            lbl_daemon_status: create_static(hwnd, hinstance, "Daemon Status: Checking...", 0)?,
            lbl_transport_status: create_static(hwnd, hinstance, "Transport: --", 0)?,
            btn_start_daemon: create_button(hwnd, hinstance, "Start Daemon", IDC_BTN_START_DAEMON)?,
            btn_stop_daemon: create_button(hwnd, hinstance, "Stop Daemon", IDC_BTN_STOP_DAEMON)?,
            btn_refresh_overview: create_button(
                hwnd,
                hinstance,
                "Refresh Status",
                IDC_BTN_REFRESH_OVERVIEW,
            )?,
            chk_autostart: create_checkbox(
                hwnd,
                hinstance,
                "Start TactInput Daemon automatically when signing in to Windows",
                IDC_CHK_AUTOSTART,
            )?,
            grp_ime: create_groupbox(hwnd, hinstance, "Pure-Offline Windows TSF IME")?,
            lbl_ime_status: create_static(hwnd, hinstance, "TSF IME Status: Checking...", 0)?,
            lbl_zero_net_badge: create_static(
                hwnd,
                hinstance,
                "[ZERO-NETWORK VERIFIED] tactinput_tsf.dll contains 0 network imports (Named Pipe IPC only)",
                0,
            )?,
            btn_register_ime: create_button(hwnd, hinstance, "Register IME", IDC_BTN_REGISTER_IME)?,
            btn_unregister_ime: create_button(
                hwnd,
                hinstance,
                "Unregister IME",
                IDC_BTN_UNREGISTER_IME,
            )?,
        };

        // ---- Sync Settings tab ----
        let sync = SyncControls {
            lbl_device_id: create_static(hwnd, hinstance, "Device ID:", 0)?,
            edt_device_id: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_DEVICE_ID)?,
            lbl_room: create_static(hwnd, hinstance, "Room Salt / Namespace:", 0)?,
            edt_room: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_ROOM)?,
            lbl_secret: create_static(hwnd, hinstance, "E2EE Shared Secret:", 0)?,
            edt_secret: create_edit(hwnd, hinstance, "", true, false, IDC_EDT_SECRET)?,
            chk_show_secret: create_checkbox(hwnd, hinstance, "Show", IDC_CHK_SHOW_SECRET)?,
            btn_gen_secret: create_button(hwnd, hinstance, "Generate 256-bit", IDC_BTN_GEN_SECRET)?,
            lbl_room_id_preview: create_static(
                hwnd,
                hinstance,
                "Derived Room ID: (set secret)",
                0,
            )?,
            lbl_relay_url: create_static(hwnd, hinstance, "Relay WebSocket URL:", 0)?,
            edt_relay_url: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_RELAY_URL)?,
            lbl_auth_mode: create_static(hwnd, hinstance, "Relay Auth Mode:", 0)?,
            cmb_auth_mode: create_combobox(hwnd, hinstance, IDC_CMB_AUTH_MODE)?,
            lbl_auth_secret: create_static(hwnd, hinstance, "Auth Token / HMAC Secret:", 0)?,
            edt_auth_secret: create_edit(hwnd, hinstance, "", true, false, IDC_EDT_AUTH_SECRET)?,
            lbl_routing: create_static(hwnd, hinstance, "Routing Policy:", 0)?,
            cmb_routing: create_combobox(hwnd, hinstance, IDC_CMB_ROUTING)?,
            chk_lan_discovery: create_checkbox(
                hwnd,
                hinstance,
                "Enable LAN UDP/mDNS discovery",
                IDC_CHK_LAN_DISCOVERY,
            )?,
            lbl_lan_port: create_static(hwnd, hinstance, "LAN Port (0 = auto):", 0)?,
            edt_lan_port: create_edit(hwnd, hinstance, "0", false, false, IDC_EDT_LAN_PORT)?,
            btn_save_sync: create_button(hwnd, hinstance, "Save && Apply", IDC_BTN_SAVE_SYNC)?,
        };

        for mode in [
            RelayAuthMode::None,
            RelayAuthMode::BearerToken,
            RelayAuthMode::HmacSha256,
        ] {
            combo_add_string(sync.cmb_auth_mode, mode.label());
        }
        for routing in [
            RoutingMode::LanFirst,
            RoutingMode::LanOnly,
            RoutingMode::RelayOnly,
        ] {
            combo_add_string(sync.cmb_routing, routing.label());
        }

        // ---- Clipboard History tab ----
        let lv_history = create_control(
            hwnd,
            hinstance,
            WC_LISTVIEWW,
            "",
            WS_CHILD
                | WS_BORDER
                | WS_TABSTOP
                | WINDOW_STYLE(LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS),
            WS_EX_CLIENTEDGE,
            IDC_LV_HISTORY,
        )?;
        // SAFETY: Setting full-row selection and grid lines on valid ListView.
        unsafe {
            SendMessageW(
                lv_history,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM((LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize)),
            );
        }
        insert_listview_column(lv_history, 0, "#", scale_dpi(42, dpi));
        insert_listview_column(lv_history, 1, "Source", scale_dpi(145, dpi));
        insert_listview_column(lv_history, 2, "Timestamp", scale_dpi(135, dpi));
        insert_listview_column(lv_history, 3, "Clipboard Text", scale_dpi(420, dpi));

        let history = HistoryControls {
            lbl_search: create_static(hwnd, hinstance, "Filter:", 0)?,
            edt_search: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_SEARCH)?,
            btn_refresh_history: create_button(
                hwnd,
                hinstance,
                "Refresh",
                IDC_BTN_REFRESH_HISTORY,
            )?,
            lv_history,
            edt_preview: create_edit(hwnd, hinstance, "", false, true, 0)?,
            btn_copy_selected: create_button(
                hwnd,
                hinstance,
                "Copy Selected",
                IDC_BTN_COPY_SELECTED,
            )?,
            btn_delete_selected: create_button(
                hwnd,
                hinstance,
                "Delete Selected",
                IDC_BTN_DELETE_SELECTED,
            )?,
            btn_clear_history: create_button(hwnd, hinstance, "Clear All", IDC_BTN_CLEAR_HISTORY)?,
        };

        // ---- Updates tab ----
        let pb_download = create_control(
            hwnd,
            hinstance,
            PROGRESS_CLASSW,
            "",
            WS_CHILD,
            WINDOW_EX_STYLE(0),
            0,
        )?;
        // SAFETY: Initializing standard progress bar range 0..100.
        unsafe {
            SendMessageW(
                pb_download,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(LPARAM(100)),
            );
        }

        let updates = UpdateControls {
            lbl_current_version: create_static(
                hwnd,
                hinstance,
                &format!("Installed Version: v{}", config.current_version),
                0,
            )?,
            lbl_github_repo: create_static(hwnd, hinstance, "GitHub Repo (owner/repo):", 0)?,
            edt_github_repo: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_GITHUB_REPO)?,
            lbl_manifest_url: create_static(
                hwnd,
                hinstance,
                "Custom Manifest URL Override (optional):",
                0,
            )?,
            edt_manifest_url: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_MANIFEST_URL)?,
            chk_auto_updates: create_checkbox(
                hwnd,
                hinstance,
                "Automatically check for updates",
                IDC_CHK_AUTO_UPDATES,
            )?,
            btn_save_update_settings: create_button(
                hwnd,
                hinstance,
                "Save Update Settings",
                IDC_BTN_SAVE_UPDATE_SETTINGS,
            )?,
            btn_check_updates: create_button(
                hwnd,
                hinstance,
                "Check for Updates",
                IDC_BTN_CHECK_UPDATES,
            )?,
            chk_silent_update: create_checkbox(
                hwnd,
                hinstance,
                "Silent install (--silent)",
                IDC_CHK_SILENT_UPDATE,
            )?,
            lbl_update_status: create_static(
                hwnd,
                hinstance,
                "Update Status: Click 'Check for Updates' to query the release channel.",
                0,
            )?,
            lbl_sha256_status: create_static(hwnd, hinstance, "SHA-256 Verification: Pending", 0)?,
            edt_release_notes: create_edit(hwnd, hinstance, "", false, true, 0)?,
            pb_download,
            btn_download_install: create_button(
                hwnd,
                hinstance,
                "Download && Install Update",
                IDC_BTN_DOWNLOAD_INSTALL,
            )?,
        };
        set_enabled(updates.btn_download_install, false);

        let initial_tab = config.initial_tab;
        let state = Self {
            hwnd,
            dpi,
            fonts,
            config,
            active_tab: initial_tab,
            daemon_cfg,
            app_settings,
            all_history: Vec::new(),
            filtered_history: Vec::new(),
            available_manifest: None,
            worker_results: Arc::new(Mutex::new(WorkerResults::default())),
            lbl_header_title,
            lbl_header_subtitle,
            tab_ctrl,
            lbl_status_bar,
            overview,
            sync,
            history,
            updates,
        };

        state.apply_fonts();
        Ok(state)
    }

    fn apply_fonts(&self) {
        set_font(self.lbl_header_title, self.fonts.title);
        set_font(self.lbl_header_subtitle, self.fonts.ui);
        set_font(self.tab_ctrl, self.fonts.ui);
        set_font(self.lbl_status_bar, self.fonts.ui);

        for h in self.overview.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.overview.lbl_zero_net_badge, self.fonts.bold);

        for h in self.sync.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.sync.lbl_room_id_preview, self.fonts.mono);

        for h in self.history.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.history.edt_preview, self.fonts.mono);

        for h in self.updates.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.updates.lbl_current_version, self.fonts.bold);
        set_font(self.updates.lbl_sha256_status, self.fonts.mono);
    }

    fn populate_initial_data(&mut self) {
        // Sync tab fields from `config.json`.
        set_text(
            self.sync.edt_device_id,
            self.daemon_cfg.device_id.as_deref().unwrap_or(""),
        );
        set_text(
            self.sync.edt_room,
            self.daemon_cfg.room.as_deref().unwrap_or(""),
        );
        set_text(
            self.sync.edt_secret,
            self.daemon_cfg.secret.as_deref().unwrap_or(""),
        );
        set_text(
            self.sync.edt_relay_url,
            self.daemon_cfg.relay.as_deref().unwrap_or(""),
        );
        let (auth_mode, auth_val) = self.daemon_cfg.relay_auth_view();
        combo_set_cur_sel(self.sync.cmb_auth_mode, auth_mode.to_index());
        set_text(self.sync.edt_auth_secret, auth_val);
        let routing = self.daemon_cfg.routing.unwrap_or(RoutingMode::LanFirst);
        combo_set_cur_sel(self.sync.cmb_routing, routing.to_index());
        set_checked(
            self.sync.chk_lan_discovery,
            !self.daemon_cfg.no_lan_discovery.unwrap_or(false),
        );
        set_text(
            self.sync.edt_lan_port,
            &self.daemon_cfg.lan_port.unwrap_or(0).to_string(),
        );
        self.update_room_id_preview();

        // Updates tab fields from `app_settings.json`.
        set_text(self.updates.edt_github_repo, &self.app_settings.github_repo);
        set_text(
            self.updates.edt_manifest_url,
            self.app_settings
                .update_manifest_url
                .as_deref()
                .unwrap_or(""),
        );
        set_checked(
            self.updates.chk_auto_updates,
            self.app_settings.auto_check_updates,
        );
        set_checked(self.updates.chk_silent_update, true);

        // Overview status.
        self.refresh_overview();
    }

    fn select_tab(&mut self, tab: TabPage) {
        self.active_tab = tab;
        // SAFETY: Selecting tab index on valid `SysTabControl32`.
        unsafe {
            SendMessageW(
                self.tab_ctrl,
                TCM_SETCURSEL,
                Some(WPARAM(tab.index())),
                Some(LPARAM(0)),
            );
        }

        let show_ov = tab == TabPage::Overview;
        let show_sy = tab == TabPage::Sync;
        let show_hi = tab == TabPage::History;
        let show_up = tab == TabPage::Updates;

        for h in self.overview.all_hwnds() {
            show_control(h, show_ov);
        }
        for h in self.sync.all_hwnds() {
            show_control(h, show_sy);
        }
        for h in self.history.all_hwnds() {
            show_control(h, show_hi);
        }
        for h in self.updates.all_hwnds() {
            show_control(h, show_up);
        }

        if tab == TabPage::Overview {
            self.refresh_overview();
        } else if tab == TabPage::History {
            self.refresh_history();
        }

        // SAFETY: Trigger repaint after toggling visibility.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    fn layout(&self) {
        let mut client = RECT::default();
        // SAFETY: Reading client area of valid main window.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let cw = (client.right - client.left).max(400);
        let ch = (client.bottom - client.top).max(360);
        let s = |px: i32| scale_dpi(px, self.dpi);

        let pad = s(14);
        let status_h = s(22);

        move_ctrl(self.lbl_header_title, pad, s(10), cw - pad * 2, s(28));
        move_ctrl(self.lbl_header_subtitle, pad, s(38), cw - pad * 2, s(20));

        let tab_top = s(64);
        let tab_h = (ch - tab_top - status_h - s(16)).max(s(220));
        move_ctrl(self.tab_ctrl, pad, tab_top, cw - pad * 2, tab_h);
        move_ctrl(
            self.lbl_status_bar,
            pad,
            ch - status_h - s(6),
            cw - pad * 2,
            status_h,
        );

        // Compute inner tab client area.
        let mut page = RECT {
            left: pad,
            top: tab_top,
            right: cw - pad,
            bottom: tab_top + tab_h,
        };
        // SAFETY: Asking `SysTabControl32` to compute display rect from window rect.
        unsafe {
            SendMessageW(
                self.tab_ctrl,
                TCM_ADJUSTRECT,
                Some(WPARAM(0)),
                Some(LPARAM((&mut page as *mut RECT) as isize)),
            );
        }
        let px = page.left + s(12);
        let py = page.top + s(10);
        let pw = (page.right - page.left - s(24)).max(s(320));
        let ph = (page.bottom - page.top - s(20)).max(s(200));

        // ---- Layout Overview ----
        let grp1_h = s(205);
        move_ctrl(self.overview.grp_daemon, px, py, pw, grp1_h);
        let gx = px + s(14);
        let gw = pw - s(28);
        move_ctrl(self.overview.lbl_daemon_status, gx, py + s(26), gw, s(42));
        move_ctrl(
            self.overview.lbl_transport_status,
            gx,
            py + s(72),
            gw,
            s(40),
        );
        let btn_w = s(135);
        let btn_h = s(30);
        move_ctrl(
            self.overview.btn_start_daemon,
            gx,
            py + s(120),
            btn_w,
            btn_h,
        );
        move_ctrl(
            self.overview.btn_stop_daemon,
            gx + btn_w + s(10),
            py + s(120),
            btn_w,
            btn_h,
        );
        move_ctrl(
            self.overview.btn_refresh_overview,
            gx + (btn_w + s(10)) * 2,
            py + s(120),
            btn_w,
            btn_h,
        );
        move_ctrl(self.overview.chk_autostart, gx, py + s(162), gw, s(24));

        let grp2_y = py + grp1_h + s(14);
        let grp2_h = (ph - grp1_h - s(14)).max(s(170));
        move_ctrl(self.overview.grp_ime, px, grp2_y, pw, grp2_h);
        move_ctrl(self.overview.lbl_ime_status, gx, grp2_y + s(26), gw, s(44));
        move_ctrl(
            self.overview.lbl_zero_net_badge,
            gx,
            grp2_y + s(76),
            gw,
            s(36),
        );
        move_ctrl(
            self.overview.btn_register_ime,
            gx,
            grp2_y + s(122),
            btn_w,
            btn_h,
        );
        move_ctrl(
            self.overview.btn_unregister_ime,
            gx + btn_w + s(10),
            grp2_y + s(122),
            btn_w,
            btn_h,
        );

        // ---- Layout Sync Settings ----
        let lbl_w = s(180);
        let field_x = px + lbl_w + s(8);
        let field_w = (pw - lbl_w - s(8)).max(s(180));
        let row_h = s(26);
        let row_step = s(36);
        let mut y = py + s(4);

        move_ctrl(self.sync.lbl_device_id, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.edt_device_id, field_x, y, field_w, row_h);
        y += row_step;

        move_ctrl(self.sync.lbl_room, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.edt_room, field_x, y, field_w, row_h);
        y += row_step;

        let show_w = s(64);
        let gen_w = s(130);
        let sec_w = (field_w - show_w - gen_w - s(16)).max(s(120));
        move_ctrl(self.sync.lbl_secret, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.edt_secret, field_x, y, sec_w, row_h);
        move_ctrl(
            self.sync.chk_show_secret,
            field_x + sec_w + s(8),
            y + s(2),
            show_w,
            s(22),
        );
        move_ctrl(
            self.sync.btn_gen_secret,
            field_x + sec_w + show_w + s(16),
            y - s(1),
            gen_w,
            s(28),
        );
        y += s(32);

        move_ctrl(self.sync.lbl_room_id_preview, field_x, y, field_w, s(22));
        y += s(30);

        move_ctrl(self.sync.lbl_relay_url, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.edt_relay_url, field_x, y, field_w, row_h);
        y += row_step;

        move_ctrl(self.sync.lbl_auth_mode, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.cmb_auth_mode, field_x, y, field_w, s(160));
        y += row_step;

        move_ctrl(self.sync.lbl_auth_secret, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.edt_auth_secret, field_x, y, field_w, row_h);
        y += row_step;

        move_ctrl(self.sync.lbl_routing, px, y + s(4), lbl_w, s(20));
        move_ctrl(self.sync.cmb_routing, field_x, y, field_w, s(160));
        y += row_step;

        move_ctrl(
            self.sync.chk_lan_discovery,
            field_x,
            y + s(2),
            s(260),
            s(24),
        );
        move_ctrl(
            self.sync.lbl_lan_port,
            field_x + s(272),
            y + s(4),
            s(135),
            s(20),
        );
        move_ctrl(
            self.sync.edt_lan_port,
            field_x + s(412),
            y,
            (field_w - s(412)).max(s(70)),
            row_h,
        );
        y += s(42);

        move_ctrl(self.sync.btn_save_sync, field_x, y, s(160), s(32));

        // ---- Layout Clipboard History ----
        let refresh_w = s(95);
        move_ctrl(self.history.lbl_search, px, py + s(5), s(50), s(20));
        move_ctrl(
            self.history.edt_search,
            px + s(54),
            py,
            (pw - s(54) - refresh_w - s(10)).max(s(140)),
            row_h,
        );
        move_ctrl(
            self.history.btn_refresh_history,
            px + pw - refresh_w,
            py - s(1),
            refresh_w,
            s(28),
        );

        let lv_y = py + s(36);
        let bottom_bar_h = s(32);
        let preview_h = s(96);
        let lv_h = (ph - s(36) - preview_h - bottom_bar_h - s(24)).max(s(110));
        move_ctrl(self.history.lv_history, px, lv_y, pw, lv_h);

        let prev_y = lv_y + lv_h + s(10);
        move_ctrl(self.history.edt_preview, px, prev_y, pw, preview_h);

        let act_y = prev_y + preview_h + s(10);
        let hbtn_w = s(130);
        move_ctrl(
            self.history.btn_copy_selected,
            px,
            act_y,
            hbtn_w,
            bottom_bar_h,
        );
        move_ctrl(
            self.history.btn_delete_selected,
            px + hbtn_w + s(10),
            act_y,
            hbtn_w,
            bottom_bar_h,
        );
        move_ctrl(
            self.history.btn_clear_history,
            px + pw - hbtn_w,
            act_y,
            hbtn_w,
            bottom_bar_h,
        );

        // ---- Layout Updates ----
        let mut uy = py + s(4);
        move_ctrl(self.updates.lbl_current_version, px, uy, pw, s(22));
        uy += s(30);

        let ulbl_w = s(245);
        let ufld_x = px + ulbl_w + s(8);
        let ufld_w = (pw - ulbl_w - s(8)).max(s(160));
        move_ctrl(self.updates.lbl_github_repo, px, uy + s(4), ulbl_w, s(20));
        move_ctrl(self.updates.edt_github_repo, ufld_x, uy, ufld_w, row_h);
        uy += row_step;

        move_ctrl(self.updates.lbl_manifest_url, px, uy + s(4), ulbl_w, s(20));
        move_ctrl(self.updates.edt_manifest_url, ufld_x, uy, ufld_w, row_h);
        uy += row_step;

        move_ctrl(self.updates.chk_auto_updates, px, uy + s(3), s(230), s(24));
        move_ctrl(
            self.updates.btn_save_update_settings,
            px + s(240),
            uy,
            s(165),
            s(28),
        );
        uy += s(40);

        move_ctrl(self.updates.btn_check_updates, px, uy, s(155), s(30));
        move_ctrl(
            self.updates.btn_download_install,
            px + s(165),
            uy,
            s(200),
            s(30),
        );
        move_ctrl(
            self.updates.chk_silent_update,
            px + s(378),
            uy + s(4),
            (pw - s(378)).max(s(140)),
            s(24),
        );
        uy += s(40);

        move_ctrl(self.updates.lbl_update_status, px, uy, pw, s(22));
        uy += s(24);
        move_ctrl(self.updates.lbl_sha256_status, px, uy, pw, s(22));
        uy += s(28);

        let pb_h = s(20);
        let notes_h = (py + ph - uy - pb_h - s(12)).max(s(90));
        move_ctrl(self.updates.edt_release_notes, px, uy, pw, notes_h);
        move_ctrl(self.updates.pb_download, px, uy + notes_h + s(10), pw, pb_h);
    }

    fn set_status(&self, msg: &str) {
        set_text(self.lbl_status_bar, msg);
    }

    fn refresh_overview(&self) {
        let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 250);
        match pipe.get_status() {
            Ok(st) => {
                let transport = match st.state {
                    SyncConnectionState::Disconnected => "Disconnected (Local only)".to_string(),
                    SyncConnectionState::LanDirect { peer_count } => {
                        format!("LAN Direct ({peer_count} peer(s))")
                    }
                    SyncConnectionState::RelayConnected => "Relay Connected (E2EE)".to_string(),
                    SyncConnectionState::LanAndRelay { peer_count } => {
                        format!("LAN ({peer_count} peer(s)) + Relay Connected")
                    }
                };
                set_text(
                    self.overview.lbl_daemon_status,
                    &format!(
                        "Daemon: RUNNING   |   Device: {}\r\nRoom ID: {}",
                        st.device_id, st.room_id
                    ),
                );
                set_text(
                    self.overview.lbl_transport_status,
                    &format!(
                        "Transport: {transport}\r\nHistory Items: {}   |   Packets Out/In: {} / {}",
                        st.history_count, st.outbound_packets, st.inbound_packets
                    ),
                );
            }
            Err(_) => {
                set_text(
                    self.overview.lbl_daemon_status,
                    "Daemon: STOPPED (Named Pipe unreachable)",
                );
                set_text(
                    self.overview.lbl_transport_status,
                    "Transport: Offline — click 'Start Daemon' to enable E2EE clipboard sync.",
                );
            }
        }

        set_checked(self.overview.chk_autostart, is_autostart_enabled());

        let tsf = query_tsf_status();
        let dll_display = tsf
            .registered_dll_path
            .clone()
            .or_else(|| {
                tsf.sibling_dll_path
                    .as_ref()
                    .map(|p| p.display().to_string())
            })
            .unwrap_or_else(|| format!("{TSF_DLL_NAME} not found next to TactInput.exe"));
        set_text(
            self.overview.lbl_ime_status,
            &format!("TSF IME: {}\r\nDLL Path: {dll_display}", tsf.scope_label()),
        );
    }

    fn update_room_id_preview(&self) {
        let secret = get_text(self.sync.edt_secret);
        let room = get_text(self.sync.edt_room);
        let preview = match derive_room_id_preview(&secret, &room) {
            Some(id) => format!("Derived Room ID: {id}"),
            None => "Derived Room ID: (enter or generate an E2EE shared secret)".to_string(),
        };
        set_text(self.sync.lbl_room_id_preview, &preview);
    }

    fn save_sync_settings(&mut self) {
        let device_id = get_text(self.sync.edt_device_id);
        let room = get_text(self.sync.edt_room);
        let secret = get_text(self.sync.edt_secret);
        let relay = get_text(self.sync.edt_relay_url);
        let auth_mode = RelayAuthMode::from_index(combo_get_cur_sel(self.sync.cmb_auth_mode));
        let auth_secret = get_text(self.sync.edt_auth_secret);
        let routing = RoutingMode::from_index(combo_get_cur_sel(self.sync.cmb_routing));
        let lan_discovery = is_checked(self.sync.chk_lan_discovery);
        let lan_port_str = get_text(self.sync.edt_lan_port);
        let lan_port = match lan_port_str.trim().parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                self.set_status("Invalid LAN port number (expected 0-65535).");
                return;
            }
        };

        self.daemon_cfg.device_id = opt_non_empty(&device_id);
        self.daemon_cfg.room = opt_non_empty(&room);
        self.daemon_cfg.secret = opt_non_empty(&secret);
        self.daemon_cfg.relay = opt_non_empty(&relay);
        self.daemon_cfg.set_relay_auth(auth_mode, &auth_secret);
        self.daemon_cfg.routing = Some(routing);
        self.daemon_cfg.no_lan_discovery = Some(!lan_discovery);
        self.daemon_cfg.lan_port = Some(lan_port);

        if let Err(err) = self.daemon_cfg.save(&self.config.config_path) {
            self.set_status(&format!("Failed to save config.json: {err}"));
            return;
        }

        // If daemon is currently running, restart it gracefully so new settings take effect.
        let pipe = self.daemon_cfg.effective_pipe_name().to_string();
        if crate::system::is_daemon_running(&pipe) {
            let _ = stop_daemon(&pipe, DAEMON_SHUTDOWN_EVENT_NAME, Duration::from_secs(3));
            match start_daemon(&self.config.config_path) {
                Ok(pid) => self.set_status(&format!(
                    "Saved config.json and restarted daemon (PID {pid})."
                )),
                Err(err) => self.set_status(&format!(
                    "Saved config.json (daemon stopped; restart skipped: {err})."
                )),
            }
        } else {
            self.set_status(&format!(
                "Saved sync settings to {}.",
                self.config.config_path.display()
            ));
        }
        self.update_room_id_preview();
    }

    fn refresh_history(&mut self) {
        let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 500);
        match pipe.get_history(200, 0) {
            Ok((entries, total)) => {
                self.all_history = entries;
                self.apply_history_filter();
                self.set_status(&format!(
                    "Loaded {} of {} decrypted clipboard entries.",
                    self.all_history.len(),
                    total
                ));
            }
            Err(err) => {
                self.all_history.clear();
                self.apply_history_filter();
                self.set_status(&format!("Unable to fetch clipboard history: {err}"));
            }
        }
    }

    fn apply_history_filter(&mut self) {
        let query = get_text(self.history.edt_search)
            .trim()
            .to_ascii_lowercase();
        self.filtered_history = self
            .all_history
            .iter()
            .filter(|e| {
                query.is_empty()
                    || e.text.to_ascii_lowercase().contains(&query)
                    || e.source_device_id.to_ascii_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        // SAFETY: Clearing and repopulating ListView rows on owning UI thread.
        unsafe {
            SendMessageW(
                self.history.lv_history,
                LVM_DELETEALLITEMS,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }

        for (row, entry) in self.filtered_history.iter().enumerate() {
            let idx_text = format!("{}", row + 1);
            insert_listview_row(self.history.lv_history, row as i32, &idx_text);
            let source = if entry.is_local {
                format!("{} (local)", entry.source_device_id)
            } else {
                entry.source_device_id.clone()
            };
            set_listview_subitem(self.history.lv_history, row as i32, 1, &source);
            set_listview_subitem(
                self.history.lv_history,
                row as i32,
                2,
                &format_timestamp_ms(entry.created_at_ms),
            );
            let single_line: String = entry
                .text
                .replace(['\r', '\n', '\t'], " ")
                .chars()
                .take(120)
                .collect();
            set_listview_subitem(self.history.lv_history, row as i32, 3, &single_line);
        }
        set_text(self.history.edt_preview, "");
    }

    fn selected_history_entry(&self) -> Option<&ClipboardHistoryEntry> {
        // SAFETY: Querying currently selected row index from valid ListView.
        let idx = unsafe {
            SendMessageW(
                self.history.lv_history,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0
        };
        if idx >= 0 {
            self.filtered_history.get(idx as usize)
        } else {
            None
        }
    }

    fn save_update_settings(&mut self) {
        let repo = get_text(self.updates.edt_github_repo);
        let url = get_text(self.updates.edt_manifest_url);
        self.app_settings.github_repo = if repo.trim().is_empty() {
            crate::config::DEFAULT_GITHUB_REPO.to_string()
        } else {
            repo.trim().to_string()
        };
        self.app_settings.update_manifest_url = opt_non_empty(&url);
        self.app_settings.auto_check_updates = is_checked(self.updates.chk_auto_updates);

        match self.app_settings.save(&self.config.settings_path) {
            Ok(()) => self.set_status(&format!(
                "Saved update settings to {}.",
                self.config.settings_path.display()
            )),
            Err(err) => self.set_status(&format!("Failed saving update settings: {err}")),
        }
    }

    fn trigger_update_check(&mut self) {
        let repo = get_text(self.updates.edt_github_repo);
        let url = get_text(self.updates.edt_manifest_url);
        let source = UpdateSource::from_settings(opt_non_empty(&url).as_deref(), &repo);
        let current_ver = self.config.current_version.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let results = Arc::clone(&self.worker_results);

        set_enabled(self.updates.btn_check_updates, false);
        set_enabled(self.updates.btn_download_install, false);
        set_text(
            self.updates.lbl_update_status,
            "Update Status: Checking release channel via WinHTTP...",
        );
        self.set_status("Checking for updates...");

        thread::spawn(move || {
            let outcome = check_for_update(&current_ver, &source).map_err(|e| e.to_string());
            if let Ok(mut guard) = results.lock() {
                guard.check_result = Some(outcome);
            }
            // SAFETY: Posting completion notification to main UI window handle.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_UPDATE_CHECK_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_update_check_done(&mut self) {
        set_enabled(self.updates.btn_check_updates, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.check_result.take());

        match result {
            Some(Ok(UpdateCheckResult::UpToDate { current, latest })) => {
                self.available_manifest = None;
                set_enabled(self.updates.btn_download_install, false);
                set_text(
                    self.updates.lbl_update_status,
                    &format!("Update Status: Up to date (installed v{current}, latest v{latest})."),
                );
                set_text(
                    self.updates.lbl_sha256_status,
                    "SHA-256 Verification: No download required",
                );
                set_text(
                    self.updates.edt_release_notes,
                    "You are running the latest version.",
                );
                self.set_status("TactInput is up to date.");
            }
            Some(Ok(UpdateCheckResult::UpdateAvailable(manifest))) => {
                set_text(
                    self.updates.lbl_update_status,
                    &format!(
                        "Update Available: v{} ({}) — {} bytes",
                        manifest.version, manifest.installer_name, manifest.installer_size
                    ),
                );
                set_text(
                    self.updates.lbl_sha256_status,
                    &format!("Expected SHA-256: {}", manifest.installer_sha256),
                );
                let notes = if manifest.notes.trim().is_empty() {
                    format!("Release {} ({})", manifest.version, manifest.published_at)
                } else {
                    manifest.notes.replace('\n', "\r\n")
                };
                set_text(self.updates.edt_release_notes, &notes);
                self.available_manifest = Some(manifest);
                set_enabled(self.updates.btn_download_install, true);
                self.set_status("New TactInput update available.");
            }
            Some(Err(err)) => {
                self.available_manifest = None;
                set_enabled(self.updates.btn_download_install, false);
                set_text(
                    self.updates.lbl_update_status,
                    &format!("Update Check Failed: {err}"),
                );
                self.set_status(&format!("Update check failed: {err}"));
            }
            None => {}
        }
    }

    fn trigger_download_and_install(&mut self) {
        let Some(manifest) = self.available_manifest.clone() else {
            return;
        };
        let dest_dir = self.config.updates_dir.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let results = Arc::clone(&self.worker_results);

        set_enabled(self.updates.btn_check_updates, false);
        set_enabled(self.updates.btn_download_install, false);
        // SAFETY: Resetting progress bar position to 0.
        unsafe {
            SendMessageW(
                self.updates.pb_download,
                PBM_SETPOS,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        set_text(
            self.updates.lbl_sha256_status,
            "SHA-256 Verification: Downloading & hashing stream...",
        );
        self.set_status("Downloading update installer...");

        thread::spawn(move || {
            let outcome = download_and_verify(&manifest, &dest_dir, |progress| {
                if let Some(pct) = progress.percent() {
                    // SAFETY: Posting progress percentage to main window thread.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut c_void)),
                            WM_APP_DOWNLOAD_PROGRESS,
                            WPARAM(pct as usize),
                            LPARAM(0),
                        );
                    }
                }
            })
            .map_err(|e| e.to_string());

            if let Ok(mut guard) = results.lock() {
                guard.download_result = Some(outcome);
            }
            // SAFETY: Posting download completion event to main window thread.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_DOWNLOAD_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_download_done(&mut self) {
        set_enabled(self.updates.btn_check_updates, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.download_result.take());

        match result {
            Some(Ok(verified_exe)) => {
                // SAFETY: Progress bar to 100%.
                unsafe {
                    SendMessageW(
                        self.updates.pb_download,
                        PBM_SETPOS,
                        Some(WPARAM(100)),
                        Some(LPARAM(0)),
                    );
                }
                set_text(
                    self.updates.lbl_sha256_status,
                    "SHA-256 Verification: PASSED (Exact Match)",
                );
                let silent = is_checked(self.updates.chk_silent_update);
                let install_dir = current_install_dir();
                match launch_installer_update(&verified_exe, &install_dir, silent) {
                    Ok(pid) => {
                        self.set_status(&format!(
                            "Verified installer launched (PID {pid}); closing client for update..."
                        ));
                        // Close TactInput.exe cleanly so the installer can replace it cleanly.
                        // SAFETY: Posting WM_CLOSE to our own window.
                        unsafe {
                            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    Err(err) => {
                        set_enabled(self.updates.btn_download_install, true);
                        self.set_status(&format!("Installer verified, but launch failed: {err}"));
                    }
                }
            }
            Some(Err(err)) => {
                set_enabled(self.updates.btn_download_install, true);
                set_text(
                    self.updates.lbl_sha256_status,
                    &format!("SHA-256 Verification FAILED: {err}"),
                );
                self.set_status(&format!("Update download failed: {err}"));
            }
            None => {}
        }
    }

    fn handle_command(&mut self, control_id: usize, notify_code: u16) {
        match control_id {
            IDC_BTN_START_DAEMON => {
                if !self.config.config_path.exists() {
                    let _ = self.daemon_cfg.save(&self.config.config_path);
                }
                match start_daemon(&self.config.config_path) {
                    Ok(pid) => {
                        self.set_status(&format!("Started tactinput-daemon.exe (PID {pid})."));
                        thread::sleep(Duration::from_millis(180));
                        self.refresh_overview();
                    }
                    Err(err) => self.set_status(&format!("Failed to start daemon: {err}")),
                }
            }
            IDC_BTN_STOP_DAEMON => {
                let pipe = self.daemon_cfg.effective_pipe_name().to_string();
                match stop_daemon(&pipe, DAEMON_SHUTDOWN_EVENT_NAME, Duration::from_secs(3)) {
                    Ok(true) => self.set_status("Daemon stopped cleanly via shutdown event."),
                    Ok(false) => self.set_status("Daemon is not currently running."),
                    Err(err) => self.set_status(&format!("Failed to stop daemon: {err}")),
                }
                self.refresh_overview();
            }
            IDC_BTN_REFRESH_OVERVIEW => {
                self.refresh_overview();
                self.set_status("Status refreshed.");
            }
            IDC_CHK_AUTOSTART => {
                let enable = is_checked(self.overview.chk_autostart);
                let daemon_exe = find_sibling_binary(DAEMON_EXE_NAME)
                    .unwrap_or_else(|| current_install_dir().join(DAEMON_EXE_NAME));
                match set_autostart_enabled(enable, &daemon_exe, &self.config.config_path) {
                    Ok(()) => self.set_status(if enable {
                        "Enabled Windows sign-in auto-start for TactInput Daemon."
                    } else {
                        "Disabled Windows sign-in auto-start."
                    }),
                    Err(err) => {
                        set_checked(self.overview.chk_autostart, !enable);
                        self.set_status(&format!("Failed updating auto-start registry key: {err}"));
                    }
                }
            }
            IDC_BTN_REGISTER_IME => {
                if let Some(dll) = find_sibling_binary(TSF_DLL_NAME) {
                    match register_tsf_ime(&dll) {
                        Ok(msg) => self.set_status(&msg),
                        Err(err) => self.set_status(&format!("Register IME failed: {err}")),
                    }
                    self.refresh_overview();
                } else {
                    self.set_status(&format!(
                        "Cannot register IME: {TSF_DLL_NAME} not found next to TactInput.exe."
                    ));
                }
            }
            IDC_BTN_UNREGISTER_IME => {
                if let Some(dll) = find_sibling_binary(TSF_DLL_NAME) {
                    match unregister_tsf_ime(&dll) {
                        Ok(msg) => self.set_status(&msg),
                        Err(err) => self.set_status(&format!("Unregister IME failed: {err}")),
                    }
                    self.refresh_overview();
                } else {
                    self.set_status(&format!(
                        "Cannot unregister IME: {TSF_DLL_NAME} not found next to TactInput.exe."
                    ));
                }
            }
            IDC_CHK_SHOW_SECRET => {
                let show = is_checked(self.sync.chk_show_secret);
                let pw_char = if show { 0usize } else { '•' as usize };
                // SAFETY: Toggling password mask character on valid Edit control.
                unsafe {
                    SendMessageW(
                        self.sync.edt_secret,
                        EM_SETPASSWORDCHAR,
                        Some(WPARAM(pw_char)),
                        Some(LPARAM(0)),
                    );
                    let _ = InvalidateRect(Some(self.sync.edt_secret), None, true);
                }
            }
            IDC_BTN_GEN_SECRET => {
                let new_secret = generate_room_secret();
                set_text(self.sync.edt_secret, &new_secret);
                self.update_room_id_preview();
                self.set_status(
                    "Generated new 256-bit random E2EE shared secret (click Save & Apply).",
                );
            }
            IDC_EDT_SECRET | IDC_EDT_ROOM if notify_code == EN_CHANGE as u16 => {
                self.update_room_id_preview();
            }
            IDC_BTN_SAVE_SYNC => {
                self.save_sync_settings();
            }
            IDC_EDT_SEARCH if notify_code == EN_CHANGE as u16 => {
                self.apply_history_filter();
            }
            IDC_BTN_REFRESH_HISTORY => {
                self.refresh_history();
            }
            IDC_BTN_COPY_SELECTED => {
                if let Some(entry) = self.selected_history_entry().cloned() {
                    match copy_text_to_clipboard(&entry.text) {
                        Ok(()) => self.set_status("Copied selected entry to Windows clipboard."),
                        Err(err) => self.set_status(&format!("Clipboard write failed: {err}")),
                    }
                } else {
                    self.set_status("Select a clipboard history item first.");
                }
            }
            IDC_BTN_DELETE_SELECTED => {
                if let Some(entry) = self.selected_history_entry().cloned() {
                    let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 500);
                    match pipe.delete_entry(&entry.id) {
                        Ok(()) => {
                            self.set_status("Deleted selected clipboard history entry.");
                            self.refresh_history();
                        }
                        Err(err) => self.set_status(&format!("Delete failed: {err}")),
                    }
                } else {
                    self.set_status("Select a clipboard history item to delete.");
                }
            }
            IDC_BTN_CLEAR_HISTORY => {
                let msg_w = to_wide_null("Clear all encrypted clipboard history entries?");
                let cap_w = to_wide_null("TactInput — Clear History");
                // SAFETY: Standard modal confirmation dialog owned by main window.
                let choice = unsafe {
                    MessageBoxW(
                        Some(self.hwnd),
                        PCWSTR(msg_w.as_ptr()),
                        PCWSTR(cap_w.as_ptr()),
                        MB_YESNO | MB_ICONQUESTION,
                    )
                };
                if choice == IDYES {
                    let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 500);
                    match pipe.clear_history() {
                        Ok(()) => {
                            self.set_status("Cleared all encrypted clipboard history.");
                            self.refresh_history();
                        }
                        Err(err) => self.set_status(&format!("Clear history failed: {err}")),
                    }
                }
            }
            IDC_BTN_SAVE_UPDATE_SETTINGS => {
                self.save_update_settings();
            }
            IDC_BTN_CHECK_UPDATES => {
                self.trigger_update_check();
            }
            IDC_BTN_DOWNLOAD_INSTALL => {
                self.trigger_download_and_install();
            }
            _ => {}
        }
    }

    fn handle_notify(&mut self, lparam: LPARAM) {
        if lparam.0 == 0 {
            return;
        }
        // SAFETY: `lparam` points to an `NMHDR` provided by Windows `WM_NOTIFY`.
        let nmhdr = unsafe { &*(lparam.0 as *const NMHDR) };
        if nmhdr.idFrom == IDC_TAB_MAIN && nmhdr.code == TCN_SELCHANGE {
            // SAFETY: Querying selected tab index from `SysTabControl32`.
            let sel = unsafe {
                SendMessageW(
                    self.tab_ctrl,
                    TCM_GETCURSEL,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                )
                .0
            };
            if sel >= 0 {
                self.select_tab(TabPage::from_index(sel as usize));
            }
        } else if nmhdr.idFrom == IDC_LV_HISTORY && nmhdr.code == LVN_ITEMCHANGED {
            if let Some(entry) = self.selected_history_entry() {
                set_text(self.history.edt_preview, &entry.text.replace('\n', "\r\n"));
            }
        }
    }

    fn handle_dpi_changed(&mut self, new_dpi: u32, suggested_rect: *const RECT) {
        if new_dpi == 0 {
            return;
        }
        self.dpi = new_dpi;
        self.fonts = FontBundle::create(new_dpi);
        self.apply_fonts();
        if !suggested_rect.is_null() {
            // SAFETY: `suggested_rect` is provided by Windows `WM_DPICHANGED`.
            let rc = unsafe { *suggested_rect };
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.layout();
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds null before attachment or a live `Box<WindowState>` pointer.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState };

    match msg {
        WM_SIZE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.layout();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                state.handle_dpi_changed(new_dpi, lparam.0 as *const RECT);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                let control_id = wparam.0 & 0xFFFF;
                let notify_code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                state.handle_command(control_id, notify_code);
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.handle_notify(lparam);
            }
            LRESULT(0)
        }
        WM_APP_UPDATE_CHECK_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_update_check_done();
            }
            LRESULT(0)
        }
        WM_APP_DOWNLOAD_PROGRESS => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                let pct = wparam.0.min(100);
                // SAFETY: Updating progress bar position on UI thread.
                unsafe {
                    SendMessageW(
                        state.updates.pb_download,
                        PBM_SETPOS,
                        Some(WPARAM(pct)),
                        Some(LPARAM(0)),
                    );
                }
            }
            LRESULT(0)
        }
        WM_APP_DOWNLOAD_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_download_done();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: Destroying this window cleanly on close request.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let should_quit = unsafe { state_ptr.as_ref() }
                .map(|s| s.config.post_quit_on_destroy)
                .unwrap_or(false);
            if should_quit {
                // SAFETY: Posting WM_QUIT to exit interactive GUI message loop.
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !state_ptr.is_null() {
                // SAFETY: Final message for this HWND; zero user data and drop owned `WindowState`.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ============================================================================
// Win32 Helper Primitives
// ============================================================================

fn init_dpi_and_common_controls() {
    // SAFETY: Best-effort DPI awareness call (manifest already requests PerMonitorV2).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_TAB_CLASSES | ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
    };
    // SAFETY: Initializing standard Win32 Common Controls v6 classes.
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }
}

fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: Reading monitor DPI for valid window handle.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

fn scale_dpi(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

fn is_valid_hwnd(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() }
}

fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let face_w = to_wide_null(face);
    // SAFETY: Creating standard GDI logical font with null-terminated face name.
    unsafe {
        CreateFontW(
            -height.abs(),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face_w.as_ptr()),
        )
    }
}

fn create_control(
    parent: HWND,
    hinstance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    id: usize,
) -> Result<HWND, UiError> {
    let text_w = to_wide_null(text);
    // SAFETY: Creating child Win32 control parented to valid `parent`.
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            PCWSTR(text_w.as_ptr()),
            style,
            0,
            0,
            100,
            24,
            Some(parent),
            Some(HMENU(id as *mut c_void)),
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| UiError::Win32 {
        op: "CreateWindowExW(child)",
        message: e.to_string(),
    })
}

fn create_static(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("STATIC");
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        WS_CHILD,
        WINDOW_EX_STYLE(0),
        id,
    )
}

fn create_groupbox(parent: HWND, hinstance: HINSTANCE, text: &str) -> Result<HWND, UiError> {
    let cls = to_wide_null("BUTTON");
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        WS_CHILD | WINDOW_STYLE(BS_GROUPBOX as u32),
        WINDOW_EX_STYLE(0),
        0,
    )
}

fn create_button(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("BUTTON");
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
        WINDOW_EX_STYLE(0),
        id,
    )
}

fn create_checkbox(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("BUTTON");
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
        WINDOW_EX_STYLE(0),
        id,
    )
}

fn create_edit(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    password: bool,
    multiline_readonly: bool,
    id: usize,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("EDIT");
    let mut style = WS_CHILD | WS_BORDER | WS_TABSTOP;
    if multiline_readonly {
        style |= WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32);
    } else {
        style |= WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        if password {
            style |= WINDOW_STYLE(ES_PASSWORD as u32);
        }
    }
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        style,
        WS_EX_CLIENTEDGE,
        id,
    )
}

fn create_combobox(parent: HWND, hinstance: HINSTANCE, id: usize) -> Result<HWND, UiError> {
    let cls = to_wide_null("COMBOBOX");
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        "",
        WS_CHILD | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
        WINDOW_EX_STYLE(0),
        id,
    )
}

fn insert_tab_item(tab_ctrl: HWND, idx: usize, title: &str) {
    let mut text_w = to_wide_null(title);
    let item = TCITEMW {
        mask: TCIF_TEXT,
        pszText: PWSTR(text_w.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: Inserting UTF-16 tab item into valid `SysTabControl32`.
    unsafe {
        SendMessageW(
            tab_ctrl,
            TCM_INSERTITEMW,
            Some(WPARAM(idx)),
            Some(LPARAM((&item as *const TCITEMW) as isize)),
        );
    }
}

fn insert_listview_column(lv: HWND, col: i32, title: &str, width: i32) {
    let mut text_w = to_wide_null(title);
    let lvc = LVCOLUMNW {
        mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT,
        fmt: LVCFMT_LEFT,
        cx: width,
        pszText: PWSTR(text_w.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: Inserting column into valid `SysListView32`.
    unsafe {
        SendMessageW(
            lv,
            LVM_INSERTCOLUMNW,
            Some(WPARAM(col as usize)),
            Some(LPARAM((&lvc as *const LVCOLUMNW) as isize)),
        );
    }
}

fn insert_listview_row(lv: HWND, row: i32, text: &str) {
    let mut text_w = to_wide_null(text);
    let item = LVITEMW {
        mask: LVIF_TEXT,
        iItem: row,
        iSubItem: 0,
        pszText: PWSTR(text_w.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: Inserting row item into valid `SysListView32`.
    unsafe {
        SendMessageW(
            lv,
            LVM_INSERTITEMW,
            Some(WPARAM(0)),
            Some(LPARAM((&item as *const LVITEMW) as isize)),
        );
    }
}

fn set_listview_subitem(lv: HWND, row: i32, col: i32, text: &str) {
    let mut text_w = to_wide_null(text);
    let item = LVITEMW {
        mask: LVIF_TEXT,
        iItem: row,
        iSubItem: col,
        pszText: PWSTR(text_w.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: Setting subitem text on valid `SysListView32`.
    unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMTEXTW,
            Some(WPARAM(row as usize)),
            Some(LPARAM((&item as *const LVITEMW) as isize)),
        );
    }
}

fn combo_add_string(cmb: HWND, text: &str) {
    let text_w = to_wide_null(text);
    // SAFETY: Adding string item to valid `COMBOBOX`.
    unsafe {
        SendMessageW(
            cmb,
            CB_ADDSTRING,
            Some(WPARAM(0)),
            Some(LPARAM(text_w.as_ptr() as isize)),
        );
    }
}

fn combo_set_cur_sel(cmb: HWND, idx: usize) {
    // SAFETY: Selecting item index in valid `COMBOBOX`.
    unsafe {
        SendMessageW(cmb, CB_SETCURSEL, Some(WPARAM(idx)), Some(LPARAM(0)));
    }
}

fn combo_get_cur_sel(cmb: HWND) -> usize {
    // SAFETY: Reading selected index from valid `COMBOBOX`.
    let sel = unsafe { SendMessageW(cmb, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    if sel < 0 {
        0
    } else {
        sel as usize
    }
}

fn set_font(hwnd: HWND, font: HFONT) {
    // SAFETY: Assigning valid `HFONT` to valid control window.
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

fn move_ctrl(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    // SAFETY: Repositioning valid child control.
    unsafe {
        let _ = MoveWindow(hwnd, x, y, w.max(1), h.max(1), true);
    }
}

fn show_control(hwnd: HWND, visible: bool) {
    // SAFETY: Showing/hiding valid child control.
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

fn set_enabled(hwnd: HWND, enabled: bool) {
    // SAFETY: Enabling/disabling valid child control.
    unsafe {
        let _ = EnableWindow(hwnd, enabled);
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let wide = to_wide_null(text);
    // SAFETY: Setting UTF-16 text on valid control window.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

fn get_text(hwnd: HWND) -> String {
    // SAFETY: Reading UTF-16 text from valid control window.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..copied.min(buf.len())])
}

fn set_checked(hwnd: HWND, checked: bool) {
    let state = if checked {
        BST_CHECKED_VAL
    } else {
        BST_UNCHECKED_VAL
    };
    // SAFETY: Setting checkbox check state on valid `BUTTON` control.
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }
}

fn is_checked(hwnd: HWND) -> bool {
    // SAFETY: Reading checkbox check state from valid `BUTTON` control.
    let res = unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    res as usize == BST_CHECKED_VAL
}

fn opt_non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn format_timestamp_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let rem_day = secs % 86_400;
    let h = rem_day / 3600;
    let m = (rem_day % 3600) / 60;
    let s = rem_day % 60;
    format!("{h:02}:{m:02}:{s:02} UTC")
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
