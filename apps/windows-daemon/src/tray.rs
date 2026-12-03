//! Native Win32 system tray icon (`Shell_NotifyIconW`) and context menu.
//!
//! Runs a hidden top-level Win32 window on a dedicated UI thread so the daemon
//! remains responsive without blocking Tokio workers. Automatically recovers the
//! tray icon if `explorer.exe` restarts (`TaskbarCreated`).
//!
//! Left double-clicking the tray icon or selecting **"打开主界面 (Open TactInput)"**
//! launches the sibling `TactInput.exe` desktop client if installed alongside
//! `tactinput-daemon.exe`.

use crate::clipboard::{copy_str_to_wide_buf, to_wide_null};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use tact_core::ipc::{SyncConnectionState, SyncStatus};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, LoadIconW,
    LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, UnregisterClassW,
    CREATESTRUCTW, GWLP_USERDATA, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_NCCREATE, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_UPDATE_STATE: u32 = WM_APP + 2;
const TRAY_ICON_ID: u32 = 1;

const MENU_ID_OPEN_MAIN: usize = 1000;
const MENU_ID_STATUS: usize = 1001;
const MENU_ID_TOGGLE_PAUSE: usize = 1002;
const MENU_ID_CLEAR_HISTORY: usize = 1003;
const MENU_ID_CHECK_UPDATES: usize = 1004;
const MENU_ID_EXIT: usize = 1005;

/// Expected sibling desktop client executable name installed beside `tactinput-daemon.exe`.
pub const SIBLING_APP_EXE_NAME: &str = "TactInput.exe";

/// Menu label for opening the standalone desktop client.
pub const MENU_LABEL_OPEN_MAIN: &str = "打开主界面 (Open TactInput)";
/// Menu label for launching the software updater tab.
pub const MENU_LABEL_CHECK_UPDATES: &str = "检查更新 (Check for Updates)";

static NEXT_TRAY_CLASS_ID: AtomicU64 = AtomicU64::new(1);

/// Errors returned when creating the Win32 system tray icon.
#[derive(Debug, Error)]
pub enum TrayError {
    #[error("Win32 tray initialization failed: {0}")]
    Win32(String),
    #[error("tray UI thread exited before initialization completed")]
    ThreadExited,
}

/// Actions triggered by user interaction with the system tray icon or context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenMainWindow,
    TogglePause,
    ClearLocalHistory,
    CheckForUpdates,
    Exit,
}

/// Compute the expected path of sibling `TactInput.exe` relative to `current_exe`.
pub fn resolve_sibling_app_path(current_exe: &Path) -> PathBuf {
    match current_exe.parent() {
        Some(dir) => dir.join(SIBLING_APP_EXE_NAME),
        None => PathBuf::from(SIBLING_APP_EXE_NAME),
    }
}

/// Locate sibling `TactInput.exe` next to the running `tactinput-daemon.exe`, if present.
pub fn find_sibling_app_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = resolve_sibling_app_path(&exe);
    candidate.is_file().then_some(candidate)
}

/// Spawn sibling `TactInput.exe` with `args` if installed beside `tactinput-daemon.exe`.
///
/// Returns `Ok(true)` if spawned, `Ok(false)` if `TactInput.exe` is not present alongside
/// the daemon executable.
pub fn launch_sibling_app(args: &[&str]) -> Result<bool, std::io::Error> {
    launch_sibling_app_internal(args, false)
}

/// Spawn sibling `TactInput.exe` silently with `CREATE_NO_WINDOW` (for background sync jobs).
pub fn launch_sibling_app_hidden(args: &[&str]) -> Result<bool, std::io::Error> {
    launch_sibling_app_internal(args, true)
}

