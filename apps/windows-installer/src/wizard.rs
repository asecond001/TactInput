//! Native high-DPI Win32 Setup Wizard and Uninstall Confirmation GUI (localized in Chinese).
//!
//! Uses pure Win32 + Common Controls v6 + GDI + optional Win11 DWM light caption
//! (`PerMonitorV2` DPI aware, `Microsoft YaHei UI`, `#F8FAFC` light canvas with crisp white cards)
//! with zero Electron/WebView2/Flutter runtime overhead. All install/update/uninstall work runs
//! on a background worker thread posting progress and completion updates to the Win32 message loop.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use windows::core::{HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CANCELLED, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor, UpdateWindow,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_BOLD, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::SS_LEFT;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, DRAWITEMSTRUCT, EM_REPLACESEL, EM_SETSEL, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, ODS_DISABLED, ODS_SELECTED, PBM_SETPOS,
    PBM_SETRANGE32, PROGRESS_CLASSW,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx, GetClientRect,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    KillTimer, LoadCursorW, LoadIconW, LoadImageW, MessageBoxW, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, UnregisterClassW, BM_GETCHECK, BM_SETCHECK,
    BS_AUTOCHECKBOX, BS_OWNERDRAW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, DI_NORMAL, EN_CHANGE,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, HICON, HMENU,
    IDC_ARROW, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, MB_ICONERROR,
    MB_ICONINFORMATION, MB_OK, MSG, SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYICON, SM_CYSCREEN,
    SM_CYSMICON, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED,
    WM_DRAWITEM, WM_NCCREATE, WM_PAINT, WM_SETFONT, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::engine::{
    self, read_installed_version, to_wide_null, InstallOptions, TsfRegistrationOutcome,
    UninstallOptions, UpdateOptions, DAEMON_SHUTDOWN_EVENT,
};
use crate::payload::read_embedded_payload;

const WM_APP_PROGRESS: u32 = WM_APP + 10;
const WM_APP_DONE: u32 = WM_APP + 11;
const WM_APP_AUTO_START: u32 = WM_APP + 12;
const TIMER_AUTO_CLOSE: usize = 1;

const ID_EDIT_DIR: usize = 101;
const ID_BTN_BROWSE: usize = 102;
const ID_CHK_DESKTOP: usize = 103;
const ID_CHK_STARTMENU: usize = 104;
const ID_CHK_AUTOSTART: usize = 105;
const ID_CHK_TSF: usize = 106;
const ID_CHK_LAUNCH: usize = 107;
const ID_BTN_ACTION: usize = 108;
const ID_BTN_CLOSE: usize = 109;
const ID_CHK_PURGE_DATA: usize = 110;

const BST_CHECKED_VAL: usize = 1;
const BST_UNCHECKED_VAL: usize = 0;

// Interact® Warm Olive & Chartreuse consumer palette (Win32 COLORREF is 0x00BBGGRR).
const COLOR_CANVAS: COLORREF = COLORREF(0x00ED_F3F4); // #F4F3ED
const COLOR_CARD: COLORREF = COLORREF(0x00F7_FBFC); // #FCFBF7
const COLOR_BORDER: COLORREF = COLORREF(0x00CF_DCD9); // #D9DCCF
const COLOR_TEXT_PRIMARY: COLORREF = COLORREF(0x001F_2724); // #24271F
const COLOR_TEXT_MUTED: COLORREF = COLORREF(0x005D_6865); // #65685D
const COLOR_TEXT_ACCENT: COLORREF = COLORREF(0x001F_2724); // #24271F (primary CTA)
const COLOR_SAGE_ACCENT: COLORREF = COLORREF(0x0039_714F); // #4F7139 (sage indicator/accent)
const COLOR_PRIMARY_DOWN: COLORREF = COLORREF(0x0014_1A18); // #181A14
const COLOR_PRIMARY_DISABLED: COLORREF = COLORREF(0x009E_ABA7); // #A7AB9E
const COLOR_PRIMARY_FG: COLORREF = COLORREF(0x00E6_F1EF); // #EFF1E6
const COLOR_SEC_BORDER: COLORREF = COLORREF(0x00CF_DCD9); // #D9DCCF
const COLOR_SEC_DOWN: COLORREF = COLORREF(0x00DC_E6E5); // #E5E6DC

const WIZARD_SUBTITLE: &str = "纯离线拼音输入 · 端到端加密剪贴板同步";

static NEXT_WIZARD_CLASS_ID: AtomicU64 = AtomicU64::new(1);

/// Mode requested for the setup wizard window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupWizardMode {
    AutoDetect,
    ForceInstall,
    ForceUpdate,
}

/// Configuration for the Setup / Update Wizard GUI.
#[derive(Debug, Clone)]
pub struct SetupWizardConfig {
    pub installer_exe: PathBuf,
    pub initial_dir: PathBuf,
    pub mode: SetupWizardMode,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcuts: bool,
    pub enable_autostart: bool,
    pub register_tsf: bool,
    pub allow_uac_elevation: bool,
    pub launch_after: bool,
    pub register_arp: bool,
    pub shutdown_event_name: String,
    pub auto_start: bool,
}

/// Configuration for the Uninstall Confirmation GUI.
#[derive(Debug, Clone)]
pub struct UninstallWizardConfig {
    pub install_dir: PathBuf,
    pub purge_data: bool,
    pub unregister_tsf: bool,
    pub allow_uac_elevation: bool,
    pub remove_arp: bool,
    pub remove_shortcuts: bool,
    pub remove_autostart: bool,
    pub shutdown_event_name: String,
}

/// Format the consumer-friendly Chinese completion message shown after install or update.
pub fn format_install_completion_message(
    is_update: bool,
    tsf_status: TsfRegistrationOutcome,
) -> String {
    format_install_completion_message_with_rotation(is_update, tsf_status, false)
}

/// Format completion message including an explicit restart notice when `tactinput_tsf.dll` was
/// rotated while held open by already-running applications.
pub fn format_install_completion_message_with_rotation(
    is_update: bool,
    tsf_status: TsfRegistrationOutcome,
    rotated_tsf_dll: bool,
) -> String {
    let mut base = match tsf_status {
        TsfRegistrationOutcome::Succeeded => {
            if is_update {
                "更新完成！TactInput 拼音输入法已添加到系统输入法，按 Win + 空格 即可切换使用。"
                    .to_string()
            } else {
                "安装完成！TactInput 拼音输入法已添加到系统输入法，按 Win + 空格 即可切换使用。"
                    .to_string()
            }
        }
        TsfRegistrationOutcome::NeedsElevation(_) | TsfRegistrationOutcome::UserCancelled => {
            "程序已安装完成，但尚未完成输入法系统注册。打开 TactInput 后点击「一键添加到系统输入法」即可启用。"
                .to_string()
        }
        TsfRegistrationOutcome::Skipped => {
            "程序已安装完成，已跳过输入法系统注册。打开 TactInput 后点击「一键添加到系统输入法」即可随时启用。"
                .to_string()
        }
        TsfRegistrationOutcome::MissingDll | TsfRegistrationOutcome::Failed(_) => {
            "程序已安装完成，但尚未完成输入法系统注册。打开 TactInput 后点击「一键添加到系统输入法」即可启用。"
                .to_string()
        }
    };
    if rotated_tsf_dll {
        base.push_str(
            "（提示：检测到部分运行中的软件仍在占用旧版输入法，请重启这些软件或注销重登录后生效新版引擎与词库。）",
        );
    }
    base
}

/// Hide the transient console window ONLY when this process owns its console exclusively
/// (e.g. double-clicked from Windows Explorer), leaving PowerShell/cmd terminals untouched.
pub fn hide_transient_console_if_owned() {
    // SAFETY: Standard Win32 console inspection and hiding owned transient console window.
    unsafe {
        let mut pids = [0u32; 4];
        let count = GetConsoleProcessList(&mut pids);
        if count == 1 {
            let console_hwnd = GetConsoleWindow();
            if !console_hwnd.0.is_null() {
                let _ = ShowWindow(console_hwnd, SW_HIDE);
            }
        }
    }
}

/// Display a native Win32 informational or error message box.
pub fn show_message_box(title: &str, message: &str, is_error: bool) {
    init_gui_runtime();
    let title_w = to_wide_null(title);
    let msg_w = to_wide_null(message);
    let flags = if is_error {
        MB_OK | MB_ICONERROR
    } else {
        MB_OK | MB_ICONINFORMATION
    };
    // SAFETY: Null-terminated UTF-16 strings passed to `MessageBoxW`.
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            flags,
        );
    }
}

/// Launch the interactive high-DPI Win32 Setup / Update Wizard.
/// Returns `Ok(0)` on successful completion or user cancel, `Ok(1)` if an operation failed.
pub fn run_setup_wizard(config: SetupWizardConfig) -> Result<i32, String> {
    init_gui_runtime();
    let archive = read_embedded_payload(&config.installer_exe)
        .map_err(|e| format!("无法读取安装包内置文件：{e}"))?;
    let payload_version = archive.manifest.version;
    run_wizard_window(WizardKind::Setup {
        config,
        payload_version,
    })
}

/// Launch the interactive high-DPI Win32 Uninstall Confirmation dialog.
pub fn run_uninstall_wizard(config: UninstallWizardConfig) -> Result<i32, String> {
    init_gui_runtime();
    let detected_version = read_installed_version(&config.install_dir).map(|v| v.version);
    run_wizard_window(WizardKind::Uninstall {
        config,
        detected_version,
    })
}

/// Headless smoke test helper: creates a hidden Setup Wizard window, verifies all 15 controls are
/// created with non-null handles, and destroys it cleanly without triggering UAC.
pub fn smoke_test_wizard_window(install_dir: PathBuf) -> Result<usize, String> {
    init_gui_runtime();
    let config = SetupWizardConfig {
        installer_exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("setup.exe")),
        initial_dir: install_dir,
        mode: SetupWizardMode::AutoDetect,
        create_desktop_shortcut: true,
        create_start_menu_shortcuts: true,
        enable_autostart: true,
        register_tsf: true,
        allow_uac_elevation: false,
        launch_after: false,
        register_arp: false,
        shutdown_event_name: DAEMON_SHUTDOWN_EVENT.to_string(),
        auto_start: false,
    };
    create_and_verify_hidden_window(WizardKind::Setup {
        config,
        payload_version: "0.1.0".to_string(),
    })
}

/// Headless smoke test helper for the Uninstall Confirmation dialog.
pub fn smoke_test_uninstall_window(install_dir: PathBuf) -> Result<usize, String> {
    init_gui_runtime();
    let config = UninstallWizardConfig {
        install_dir,
        purge_data: false,
        unregister_tsf: false,
        allow_uac_elevation: false,
        remove_arp: false,
        remove_shortcuts: false,
        remove_autostart: false,
        shutdown_event_name: DAEMON_SHUTDOWN_EVENT.to_string(),
    };
    create_and_verify_hidden_window(WizardKind::Uninstall {
        config,
        detected_version: Some("0.1.0".to_string()),
    })
}

enum WizardKind {
    Setup {
        config: SetupWizardConfig,
        payload_version: String,
    },
    Uninstall {
        config: UninstallWizardConfig,
        detected_version: Option<String>,
    },
}

struct WizardControls {
    lbl_title: HWND,
    lbl_subtitle: HWND,
    lbl_mode: HWND,
    lbl_dir: HWND,
    edit_dir: HWND,
    btn_browse: HWND,
    chk_desktop: HWND,
    chk_startmenu: HWND,
    chk_autostart: HWND,
    chk_tsf: HWND,
    chk_launch: HWND,
    chk_purge_data: HWND,
    progress: HWND,
    log_edit: HWND,
    btn_action: HWND,
    btn_close: HWND,
}

impl Default for WizardControls {
    fn default() -> Self {
        Self {
            lbl_title: HWND(std::ptr::null_mut()),
            lbl_subtitle: HWND(std::ptr::null_mut()),
            lbl_mode: HWND(std::ptr::null_mut()),
            lbl_dir: HWND(std::ptr::null_mut()),
            edit_dir: HWND(std::ptr::null_mut()),
            btn_browse: HWND(std::ptr::null_mut()),
            chk_desktop: HWND(std::ptr::null_mut()),
            chk_startmenu: HWND(std::ptr::null_mut()),
            chk_autostart: HWND(std::ptr::null_mut()),
            chk_tsf: HWND(std::ptr::null_mut()),
            chk_launch: HWND(std::ptr::null_mut()),
            chk_purge_data: HWND(std::ptr::null_mut()),
            progress: HWND(std::ptr::null_mut()),
            log_edit: HWND(std::ptr::null_mut()),
            btn_action: HWND(std::ptr::null_mut()),
            btn_close: HWND(std::ptr::null_mut()),
        }
    }
}

struct WizardState {
    kind: WizardKind,
    dpi: u32,
    font_title: HFONT,
    font_subtitle: HFONT,
    font_body: HFONT,
    canvas_brush: HBRUSH,
    card_brush: HBRUSH,
    hicon_banner: HICON,
    controls: WizardControls,
    busy: bool,
    completed: bool,
    exit_code: i32,
    detected_update_mode: bool,
    post_quit_on_destroy: bool,
}

impl WizardState {
    fn is_setup(&self) -> bool {
        matches!(self.kind, WizardKind::Setup { .. })
    }