fn launch_sibling_app_internal(args: &[&str], hidden: bool) -> Result<bool, std::io::Error> {
    let Some(app_exe) = find_sibling_app_exe() else {
        warn!(
            exe = SIBLING_APP_EXE_NAME,
            "Sibling desktop client executable not found next to tactinput-daemon.exe"
        );
        return Ok(false);
    };

    info!(path = %app_exe.display(), ?args, hidden, "Launching sibling TactInput desktop client");
    let mut cmd = Command::new(&app_exe);
    cmd.args(args);
    if hidden {
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
    cmd.spawn()?;
    Ok(true)
}

/// Snapshot rendered in the tray tooltip and context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayDisplayState {
    pub paused: bool,
    pub status_label: String,
    pub tooltip: String,
}

impl TrayDisplayState {
    /// Format tooltip and menu status text from a [`SyncStatus`] and pause flag.
    pub fn from_sync_status(status: &SyncStatus, paused: bool) -> Self {
        let mode_label = if paused {
            "Paused".to_string()
        } else {
            match status.state {
                SyncConnectionState::Disconnected => "Offline".to_string(),
                SyncConnectionState::LanDirect { peer_count } => {
                    format!("LAN Direct ({peer_count} peer(s))")
                }
                SyncConnectionState::RelayConnected => "Relay Connected".to_string(),
                SyncConnectionState::LanAndRelay { peer_count } => {
                    format!("LAN ({peer_count}) + Relay")
                }
            }
        };

        let status_label = format!(
            "Sync Status: {} ({} items)",
            mode_label, status.history_count
        );
        let tooltip = format!(
            "TactInput Sync — {} | {} items",
            mode_label, status.history_count
        );
        Self {
            paused,
            status_label,
            tooltip,
        }
    }
}

/// Handle to the running native Win32 system tray icon and menu loop.
pub struct TrayController {
    hwnd_raw: isize,
    shared_state: Arc<Mutex<TrayDisplayState>>,
    thread: Option<JoinHandle<()>>,
}

impl TrayController {
    /// Start the native Win32 system tray icon on a dedicated UI thread.
    pub fn start(
        initial_state: TrayDisplayState,
        cmd_tx: mpsc::UnboundedSender<TrayCommand>,
    ) -> Result<Self, TrayError> {
        let shared_state = Arc::new(Mutex::new(initial_state));
        let thread_state = Arc::clone(&shared_state);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<isize, TrayError>>(1);
        let class_id = NEXT_TRAY_CLASS_ID.fetch_add(1, Ordering::Relaxed);

        let thread = thread::Builder::new()
            .name(format!("tactinput-tray-{class_id}"))
            .spawn(move || {
                run_tray_loop(class_id, thread_state, cmd_tx, ready_tx);
            })
            .map_err(|e| TrayError::Win32(format!("spawn tray thread failed: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(hwnd_raw)) => Ok(Self {
                hwnd_raw,
                shared_state,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err(TrayError::ThreadExited)
            }
        }
    }

    /// Update the live tray tooltip and context menu status snapshot.
    pub fn update_state(&self, next: TrayDisplayState) {
        if let Ok(mut guard) = self.shared_state.lock() {
            *guard = next;
        }
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            // SAFETY: Posting custom WM_APP message to our tray HWND is thread-safe.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_UPDATE_STATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Remove the tray icon, close the hidden window, and join the UI thread.
    pub fn shutdown(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            // SAFETY: Posting WM_CLOSE to our tray HWND is thread-safe.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            self.hwnd_raw = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct TrayWndState {
    shared_state: Arc<Mutex<TrayDisplayState>>,
    cmd_tx: mpsc::UnboundedSender<TrayCommand>,
    icon: HICON,
    taskbar_created_msg: u32,
}

fn run_tray_loop(
    class_id: u64,
    shared_state: Arc<Mutex<TrayDisplayState>>,
    cmd_tx: mpsc::UnboundedSender<TrayCommand>,
    ready_tx: std_mpsc::SyncSender<Result<isize, TrayError>>,
) {
    let class_name = to_wide_null(&format!("TactInputTrayWindow_{class_id}"));
    let window_name = to_wide_null("TactInput Sync Daemon");
    let taskbar_msg_name = to_wide_null("TaskbarCreated");

    // SAFETY: Standard Win32 window and Shell_NotifyIconW lifecycle confined to this thread.
    unsafe {
        let hmodule = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready_tx.send(Err(TrayError::Win32(format!(
                    "GetModuleHandleW failed: {e}"
                ))));
                return;
            }
        };
        let hinstance = HINSTANCE(hmodule.0);

        let icon = match load_embedded_tray_icon(hinstance) {
            Ok(ic) => ic,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            hIcon: icon,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            let _ = ready_tx.send(Err(TrayError::Win32("RegisterClassW returned 0".into())));
            return;
        }

        let taskbar_created_msg = RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr()));
        let state = Box::new(TrayWndState {
            shared_state,
            cmd_tx,
            icon,
            taskbar_created_msg,
        });
        let state_ptr = Box::into_raw(state);