    fn scale(&self, px: i32) -> i32 {
        (px * self.dpi as i32 + 48) / 96
    }

    fn is_card_control(&self, hwnd: HWND) -> bool {
        [
            self.controls.lbl_dir,
            self.controls.chk_desktop,
            self.controls.chk_startmenu,
            self.controls.chk_autostart,
            self.controls.chk_tsf,
            self.controls.chk_launch,
            self.controls.chk_purge_data,
            self.controls.log_edit,
        ]
        .contains(&hwnd)
    }

    unsafe fn recreate_fonts(&mut self) {
        for f in [self.font_title, self.font_subtitle, self.font_body] {
            if !f.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
        let face = to_wide_null("Microsoft YaHei UI");
        self.font_title = CreateFontW(
            -self.scale(21),
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        );
        self.font_subtitle = CreateFontW(
            -self.scale(13),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        );
        self.font_body = CreateFontW(
            -self.scale(14),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        );
    }

    unsafe fn apply_fonts(&self) {
        set_ctrl_font(self.controls.lbl_title, self.font_title);
        set_ctrl_font(self.controls.lbl_subtitle, self.font_subtitle);
        for hwnd in [
            self.controls.lbl_mode,
            self.controls.lbl_dir,
            self.controls.edit_dir,
            self.controls.btn_browse,
            self.controls.chk_desktop,
            self.controls.chk_startmenu,
            self.controls.chk_autostart,
            self.controls.chk_tsf,
            self.controls.chk_launch,
            self.controls.chk_purge_data,
            self.controls.log_edit,
            self.controls.btn_action,
            self.controls.btn_close,
        ] {
            set_ctrl_font(hwnd, self.font_body);
        }
    }

    fn card_rect(&self) -> RECT {
        let s = |v: i32| self.scale(v);
        if self.is_setup() {
            RECT {
                left: s(20),
                top: s(100),
                right: s(580),
                bottom: s(324),
            }
        } else {
            RECT {
                left: s(20),
                top: s(100),
                right: s(580),
                bottom: s(196),
            }
        }
    }

    unsafe fn layout_controls(&self) {
        let s = |v: i32| self.scale(v);
        let pad = s(22);
        let full_w = s(556);
        let card_x = s(36);
        let card_w = s(528);
        let title_x = pad + s(54);
        let title_w = (full_w - s(54)).max(s(240));

        move_if_valid(self.controls.lbl_title, title_x, s(18), title_w, s(30));
        move_if_valid(self.controls.lbl_subtitle, title_x, s(48), title_w, s(20));
        move_if_valid(self.controls.lbl_mode, pad, s(74), full_w, s(22));

        if self.is_setup() {
            move_if_valid(self.controls.lbl_dir, card_x, s(112), card_w, s(20));
            let browse_w = s(88);
            let edit_w = card_w - browse_w - s(8);
            move_if_valid(self.controls.edit_dir, card_x, s(136), edit_w, s(28));
            move_if_valid(
                self.controls.btn_browse,
                card_x + edit_w + s(8),
                s(136),
                browse_w,
                s(28),
            );

            let mut y = s(176);
            let step = s(27);
            for chk in [
                self.controls.chk_desktop,
                self.controls.chk_startmenu,
                self.controls.chk_autostart,
                self.controls.chk_tsf,
                self.controls.chk_launch,
            ] {
                move_if_valid(chk, card_x, y, card_w, s(24));
                y += step;
            }

            move_if_valid(self.controls.progress, pad, s(338), full_w, s(18));
            move_if_valid(self.controls.log_edit, pad, s(364), full_w, s(106));

            let btn_w = s(112);
            let btn_h = s(34);
            let btn_y = s(482);
            move_if_valid(
                self.controls.btn_action,
                pad + full_w - btn_w * 2 - s(10),
                btn_y,
                btn_w,
                btn_h,
            );
            move_if_valid(
                self.controls.btn_close,
                pad + full_w - btn_w,
                btn_y,
                btn_w,
                btn_h,
            );
        } else {
            move_if_valid(self.controls.lbl_dir, card_x, s(116), card_w, s(24));
            move_if_valid(self.controls.chk_purge_data, card_x, s(152), card_w, s(26));
            move_if_valid(self.controls.progress, pad, s(212), full_w, s(18));
            move_if_valid(self.controls.log_edit, pad, s(238), full_w, s(126));

            let btn_w = s(112);
            let btn_h = s(34);
            let btn_y = s(376);
            move_if_valid(
                self.controls.btn_action,
                pad + full_w - btn_w * 2 - s(10),
                btn_y,
                btn_w,
                btn_h,
            );
            move_if_valid(
                self.controls.btn_close,
                pad + full_w - btn_w,
                btn_y,
                btn_w,
                btn_h,
            );
        }
    }

    unsafe fn refresh_setup_mode_banner(&mut self, parent_hwnd: HWND) {
        let WizardKind::Setup {
            config,
            payload_version,
        } = &self.kind
        else {
            return;
        };

        let dir_str = get_window_text_string(self.controls.edit_dir);
        let dir_path = if dir_str.trim().is_empty() {
            config.initial_dir.clone()
        } else {
            PathBuf::from(dir_str.trim())
        };

        let existing = read_installed_version(&dir_path);
        let is_update = match config.mode {
            SetupWizardMode::ForceInstall => false,
            SetupWizardMode::ForceUpdate => true,
            SetupWizardMode::AutoDetect => existing.is_some(),
        };
        self.detected_update_mode = is_update;

        let title_text = if is_update {
            format!("更新 TactInput v{payload_version}")
        } else {
            format!("安装 TactInput 拼音输入法 v{payload_version}")
        };
        set_window_text_str(parent_hwnd, &title_text);
        set_window_text_str(self.controls.lbl_title, &title_text);

        let mode_text = if is_update {
            if let Some(prev) = existing {
                format!(
                    "检测到已安装 v{}，将原地更新至 v{}（完整保留 data 目录与同步配置）",
                    prev.version, payload_version
                )
            } else {
                format!("原地更新至 v{payload_version}（完整保留 data 目录与同步配置）")
            }
        } else {
            format!("全新安装至当前用户目录（v{payload_version}）")
        };

        set_window_text_str(self.controls.lbl_mode, &mode_text);
        if !self.busy && !self.completed {
            set_window_text_str(
                self.controls.btn_action,
                if is_update {
                    "立即更新"
                } else {
                    "立即安装"
                },
            );
            let enable_install_only = !is_update;
            let _ = EnableWindow(self.controls.chk_desktop, enable_install_only);
            let _ = EnableWindow(self.controls.chk_startmenu, enable_install_only);
            let _ = EnableWindow(self.controls.chk_autostart, enable_install_only);
        }
    }

    unsafe fn append_log(&self, line: &str) {
        let len = GetWindowTextLengthW(self.controls.log_edit);
        let _ = SendMessageW(
            self.controls.log_edit,
            EM_SETSEL,
            Some(WPARAM(len as usize)),
            Some(LPARAM(len as isize)),
        );
        let formatted = if len == 0 {
            line.to_string()
        } else {
            format!("\r\n{line}")
        };
        let wide = to_wide_null(&formatted);
        let _ = SendMessageW(
            self.controls.log_edit,
            EM_REPLACESEL,
            Some(WPARAM(0)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }

    unsafe fn set_controls_busy(&mut self, busy: bool) {
        self.busy = busy;
        let enabled = !busy;
        for hwnd in [
            self.controls.edit_dir,
            self.controls.btn_browse,
            self.controls.chk_desktop,
            self.controls.chk_startmenu,
            self.controls.chk_autostart,
            self.controls.chk_tsf,
            self.controls.chk_launch,
            self.controls.chk_purge_data,
            self.controls.btn_action,
            self.controls.btn_close,
        ] {
            if !hwnd.0.is_null() {
                let _ = EnableWindow(hwnd, enabled);
            }
        }
    }
}

impl Drop for WizardState {
    fn drop(&mut self) {
        // SAFETY: Releasing GDI resources owned by this window state.
        unsafe {
            for h in [
                HGDIOBJ(self.font_title.0),
                HGDIOBJ(self.font_subtitle.0),
                HGDIOBJ(self.font_body.0),
                HGDIOBJ(self.canvas_brush.0),
                HGDIOBJ(self.card_brush.0),
            ] {
                if !h.0.is_null() {
                    let _ = DeleteObject(h);
                }
            }
        }
    }
}

fn init_gui_runtime() {
    // SAFETY: Standard Win32 DPI awareness + Common Controls v6 initialization.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS,
        };
        let _ = InitCommonControlsEx(&icc);
    }
}

unsafe fn apply_light_caption(hwnd: HWND) {
    let caption = COLOR_CANVAS.0;
    let text = COLOR_TEXT_PRIMARY.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR,
        (&caption as *const u32).cast::<c_void>(),
        std::mem::size_of::<u32>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_TEXT_COLOR,
        (&text as *const u32).cast::<c_void>(),
        std::mem::size_of::<u32>() as u32,
    );
}

fn run_wizard_window(kind: WizardKind) -> Result<i32, String> {
    let is_setup = matches!(kind, WizardKind::Setup { .. });
    let class_id = NEXT_WIZARD_CLASS_ID.fetch_add(1, Ordering::Relaxed);
    let class_name = to_wide_null(&format!("TactInputSetupWizard_{class_id}"));
    let window_title = match &kind {
        WizardKind::Setup {
            config,
            payload_version,
        } => {
            let is_update = match config.mode {
                SetupWizardMode::ForceUpdate => true,
                SetupWizardMode::ForceInstall => false,
                SetupWizardMode::AutoDetect => {
                    read_installed_version(&config.initial_dir).is_some()
                }
            };
            if is_update {
                to_wide_null(&format!("更新 TactInput v{payload_version}"))
            } else {
                to_wide_null(&format!("安装 TactInput 拼音输入法 v{payload_version}"))
            }
        }
        WizardKind::Uninstall { .. } => to_wide_null("卸载 TactInput"),
    };

    // SAFETY: Standard Win32 window registration, creation, and modal message loop on the UI thread.
    unsafe {
        let hmodule = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);

        let canvas_brush = CreateSolidBrush(COLOR_CANVAS);
        let card_brush = CreateSolidBrush(COLOR_CARD);
        let hicon_big = load_embedded_wizard_icon(
            hinstance,
            GetSystemMetrics(SM_CXICON).max(32),
            GetSystemMetrics(SM_CYICON).max(32),
        );
        let hicon_small = load_embedded_wizard_icon(
            hinstance,
            GetSystemMetrics(SM_CXSMICON).max(16),
            GetSystemMetrics(SM_CYSMICON).max(16),
        );
        let hicon_banner = load_embedded_wizard_icon(hinstance, 48, 48);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wizard_wnd_proc),
            hInstance: hinstance,
            hIcon: hicon_big,
            hIconSm: hicon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: canvas_brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        if RegisterClassExW(&wc) == 0 {
            let _ = DeleteObject(HGDIOBJ(canvas_brush.0));
            let _ = DeleteObject(HGDIOBJ(card_brush.0));
            return Err("RegisterClassExW failed".into());
        }

        let state = Box::new(WizardState {
            kind,
            dpi: 96,
            font_title: HFONT(std::ptr::null_mut()),
            font_subtitle: HFONT(std::ptr::null_mut()),
            font_body: HFONT(std::ptr::null_mut()),
            canvas_brush,
            card_brush,
            hicon_banner,
            controls: WizardControls::default(),
            busy: false,
            completed: false,
            exit_code: 0,
            detected_update_mode: false,
            post_quit_on_destroy: true,
        });
        let state_ptr = Box::into_raw(state);

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let client_w = 600;
        let client_h = if is_setup { 532 } else { 426 };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, WINDOW_EX_STYLE(0), 96);
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;
        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        let pos_x = ((scr_w - win_w) / 2).max(0);
        let pos_y = ((scr_h - win_h) / 2).max(0);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_title.as_ptr()),
            style,
            pos_x,
            pos_y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            Some(state_ptr.cast::<c_void>()),
        ) {
            Ok(h) => h,
            Err(e) => {
                drop(Box::from_raw(state_ptr));
                let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                return Err(format!("CreateWindowExW failed: {e}"));
            }
        };

        apply_light_caption(hwnd);

        let dpi = GetDpiForWindow(hwnd).max(96);
        let state_mut = &mut *state_ptr;
        state_mut.dpi = dpi;
        if dpi != 96 {
            let mut dpi_rect = RECT {
                left: 0,
                top: 0,
                right: state_mut.scale(client_w),
                bottom: state_mut.scale(client_h),
            };
            let _ = AdjustWindowRectExForDpi(&mut dpi_rect, style, false, WINDOW_EX_STYLE(0), dpi);
            let sw = dpi_rect.right - dpi_rect.left;
            let sh = dpi_rect.bottom - dpi_rect.top;
            let sx = ((scr_w - sw) / 2).max(0);
            let sy = ((scr_h - sh) / 2).max(0);
            let _ = SetWindowPos(hwnd, None, sx, sy, sw, sh, SWP_NOZORDER | SWP_NOACTIVATE);
        }

        create_wizard_controls(hwnd, hinstance, state_mut)?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        if matches!(
            &state_mut.kind,
            WizardKind::Setup { config, .. } if config.auto_start
        ) {
            let _ = PostMessageW(Some(hwnd), WM_APP_AUTO_START, WPARAM(0), LPARAM(0));
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let final_exit = (*state_ptr).exit_code;
        drop(Box::from_raw(state_ptr));
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
        Ok(final_exit)
    }
}