        // Note: Hidden top-level window (NOT HWND_MESSAGE) so Explorer's
        // `TaskbarCreated` broadcast is delivered properly.
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_name.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            Some(state_ptr.cast::<c_void>()),
        ) {
            Ok(h) => h,
            Err(e) => {
                drop(Box::from_raw(state_ptr));
                let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                let _ = ready_tx.send(Err(TrayError::Win32(format!(
                    "CreateWindowExW failed: {e}"
                ))));
                return;
            }
        };

        let state_ref = &*state_ptr;
        let initial_tip = state_ref
            .shared_state
            .lock()
            .map(|g| g.tooltip.clone())
            .unwrap_or_else(|_| "TactInput Sync".to_string());

        let nid = build_notify_icon_data(hwnd, icon, &initial_tip);
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            warn!("Shell_NotifyIconW(NIM_ADD) returned false (may be running without interactive desktop)");
        }

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
    }
}

unsafe fn load_embedded_tray_icon(hinstance: HINSTANCE) -> Result<HICON, TrayError> {
    let cx = GetSystemMetrics(SM_CXSMICON).max(16);
    let cy = GetSystemMetrics(SM_CYSMICON).max(16);
    if let Ok(handle) = LoadImageW(
        Some(hinstance),
        PCWSTR(std::ptr::without_provenance(1)),
        IMAGE_ICON,
        cx,
        cy,
        LR_DEFAULTCOLOR | LR_SHARED,
    ) {
        if !handle.is_invalid() {
            return Ok(HICON(handle.0));
        }
    }
    LoadIconW(None, IDI_APPLICATION).map_err(|e| TrayError::Win32(format!("LoadIconW failed: {e}")))
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TRAY_CALLBACK => {
            let mouse_event = (lparam.0 & 0xFFFF) as u32;
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWndState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                if mouse_event == WM_LBUTTONDBLCLK {
                    let _ = state.cmd_tx.send(TrayCommand::OpenMainWindow);
                } else if mouse_event == WM_RBUTTONUP || mouse_event == WM_CONTEXTMENU {
                    show_tray_context_menu(hwnd, state);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_UPDATE_STATE => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWndState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                if let Ok(guard) = state.shared_state.lock() {
                    let nid = build_notify_icon_data(hwnd, state.icon, &guard.tooltip);
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let menu_id = wparam.0 & 0xFFFF;
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWndState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                match menu_id {
                    MENU_ID_OPEN_MAIN => {
                        let _ = state.cmd_tx.send(TrayCommand::OpenMainWindow);
                    }
                    MENU_ID_TOGGLE_PAUSE => {
                        let _ = state.cmd_tx.send(TrayCommand::TogglePause);
                    }
                    MENU_ID_CLEAR_HISTORY => {
                        let _ = state.cmd_tx.send(TrayCommand::ClearLocalHistory);
                    }
                    MENU_ID_CHECK_UPDATES => {
                        let _ = state.cmd_tx.send(TrayCommand::CheckForUpdates);
                    }
                    MENU_ID_EXIT => {
                        let _ = state.cmd_tx.send(TrayCommand::Exit);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_ICON_ID,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let state_ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut TrayWndState;
            if !state_ptr.is_null() {
                drop(Box::from_raw(state_ptr));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        other => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWndState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                if state.taskbar_created_msg != 0 && other == state.taskbar_created_msg {
                    debug!("Explorer TaskbarCreated received; restoring TactInput tray icon");
                    if let Ok(guard) = state.shared_state.lock() {
                        let nid = build_notify_icon_data(hwnd, state.icon, &guard.tooltip);
                        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
                    }
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

unsafe fn show_tray_context_menu(hwnd: HWND, state: &TrayWndState) {
    let Ok(hmenu) = CreatePopupMenu() else {
        return;
    };

    let (status_text, pause_text) = match state.shared_state.lock() {
        Ok(guard) => {
            let pause_label = if guard.paused {
                "Resume Sync"
            } else {
                "Pause Sync"
            };
            (guard.status_label.clone(), pause_label)
        }
        Err(_) => ("Sync Status: Unknown".to_string(), "Pause Sync"),
    };

    let open_wide = to_wide_null(MENU_LABEL_OPEN_MAIN);
    let status_wide = to_wide_null(&status_text);
    let pause_wide = to_wide_null(pause_text);
    let clear_wide = to_wide_null("Clear Local History");
    let update_wide = to_wide_null(MENU_LABEL_CHECK_UPDATES);
    let exit_wide = to_wide_null("Exit");

    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        MENU_ID_OPEN_MAIN,
        PCWSTR(open_wide.as_ptr()),
    );
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        hmenu,
        MF_STRING | MF_GRAYED,
        MENU_ID_STATUS,
        PCWSTR(status_wide.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        MENU_ID_TOGGLE_PAUSE,
        PCWSTR(pause_wide.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        MENU_ID_CLEAR_HISTORY,
        PCWSTR(clear_wide.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        MENU_ID_CHECK_UPDATES,
        PCWSTR(update_wide.as_ptr()),
    );
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(hmenu, MF_STRING, MENU_ID_EXIT, PCWSTR(exit_wide.as_ptr()));

    let mut pt = POINT::default();
    if GetCursorPos(&mut pt).is_ok() {
        // KB135788: Bring hidden tray owner to foreground before TrackPopupMenu so
        // clicking outside cleanly dismisses the menu.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }

    let _ = DestroyMenu(hmenu);
}

fn build_notify_icon_data(hwnd: HWND, icon: HICON, tooltip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    copy_str_to_wide_buf(tooltip, &mut nid.szTip);
    nid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_display_state_formats_connected_and_paused_labels() {
        let status = SyncStatus {
            device_id: "win-1".to_string(),
            room_id: "room-abc".to_string(),
            state: SyncConnectionState::LanAndRelay { peer_count: 2 },
            connected_peers: 3,
            history_count: 14,
            last_sync_at_ms: Some(1_700_000_000_000),
            outbound_packets: 5,
            inbound_packets: 9,
        };

        let active = TrayDisplayState::from_sync_status(&status, false);
        assert!(!active.paused);
        assert!(active.status_label.contains("LAN (2) + Relay"));
        assert!(active.status_label.contains("14 items"));
        assert!(active.tooltip.contains("TactInput Sync"));

        let paused = TrayDisplayState::from_sync_status(&status, true);
        assert!(paused.paused);
        assert!(paused.status_label.contains("Paused"));
    }

    #[test]
    fn resolves_sibling_desktop_app_executable_path() {
        let daemon_exe = Path::new(r"C:\Users\demo\AppData\Local\TactInput\tactinput-daemon.exe");
        let app_exe = resolve_sibling_app_path(daemon_exe);
        assert_eq!(
            app_exe,
            PathBuf::from(r"C:\Users\demo\AppData\Local\TactInput\TactInput.exe")
        );
    }
}