fn create_and_verify_hidden_window(kind: WizardKind) -> Result<usize, String> {
    let class_id = NEXT_WIZARD_CLASS_ID.fetch_add(1, Ordering::Relaxed);
    let class_name = to_wide_null(&format!("TactInputSetupSmoke_{class_id}"));
    let window_title = to_wide_null("TactInput Setup Smoke Test");

    // SAFETY: Creating a hidden Win32 window on this thread, verifying controls, and destroying immediately.
    unsafe {
        let hmodule = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);

        let canvas_brush = CreateSolidBrush(COLOR_CANVAS);
        let card_brush = CreateSolidBrush(COLOR_CARD);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wizard_wnd_proc),
            hInstance: hinstance,
            hbrBackground: canvas_brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        if RegisterClassExW(&wc) == 0 {
            let _ = DeleteObject(HGDIOBJ(canvas_brush.0));
            let _ = DeleteObject(HGDIOBJ(card_brush.0));
            return Err("RegisterClassExW failed".into());
        }

        let is_setup = matches!(kind, WizardKind::Setup { .. });
        let hicon_banner = load_embedded_wizard_icon(hinstance, 48, 48);
        let state = Box::new(WizardState {
            kind,
            dpi: 96,
            font_title: HFONT(std::ptr::null_mut()),
            font_subtitle: HFONT(std::ptr::null_mut()),
            font_body: HFONT(std::ptr::null_mut()),
            canvas_brush,
            card_brush,
            hicon_banner,
            controls: WizardControls::default(),
            busy: false,
            completed: false,
            exit_code: 0,
            detected_update_mode: false,
            post_quit_on_destroy: false,
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_title.as_ptr()),
            WS_CAPTION | WS_SYSMENU,
            0,
            0,
            600,
            532,
            None,
            None,
            Some(hinstance),
            Some(state_ptr.cast::<c_void>()),
        ) {
            Ok(h) => h,
            Err(e) => {
                drop(Box::from_raw(state_ptr));
                let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                return Err(format!("CreateWindowExW failed: {e}"));
            }
        };

        let state_mut = &mut *state_ptr;
        state_mut.dpi = GetDpiForWindow(hwnd).max(96);
        create_wizard_controls(hwnd, hinstance, state_mut)?;

        let non_null_count = if is_setup {
            [
                state_mut.controls.lbl_title,
                state_mut.controls.lbl_subtitle,
                state_mut.controls.lbl_mode,
                state_mut.controls.lbl_dir,
                state_mut.controls.edit_dir,
                state_mut.controls.btn_browse,
                state_mut.controls.chk_desktop,
                state_mut.controls.chk_startmenu,
                state_mut.controls.chk_autostart,
                state_mut.controls.chk_tsf,
                state_mut.controls.chk_launch,
                state_mut.controls.progress,
                state_mut.controls.log_edit,
                state_mut.controls.btn_action,
                state_mut.controls.btn_close,
            ]
            .iter()
            .filter(|h| !h.0.is_null())
            .count()
        } else {
            [
                state_mut.controls.lbl_title,
                state_mut.controls.lbl_subtitle,
                state_mut.controls.lbl_mode,
                state_mut.controls.lbl_dir,
                state_mut.controls.chk_purge_data,
                state_mut.controls.progress,
                state_mut.controls.log_edit,
                state_mut.controls.btn_action,
                state_mut.controls.btn_close,
            ]
            .iter()
            .filter(|h| !h.0.is_null())
            .count()
        };

        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(state_ptr));
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
        Ok(non_null_count)
    }
}

unsafe fn create_wizard_controls(
    parent: HWND,
    hinstance: HINSTANCE,
    state: &mut WizardState,
) -> Result<(), String> {
    state.recreate_fonts();

    let (title_text, subtitle_text) = match &state.kind {
        WizardKind::Setup {
            payload_version, ..
        } => (
            format!("安装 TactInput 拼音输入法 v{payload_version}"),
            WIZARD_SUBTITLE.to_string(),
        ),
        WizardKind::Uninstall {
            detected_version, ..
        } => {
            let title = match detected_version.as_deref() {
                Some(ver) => format!("卸载 TactInput（v{ver}）"),
                None => "卸载 TactInput".to_string(),
            };
            (title, WIZARD_SUBTITLE.to_string())
        }
    };

    let static_cls = to_wide_null("STATIC");
    let edit_cls = to_wide_null("EDIT");
    let button_cls = to_wide_null("BUTTON");

    state.controls.lbl_title = create_child(
        parent,
        hinstance,
        &static_cls,
        &title_text,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0),
        WINDOW_EX_STYLE(0),
        0,
    )?;
    state.controls.lbl_subtitle = create_child(
        parent,
        hinstance,
        &static_cls,
        &subtitle_text,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0),
        WINDOW_EX_STYLE(0),
        0,
    )?;
    state.controls.lbl_mode = create_child(
        parent,
        hinstance,
        &static_cls,
        "",
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0),
        WINDOW_EX_STYLE(0),
        0,
    )?;

    match &state.kind {
        WizardKind::Setup { config, .. } => {
            state.controls.lbl_dir = create_child(
                parent,
                hinstance,
                &static_cls,
                "安装目录（默认安装至当前用户目录）：",
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0),
                WINDOW_EX_STYLE(0),
                0,
            )?;
            state.controls.edit_dir = create_child(
                parent,
                hinstance,
                &edit_cls,
                &config.initial_dir.to_string_lossy(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                WS_EX_CLIENTEDGE,
                ID_EDIT_DIR,
            )?;
            state.controls.btn_browse = create_child(
                parent,
                hinstance,
                &button_cls,
                "浏览...",
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                WINDOW_EX_STYLE(0),
                ID_BTN_BROWSE,
            )?;

            state.controls.chk_desktop = create_checkbox(
                parent,
                hinstance,
                "创建桌面快捷方式",
                ID_CHK_DESKTOP,
                config.create_desktop_shortcut,
            )?;
            state.controls.chk_startmenu = create_checkbox(
                parent,
                hinstance,
                "创建开始菜单快捷方式",
                ID_CHK_STARTMENU,
                config.create_start_menu_shortcuts,
            )?;
            state.controls.chk_autostart = create_checkbox(
                parent,
                hinstance,
                "开机自动启动后台同步服务",
                ID_CHK_AUTOSTART,
                config.enable_autostart,
            )?;
            state.controls.chk_tsf = create_checkbox(
                parent,
                hinstance,
                "注册并添加到 Windows 系统输入法（将请求一次管理员授权）",
                ID_CHK_TSF,
                config.register_tsf,
            )?;
            state.controls.chk_launch = create_checkbox(
                parent,
                hinstance,
                "安装完成后打开 TactInput",
                ID_CHK_LAUNCH,
                config.launch_after,
            )?;
        }
        WizardKind::Uninstall { config, .. } => {
            set_window_text_str(
                state.controls.lbl_mode,
                "默认保留剪贴板历史与同步配置（data 目录），卸载后可随时重新安装。",
            );
            state.controls.lbl_dir = create_child(
                parent,
                hinstance,
                &static_cls,
                &format!("安装目录：{}", config.install_dir.display()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_LEFT.0),
                WINDOW_EX_STYLE(0),
                0,
            )?;
            state.controls.chk_purge_data = create_checkbox(
                parent,
                hinstance,
                "同时删除剪贴板历史与同步配置（data 目录）",
                ID_CHK_PURGE_DATA,
                config.purge_data,
            )?;
        }
    }

    state.controls.progress = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PROGRESS_CLASSW,
        PCWSTR::null(),
        WS_CHILD | WS_VISIBLE,
        0,
        0,
        10,
        10,
        Some(parent),
        None,
        Some(hinstance),
        None,
    )
    .map_err(|e| format!("create progress bar failed: {e}"))?;
    let _ = SendMessageW(
        state.controls.progress,
        PBM_SETRANGE32,
        Some(WPARAM(0)),
        Some(LPARAM(100)),
    );

    state.controls.log_edit = create_child(
        parent,
        hinstance,
        &edit_cls,
        "准备就绪，点击下方按钮开始。",
        WS_CHILD
            | WS_VISIBLE
            | WS_BORDER
            | WS_VSCROLL
            | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
        WINDOW_EX_STYLE(0),
        0,
    )?;

    let action_label = if state.is_setup() {
        "立即安装"
    } else {
        "立即卸载"
    };
    state.controls.btn_action = create_child(
        parent,
        hinstance,
        &button_cls,
        action_label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
        WINDOW_EX_STYLE(0),
        ID_BTN_ACTION,
    )?;
    state.controls.btn_close = create_child(
        parent,
        hinstance,
        &button_cls,
        "取消",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
        WINDOW_EX_STYLE(0),
        ID_BTN_CLOSE,
    )?;

    state.apply_fonts();
    state.layout_controls();
    if state.is_setup() {
        state.refresh_setup_mode_banner(parent);
    }
    Ok(())
}

unsafe fn create_child(
    parent: HWND,
    hinstance: HINSTANCE,
    class_w: &[u16],
    text: &str,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    id: usize,
) -> Result<HWND, String> {
    let text_w = to_wide_null(text);
    CreateWindowExW(
        ex_style,
        PCWSTR(class_w.as_ptr()),
        PCWSTR(text_w.as_ptr()),
        style,
        0,
        0,
        10,
        10,
        Some(parent),
        Some(HMENU(id as *mut c_void)),
        Some(hinstance),
        None,
    )
    .map_err(|e| format!("CreateWindowExW child id={id} failed: {e}"))
}

unsafe fn create_checkbox(
    parent: HWND,
    hinstance: HINSTANCE,
    label: &str,
    id: usize,
    checked: bool,
) -> Result<HWND, String> {
    let button_cls = to_wide_null("BUTTON");
    let hwnd = create_child(
        parent,
        hinstance,
        &button_cls,
        label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
        WINDOW_EX_STYLE(0),
        id,
    )?;
    let state_val = if checked {
        BST_CHECKED_VAL
    } else {
        BST_UNCHECKED_VAL
    };
    let _ = SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(state_val)), Some(LPARAM(0)));
    Ok(hwnd)
}

unsafe fn load_embedded_wizard_icon(hinstance: HINSTANCE, cx: i32, cy: i32) -> HICON {
    if let Ok(h) = LoadImageW(
        Some(hinstance),
        PCWSTR(std::ptr::without_provenance(1)),
        IMAGE_ICON,
        cx,
        cy,
        LR_DEFAULTCOLOR | LR_SHARED,
    ) {
        if !h.is_invalid() {
            return HICON(h.0);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe fn draw_wizard_button(dis: &DRAWITEMSTRUCT, state: &WizardState) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let ctl_id = dis.CtlID as usize;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let is_primary = ctl_id == ID_BTN_ACTION;

    let bg_brush = if ctl_id == ID_BTN_BROWSE {
        state.card_brush
    } else {
        state.canvas_brush
    };
    let _ = FillRect(hdc, &rc, bg_brush);

    let (fill, border, text_col) = if is_primary {
        let f = if disabled {
            COLOR_PRIMARY_DISABLED
        } else if pressed {
            COLOR_PRIMARY_DOWN
        } else {
            COLOR_TEXT_ACCENT
        };
        (f, f, COLOR_PRIMARY_FG)
    } else {
        let f = if pressed { COLOR_SEC_DOWN } else { COLOR_CARD };
        let t = if disabled {
            COLOR_TEXT_MUTED
        } else {
            COLOR_TEXT_PRIMARY
        };
        (f, COLOR_SEC_BORDER, t)
    };

    let radius = state.scale(8);
    let pen = CreatePen(PS_SOLID, 1, border);
    let brush = CreateSolidBrush(fill);
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));

    let label = get_window_text_string(dis.hwndItem);
    let mut wide: Vec<u16> = label.encode_utf16().collect();
    let old_font = SelectObject(hdc, HGDIOBJ(state.font_body.0));
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, text_col);
    let mut draw_rc = rc;
    DrawTextW(
        hdc,
        &mut wide,
        &mut draw_rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(hdc, old_font);
}

unsafe extern "system" fn wizard_wnd_proc(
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
        WM_PAINT => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let _ = FillRect(hdc, &client, state.canvas_brush);

                // Draw TactInput brand icon in top-left header
                if !state.hicon_banner.is_invalid() {
                    let icon_sz = state.scale(44);
                    let _ = DrawIconEx(
                        hdc,
                        state.scale(22),
                        state.scale(19),
                        state.hicon_banner,
                        icon_sz,
                        icon_sz,
                        0,
                        None,
                        DI_NORMAL,
                    );
                }

                // Draw clean warm-surface rounded options card with 1px `#D9DCCF` border.
                let card = state.card_rect();
                let radius = state.scale(16);
                let pen = CreatePen(PS_SOLID, 1, COLOR_BORDER);
                let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                let old_brush = SelectObject(hdc, HGDIOBJ(state.card_brush.0));
                let _ = RoundRect(
                    hdc,
                    card.left,
                    card.top,
                    card.right,
                    card.bottom,
                    radius,
                    radius,
                );
                SelectObject(hdc, old_brush);
                SelectObject(hdc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));

                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            if !state_ptr.is_null() && lparam.0 != 0 {
                let state = &*state_ptr;
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                draw_wizard_button(dis, state);
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                let ctrl = HWND(lparam.0 as *mut c_void);
                if state.is_card_control(ctrl) {
                    SetBkMode(hdc, TRANSPARENT);
                    SetBkColor(hdc, COLOR_CARD);
                    SetTextColor(hdc, COLOR_TEXT_PRIMARY);
                    return LRESULT(state.card_brush.0 as isize);
                }
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, COLOR_CANVAS);
                let color = if ctrl == state.controls.lbl_subtitle {
                    COLOR_TEXT_MUTED
                } else if ctrl == state.controls.lbl_mode {
                    COLOR_SAGE_ACCENT
                } else {
                    COLOR_TEXT_PRIMARY
                };
                SetTextColor(hdc, color);
                return LRESULT(state.canvas_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DPICHANGED => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                state.dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                state.recreate_fonts();
                state.apply_fonts();
                state.layout_controls();
                let suggested = lparam.0 as *const RECT;
                if !suggested.is_null() {
                    let r = *suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let ctrl_id = wparam.0 & 0xFFFF;
            let notify_code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                match ctrl_id {
                    ID_EDIT_DIR if notify_code == EN_CHANGE => {
                        state.refresh_setup_mode_banner(hwnd);
                    }
                    ID_BTN_BROWSE if !state.busy => {
                        let current =
                            PathBuf::from(get_window_text_string(state.controls.edit_dir));
                        if let Some(chosen) = pick_folder_dialog(hwnd, &current) {
                            set_window_text_str(state.controls.edit_dir, &chosen.to_string_lossy());
                            state.refresh_setup_mode_banner(hwnd);
                        }
                    }
                    ID_BTN_ACTION if !state.busy && !state.completed => {
                        start_background_operation(hwnd, state);
                    }
                    ID_BTN_CLOSE if !state.busy => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_APP_PROGRESS => {
            let pct = wparam.0 as u32;
            let msg_ptr = lparam.0 as *mut String;
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            let text = if !msg_ptr.is_null() {
                Some(*Box::from_raw(msg_ptr))
            } else {
                None
            };
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                let _ = SendMessageW(
                    state.controls.progress,
                    PBM_SETPOS,
                    Some(WPARAM(pct as usize)),
                    Some(LPARAM(0)),
                );
                if let Some(line) = text {
                    state.append_log(&line);
                }
            }
            LRESULT(0)
        }
        WM_APP_AUTO_START => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                if !state.busy && !state.completed {
                    start_background_operation(hwnd, state);
                }
            }
            LRESULT(0)
        }
        WM_APP_DONE => {
            let ok = wparam.0 != 0;
            let msg_ptr = lparam.0 as *mut String;
            let summary = if !msg_ptr.is_null() {
                *Box::from_raw(msg_ptr)
            } else {
                String::new()
            };
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                state.set_controls_busy(false);
                state.completed = ok;
                state.exit_code = if ok { 0 } else { 1 };
                if ok {
                    let _ = SendMessageW(
                        state.controls.progress,
                        PBM_SETPOS,
                        Some(WPARAM(100)),
                        Some(LPARAM(0)),
                    );
                    let _ = EnableWindow(state.controls.btn_action, false);
                    set_window_text_str(state.controls.btn_close, "完成");
                    if !summary.is_empty() {
                        set_window_text_str(state.controls.lbl_mode, &summary);
                    }
                    if matches!(
                        &state.kind,
                        WizardKind::Setup { config, .. } if config.auto_start
                    ) {
                        let _ = SetTimer(Some(hwnd), TIMER_AUTO_CLOSE, 1500, None);
                    }
                }
                if !summary.is_empty() {
                    state.append_log(&summary);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_AUTO_CLOSE {
                let _ = KillTimer(Some(hwnd), TIMER_AUTO_CLOSE);
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            if !state_ptr.is_null() && (*state_ptr).busy {
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_AUTO_CLOSE);
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WizardState;
            if state_ptr.is_null() || (*state_ptr).post_quit_on_destroy {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn start_background_operation(hwnd: HWND, state: &mut WizardState) {
    state.set_controls_busy(true);
    let _ = SendMessageW(
        state.controls.progress,
        PBM_SETPOS,
        Some(WPARAM(0)),
        Some(LPARAM(0)),
    );
    set_window_text_str(state.controls.log_edit, "正在开始执行...");

    let hwnd_raw = hwnd.0 as isize;
    match &state.kind {
        WizardKind::Setup { config, .. } => {
            let dir_str = get_window_text_string(state.controls.edit_dir);
            let install_dir = if dir_str.trim().is_empty() {
                config.initial_dir.clone()
            } else {
                PathBuf::from(dir_str.trim())
            };
            let is_update = state.detected_update_mode;
            let desktop = is_checked(state.controls.chk_desktop);
            let start_menu = is_checked(state.controls.chk_startmenu);
            let autostart = is_checked(state.controls.chk_autostart);
            let register_tsf = is_checked(state.controls.chk_tsf);
            let launch_after = is_checked(state.controls.chk_launch);
            let installer_exe = config.installer_exe.clone();
            let register_arp = config.register_arp;
            let allow_uac_elevation = config.allow_uac_elevation;
            let shutdown_event_name = config.shutdown_event_name.clone();

            thread::spawn(move || {
                let mut cb = |pct: u32, msg: &str| {
                    post_progress(hwnd_raw, pct, msg);
                };

                let result = if is_update {
                    let opts = UpdateOptions {
                        installer_exe,
                        install_dir,
                        register_tsf,
                        allow_uac_elevation,
                        update_arp: register_arp,
                        launch_after,
                        shutdown_event_name,
                    };
                    engine::update(&opts, Some(&mut cb)).map(|rep| {
                        let rotated_tsf = rep.rotated_files.iter().any(|r| {
                            r.original
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case("tactinput_tsf.dll"))
                        });
                        format_install_completion_message_with_rotation(
                            true,
                            rep.tsf_status,
                            rotated_tsf,
                        )
                    })
                } else {
                    let opts = InstallOptions {
                        installer_exe,
                        install_dir,
                        create_desktop_shortcut: desktop,
                        create_start_menu_shortcuts: start_menu,
                        register_tsf,
                        allow_uac_elevation,
                        enable_autostart: autostart,
                        register_arp,
                        launch_after,
                        shutdown_event_name,
                    };
                    engine::install(&opts, Some(&mut cb)).map(|rep| {
                        let rotated_tsf = rep.rotated_files.iter().any(|r| {
                            r.original
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.eq_ignore_ascii_case("tactinput_tsf.dll"))
                        });
                        format_install_completion_message_with_rotation(
                            false,
                            rep.tsf_status,
                            rotated_tsf,
                        )
                    })
                };

                match result {
                    Ok(summary) => post_done(hwnd_raw, true, &summary),
                    Err(err) => post_done(hwnd_raw, false, &format!("操作失败：{err}")),
                }
            });
        }
        WizardKind::Uninstall { config, .. } => {
            let opts = UninstallOptions {
                install_dir: config.install_dir.clone(),
                purge_data: is_checked(state.controls.chk_purge_data),
                unregister_tsf: config.unregister_tsf,
                allow_uac_elevation: config.allow_uac_elevation,
                remove_arp: config.remove_arp,
                remove_shortcuts: config.remove_shortcuts,
                remove_autostart: config.remove_autostart,
                shutdown_event_name: config.shutdown_event_name.clone(),
                current_exe_override: None,
            };

            thread::spawn(move || {
                let mut cb = |pct: u32, msg: &str| {
                    post_progress(hwnd_raw, pct, msg);
                };
                match engine::uninstall(&opts, Some(&mut cb)) {
                    Ok(rep) => {
                        let summary = if rep.data_preserved {
                            "卸载完成！已保留剪贴板历史与同步配置（data 目录）。"
                        } else {
                            "卸载完成！已清除所有程序文件与用户数据。"
                        };
                        post_done(hwnd_raw, true, summary);
                    }
                    Err(err) => post_done(hwnd_raw, false, &format!("卸载失败：{err}")),
                }
            });
        }
    }
}

fn post_progress(hwnd_raw: isize, pct: u32, msg: &str) {
    let boxed = Box::into_raw(Box::new(msg.to_string()));
    // SAFETY: Posting heap-allocated message payload to live wizard HWND; `WM_APP_PROGRESS` frees it.
    unsafe {
        if PostMessageW(
            Some(HWND(hwnd_raw as *mut c_void)),
            WM_APP_PROGRESS,
            WPARAM(pct as usize),
            LPARAM(boxed as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(boxed));
        }
    }
}

fn post_done(hwnd_raw: isize, ok: bool, summary: &str) {
    let boxed = Box::into_raw(Box::new(summary.to_string()));
    // SAFETY: Posting heap-allocated completion payload to live wizard HWND; `WM_APP_DONE` frees it.
    unsafe {
        if PostMessageW(
            Some(HWND(hwnd_raw as *mut c_void)),
            WM_APP_DONE,
            WPARAM(usize::from(ok)),
            LPARAM(boxed as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(boxed));
        }
    }
}

enum ModernDialogOutcome {
    Selected(PathBuf),
    Cancelled,
    Unavailable,
}

fn pick_folder_dialog(owner: HWND, _initial: &Path) -> Option<PathBuf> {
    // SAFETY: Standard Win32 COM `IFileOpenDialog` with `FOS_PICKFOLDERS`, falling back to
    // `SHBrowseForFolderW` ONLY if `IFileOpenDialog` cannot be created/configured (never on user Cancel).
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();

        let modern = (|| -> ModernDialogOutcome {
            let Ok(dialog): windows::core::Result<IFileOpenDialog> =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            else {
                return ModernDialogOutcome::Unavailable;
            };
            let Ok(opts) = dialog.GetOptions() else {
                return ModernDialogOutcome::Unavailable;
            };
            if dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                .is_err()
            {
                return ModernDialogOutcome::Unavailable;
            }
            let title_w = to_wide_null("选择 TactInput 安装目录");
            let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));

            match dialog.Show(Some(owner)) {
                Ok(()) => {}
                Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                    return ModernDialogOutcome::Cancelled;
                }
                Err(_) => return ModernDialogOutcome::Unavailable,
            }

            let Ok(item) = dialog.GetResult() else {
                return ModernDialogOutcome::Cancelled;
            };
            let Ok(pwstr): windows::core::Result<PWSTR> = item.GetDisplayName(SIGDN_FILESYSPATH)
            else {
                return ModernDialogOutcome::Cancelled;
            };
            let path_opt = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const c_void));
            match path_opt {
                Some(path_str) => ModernDialogOutcome::Selected(PathBuf::from(path_str)),
                None => ModernDialogOutcome::Cancelled,
            }
        })();

        match modern {
            ModernDialogOutcome::Selected(path) => {
                if should_uninit {
                    CoUninitialize();
                }
                return Some(path);
            }
            ModernDialogOutcome::Cancelled => {
                if should_uninit {
                    CoUninitialize();
                }
                return None;
            }
            ModernDialogOutcome::Unavailable => {}
        }

        // Legacy Shell fallback (`SHBrowseForFolderW`) used only when `IFileOpenDialog` is unavailable.
        let title_w = to_wide_null("选择 TactInput 安装目录");
        let bi = BROWSEINFOW {
            hwndOwner: owner,
            lpszTitle: PCWSTR(title_w.as_ptr()),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..Default::default()
        };
        let pidl = SHBrowseForFolderW(&bi);
        let fallback = if !pidl.is_null() {
            let mut buf = [0u16; 260];
            let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
            CoTaskMemFree(Some(pidl as *const c_void));
            if ok {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
            } else {
                None
            }
        } else {
            None
        };

        if should_uninit {
            CoUninitialize();
        }
        fallback
    }
}

unsafe fn set_ctrl_font(hwnd: HWND, font: HFONT) {
    if !hwnd.0.is_null() && !font.0.is_null() {
        let _ = SendMessageW(
            hwnd,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

unsafe fn move_if_valid(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    if !hwnd.0.is_null() {
        let _ = MoveWindow(hwnd, x, y, w, h, true);
    }
}

unsafe fn set_window_text_str(hwnd: HWND, text: &str) {
    if !hwnd.0.is_null() {
        let wide = to_wide_null(text);
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

unsafe fn get_window_text_string(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..copied as usize])
}

unsafe fn is_checked(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize == BST_CHECKED_VAL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_messages_match_tsf_outcomes() {
        let ok_install =
            format_install_completion_message(false, TsfRegistrationOutcome::Succeeded);
        assert!(ok_install.contains("Win + 空格"));
        assert!(ok_install.contains("安装完成"));

        let ok_update = format_install_completion_message(true, TsfRegistrationOutcome::Succeeded);
        assert!(ok_update.contains("Win + 空格"));
        assert!(ok_update.contains("更新完成"));

        let uac_needed =
            format_install_completion_message(false, TsfRegistrationOutcome::NeedsElevation(5));
        assert!(uac_needed.contains("一键添加到系统输入法"));

        let uac_cancelled =
            format_install_completion_message(false, TsfRegistrationOutcome::UserCancelled);
        assert!(uac_cancelled.contains("一键添加到系统输入法"));

        let rotated = format_install_completion_message_with_rotation(
            true,
            TsfRegistrationOutcome::Succeeded,
            true,
        );
        assert!(rotated.contains("更新完成"));
        assert!(rotated.contains("重启这些软件或注销重登录"));
    }
}
