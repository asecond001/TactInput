//! Minimalist consumer-friendly Chinese Win32 GUI for `TactInput.exe`.
//!
//! 100% pure native Rust + Win32 + GDI + DWM (ZERO Electron, ZERO WebView2, ZERO Flutter).
//! Features a left navigation sidebar, clean `#F8FAFC` canvas with white rounded cards,
//! `Microsoft YaHei UI` typography, owner-drawn hoverable buttons (`BS_OWNERDRAW`),
//! progressive disclosure for advanced sync/update settings, Win11 DWM light title bar,
//! Per-Monitor-V2 DPI scaling (`WM_DPICHANGED`), and non-blocking background workers for
//! TSF UAC registration and WinHTTP update checks/downloads.

use crate::config::{
    default_app_settings_path, default_daemon_config_path, default_data_dir, default_updates_dir,
    derive_room_id_preview, dicts_active_path_in, generate_room_secret, ime_config_path_in,
    load_active_dict_manifest, load_ime_config, save_ime_config, AppSettings, AppThemeMode,
    DaemonFileConfig, RelayAuthMode, RoutingMode,
};
use crate::dict_manager::{
    default_dict_manifest_url, fetch_dict_manifest, import_local_dict_file,
    install_or_update_pack_from_manifest, list_effective_installed_packs,
    remove_or_reset_pack_with_builtin, resolve_dict_manifest_url, set_pack_enabled_with_builtin,
    set_pack_priority_bias_with_builtin, should_run_auto_dict_sync,
    sync_builtin_and_subscribed_packs, DictAutoSyncReport, EffectivePackEntry, EffectivePackSource,
};
use crate::ipc_client::PipeClient;
use crate::sync_provision::{
    apply_provisioned_to_daemon_config, provision_worker_sync, CloudSyncProvisionRequest,
    ProvisionMode, ProvisionStep, ProvisionedWorkerArtifacts, DEFAULT_WORKER_SCRIPT_NAME,
};
use crate::system::{
    copy_text_to_clipboard, current_install_dir, find_sibling_binary, is_autostart_enabled,
    is_daemon_running, open_directory_in_explorer, open_windows_language_settings,
    query_tsf_status, read_text_from_clipboard, register_tsf_ime, set_as_default_ime,
    set_autostart_enabled, start_daemon, stop_daemon, unregister_tsf_ime, DAEMON_EXE_NAME,
    DAEMON_SHUTDOWN_EVENT_NAME, TSF_DLL_NAME,
};
use crate::updater::{
    check_for_update, download_and_verify, launch_installer_update_ex, ReleaseManifest,
    UpdateCheckResult, UpdateSource,
};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tact_core::ime::{
    ActiveDictManifest, ActivePackRecord, CandidateOrientation, CandidateTheme, ChineseScriptMode,
    DictSubscriptionManifest, DictSubscriptionPack, FuzzyPinyinConfig, ImeConfig, InputMode,
    ShiftToggleMode,
};
use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState};
use tact_core::motion::{Spring1D, SpringParams};
use tact_core::pairing::{QrMatrix, SyncPairingBundle};
use thiserror::Error;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreatePen, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    GdiAlphaBlend, InvalidateRect, LineTo, MoveToEx, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_BOLD,
    FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, OPAQUE, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, DRAWITEMSTRUCT, EM_SETPASSWORDCHAR, ICC_LISTVIEW_CLASSES,
    ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCF_FMT,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETBKCOLOR, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMTEXTW, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, LVNI_SELECTED, LVN_ITEMCHANGED,
    LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, NMHDR,
    ODS_DISABLED, ODS_SELECTED, PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, IsWindow, KillTimer, LoadCursorW, LoadIconW, LoadImageW, MessageBoxW,
    MoveWindow, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, SystemParametersInfoW,
    TranslateMessage, UnregisterClassW, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_OWNERDRAW,
    CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, DI_NORMAL, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD,
    ES_READONLY, GWLP_USERDATA, GWLP_WNDPROC, HICON, HMENU, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDI_APPLICATION, IDYES, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, MB_ICONQUESTION, MB_YESNO,
    MINMAXINFO, MSG, PM_REMOVE, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
    SPI_GETCLIENTAREAANIMATION, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SW_HIDE,
    SW_MINIMIZE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETFONT, WM_SETICON, WM_SETTINGCHANGE,
    WM_SIZE, WM_TIMER, WNDCLASSW, WNDPROC, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

// ============================================================================
// Constants & Palette
// ============================================================================

const WM_MOUSELEAVE: u32 = 0x02A3;

const WM_APP_UPDATE_CHECK_DONE: u32 = WM_APP + 10;
const WM_APP_DOWNLOAD_PROGRESS: u32 = WM_APP + 11;
const WM_APP_DOWNLOAD_DONE: u32 = WM_APP + 12;
const WM_APP_IME_ACTION_DONE: u32 = WM_APP + 13;
const WM_APP_DICT_MANIFEST_DONE: u32 = WM_APP + 14;
const WM_APP_DICT_INSTALL_DONE: u32 = WM_APP + 15;
const WM_APP_DICT_AUTO_SYNC_DONE: u32 = WM_APP + 16;
const WM_APP_CLOUD_PROVISION_STEP: u32 = WM_APP + 17;
const WM_APP_CLOUD_PROVISION_DONE: u32 = WM_APP + 18;

const EM_SETCUEBANNER_MSG: u32 = 0x1501;

// DWM Windows 11 attributes (best-effort; silently ignored on Windows 10)
const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWA_CAPTION_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(35);
const DWMWA_TEXT_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(36);
const DWMWCP_ROUND: u32 = 2;

// Sidebar navigation button IDs
const IDC_NAV_OVERVIEW: usize = 1001;
const IDC_NAV_HISTORY: usize = 1002;
const IDC_NAV_SYNC: usize = 1003;
const IDC_NAV_UPDATES: usize = 1004;
const IDC_NAV_IME: usize = 1005;
const IDC_NAV_DICTS: usize = 1006;
const IDC_BTN_THEME_TOGGLE: usize = 1007;

// Overview (开始使用) controls
const IDC_BTN_REGISTER_IME: usize = 1101;
const IDC_BTN_SET_DEFAULT_IME: usize = 1102;
const IDC_BTN_OPEN_LANG_SETTINGS: usize = 1103;
const IDC_BTN_UNREGISTER_IME: usize = 1104;
const IDC_EDT_TYPING_SANDBOX: usize = 1105;
const IDC_BTN_TOGGLE_DAEMON: usize = 1106;
const IDC_BTN_REFRESH_OVERVIEW: usize = 1107;
const IDC_CHK_AUTOSTART: usize = 1108;

// Sync (多设备同步) controls
const IDC_EDT_DEVICE_ID: usize = 1201;
const IDC_EDT_SECRET: usize = 1202;
const IDC_CHK_SHOW_SECRET: usize = 1203;
const IDC_BTN_GEN_SECRET: usize = 1204;
const IDC_BTN_COPY_SECRET: usize = 1205;
const IDC_CHK_LAN_DISCOVERY: usize = 1206;
const IDC_BTN_SAVE_SYNC: usize = 1207;
const IDC_BTN_TOGGLE_SYNC_ADV: usize = 1208;
const IDC_EDT_ROOM: usize = 1209;
const IDC_EDT_RELAY_URL: usize = 1210;
const IDC_CMB_AUTH_MODE: usize = 1211;
const IDC_EDT_AUTH_SECRET: usize = 1212;
const IDC_CMB_ROUTING: usize = 1213;
const IDC_EDT_LAN_PORT: usize = 1214;
const IDC_BTN_QUICK_ENABLE_SYNC: usize = 1215;
const IDC_BTN_COPY_PAIRING_URI: usize = 1216;
const IDC_BTN_IMPORT_PAIRING: usize = 1217;
const IDC_BTN_CLOUD_MODE_DEPLOY: usize = 1218;
const IDC_BTN_CLOUD_MODE_MANUAL: usize = 1219;
const IDC_CMB_CF_METHOD: usize = 1220;
const IDC_EDT_CF_WORKER_NAME: usize = 1221;
const IDC_EDT_CF_TOKEN: usize = 1222;
const IDC_BTN_CF_DEPLOY: usize = 1223;
const IDC_BTN_SAVE_ADV_SYNC: usize = 1224;

// History (剪贴板历史) controls
const IDC_EDT_SEARCH: usize = 1301;
const IDC_BTN_REFRESH_HISTORY: usize = 1302;
const IDC_LV_HISTORY: usize = 1303;
const IDC_BTN_COPY_SELECTED: usize = 1304;
const IDC_BTN_DELETE_SELECTED: usize = 1305;
const IDC_BTN_CLEAR_HISTORY: usize = 1306;

// Updates (检查更新) controls
const IDC_BTN_CHECK_UPDATES: usize = 1401;
const IDC_BTN_DOWNLOAD_INSTALL: usize = 1402;
const IDC_CHK_AUTO_UPDATES: usize = 1403;
const IDC_BTN_TOGGLE_UPDATE_ADV: usize = 1404;
const IDC_EDT_GITHUB_REPO: usize = 1405;
const IDC_EDT_MANIFEST_URL: usize = 1406;
const IDC_CHK_SILENT_UPDATE: usize = 1407;
const IDC_BTN_SAVE_UPDATE_SETTINGS: usize = 1408;

// IME Settings (输入法设置) controls
const IDC_CMB_IME_PAGE_SIZE: usize = 1501;
const IDC_CHK_IME_MIXED_EN: usize = 1502;
const IDC_CHK_IME_INLINE_EN: usize = 1503;
const IDC_CHK_IME_AUTO_SPACE: usize = 1504;
const IDC_CHK_IME_CHINESE_PUNCT: usize = 1505;
const IDC_CHK_IME_DIGIT_PUNCT: usize = 1506;
const IDC_CHK_IME_COMMA_PAGING: usize = 1507;
const IDC_CHK_IME_SHIFT_RAW: usize = 1508;
const IDC_CHK_IME_AUTO_WORD: usize = 1509;
const IDC_CHK_IME_FUZZY_MASTER: usize = 1510;
const IDC_CHK_IME_FZ_ZH: usize = 1511;
const IDC_CHK_IME_FZ_CH: usize = 1512;
const IDC_CHK_IME_FZ_SH: usize = 1513;
const IDC_CHK_IME_FZ_NL: usize = 1514;
const IDC_CHK_IME_FZ_FH: usize = 1515;
const IDC_CHK_IME_FZ_RL: usize = 1516;
const IDC_CHK_IME_FZ_KG: usize = 1517;
const IDC_CHK_IME_FZ_AN: usize = 1518;
const IDC_CHK_IME_FZ_EN: usize = 1519;
const IDC_CHK_IME_FZ_IN: usize = 1520;
const IDC_CHK_IME_FZ_IAN: usize = 1521;
const IDC_CHK_IME_FZ_UAN: usize = 1522;
const IDC_CHK_IME_FZ_UV: usize = 1523;
const IDC_BTN_IME_APPLY: usize = 1524;
const IDC_BTN_IME_RESET: usize = 1525;
const IDC_CMB_IME_DEFAULT_MODE: usize = 1526;
const IDC_CMB_IME_SHIFT_MODE: usize = 1527;
const IDC_CHK_IME_MINUS_PAGING: usize = 1528;
const IDC_CHK_IME_BRACKET_SELECT: usize = 1529;
const IDC_CHK_IME_AUTOSTART: usize = 1530;
const IDC_CMB_IME_ORIENTATION: usize = 1531;
const IDC_CMB_IME_THEME: usize = 1532;
const IDC_CMB_IME_FONT_SIZE: usize = 1533;
const IDC_CHK_IME_SHOW_COMMENTS: usize = 1534;
const IDC_CHK_IME_SHOW_BADGE: usize = 1535;
const IDC_CHK_IME_EN_PUNCT: usize = 1536;
const IDC_CHK_IME_AUTO_PROMOTE_EN: usize = 1537;
const IDC_CHK_IME_AUTO_PAIR_PUNCT: usize = 1538;
const IDC_CHK_IME_CONTEXTUAL: usize = 1539;
const IDC_BTN_IME_TAB_GENERAL: usize = 1540;
const IDC_BTN_IME_TAB_APPEAR: usize = 1541;
const IDC_BTN_IME_TAB_FUZZY: usize = 1542;
const IDC_BTN_IME_TAB_UPDATE: usize = 1543;
const IDC_BTN_IME_FUZZY_SOUTH: usize = 1544;
const IDC_BTN_IME_FUZZY_ALL: usize = 1545;
const IDC_BTN_IME_FUZZY_CLEAR: usize = 1546;
const IDC_CHK_IME_AUTO_UPDATE: usize = 1547;
const IDC_BTN_IME_CHECK_UPDATE: usize = 1548;
const IDC_BTN_IME_OPEN_UPDATES: usize = 1549;
const IDC_BTN_IME_OPEN_DATA_DIR: usize = 1550;
const IDC_CMB_IME_CHINESE_SCRIPT: usize = 1551;

// Dict Manager (词库管理) controls
const IDC_LV_DICTS_INSTALLED: usize = 1601;
const IDC_BTN_DICT_TOGGLE: usize = 1602;
const IDC_BTN_DICT_PRIORITY: usize = 1603;
const IDC_BTN_DICT_REMOVE: usize = 1604;
const IDC_BTN_DICT_IMPORT: usize = 1605;
const IDC_EDT_DICT_MANIFEST_URL: usize = 1606;
const IDC_BTN_DICT_REFRESH_REMOTE: usize = 1607;
const IDC_LV_DICTS_REMOTE: usize = 1608;
const IDC_BTN_DICT_INSTALL_REMOTE: usize = 1609;
const IDC_CHK_DICT_AUTO_UPDATE: usize = 1610;
const IDC_BTN_DICT_SYNC_NOW: usize = 1611;

const BST_CHECKED_VAL: usize = 1;
const BST_UNCHECKED_VAL: usize = 0;

// Per-HWND bitflags stored in `GWLP_USERDATA` for owner-drawn buttons / switches / chips.
const BTN_FLAG_HOVERED: isize = 1 << 0;
const BTN_FLAG_CHECKED: isize = 1 << 1;
const BTN_FLAG_OWNER_TOGGLE: isize = 1 << 2;

// Interact® Warm Olive & Chartreuse Palette (Win32 COLORREF = 0x00BBGGRR)
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const TIMER_UI_ANIM: usize = 1;
const ANIM_TICK_MS: u32 = 16;
const INLINE_CONFIRM_SECS: f32 = 2.2;

#[derive(Debug, Clone, Copy)]
struct AppPalette {
    bg: u32,
    sidebar: u32,
    sidebar_div: u32,
    card: u32,
    card_border: u32,
    card_shadow: u32,
    surface_raised: u32,
    well: u32,
    line: u32,
    row_div: u32,
    seg_track: u32,
    ink: u32,
    text_sec: u32,
    text_muted: u32,
    primary_bg: u32,
    primary_hover: u32,
    primary_down: u32,
    primary_fg: u32,
    primary_disabled: u32,
    sec_bg: u32,
    sec_hover: u32,
    sec_down: u32,
    sec_border: u32,
    sage: u32,
    sage_soft_bg: u32,
    sage_soft_border: u32,
    sage_text: u32,
    chip_on_bg: u32,
    chip_on_border: u32,
    chip_on_text: u32,
    danger_text: u32,
    danger_border: u32,
    danger_hover: u32,
    danger_down: u32,
    nav_active_bg: u32,
    nav_active_border: u32,
    nav_hover_bg: u32,
    toggle_off_bg: u32,
    toggle_off_border: u32,
    edit_bg: u32,
    edit_text: u32,
    success: u32,
    success_dot: u32,
    warning_dot: u32,
    offline_dot: u32,
}

impl AppPalette {
    const fn light() -> Self {
        Self {
            bg: rgb(0xF4, 0xF3, 0xED),
            sidebar: rgb(0xED, 0xEC, 0xE5),
            sidebar_div: rgb(0xD9, 0xDC, 0xCF),
            card: rgb(0xFC, 0xFB, 0xF7),
            card_border: rgb(0xD9, 0xDC, 0xCF),
            card_shadow: rgb(0xE1, 0xE2, 0xD6),
            surface_raised: rgb(0xFF, 0xFE, 0xF9),
            well: rgb(0xED, 0xEC, 0xE5),
            line: rgb(0xD9, 0xDC, 0xCF),
            row_div: rgb(0xE6, 0xE8, 0xDC),
            seg_track: rgb(0xE5, 0xE6, 0xDC),
            ink: rgb(0x24, 0x27, 0x1F),
            text_sec: rgb(0x52, 0x56, 0x4B),
            text_muted: rgb(0x65, 0x68, 0x5D),
            primary_bg: rgb(0x24, 0x27, 0x1F),
            primary_hover: rgb(0x35, 0x3A, 0x2E),
            primary_down: rgb(0x18, 0x1A, 0x14),
            primary_fg: rgb(0xEF, 0xF1, 0xE6),
            primary_disabled: rgb(0xA7, 0xAB, 0x9E),
            sec_bg: rgb(0xFF, 0xFE, 0xF9),
            sec_hover: rgb(0xF1, 0xF0, 0xE8),
            sec_down: rgb(0xE5, 0xE6, 0xDC),
            sec_border: rgb(0xCF, 0xD2, 0xC4),
            sage: rgb(0x77, 0x95, 0x47),
            sage_soft_bg: rgb(0xEA, 0xF3, 0xDC),
            sage_soft_border: rgb(0xC4, 0xD8, 0xA3),
            sage_text: rgb(0x3F, 0x5D, 0x2B),
            chip_on_bg: rgb(0xEC, 0xFA, 0xD1),
            chip_on_border: rgb(0x9F, 0xC6, 0x5D),
            chip_on_text: rgb(0x28, 0x33, 0x1C),
            danger_text: rgb(0xA3, 0x3F, 0x31),
            danger_border: rgb(0xE5, 0xB9, 0xB0),
            danger_hover: rgb(0xF8, 0xEC, 0xE9),
            danger_down: rgb(0xF2, 0xDD, 0xD8),
            nav_active_bg: rgb(0xFF, 0xFE, 0xF9),
            nav_active_border: rgb(0xD9, 0xDC, 0xCF),
            nav_hover_bg: rgb(0xE4, 0xE4, 0xDA),
            toggle_off_bg: rgb(0xE3, 0xE4, 0xDA),
            toggle_off_border: rgb(0xB8, 0xBC, 0xAD),
            edit_bg: rgb(0xFF, 0xFE, 0xF9),
            edit_text: rgb(0x24, 0x27, 0x1F),
            success: rgb(0x4F, 0x71, 0x39),
            success_dot: rgb(0x77, 0x95, 0x47),
            warning_dot: rgb(0xE0, 0x7A, 0x4F),
            offline_dot: rgb(0x92, 0x96, 0x88),
        }
    }

    const fn dark() -> Self {
        Self {
            bg: rgb(0x17, 0x19, 0x14),
            sidebar: rgb(0x1A, 0x1E, 0x17),
            sidebar_div: rgb(0x3A, 0x40, 0x32),
            card: rgb(0x20, 0x23, 0x1C),
            card_border: rgb(0x3A, 0x40, 0x32),
            card_shadow: rgb(0x10, 0x12, 0x0E),
            surface_raised: rgb(0x29, 0x2E, 0x23),
            well: rgb(0x1A, 0x1E, 0x17),
            line: rgb(0x3A, 0x40, 0x32),
            row_div: rgb(0x2C, 0x31, 0x26),
            seg_track: rgb(0x1A, 0x1E, 0x17),
            ink: rgb(0xEF, 0xF1, 0xE6),
            text_sec: rgb(0xC6, 0xCC, 0xB9),
            text_muted: rgb(0xA3, 0xAA, 0x98),
            primary_bg: rgb(0xD7, 0xF7, 0x9B),
            primary_hover: rgb(0xE2, 0xFA, 0xAD),
            primary_down: rgb(0xC1, 0xE5, 0x7F),
            primary_fg: rgb(0x20, 0x28, 0x16),
            primary_disabled: rgb(0x49, 0x52, 0x3D),
            sec_bg: rgb(0x29, 0x2E, 0x23),
            sec_hover: rgb(0x32, 0x38, 0x2B),
            sec_down: rgb(0x1E, 0x22, 0x1A),
            sec_border: rgb(0x43, 0x4A, 0x3A),
            sage: rgb(0x8A, 0xA6, 0x5E),
            sage_soft_bg: rgb(0x25, 0x2E, 0x1E),
            sage_soft_border: rgb(0x44, 0x54, 0x35),
            sage_text: rgb(0xB8, 0xD9, 0x9B),
            chip_on_bg: rgb(0x32, 0x3E, 0x25),
            chip_on_border: rgb(0x8A, 0xA6, 0x5E),
            chip_on_text: rgb(0xD7, 0xF7, 0x9B),
            danger_text: rgb(0xF0, 0xA1, 0x8D),
            danger_border: rgb(0x6B, 0x3C, 0x33),
            danger_hover: rgb(0x35, 0x23, 0x20),
            danger_down: rgb(0x45, 0x2B, 0x26),
            nav_active_bg: rgb(0x29, 0x2E, 0x23),
            nav_active_border: rgb(0x43, 0x4B, 0x3A),
            nav_hover_bg: rgb(0x24, 0x29, 0x1F),
            toggle_off_bg: rgb(0x2C, 0x32, 0x26),
            toggle_off_border: rgb(0x4E, 0x56, 0x44),
            edit_bg: rgb(0x1A, 0x1E, 0x17),
            edit_text: rgb(0xEF, 0xF1, 0xE6),
            success: rgb(0xB8, 0xD9, 0x9B),
            success_dot: rgb(0x9F, 0xC6, 0x5D),
            warning_dot: rgb(0xF2, 0x8B, 0x64),
            offline_dot: rgb(0x6D, 0x73, 0x64),
        }
    }

    const fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

fn system_prefers_dark_theme() -> bool {
    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let val_name = to_wide_null("AppsUseLightTheme");
    let mut hkey = HKEY::default();
    // SAFETY: Read-only registry query against `HKCU\...\Themes\Personalize`.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut data: u32 = 1;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_DWORD;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && data == 0
    }
}

fn resolve_theme_dark(mode: AppThemeMode) -> bool {
    match mode {
        AppThemeMode::System => system_prefers_dark_theme(),
        AppThemeMode::Light => false,
        AppThemeMode::Dark => true,
    }
}

fn system_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    // SAFETY: Standard read-only `SystemParametersInfoW` query writing into a stack `BOOL` (`i32`).
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut i32).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    !ok || enabled != 0
}

static NEXT_WINDOW_CLASS_ID: AtomicU64 = AtomicU64::new(1);
static ORIG_BUTTON_WNDPROC: AtomicIsize = AtomicIsize::new(0);

/// Errors produced when initializing or running the native Win32 desktop UI.
#[derive(Debug, Error)]
pub enum UiError {
    #[error("Win32 界面初始化失败 ({op}): {message}")]
    Win32 { op: &'static str, message: String },
}

/// Top-level navigation pages in `TactInput.exe` (CLI `--tab` compatible).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabPage {
    #[default]
    Overview = 0,
    Sync = 1,
    History = 2,
    Updates = 3,
    ImeSettings = 4,
    DictManager = 5,
}

impl TabPage {
    /// Parse a CLI `--tab` value (`overview`, `ime`, `dicts`, `sync`, `history`, `update`).
    pub fn parse_cli(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "overview" | "home" | "start" => Some(Self::Overview),
            "ime" | "input" | "ime-settings" => Some(Self::ImeSettings),
            "dicts" | "dict" | "dictionary" | "dictionaries" => Some(Self::DictManager),
            "sync" | "settings" => Some(Self::Sync),
            "history" | "clipboard" => Some(Self::History),
            "update" | "updates" => Some(Self::Updates),
            _ => None,
        }
    }

    /// Convert a zero-based page index (`0..=5`) to [`TabPage`].
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Sync,
            2 => Self::History,
            3 => Self::Updates,
            4 => Self::ImeSettings,
            5 => Self::DictManager,
            _ => Self::Overview,
        }
    }

    /// Zero-based page index.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Chinese page header title rendered at top of main canvas.
    pub const fn title_zh(self) -> &'static str {
        match self {
            Self::Overview => "开始使用",
            Self::ImeSettings => "输入法设置",
            Self::DictManager => "词库管理",
            Self::History => "剪贴板历史",
            Self::Sync => "多设备同步",
            Self::Updates => "检查更新",
        }
    }

    /// Short Chinese subtitle rendered beneath the page header.
    pub const fn subtitle_zh(self) -> &'static str {
        match self {
            Self::Overview => "管理输入法启用状态、体验离线拼音并控制后台同步服务",
            Self::ImeSettings => "常用输入设置、候选栏外观、模糊音纠错与软件更新（保存热生效）",
            Self::DictManager => "零追踪静态词库订阅、SHA-256 校验更新与搜狗/RIME 本地导入",
            Self::History => "本地端到端加密存储的历史记录，仅在当前设备解密显示",
            Self::Sync => "输入相同密钥即可自动局域网直连或通过零知识中继加密同步",
            Self::Updates => "通过 Windows 原生 WinHTTP 获取签名校验的官方版本",
        }
    }

    /// Editorial uppercase eyebrow tag displayed above the page title.
    pub const fn eyebrow_en(self) -> &'static str {
        match self {
            Self::Overview => "01 / OVERVIEW · INPUT",
            Self::ImeSettings => "02 / IME · ENGINE",
            Self::DictManager => "03 / DICTIONARIES",
            Self::History => "04 / E2EE · CLIPBOARD",
            Self::Sync => "05 / SYNC · MESH",
            Self::Updates => "06 / UPDATES",
        }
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
    pub data_dir: PathBuf,
    pub install_dicts_dir: Option<PathBuf>,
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
            data_dir: default_data_dir(),
            install_dicts_dir: None,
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
    pub ime_controls_count: usize,
    pub dict_controls_count: usize,
    pub sync_controls_count: usize,
    pub history_controls_count: usize,
    pub update_controls_count: usize,
    pub all_controls_non_null: bool,
}

/// Scale a 96-DPI logical pixel coordinate to target monitor DPI.
pub const fn scale_for_dpi(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

/// Owned handle to a live native Win32 TactInput desktop window.
pub struct AppWindow {
    hwnd: HWND,
    class_name_w: Vec<u16>,
    hinstance: HINSTANCE,
    destroyed: bool,
}

impl AppWindow {
    /// Create the native Win32 window and all 4 pages on the calling thread.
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
        let title_w = to_wide_null("TactInput 拼音输入法");

        // SAFETY: Loading built-in standard Windows arrow cursor and embedded TactInput brand icon.
        let hcursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let hicon_big = unsafe { load_embedded_icon(hinstance, true) };
        let hicon_small = unsafe { load_embedded_icon(hinstance, false) };

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinstance,
            hIcon: hicon_big,
            hCursor: hcursor,
            hbrBackground: HBRUSH::default(),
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

        // SAFETY: Creating the top-level main window (initially hidden while children build).
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                960,
                720,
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

        // SAFETY: Setting both big and small window/taskbar icons to embedded TactInput icon.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(hicon_big.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(hicon_small.0 as isize)),
            );
        }

        let dpi = window_dpi(hwnd);
        let mut state = Box::new(WindowState::build(hwnd, hinstance, dpi, config)?);
        state.populate_initial_data();
        state.apply_theme();

        let auto_check = state.config.auto_check_update_on_open;
        let start_hidden = state.config.start_hidden;
        let start_minimized = state.config.start_minimized;

        let state_ptr = Box::into_raw(state);
        // SAFETY: Attaching owned `WindowState` pointer to `GWLP_USERDATA`; freed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }

        // Resize outer window to DPI-scaled default 960x720, clamped to the work area
        // so high-DPI laptops never open off-screen (triggers WM_SIZE -> layout).
        let mut win_w = scale_for_dpi(960, dpi);
        let mut win_h = scale_for_dpi(720, dpi);
        let mut work = RECT::default();
        // SAFETY: Reading desktop work area `RECT` via `SystemParametersInfoW`.
        let got_work = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
        };
        if got_work && work.right > work.left && work.bottom > work.top {
            win_w = win_w.min((work.right - work.left - 24).max(scale_for_dpi(880, dpi)));
            win_h = win_h.min((work.bottom - work.top - 24).max(scale_for_dpi(660, dpi)));
        }
        // SAFETY: Resizing valid top-level window before initial layout & show.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                win_w,
                win_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            (*state_ptr).layout();
            (*state_ptr).select_tab((*state_ptr).active_tab);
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

        if !start_hidden {
            // SAFETY: `state_ptr` is alive and owned by `hwnd` on this thread.
            unsafe {
                let st = &mut *state_ptr;
                let now_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if st.app_settings.auto_update_dicts
                    && should_run_auto_dict_sync(&st.app_settings, now_secs, false)
                {
                    st.trigger_dict_auto_sync(false, true);
                }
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

    /// Current monitor DPI applied to this window.
    pub fn dpi(&self) -> u32 {
        self.state_ref().map(|s| s.dpi).unwrap_or(96)
    }

    /// Programmatically switch the active navigation page.
    pub fn select_tab(&mut self, tab: TabPage) {
        if let Some(state) = self.state_mut() {
            state.select_tab(tab);
        }
    }

    /// Return the currently selected navigation page.
    pub fn active_tab(&self) -> TabPage {
        self.state_ref()
            .map(|s| s.active_tab)
            .unwrap_or(TabPage::Overview)
    }

    /// Programmatically switch the active sub-tab inside the Settings page (`0..=3`).
    pub fn select_ime_subtab(&mut self, idx: usize) {
        if let Some(state) = self.state_mut() {
            state.select_ime_subtab(idx);
        }
    }

    /// Return the active sub-tab index inside the Settings page (`0..=3`).
    pub fn active_ime_subtab(&self) -> usize {
        self.state_ref().map(|s| s.ime_subtab).unwrap_or(0)
    }

    /// Whether the Sync page's "高级网络设置" card is currently expanded.
    pub fn sync_advanced_expanded(&self) -> bool {
        self.state_ref()
            .map(|s| s.sync_advanced_expanded)
            .unwrap_or(false)
    }

    /// Expand or collapse the Sync page's "高级网络设置" card.
    pub fn set_sync_advanced_expanded(&mut self, expanded: bool) {
        if let Some(state) = self.state_mut() {
            state.set_sync_advanced_expanded(expanded);
        }
    }

    /// Whether the Updates page's "高级更新源设置" section is currently expanded.
    pub fn update_advanced_expanded(&self) -> bool {
        self.state_ref()
            .map(|s| s.update_advanced_expanded)
            .unwrap_or(false)
    }

    /// Expand or collapse the Updates page's "高级更新源设置" section.
    pub fn set_update_advanced_expanded(&mut self, expanded: bool) {
        if let Some(state) = self.state_mut() {
            state.set_update_advanced_expanded(expanded);
        }
    }

    /// Simulate a Per-Monitor-V2 DPI change (used by headless DPI scaling tests).
    pub fn simulate_dpi_change(&mut self, new_dpi: u32) {
        if let Some(state) = self.state_mut() {
            state.handle_dpi_changed(new_dpi, std::ptr::null());
        }
    }

    /// Inspect all created child controls (for headless UI verification).
    pub fn control_summary(&self) -> ControlSummary {
        let Some(state) = self.state_ref() else {
            return ControlSummary {
                main_hwnd_valid: false,
                tab_control_valid: false,
                overview_controls_count: 0,
                ime_controls_count: 0,
                dict_controls_count: 0,
                sync_controls_count: 0,
                history_controls_count: 0,
                update_controls_count: 0,
                all_controls_non_null: false,
            };
        };

        let nav = state.nav.all_hwnds();
        let ov = state.overview.all_hwnds();
        let im = state.ime.all_hwnds();
        let di = state.dicts.all_hwnds();
        let sy = state.sync.all_hwnds();
        let hi = state.history.all_hwnds();
        let up = state.updates.all_hwnds();

        let nav_valid =
            nav.iter().all(|&h| is_valid_hwnd(h)) && is_valid_hwnd(state.nav.btn_theme_toggle);
        let all_valid = is_valid_hwnd(self.hwnd)
            && nav_valid
            && is_valid_hwnd(state.lbl_status_bar)
            && ov.iter().all(|&h| is_valid_hwnd(h))
            && im.iter().all(|&h| is_valid_hwnd(h))
            && di.iter().all(|&h| is_valid_hwnd(h))
            && sy.iter().all(|&h| is_valid_hwnd(h))
            && hi.iter().all(|&h| is_valid_hwnd(h))
            && up.iter().all(|&h| is_valid_hwnd(h));

        ControlSummary {
            main_hwnd_valid: is_valid_hwnd(self.hwnd),
            tab_control_valid: nav_valid,
            overview_controls_count: ov.len(),
            ime_controls_count: im.len(),
            dict_controls_count: di.len(),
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
        // SAFETY: Exclusive `&mut self` guarantees no concurrent borrow of `WindowState`.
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
// Theme GDI Resources (Fonts & Brushes)
// ============================================================================

struct FontBundle {
    ui: HFONT,
    bold: HFONT,
    card_title: HFONT,
    page_title: HFONT,
    brand: HFONT,
    logo: HFONT,
    small: HFONT,
    eyebrow: HFONT,
    mono: HFONT,
}

impl FontBundle {
    fn create(dpi: u32) -> Self {
        Self {
            ui: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(14, dpi),
                FW_NORMAL.0 as i32,
            ),
            bold: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(14, dpi),
                FW_SEMIBOLD.0 as i32,
            ),
            card_title: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(15, dpi),
                FW_SEMIBOLD.0 as i32,
            ),
            page_title: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(20, dpi),
                FW_SEMIBOLD.0 as i32,
            ),
            brand: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(17, dpi),
                FW_BOLD.0 as i32,
            ),
            logo: make_font("Segoe UI", scale_for_dpi(18, dpi), FW_BOLD.0 as i32),
            small: make_font(
                "Microsoft YaHei UI",
                scale_for_dpi(12, dpi),
                FW_NORMAL.0 as i32,
            ),
            eyebrow: make_font("Segoe UI", scale_for_dpi(10, dpi), FW_BOLD.0 as i32),
            mono: make_font("Consolas", scale_for_dpi(13, dpi), FW_NORMAL.0 as i32),
        }
    }
}

impl Drop for FontBundle {
    fn drop(&mut self) {
        for f in [
            self.ui,
            self.bold,
            self.card_title,
            self.page_title,
            self.brand,
            self.logo,
            self.small,
            self.eyebrow,
            self.mono,
        ] {
            if !f.is_invalid() {
                // SAFETY: Each `HFONT` was created by `CreateFontW` and owned by `FontBundle`.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

struct ThemeBrushes {
    sidebar: HBRUSH,
    canvas: HBRUSH,
    card: HBRUSH,
    edit: HBRUSH,
}

impl ThemeBrushes {
    fn create(p: &AppPalette) -> Self {
        // SAFETY: Creating standard solid GDI brushes owned by `ThemeBrushes`.
        unsafe {
            Self {
                sidebar: CreateSolidBrush(COLORREF(p.sidebar)),
                canvas: CreateSolidBrush(COLORREF(p.bg)),
                card: CreateSolidBrush(COLORREF(p.card)),
                edit: CreateSolidBrush(COLORREF(p.edit_bg)),
            }
        }
    }
}

impl Drop for ThemeBrushes {
    fn drop(&mut self) {
        for b in [self.sidebar, self.canvas, self.card, self.edit] {
            if !b.is_invalid() {
                // SAFETY: Each brush is owned by `ThemeBrushes`.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonStyle {
    Primary,
    Secondary,
    SubtleDanger,
    NavItem(TabPage),
    ThemeToggle,
    SubTab(usize),
    ToggleSwitch,
    FilterChip,
    Link,
}

#[derive(Debug, Clone)]
struct CardSpec {
    rect: RECT,
    title: &'static str,
    status_dot: Option<u32>,
}

// ============================================================================
// Control Groups
// ============================================================================

struct NavControls {
    btn_overview: HWND,
    btn_ime: HWND,
    btn_dicts: HWND,
    btn_history: HWND,
    btn_sync: HWND,
    btn_updates: HWND,
    btn_theme_toggle: HWND,
}

impl NavControls {
    fn all_hwnds(&self) -> [HWND; 6] {
        [
            self.btn_overview,
            self.btn_ime,
            self.btn_dicts,
            self.btn_history,
            self.btn_sync,
            self.btn_updates,
        ]
    }
}

struct ImeControls {
    // Sub-tab bar
    btn_tab_general: HWND,
    btn_tab_appear: HWND,
    btn_tab_fuzzy: HWND,
    btn_tab_update: HWND,
    // Sub-tab 0: 常规与按键
    lbl_default_mode: HWND,
    cmb_default_mode: HWND,
    lbl_shift_mode: HWND,
    cmb_shift_mode: HWND,
    lbl_chinese_script: HWND,
    cmb_chinese_script: HWND,
    lbl_page_size: HWND,
    cmb_page_size: HWND,
    chk_shift_raw: HWND,
    chk_minus_equal_paging: HWND,
    chk_comma_paging: HWND,
    chk_bracket_select: HWND,
    chk_auto_word: HWND,
    chk_contextual_prediction: HWND,
    chk_ime_autostart: HWND,
    // Sub-tab 1: 外观与标点
    lbl_orientation: HWND,
    cmb_orientation: HWND,
    lbl_theme: HWND,
    cmb_theme: HWND,
    lbl_font_size: HWND,
    cmb_font_size: HWND,
    chk_show_comments: HWND,
    chk_show_mode_badge: HWND,
    chk_chinese_punct: HWND,
    chk_digit_punct: HWND,
    chk_auto_pair_punct: HWND,
    chk_en_punct_after_en: HWND,
    chk_mixed_en: HWND,
    chk_auto_promote_en: HWND,
    chk_inline_cap_en: HWND,
    chk_auto_space: HWND,
    // Sub-tab 2: 模糊音纠错
    chk_fuzzy_master: HWND,
    btn_fuzzy_southern: HWND,
    btn_fuzzy_all: HWND,
    btn_fuzzy_clear: HWND,
    chk_z_zh: HWND,
    chk_c_ch: HWND,
    chk_s_sh: HWND,
    chk_l_n: HWND,
    chk_f_h: HWND,
    chk_r_l: HWND,
    chk_k_g: HWND,
    chk_an_ang: HWND,
    chk_en_eng: HWND,
    chk_in_ing: HWND,
    chk_ian_iang: HWND,
    chk_uan_uang: HWND,
    chk_u_v: HWND,
    // Sub-tab 3: 软件更新
    lbl_settings_ver: HWND,
    lbl_settings_upd_status: HWND,
    chk_settings_auto_update: HWND,
    btn_settings_check_update: HWND,
    btn_settings_open_updates: HWND,
    btn_open_data_dir: HWND,
    // Persistent action bar
    btn_apply: HWND,
    btn_reset: HWND,
}

impl ImeControls {
    fn subtab_hwnds(&self) -> [HWND; 4] {
        [
            self.btn_tab_general,
            self.btn_tab_appear,
            self.btn_tab_fuzzy,
            self.btn_tab_update,
        ]
    }

    fn action_hwnds(&self) -> [HWND; 2] {
        [self.btn_apply, self.btn_reset]
    }

    fn general_hwnds(&self) -> [HWND; 15] {
        [
            self.lbl_default_mode,
            self.cmb_default_mode,
            self.lbl_shift_mode,
            self.cmb_shift_mode,
            self.lbl_chinese_script,
            self.cmb_chinese_script,
            self.lbl_page_size,
            self.cmb_page_size,
            self.chk_shift_raw,
            self.chk_minus_equal_paging,
            self.chk_comma_paging,
            self.chk_bracket_select,
            self.chk_auto_word,
            self.chk_contextual_prediction,
            self.chk_ime_autostart,
        ]
    }

    fn appearance_hwnds(&self) -> [HWND; 16] {
        [
            self.lbl_orientation,
            self.cmb_orientation,
            self.lbl_theme,
            self.cmb_theme,
            self.lbl_font_size,
            self.cmb_font_size,
            self.chk_show_comments,
            self.chk_show_mode_badge,
            self.chk_chinese_punct,
            self.chk_digit_punct,
            self.chk_auto_pair_punct,
            self.chk_en_punct_after_en,
            self.chk_mixed_en,
            self.chk_auto_promote_en,
            self.chk_inline_cap_en,
            self.chk_auto_space,
        ]
    }

    fn fuzzy_hwnds(&self) -> [HWND; 17] {
        [
            self.chk_fuzzy_master,
            self.btn_fuzzy_southern,
            self.btn_fuzzy_all,
            self.btn_fuzzy_clear,
            self.chk_z_zh,
            self.chk_c_ch,
            self.chk_s_sh,
            self.chk_l_n,
            self.chk_f_h,
            self.chk_r_l,
            self.chk_k_g,
            self.chk_an_ang,
            self.chk_en_eng,
            self.chk_in_ing,
            self.chk_ian_iang,
            self.chk_uan_uang,
            self.chk_u_v,
        ]
    }

    fn update_hwnds(&self) -> [HWND; 6] {
        [
            self.lbl_settings_ver,
            self.lbl_settings_upd_status,
            self.chk_settings_auto_update,
            self.btn_settings_check_update,
            self.btn_settings_open_updates,
            self.btn_open_data_dir,
        ]
    }

    fn all_hwnds(&self) -> Vec<HWND> {
        let mut v = Vec::with_capacity(56);
        v.extend_from_slice(&self.subtab_hwnds());
        v.extend_from_slice(&self.general_hwnds());
        v.extend_from_slice(&self.appearance_hwnds());
        v.extend_from_slice(&self.fuzzy_hwnds());
        v.extend_from_slice(&self.update_hwnds());
        v.extend_from_slice(&self.action_hwnds());
        v
    }
}

struct DictControls {
    lv_installed: HWND,
    btn_toggle: HWND,
    btn_priority: HWND,
    btn_remove: HWND,
    btn_import: HWND,
    chk_auto_update_dicts: HWND,
    btn_sync_dicts_now: HWND,
    lbl_manifest_url: HWND,
    edt_manifest_url: HWND,
    btn_refresh_remote: HWND,
    lv_remote: HWND,
    btn_install_remote: HWND,
    lbl_dict_hint: HWND,
}

impl DictControls {
    fn all_hwnds(&self) -> [HWND; 13] {
        [
            self.lv_installed,
            self.btn_toggle,
            self.btn_priority,
            self.btn_remove,
            self.btn_import,
            self.chk_auto_update_dicts,
            self.btn_sync_dicts_now,
            self.lbl_manifest_url,
            self.edt_manifest_url,
            self.btn_refresh_remote,
            self.lv_remote,
            self.btn_install_remote,
            self.lbl_dict_hint,
        ]
    }
}

struct OverviewControls {
    lbl_ime_status: HWND,
    lbl_ime_detail: HWND,
    btn_register_ime: HWND,
    btn_set_default_ime: HWND,
    btn_open_lang_settings: HWND,
    btn_unregister_ime: HWND,
    lbl_guide_lines: HWND,
    edt_typing_sandbox: HWND,
    lbl_daemon_status: HWND,
    lbl_daemon_detail: HWND,
    btn_toggle_daemon: HWND,
    btn_refresh_overview: HWND,
    chk_autostart: HWND,
}

impl OverviewControls {
    fn all_hwnds(&self) -> [HWND; 13] {
        [
            self.lbl_ime_status,
            self.lbl_ime_detail,
            self.btn_register_ime,
            self.btn_set_default_ime,
            self.btn_open_lang_settings,
            self.btn_unregister_ime,
            self.lbl_guide_lines,
            self.edt_typing_sandbox,
            self.lbl_daemon_status,
            self.lbl_daemon_detail,
            self.btn_toggle_daemon,
            self.btn_refresh_overview,
            self.chk_autostart,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CloudSetupMode {
    #[default]
    Deploy,
    Manual,
}

struct SyncControls {
    // Card 1: 1-Click Enable + Pairing QR
    lbl_sync_summary: HWND,
    lbl_sync_hint: HWND,
    btn_quick_enable_sync: HWND,
    btn_copy_pairing_uri: HWND,
    btn_import_pairing: HWND,
    btn_toggle_sync_adv: HWND,
    // Card 2: Cross-network Cloud Relay (TokenVane 2-tab style)
    btn_cloud_mode_deploy: HWND,
    btn_cloud_mode_manual: HWND,
    cmb_cf_method: HWND,
    lbl_cf_worker_name: HWND,
    edt_cf_worker_name: HWND,
    lbl_cf_token: HWND,
    edt_cf_token: HWND,
    btn_cf_deploy: HWND,
    lbl_cf_progress: HWND,
    lbl_relay_url: HWND,
    edt_relay_url: HWND,
    lbl_auth_secret: HWND,
    edt_auth_secret: HWND,
    btn_save_sync: HWND,
    // Card 3: Advanced Settings (collapsed by default)
    lbl_device_id: HWND,
    edt_device_id: HWND,
    lbl_secret: HWND,
    edt_secret: HWND,
    chk_show_secret: HWND,
    btn_gen_secret: HWND,
    btn_copy_secret: HWND,
    lbl_room: HWND,
    edt_room: HWND,
    lbl_room_id_preview: HWND,
    chk_lan_discovery: HWND,
    lbl_auth_mode: HWND,
    cmb_auth_mode: HWND,
    lbl_routing: HWND,
    cmb_routing: HWND,
    lbl_lan_port: HWND,
    edt_lan_port: HWND,
    btn_save_adv_sync: HWND,
}

impl SyncControls {
    fn always_visible_hwnds(&self) -> [HWND; 8] {
        [
            self.lbl_sync_summary,
            self.lbl_sync_hint,
            self.btn_quick_enable_sync,
            self.btn_copy_pairing_uri,
            self.btn_import_pairing,
            self.btn_toggle_sync_adv,
            self.btn_cloud_mode_deploy,
            self.btn_cloud_mode_manual,
        ]
    }

    fn deploy_hwnds(&self) -> [HWND; 7] {
        [
            self.cmb_cf_method,
            self.lbl_cf_worker_name,
            self.edt_cf_worker_name,
            self.lbl_cf_token,
            self.edt_cf_token,
            self.btn_cf_deploy,
            self.lbl_cf_progress,
        ]
    }

    fn manual_hwnds(&self) -> [HWND; 5] {
        [
            self.lbl_relay_url,
            self.edt_relay_url,
            self.lbl_auth_secret,
            self.edt_auth_secret,
            self.btn_save_sync,
        ]
    }

    fn advanced_hwnds(&self) -> [HWND; 18] {
        [
            self.lbl_device_id,
            self.edt_device_id,
            self.lbl_secret,
            self.edt_secret,
            self.chk_show_secret,
            self.btn_gen_secret,
            self.btn_copy_secret,
            self.lbl_room,
            self.edt_room,
            self.lbl_room_id_preview,
            self.chk_lan_discovery,
            self.lbl_auth_mode,
            self.cmb_auth_mode,
            self.lbl_routing,
            self.cmb_routing,
            self.lbl_lan_port,
            self.edt_lan_port,
            self.btn_save_adv_sync,
        ]
    }

    fn all_hwnds(&self) -> Vec<HWND> {
        let mut v = Vec::with_capacity(38);
        v.extend_from_slice(&self.always_visible_hwnds());
        v.extend_from_slice(&self.deploy_hwnds());
        v.extend_from_slice(&self.manual_hwnds());
        v.extend_from_slice(&self.advanced_hwnds());
        v
    }
}

struct UpdateControls {
    // Main card
    lbl_current_version: HWND,
    lbl_update_status: HWND,
    btn_check_updates: HWND,
    btn_download_install: HWND,
    chk_auto_updates: HWND,
    pb_download: HWND,
    lbl_sha256_status: HWND,
    edt_release_notes: HWND,
    btn_toggle_update_adv: HWND,
    // Advanced card (collapsed by default)
    lbl_github_repo: HWND,
    edt_github_repo: HWND,
    lbl_manifest_url: HWND,
    edt_manifest_url: HWND,
    chk_silent_update: HWND,
    btn_save_update_settings: HWND,
}

impl UpdateControls {
    fn main_hwnds(&self) -> [HWND; 9] {
        [
            self.lbl_current_version,
            self.lbl_update_status,
            self.btn_check_updates,
            self.btn_download_install,
            self.chk_auto_updates,
            self.pb_download,
            self.lbl_sha256_status,
            self.edt_release_notes,
            self.btn_toggle_update_adv,
        ]
    }

    fn advanced_hwnds(&self) -> [HWND; 6] {
        [
            self.lbl_github_repo,
            self.edt_github_repo,
            self.lbl_manifest_url,
            self.edt_manifest_url,
            self.chk_silent_update,
            self.btn_save_update_settings,
        ]
    }

    fn all_hwnds(&self) -> Vec<HWND> {
        let mut v = Vec::with_capacity(15);
        v.extend_from_slice(&self.main_hwnds());
        v.extend_from_slice(&self.advanced_hwnds());
        v
    }
}

#[derive(Default)]
struct WorkerResults {
    check_result: Option<Result<UpdateCheckResult, String>>,
    download_progress: Option<(u64, u64)>,
    download_result: Option<Result<PathBuf, String>>,
    ime_result: Option<Result<String, String>>,
    dict_manifest_result: Option<Result<DictSubscriptionManifest, String>>,
    dict_install_result: Option<Result<ActivePackRecord, String>>,
    dict_auto_sync_result: Option<Result<DictAutoSyncReport, String>>,
    cloud_provision_step: Option<ProvisionStep>,
    cloud_provision_result: Option<Result<ProvisionedWorkerArtifacts, String>>,
}

struct WindowState {
    hwnd: HWND,
    dpi: u32,
    is_dark: bool,
    palette: AppPalette,
    fonts: FontBundle,
    brushes: ThemeBrushes,
    config: AppWindowConfig,
    active_tab: TabPage,
    ime_subtab: usize,
    daemon_cfg: DaemonFileConfig,
    app_settings: AppSettings,
    ime_config: ImeConfig,
    active_dicts: ActiveDictManifest,
    effective_dicts: Vec<EffectivePackEntry>,
    remote_dict_packs: Vec<DictSubscriptionPack>,
    all_history: Vec<ClipboardHistoryEntry>,
    filtered_history: Vec<ClipboardHistoryEntry>,
    available_manifest: Option<ReleaseManifest>,
    worker_results: Arc<Mutex<WorkerResults>>,

    // Dynamic UI states
    ime_fully_ready: bool,
    ime_busy: bool,
    dict_busy: bool,
    dict_auto_sync_silent: bool,
    daemon_running: bool,
    sync_advanced_expanded: bool,
    sync_cloud_mode: CloudSetupMode,
    cloud_provision_busy: bool,
    sync_qr_matrix: Option<QrMatrix>,
    update_advanced_expanded: bool,

    // Computed layout geometry & springs for WM_PAINT
    sidebar_width: i32,
    hicon_brand: HICON,
    nav_pill_spring: Spring1D,
    subtab_x_spring: Spring1D,
    subtab_w_spring: Spring1D,
    last_anim_tick: Option<Instant>,
    switch_anims: Vec<(isize, Spring1D)>,
    inline_confirm: Option<(usize, String, Instant)>,
    visible_cards: Vec<CardSpec>,
    row_dividers: Vec<(i32, i32, i32)>,
    overview_well_rect: Option<RECT>,
    subtab_track_rect: Option<RECT>,
    sync_qr_rect: Option<RECT>,

    // Persistent controls
    nav: NavControls,
    lbl_status_bar: HWND,

    // Per-page controls
    overview: OverviewControls,
    ime: ImeControls,
    dicts: DictControls,
    history: HistoryControls,
    sync: SyncControls,
    updates: UpdateControls,
}

impl WindowState {
    fn build(
        hwnd: HWND,
        hinstance: HINSTANCE,
        dpi: u32,
        config: AppWindowConfig,
    ) -> Result<Self, UiError> {
        let daemon_cfg = DaemonFileConfig::load_or_default(&config.config_path).unwrap_or_default();
        let mut app_settings =
            AppSettings::load_or_default(&config.settings_path).unwrap_or_default();
        if let Some(ref override_url) = config.update_url_override {
            app_settings.update_manifest_url = Some(override_url.clone());
        }
        let is_dark = resolve_theme_dark(app_settings.app_theme);
        let palette = AppPalette::for_dark(is_dark);
        let fonts = FontBundle::create(dpi);
        let brushes = ThemeBrushes::create(&palette);
        let ime_config = load_ime_config(&ime_config_path_in(&config.data_dir)).unwrap_or_default();
        let active_dicts =
            load_active_dict_manifest(&dicts_active_path_in(&config.data_dir)).unwrap_or_default();

        // ---- Left Sidebar Navigation ----
        let nav = NavControls {
            btn_overview: create_owner_button(hwnd, hinstance, "开始使用", IDC_NAV_OVERVIEW, true)?,
            btn_ime: create_owner_button(hwnd, hinstance, "输入法设置", IDC_NAV_IME, true)?,
            btn_dicts: create_owner_button(hwnd, hinstance, "词库管理", IDC_NAV_DICTS, true)?,
            btn_history: create_owner_button(hwnd, hinstance, "剪贴板历史", IDC_NAV_HISTORY, true)?,
            btn_sync: create_owner_button(hwnd, hinstance, "多设备同步", IDC_NAV_SYNC, true)?,
            btn_updates: create_owner_button(hwnd, hinstance, "检查更新", IDC_NAV_UPDATES, true)?,
            btn_theme_toggle: create_owner_button(
                hwnd,
                hinstance,
                app_settings.app_theme.button_label(),
                IDC_BTN_THEME_TOGGLE,
                true,
            )?,
        };

        let lbl_status_bar = create_static(hwnd, hinstance, "就绪", 0, true)?;

        // ---- Page 1: 开始使用 (Overview) ----
        let edt_typing_sandbox =
            create_edit(hwnd, hinstance, "", false, false, IDC_EDT_TYPING_SANDBOX)?;
        set_cue_banner(
            edt_typing_sandbox,
            "切换到 TactInput 后，可在此直接打字体验（例如输入 nihao）...",
        );

        let overview = OverviewControls {
            lbl_ime_status: create_static(hwnd, hinstance, "正在检测系统输入法状态...", 0, false)?,
            lbl_ime_detail: create_static(hwnd, hinstance, "", 0, false)?,
            btn_register_ime: create_owner_button(
                hwnd,
                hinstance,
                "一键添加到系统输入法",
                IDC_BTN_REGISTER_IME,
                false,
            )?,
            btn_set_default_ime: create_owner_button(
                hwnd,
                hinstance,
                "设为默认输入法",
                IDC_BTN_SET_DEFAULT_IME,
                false,
            )?,
            btn_open_lang_settings: create_owner_button(
                hwnd,
                hinstance,
                "打开系统语言设置",
                IDC_BTN_OPEN_LANG_SETTINGS,
                false,
            )?,
            btn_unregister_ime: create_owner_button(
                hwnd,
                hinstance,
                "移除输入法",
                IDC_BTN_UNREGISTER_IME,
                false,
            )?,
            lbl_guide_lines: create_static(
                hwnd,
                hinstance,
                "Win + 空格   切换至「TactInput 拼音输入法」\r\n\
                 拼音 + 空格 / 1~9   选择候选词上屏\r\n\
                 轻按 Shift   中 / 英文输入快速切换\r\n\
                 Ctrl + Shift + V   呼出加密剪贴板历史浮窗",
                0,
                false,
            )?,
            edt_typing_sandbox,
            lbl_daemon_status: create_static(hwnd, hinstance, "正在检测后台同步服务...", 0, false)?,
            lbl_daemon_detail: create_static(hwnd, hinstance, "", 0, false)?,
            btn_toggle_daemon: create_owner_button(
                hwnd,
                hinstance,
                "启动服务",
                IDC_BTN_TOGGLE_DAEMON,
                false,
            )?,
            btn_refresh_overview: create_owner_button(
                hwnd,
                hinstance,
                "刷新状态",
                IDC_BTN_REFRESH_OVERVIEW,
                false,
            )?,
            chk_autostart: create_checkbox(hwnd, hinstance, "开机自动运行", IDC_CHK_AUTOSTART)?,
        };

        // ---- Page 2: 剪贴板历史 (History) ----
        let edt_search = create_edit(hwnd, hinstance, "", false, false, IDC_EDT_SEARCH)?;
        set_cue_banner(edt_search, "输入关键词搜索剪贴板记录...");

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
        // SAFETY: Setting full-row selection and subtle grid lines on valid ListView.
        unsafe {
            SendMessageW(
                lv_history,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM((LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize)),
            );
        }
        insert_listview_column(lv_history, 0, "#", scale_for_dpi(38, dpi));
        insert_listview_column(lv_history, 1, "来源设备", scale_for_dpi(130, dpi));
        insert_listview_column(lv_history, 2, "时间", scale_for_dpi(105, dpi));
        insert_listview_column(lv_history, 3, "内容预览", scale_for_dpi(320, dpi));

        let history = HistoryControls {
            lbl_search: create_static(hwnd, hinstance, "筛选：", 0, false)?,
            edt_search,
            btn_refresh_history: create_owner_button(
                hwnd,
                hinstance,
                "刷新",
                IDC_BTN_REFRESH_HISTORY,
                false,
            )?,
            lv_history,
            edt_preview: create_edit(hwnd, hinstance, "", false, true, 0)?,
            btn_copy_selected: create_owner_button(
                hwnd,
                hinstance,
                "复制选中内容",
                IDC_BTN_COPY_SELECTED,
                false,
            )?,
            btn_delete_selected: create_owner_button(
                hwnd,
                hinstance,
                "删除选中",
                IDC_BTN_DELETE_SELECTED,
                false,
            )?,
            btn_clear_history: create_owner_button(
                hwnd,
                hinstance,
                "清空全部",
                IDC_BTN_CLEAR_HISTORY,
                false,
            )?,
        };

        // ---- Page 3: 多设备同步 (Sync — TokenVane 极简一键同步 + Cloudflare 中继) ----
        let edt_relay_url = create_edit(hwnd, hinstance, "", false, false, IDC_EDT_RELAY_URL)?;
        set_cue_banner(edt_relay_url, "wss://tactinput-relay.xxx.workers.dev/ws");

        let edt_cf_worker_name =
            create_edit(hwnd, hinstance, "", false, false, IDC_EDT_CF_WORKER_NAME)?;
        set_cue_banner(edt_cf_worker_name, DEFAULT_WORKER_SCRIPT_NAME);

        let edt_cf_token = create_edit(hwnd, hinstance, "", true, false, IDC_EDT_CF_TOKEN)?;
        set_cue_banner(
            edt_cf_token,
            "粘贴 Cloudflare API 令牌（需要 Account:Read + Workers Scripts:Edit）",
        );

        let edt_auth_secret = create_edit(hwnd, hinstance, "", true, false, IDC_EDT_AUTH_SECRET)?;
        set_cue_banner(edt_auth_secret, "可选：中继 Bearer Token / HMAC 密钥");

        let cmb_cf_method = create_combobox(hwnd, hinstance, IDC_CMB_CF_METHOD)?;
        combo_add_string(cmb_cf_method, "Wrangler 浏览器一键授权（免填令牌）");
        combo_add_string(cmb_cf_method, "Cloudflare API 令牌自动部署");
        combo_set_cur_sel(cmb_cf_method, 0);

        let sync = SyncControls {
            lbl_sync_summary: create_static(
                hwnd,
                hinstance,
                "未配置同步密钥：点击「一键开启同步」自动生成密钥与配对二维码",
                0,
                false,
            )?,
            lbl_sync_hint: create_static(
                hwnd,
                hinstance,
                "同 Wi-Fi 下无需服务器即可发现并端到端加密同步；扫码或复制配对链接导入其他设备即可。",
                0,
                false,
            )?,
            btn_quick_enable_sync: create_owner_button(
                hwnd,
                hinstance,
                "一键开启同步",
                IDC_BTN_QUICK_ENABLE_SYNC,
                false,
            )?,
            btn_copy_pairing_uri: create_owner_button(
                hwnd,
                hinstance,
                "复制配对链接",
                IDC_BTN_COPY_PAIRING_URI,
                false,
            )?,
            btn_import_pairing: create_owner_button(
                hwnd,
                hinstance,
                "粘贴配对码导入",
                IDC_BTN_IMPORT_PAIRING,
                false,
            )?,
            btn_toggle_sync_adv: create_owner_button(
                hwnd,
                hinstance,
                "高级设置 ▸",
                IDC_BTN_TOGGLE_SYNC_ADV,
                false,
            )?,
            btn_cloud_mode_deploy: create_owner_button(
                hwnd,
                hinstance,
                "一键部署 Cloudflare 中继",
                IDC_BTN_CLOUD_MODE_DEPLOY,
                false,
            )?,
            btn_cloud_mode_manual: create_owner_button(
                hwnd,
                hinstance,
                "连接已有中继",
                IDC_BTN_CLOUD_MODE_MANUAL,
                false,
            )?,
            cmb_cf_method,
            lbl_cf_worker_name: create_static(hwnd, hinstance, "Worker 名称：", 0, false)?,
            edt_cf_worker_name,
            lbl_cf_token: create_static(hwnd, hinstance, "授权说明：", 0, false)?,
            edt_cf_token,
            btn_cf_deploy: create_owner_button(
                hwnd,
                hinstance,
                "一键部署并连接",
                IDC_BTN_CF_DEPLOY,
                false,
            )?,
            lbl_cf_progress: create_static(
                hwnd,
                hinstance,
                "免费部署个人专用 Zero-Knowledge 中继到您的 Cloudflare 账号。",
                0,
                false,
            )?,
            lbl_relay_url: create_static(hwnd, hinstance, "中继 URL：", 0, false)?,
            edt_relay_url,
            lbl_auth_secret: create_static(hwnd, hinstance, "访问令牌：", 0, false)?,
            edt_auth_secret,
            btn_save_sync: create_owner_button(
                hwnd,
                hinstance,
                "保存并连接中继",
                IDC_BTN_SAVE_SYNC,
                false,
            )?,
            lbl_device_id: create_static(hwnd, hinstance, "设备名称：", 0, false)?,
            edt_device_id: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_DEVICE_ID)?,
            lbl_secret: create_static(hwnd, hinstance, "同步密钥：", 0, false)?,
            edt_secret: create_edit(hwnd, hinstance, "", true, false, IDC_EDT_SECRET)?,
            chk_show_secret: create_checkbox(hwnd, hinstance, "显示", IDC_CHK_SHOW_SECRET)?,
            btn_gen_secret: create_owner_button(
                hwnd,
                hinstance,
                "随机生成",
                IDC_BTN_GEN_SECRET,
                false,
            )?,
            btn_copy_secret: create_owner_button(
                hwnd,
                hinstance,
                "复制密钥",
                IDC_BTN_COPY_SECRET,
                false,
            )?,
            lbl_room: create_static(hwnd, hinstance, "房间命名空间：", 0, false)?,
            edt_room: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_ROOM)?,
            lbl_room_id_preview: create_static(
                hwnd,
                hinstance,
                "派生房间 ID：请输入或生成同步密钥",
                0,
                false,
            )?,
            chk_lan_discovery: create_checkbox(
                hwnd,
                hinstance,
                "自动发现局域网设备（同 Wi-Fi 免配置直连）",
                IDC_CHK_LAN_DISCOVERY,
            )?,
            lbl_auth_mode: create_static(hwnd, hinstance, "认证方式：", 0, false)?,
            cmb_auth_mode: create_combobox(hwnd, hinstance, IDC_CMB_AUTH_MODE)?,
            lbl_routing: create_static(hwnd, hinstance, "路由策略：", 0, false)?,
            cmb_routing: create_combobox(hwnd, hinstance, IDC_CMB_ROUTING)?,
            lbl_lan_port: create_static(hwnd, hinstance, "局域网端口：", 0, false)?,
            edt_lan_port: create_edit(hwnd, hinstance, "0", false, false, IDC_EDT_LAN_PORT)?,
            btn_save_adv_sync: create_owner_button(
                hwnd,
                hinstance,
                "保存高级设置",
                IDC_BTN_SAVE_ADV_SYNC,
                false,
            )?,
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

        // ---- Page 4: 检查更新 (Updates) ----
        let pb_download = create_control(
            hwnd,
            hinstance,
            PROGRESS_CLASSW,
            "",
            WS_CHILD,
            WINDOW_EX_STYLE(0),
            0,
        )?;
        // SAFETY: Initializing progress bar range 0..100.
        unsafe {
            SendMessageW(
                pb_download,
                PBM_SETRANGE32,
                Some(WPARAM(0)),
                Some(LPARAM(100)),
            );
        }

        let edt_manifest_url =
            create_edit(hwnd, hinstance, "", false, false, IDC_EDT_MANIFEST_URL)?;
        set_cue_banner(edt_manifest_url, "留空则默认使用 GitHub Releases 官方源");

        let updates = UpdateControls {
            lbl_current_version: create_static(
                hwnd,
                hinstance,
                &format!("当前版本：v{}", config.current_version),
                0,
                false,
            )?,
            lbl_update_status: create_static(
                hwnd,
                hinstance,
                "点击「检查更新」获取最新官方版本",
                0,
                false,
            )?,
            btn_check_updates: create_owner_button(
                hwnd,
                hinstance,
                "检查更新",
                IDC_BTN_CHECK_UPDATES,
                false,
            )?,
            btn_download_install: create_owner_button(
                hwnd,
                hinstance,
                "立即下载并更新",
                IDC_BTN_DOWNLOAD_INSTALL,
                false,
            )?,
            chk_auto_updates: create_checkbox(
                hwnd,
                hinstance,
                "启动时自动检查更新",
                IDC_CHK_AUTO_UPDATES,
            )?,
            pb_download,
            lbl_sha256_status: create_static(hwnd, hinstance, "SHA-256 校验：待检查", 0, false)?,
            edt_release_notes: create_edit(hwnd, hinstance, "", false, true, 0)?,
            btn_toggle_update_adv: create_owner_button(
                hwnd,
                hinstance,
                "高级更新源设置 ▸",
                IDC_BTN_TOGGLE_UPDATE_ADV,
                false,
            )?,
            lbl_github_repo: create_static(hwnd, hinstance, "GitHub 仓库：", 0, false)?,
            edt_github_repo: create_edit(hwnd, hinstance, "", false, false, IDC_EDT_GITHUB_REPO)?,
            lbl_manifest_url: create_static(hwnd, hinstance, "自定义清单 URL：", 0, false)?,
            edt_manifest_url,
            chk_silent_update: create_checkbox(
                hwnd,
                hinstance,
                "静默更新 (--silent)",
                IDC_CHK_SILENT_UPDATE,
            )?,
            btn_save_update_settings: create_owner_button(
                hwnd,
                hinstance,
                "保存更新源",
                IDC_BTN_SAVE_UPDATE_SETTINGS,
                false,
            )?,
        };
        set_enabled(updates.btn_download_install, false);

        // ---- Page 5: 输入法设置 (ImeSettings - 4 sub-tabs) ----
        let cmb_default_mode = create_combobox(hwnd, hinstance, IDC_CMB_IME_DEFAULT_MODE)?;
        combo_add_string(cmb_default_mode, "中文 (默认)");
        combo_add_string(cmb_default_mode, "英文");

        let cmb_shift_mode = create_combobox(hwnd, hinstance, IDC_CMB_IME_SHIFT_MODE)?;
        combo_add_string(cmb_shift_mode, "短按 Shift");
        combo_add_string(cmb_shift_mode, "仅左 Shift");
        combo_add_string(cmb_shift_mode, "仅右 Shift");
        combo_add_string(cmb_shift_mode, "仅 Ctrl+Space");
        combo_add_string(cmb_shift_mode, "禁用切换快捷键");

        let cmb_chinese_script = create_combobox(hwnd, hinstance, IDC_CMB_IME_CHINESE_SCRIPT)?;
        combo_add_string(cmb_chinese_script, "简体中文 (默认)");
        combo_add_string(cmb_chinese_script, "繁体中文");

        let cmb_page_size = create_combobox(hwnd, hinstance, IDC_CMB_IME_PAGE_SIZE)?;
        for n in 1..=9 {
            combo_add_string(cmb_page_size, &format!("{n} 个/页"));
        }

        let cmb_orientation = create_combobox(hwnd, hinstance, IDC_CMB_IME_ORIENTATION)?;
        combo_add_string(cmb_orientation, "横排候选栏 (默认)");
        combo_add_string(cmb_orientation, "竖排候选栏");

        let cmb_theme = create_combobox(hwnd, hinstance, IDC_CMB_IME_THEME)?;
        combo_add_string(cmb_theme, "浅色主题 (默认)");
        combo_add_string(cmb_theme, "深色主题");
        combo_add_string(cmb_theme, "跟随 Windows 系统");

        let cmb_font_size = create_combobox(hwnd, hinstance, IDC_CMB_IME_FONT_SIZE)?;
        for pt in [12u8, 14, 16, 18, 20, 22, 24] {
            if pt == 16 {
                combo_add_string(cmb_font_size, "16 pt (默认)");
            } else {
                combo_add_string(cmb_font_size, &format!("{pt} pt"));
            }
        }

        let ime = ImeControls {
            btn_tab_general: create_owner_button(
                hwnd,
                hinstance,
                "常规与按键",
                IDC_BTN_IME_TAB_GENERAL,
                false,
            )?,
            btn_tab_appear: create_owner_button(
                hwnd,
                hinstance,
                "外观与标点",
                IDC_BTN_IME_TAB_APPEAR,
                false,
            )?,
            btn_tab_fuzzy: create_owner_button(
                hwnd,
                hinstance,
                "模糊音纠错",
                IDC_BTN_IME_TAB_FUZZY,
                false,
            )?,
            btn_tab_update: create_owner_button(
                hwnd,
                hinstance,
                "软件更新",
                IDC_BTN_IME_TAB_UPDATE,
                false,
            )?,
            lbl_default_mode: create_static(hwnd, hinstance, "默认输入模式：", 0, false)?,
            cmb_default_mode,
            lbl_shift_mode: create_static(hwnd, hinstance, "中英切换热键：", 0, false)?,
            cmb_shift_mode,
            lbl_chinese_script: create_static(hwnd, hinstance, "简繁输出模式：", 0, false)?,
            cmb_chinese_script,
            lbl_page_size: create_static(hwnd, hinstance, "每页候选词数：", 0, false)?,
            cmb_page_size,
            chk_shift_raw: create_toggle_switch(
                hwnd,
                hinstance,
                "Shift 切换中英文时将当前拼音上屏",
                IDC_CHK_IME_SHIFT_RAW,
            )?,
            chk_minus_equal_paging: create_toggle_switch(
                hwnd,
                hinstance,
                "使用减号 / 等号键 ( - / = ) 翻页",
                IDC_CHK_IME_MINUS_PAGING,
            )?,
            chk_comma_paging: create_toggle_switch(
                hwnd,
                hinstance,
                "使用逗号 / 句号键 ( , / . ) 翻页",
                IDC_CHK_IME_COMMA_PAGING,
            )?,
            chk_bracket_select: create_toggle_switch(
                hwnd,
                hinstance,
                "使用方括号键 ( [ / ] ) 以词定字",
                IDC_CHK_IME_BRACKET_SELECT,
            )?,
            chk_auto_word: create_toggle_switch(
                hwnd,
                hinstance,
                "连续自造词自动学习记忆并 E2EE 同步",
                IDC_CHK_IME_AUTO_WORD,
            )?,
            chk_contextual_prediction: create_toggle_switch(
                hwnd,
                hinstance,
                "上下文智能预测与领域词库动态联想（纯离线）",
                IDC_CHK_IME_CONTEXTUAL,
            )?,
            chk_ime_autostart: create_toggle_switch(
                hwnd,
                hinstance,
                "登录 Windows 时自动启动 TactInput 后台服务",
                IDC_CHK_IME_AUTOSTART,
            )?,
            lbl_orientation: create_static(hwnd, hinstance, "候选栏方向：", 0, false)?,
            cmb_orientation,
            lbl_theme: create_static(hwnd, hinstance, "候选栏配色：", 0, false)?,
            cmb_theme,
            lbl_font_size: create_static(hwnd, hinstance, "候选字体大小：", 0, false)?,
            cmb_font_size,
            chk_show_comments: create_toggle_switch(
                hwnd,
                hinstance,
                "显示候选词拼音注解 / 中英提示",
                IDC_CHK_IME_SHOW_COMMENTS,
            )?,
            chk_show_mode_badge: create_toggle_switch(
                hwnd,
                hinstance,
                "显示「中 / EN」状态角标",
                IDC_CHK_IME_SHOW_BADGE,
            )?,
            chk_chinese_punct: create_toggle_switch(
                hwnd,
                hinstance,
                "中文全角标点与引号 (Ctrl+.)",
                IDC_CHK_IME_CHINESE_PUNCT,
            )?,
            chk_digit_punct: create_toggle_switch(
                hwnd,
                hinstance,
                "数字后智能半角小数点/冒号",
                IDC_CHK_IME_DIGIT_PUNCT,
            )?,
            chk_auto_pair_punct: create_toggle_switch(
                hwnd,
                hinstance,
                "自动补全成对引号和括号 (“”/（）/【】)",
                IDC_CHK_IME_AUTO_PAIR_PUNCT,
            )?,
            chk_en_punct_after_en: create_toggle_switch(
                hwnd,
                hinstance,
                "英文词后标点自动半角",
                IDC_CHK_IME_EN_PUNCT,
            )?,
            chk_mixed_en: create_toggle_switch(
                hwnd,
                hinstance,
                "启用智能中英文混输联想",
                IDC_CHK_IME_MIXED_EN,
            )?,
            chk_auto_promote_en: create_toggle_switch(
                hwnd,
                hinstance,
                "非拼音字母输入置顶英文候选",
                IDC_CHK_IME_AUTO_PROMOTE_EN,
            )?,
            chk_inline_cap_en: create_toggle_switch(
                hwnd,
                hinstance,
                "Shift+大写字母临时输英文",
                IDC_CHK_IME_INLINE_EN,
            )?,
            chk_auto_space: create_toggle_switch(
                hwnd,
                hinstance,
                "中英文混排自动插半角空格",
                IDC_CHK_IME_AUTO_SPACE,
            )?,
            chk_fuzzy_master: create_toggle_switch(
                hwnd,
                hinstance,
                "启用模糊音纠错（精确拼写始终优先）",
                IDC_CHK_IME_FUZZY_MASTER,
            )?,
            btn_fuzzy_southern: create_owner_button(
                hwnd,
                hinstance,
                "南方常用预设",
                IDC_BTN_IME_FUZZY_SOUTH,
                false,
            )?,
            btn_fuzzy_all: create_owner_button(
                hwnd,
                hinstance,
                "全部开启",
                IDC_BTN_IME_FUZZY_ALL,
                false,
            )?,
            btn_fuzzy_clear: create_owner_button(
                hwnd,
                hinstance,
                "全部关闭",
                IDC_BTN_IME_FUZZY_CLEAR,
                false,
            )?,
            chk_z_zh: create_filter_chip(hwnd, hinstance, "z = zh", IDC_CHK_IME_FZ_ZH)?,
            chk_c_ch: create_filter_chip(hwnd, hinstance, "c = ch", IDC_CHK_IME_FZ_CH)?,
            chk_s_sh: create_filter_chip(hwnd, hinstance, "s = sh", IDC_CHK_IME_FZ_SH)?,
            chk_l_n: create_filter_chip(hwnd, hinstance, "l = n", IDC_CHK_IME_FZ_NL)?,
            chk_f_h: create_filter_chip(hwnd, hinstance, "f = h", IDC_CHK_IME_FZ_FH)?,
            chk_r_l: create_filter_chip(hwnd, hinstance, "r = l", IDC_CHK_IME_FZ_RL)?,
            chk_k_g: create_filter_chip(hwnd, hinstance, "k = g", IDC_CHK_IME_FZ_KG)?,
            chk_an_ang: create_filter_chip(hwnd, hinstance, "an = ang", IDC_CHK_IME_FZ_AN)?,
            chk_en_eng: create_filter_chip(hwnd, hinstance, "en = eng", IDC_CHK_IME_FZ_EN)?,
            chk_in_ing: create_filter_chip(hwnd, hinstance, "in = ing", IDC_CHK_IME_FZ_IN)?,
            chk_ian_iang: create_filter_chip(hwnd, hinstance, "ian = iang", IDC_CHK_IME_FZ_IAN)?,
            chk_uan_uang: create_filter_chip(hwnd, hinstance, "uan = uang", IDC_CHK_IME_FZ_UAN)?,
            chk_u_v: create_filter_chip(hwnd, hinstance, "u = ü", IDC_CHK_IME_FZ_UV)?,
            lbl_settings_ver: create_static(
                hwnd,
                hinstance,
                &format!("当前软件版本：v{}", config.current_version),
                0,
                false,
            )?,
            lbl_settings_upd_status: create_static(
                hwnd,
                hinstance,
                "更新状态：点击「立即检查更新」检测官方版本",
                0,
                false,
            )?,
            chk_settings_auto_update: create_toggle_switch(
                hwnd,
                hinstance,
                "启动 TactInput 时自动检查软件更新",
                IDC_CHK_IME_AUTO_UPDATE,
            )?,
            btn_settings_check_update: create_owner_button(
                hwnd,
                hinstance,
                "立即检查更新",
                IDC_BTN_IME_CHECK_UPDATE,
                false,
            )?,
            btn_settings_open_updates: create_owner_button(
                hwnd,
                hinstance,
                "前往更新详情与下载页",
                IDC_BTN_IME_OPEN_UPDATES,
                false,
            )?,
            btn_open_data_dir: create_owner_button(
                hwnd,
                hinstance,
                "打开配置数据目录",
                IDC_BTN_IME_OPEN_DATA_DIR,
                false,
            )?,
            btn_apply: create_owner_button(
                hwnd,
                hinstance,
                "保存并立即生效",
                IDC_BTN_IME_APPLY,
                false,
            )?,
            btn_reset: create_owner_button(hwnd, hinstance, "恢复默认", IDC_BTN_IME_RESET, false)?,
        };

        // ---- Page 6: 词库管理 (DictManager) ----
        let lv_installed = create_control(
            hwnd,
            hinstance,
            WC_LISTVIEWW,
            "",
            WS_CHILD
                | WS_BORDER
                | WS_TABSTOP
                | WINDOW_STYLE(LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS),
            WS_EX_CLIENTEDGE,
            IDC_LV_DICTS_INSTALLED,
        )?;
        unsafe {
            SendMessageW(
                lv_installed,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM((LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize)),
            );
        }
        insert_listview_column(lv_installed, 0, "词库名称", scale_for_dpi(180, dpi));
        insert_listview_column(lv_installed, 1, "分类/来源", scale_for_dpi(90, dpi));
        insert_listview_column(lv_installed, 2, "词条数", scale_for_dpi(80, dpi));
        insert_listview_column(lv_installed, 3, "权重", scale_for_dpi(90, dpi));
        insert_listview_column(lv_installed, 4, "状态", scale_for_dpi(80, dpi));

        let lv_remote = create_control(
            hwnd,
            hinstance,
            WC_LISTVIEWW,
            "",
            WS_CHILD
                | WS_BORDER
                | WS_TABSTOP
                | WINDOW_STYLE(LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS),
            WS_EX_CLIENTEDGE,
            IDC_LV_DICTS_REMOTE,
        )?;
        unsafe {
            SendMessageW(
                lv_remote,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM((LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize)),
            );
        }
        insert_listview_column(lv_remote, 0, "词库包", scale_for_dpi(170, dpi));
        insert_listview_column(lv_remote, 1, "版本", scale_for_dpi(72, dpi));
        insert_listview_column(lv_remote, 2, "词条数", scale_for_dpi(78, dpi));
        insert_listview_column(lv_remote, 3, "许可", scale_for_dpi(96, dpi));
        insert_listview_column(lv_remote, 4, "安装状态", scale_for_dpi(98, dpi));

        let edt_dict_url = create_edit(
            hwnd,
            hinstance,
            &default_dict_manifest_url(),
            false,
            false,
            IDC_EDT_DICT_MANIFEST_URL,
        )?;
        set_cue_banner(edt_dict_url, "输入静态 dict-manifest.json 订阅地址...");

        let dicts = DictControls {
            lv_installed,
            btn_toggle: create_owner_button(
                hwnd,
                hinstance,
                "启用 / 停用",
                IDC_BTN_DICT_TOGGLE,
                false,
            )?,
            btn_priority: create_owner_button(
                hwnd,
                hinstance,
                "切换权重",
                IDC_BTN_DICT_PRIORITY,
                false,
            )?,
            btn_remove: create_owner_button(
                hwnd,
                hinstance,
                "删除词库",
                IDC_BTN_DICT_REMOVE,
                false,
            )?,
            btn_import: create_owner_button(
                hwnd,
                hinstance,
                "导入本地词库 (.scel/.yaml/.txt)",
                IDC_BTN_DICT_IMPORT,
                false,
            )?,
            chk_auto_update_dicts: create_toggle_switch(
                hwnd,
                hinstance,
                "启动及后台自动同步更新内置与订阅词库",
                IDC_CHK_DICT_AUTO_UPDATE,
            )?,
            btn_sync_dicts_now: create_owner_button(
                hwnd,
                hinstance,
                "立即同步词库",
                IDC_BTN_DICT_SYNC_NOW,
                false,
            )?,
            lbl_manifest_url: create_static(hwnd, hinstance, "静态订阅源：", 0, false)?,
            edt_manifest_url: edt_dict_url,
            btn_refresh_remote: create_owner_button(
                hwnd,
                hinstance,
                "刷新列表",
                IDC_BTN_DICT_REFRESH_REMOTE,
                false,
            )?,
            lv_remote,
            btn_install_remote: create_owner_button(
                hwnd,
                hinstance,
                "下载并校验安装",
                IDC_BTN_DICT_INSTALL_REMOTE,
                false,
            )?,
            lbl_dict_hint: create_static(
                hwnd,
                hinstance,
                "内置基础词库 (base_zh + base_en) 已就绪；扩展词库采用不可变 mmap 原子热更新。",
                0,
                false,
            )?,
        };

        let initial_tab = config.initial_tab;
        let hicon_brand = unsafe { load_brand_header_icon(hinstance, scale_for_dpi(36, dpi)) };
        let initial_nav_y = nav_item_y_for_tab(initial_tab, dpi) as f32;
        let state = Self {
            hwnd,
            dpi,
            is_dark,
            palette,
            fonts,
            brushes,
            config,
            active_tab: initial_tab,
            ime_subtab: 0,
            daemon_cfg,
            app_settings,
            ime_config,
            active_dicts,
            effective_dicts: Vec::new(),
            remote_dict_packs: Vec::new(),
            all_history: Vec::new(),
            filtered_history: Vec::new(),
            available_manifest: None,
            worker_results: Arc::new(Mutex::new(WorkerResults::default())),
            ime_fully_ready: false,
            ime_busy: false,
            dict_busy: false,
            dict_auto_sync_silent: false,
            daemon_running: false,
            sync_advanced_expanded: false,
            sync_cloud_mode: CloudSetupMode::Deploy,
            cloud_provision_busy: false,
            sync_qr_matrix: None,
            update_advanced_expanded: false,
            sidebar_width: scale_for_dpi(210, dpi),
            hicon_brand,
            nav_pill_spring: Spring1D::new_settled(initial_nav_y, SpringParams::GENTLE),
            subtab_x_spring: Spring1D::new_settled(0.0, SpringParams::GENTLE),
            subtab_w_spring: Spring1D::new_settled(100.0, SpringParams::GENTLE),
            last_anim_tick: None,
            switch_anims: Vec::new(),
            inline_confirm: None,
            visible_cards: Vec::new(),
            row_dividers: Vec::new(),
            overview_well_rect: None,
            subtab_track_rect: None,
            sync_qr_rect: None,
            nav,
            lbl_status_bar,
            overview,
            ime,
            dicts,
            history,
            sync,
            updates,
        };
        state.apply_fonts();
        Ok(state)
    }

    fn apply_fonts(&self) {
        set_font(self.lbl_status_bar, self.fonts.small);
        for h in self.nav.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.nav.btn_theme_toggle, self.fonts.small);

        for h in self.overview.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.overview.lbl_ime_status, self.fonts.bold);
        set_font(self.overview.lbl_ime_detail, self.fonts.small);
        set_font(self.overview.lbl_daemon_status, self.fonts.bold);
        set_font(self.overview.lbl_daemon_detail, self.fonts.small);

        for h in self.history.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.history.edt_preview, self.fonts.mono);

        for h in self.sync.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.sync.lbl_sync_summary, self.fonts.bold);
        set_font(self.sync.lbl_sync_hint, self.fonts.small);
        set_font(self.sync.lbl_cf_progress, self.fonts.small);
        set_font(self.sync.lbl_room_id_preview, self.fonts.mono);

        for h in self.updates.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.updates.lbl_current_version, self.fonts.bold);
        set_font(self.updates.lbl_sha256_status, self.fonts.mono);

        for h in self.ime.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.ime.lbl_settings_ver, self.fonts.bold);
        for h in self.dicts.all_hwnds() {
            set_font(h, self.fonts.ui);
        }
        set_font(self.dicts.lbl_dict_hint, self.fonts.small);
    }

    fn apply_theme(&mut self) {
        let is_dark = resolve_theme_dark(self.app_settings.app_theme);
        self.is_dark = is_dark;
        self.palette = AppPalette::for_dark(is_dark);
        self.brushes = ThemeBrushes::create(&self.palette);
        apply_win11_caption(self.hwnd, is_dark, self.palette.bg, self.palette.ink);
        set_text(
            self.nav.btn_theme_toggle,
            self.app_settings.app_theme.button_label(),
        );

        let lv_bg = self.palette.surface_raised;
        let lv_fg = self.palette.ink;
        for lv in [
            self.history.lv_history,
            self.dicts.lv_installed,
            self.dicts.lv_remote,
        ] {
            if is_valid_hwnd(lv) {
                // SAFETY: Standard Win32 `SysListView32` background/text color messages.
                unsafe {
                    SendMessageW(
                        lv,
                        LVM_SETBKCOLOR,
                        Some(WPARAM(0)),
                        Some(LPARAM(lv_bg as isize)),
                    );
                    SendMessageW(
                        lv,
                        LVM_SETTEXTBKCOLOR,
                        Some(WPARAM(0)),
                        Some(LPARAM(lv_bg as isize)),
                    );
                    SendMessageW(
                        lv,
                        LVM_SETTEXTCOLOR,
                        Some(WPARAM(0)),
                        Some(LPARAM(lv_fg as isize)),
                    );
                    let _ = InvalidateRect(Some(lv), None, true);
                }
            }
        }

        self.layout();
        for h in self.nav.all_hwnds() {
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        for h in self
            .overview
            .all_hwnds()
            .into_iter()
            .chain(self.ime.all_hwnds())
            .chain(self.dicts.all_hwnds())
            .chain(self.history.all_hwnds())
            .chain(self.sync.all_hwnds())
            .chain(self.updates.all_hwnds())
            .chain([self.nav.btn_theme_toggle, self.lbl_status_bar])
        {
            if is_valid_hwnd(h) {
                unsafe {
                    let _ = InvalidateRect(Some(h), None, true);
                }
            }
        }
        self.invalidate();
    }

    fn populate_initial_data(&mut self) {
        // Sync settings from `config.json`.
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
        self.sync_cloud_mode = if self
            .daemon_cfg
            .relay
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            CloudSetupMode::Manual
        } else {
            CloudSetupMode::Deploy
        };
        self.update_room_id_preview();
        self.refresh_sync_qr_and_summary();

        // Update settings from `app_settings.json`.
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
        set_checked(
            self.ime.chk_settings_auto_update,
            self.app_settings.auto_check_updates,
        );
        set_checked(self.updates.chk_silent_update, false);
        set_checked(
            self.dicts.chk_auto_update_dicts,
            self.app_settings.auto_update_dicts,
        );
        if let Some(ref custom_dict_url) = self.app_settings.dict_manifest_url {
            if !custom_dict_url.trim().is_empty() {
                set_text(self.dicts.edt_manifest_url, custom_dict_url);
            }
        }

        self.sync_ime_controls_from_config();
        self.refresh_dict_installed_list();
        self.refresh_overview();
    }

    fn set_sync_advanced_expanded(&mut self, expanded: bool) {
        self.sync_advanced_expanded = expanded;
        set_text(
            self.sync.btn_toggle_sync_adv,
            if expanded {
                "高级设置 ▾"
            } else {
                "高级设置 ▸"
            },
        );
        self.update_visibility();
        self.layout();
        self.invalidate();
    }

    fn set_update_advanced_expanded(&mut self, expanded: bool) {
        self.update_advanced_expanded = expanded;
        set_text(
            self.updates.btn_toggle_update_adv,
            if expanded {
                "高级更新源设置 ▾"
            } else {
                "高级更新源设置 ▸"
            },
        );
        self.update_visibility();
        self.layout();
        self.invalidate();
    }

    fn select_tab(&mut self, tab: TabPage) {
        let prev_tab = self.active_tab;
        self.active_tab = tab;
        let to_y = nav_item_y_for_tab(tab, self.dpi) as f32;
        if prev_tab != tab && system_animations_enabled() {
            if (self.nav_pill_spring.value() - to_y).abs() > 0.5 {
                self.nav_pill_spring.set_target(to_y);
                self.last_anim_tick.get_or_insert_with(Instant::now);
                self.ensure_anim_timer();
            } else {
                self.nav_pill_spring.snap(to_y);
            }
        } else {
            self.nav_pill_spring.snap(to_y);
        }
        self.update_visibility();
        if tab == TabPage::Overview {
            self.refresh_overview();
        } else if tab == TabPage::History {
            self.refresh_history();
        } else if tab == TabPage::ImeSettings {
            if let Ok(cfg) = load_ime_config(&ime_config_path_in(&self.config.data_dir)) {
                self.ime_config = cfg;
            }
            self.sync_ime_controls_from_config();
        } else if tab == TabPage::DictManager {
            if let Ok(m) = load_active_dict_manifest(&dicts_active_path_in(&self.config.data_dir)) {
                self.active_dicts = m;
            }
            self.refresh_dict_installed_list();
        }
        self.layout();
        for h in self.nav.all_hwnds() {
            // SAFETY: Repainting sidebar nav buttons so active indicator updates immediately.
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        self.invalidate();
    }

    fn current_nav_pill_y(&self) -> f32 {
        self.nav_pill_spring.value()
    }

    fn current_switch_t(&self, hwnd: HWND, checked: bool) -> f32 {
        let key = hwnd.0 as isize;
        if let Some((_, spring)) = self.switch_anims.iter().find(|(k, _)| *k == key) {
            spring.value()
        } else if checked {
            1.0
        } else {
            0.0
        }
    }

    fn start_switch_anim(&mut self, hwnd: HWND, new_checked: bool) {
        let to_t = if new_checked { 1.0 } else { 0.0 };
        if !system_animations_enabled() {
            self.switch_anims.retain(|(k, _)| *k != hwnd.0 as isize);
            return;
        }
        let from_t = self.current_switch_t(hwnd, !new_checked);
        let key = hwnd.0 as isize;
        let mut spring = self
            .switch_anims
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| Spring1D::new_settled(from_t, SpringParams::GENTLE));
        spring.set_target(to_t);
        self.switch_anims.retain(|(k, _)| *k != key);
        self.switch_anims.push((key, spring));
        self.last_anim_tick.get_or_insert_with(Instant::now);
        self.ensure_anim_timer();
    }

    fn trigger_inline_confirm(&mut self, control_id: usize, label: &str) {
        let prev_id = self.inline_confirm.as_ref().map(|(id, _, _)| *id);
        self.inline_confirm = Some((control_id, label.to_string(), Instant::now()));
        if let Some(old_id) = prev_id.filter(|&old| old != control_id) {
            if let Some(h) = self.control_hwnd_by_id(old_id) {
                unsafe {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
        }
        if let Some(h) = self.control_hwnd_by_id(control_id) {
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        self.ensure_anim_timer();
    }

    fn active_confirm_label(&self, control_id: usize) -> Option<&str> {
        let (id, text, started) = self.inline_confirm.as_ref()?;
        if *id == control_id && started.elapsed().as_secs_f32() < INLINE_CONFIRM_SECS {
            Some(text.as_str())
        } else {
            None
        }
    }

    fn control_hwnd_by_id(&self, control_id: usize) -> Option<HWND> {
        match control_id {
            IDC_BTN_IME_APPLY => Some(self.ime.btn_apply),
            IDC_BTN_COPY_SECRET => Some(self.sync.btn_copy_secret),
            IDC_BTN_COPY_PAIRING_URI => Some(self.sync.btn_copy_pairing_uri),
            IDC_BTN_SAVE_SYNC => Some(self.sync.btn_save_sync),
            IDC_BTN_SAVE_ADV_SYNC => Some(self.sync.btn_save_adv_sync),
            IDC_BTN_SAVE_UPDATE_SETTINGS => Some(self.updates.btn_save_update_settings),
            _ => None,
        }
    }

    fn ensure_anim_timer(&self) {
        // SAFETY: `self.hwnd` is valid on this UI thread.
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_UI_ANIM, ANIM_TICK_MS, None);
        }
    }

    fn tick_animations(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_anim_tick
            .map(|prev| now.duration_since(prev).as_secs_f32())
            .unwrap_or(1.0 / 60.0);
        self.last_anim_tick = Some(now);

        let mut any_active = false;

        if !self.nav_pill_spring.is_settled() {
            let moving = self.nav_pill_spring.step(dt);
            any_active |= moving;
            for h in self.nav.all_hwnds() {
                // SAFETY: Repainting sidebar nav buttons smoothly without touching canvas.
                unsafe {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
        }

        let subtab_moving_x = !self.subtab_x_spring.is_settled() && self.subtab_x_spring.step(dt);
        let subtab_moving_w = !self.subtab_w_spring.is_settled() && self.subtab_w_spring.step(dt);
        if subtab_moving_x || subtab_moving_w {
            any_active = true;
            for h in self.ime.subtab_hwnds() {
                unsafe {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
        }

        if !self.switch_anims.is_empty() {
            let mut expired = Vec::new();
            let mut active_hwnds = Vec::new();
            for (idx, (key, spring)) in self.switch_anims.iter_mut().enumerate() {
                active_hwnds.push(HWND(*key as *mut c_void));
                if !spring.step(dt) {
                    expired.push(idx);
                } else {
                    any_active = true;
                }
            }
            for idx in expired.into_iter().rev() {
                self.switch_anims.remove(idx);
            }
            for h in active_hwnds {
                if is_valid_hwnd(h) {
                    // SAFETY: Repainting only the animating toggle switch HWND.
                    unsafe {
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                }
            }
        }

        if let Some((confirm_id, _, started)) = self.inline_confirm {
            if now.duration_since(started).as_secs_f32() >= INLINE_CONFIRM_SECS {
                self.inline_confirm = None;
                if let Some(h) = self.control_hwnd_by_id(confirm_id) {
                    unsafe {
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                }
            } else {
                any_active = true;
            }
        }

        if !any_active {
            self.last_anim_tick = None;
            // SAFETY: Zero idle CPU once micro-animations & confirmation dwell finish.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_UI_ANIM);
            }
        }
    }

    fn select_ime_subtab(&mut self, idx: usize) {
        let prev = self.ime_subtab;
        self.ime_subtab = idx.min(3);
        self.update_visibility();
        self.layout();
        if let Some((target_x, target_w)) = self.subtab_slot_geometry(self.ime_subtab) {
            if prev != self.ime_subtab && system_animations_enabled() {
                self.subtab_x_spring.set_target(target_x as f32);
                self.subtab_w_spring.set_target(target_w as f32);
                self.last_anim_tick.get_or_insert_with(Instant::now);
                self.ensure_anim_timer();
            } else {
                self.subtab_x_spring.snap(target_x as f32);
                self.subtab_w_spring.snap(target_w as f32);
            }
        }
        for h in self.ime.subtab_hwnds() {
            // SAFETY: Repainting sub-tab buttons to reflect active selection.
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        self.invalidate();
    }

    fn subtab_slot_geometry(&self, idx: usize) -> Option<(i32, i32)> {
        let track = self.subtab_track_rect?;
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let cw = track.right - track.left;
        let track_pad = s(4);
        let tab_gap = s(6);
        let tab_w = ((cw - track_pad * 2 - tab_gap * 3) / 4).max(s(84));
        let x = track.left + track_pad + (tab_w + tab_gap) * (idx.min(3) as i32);
        Some((x, tab_w))
    }

    fn update_visibility(&self) {
        let show_ov = self.active_tab == TabPage::Overview;
        let show_im = self.active_tab == TabPage::ImeSettings;
        let show_di = self.active_tab == TabPage::DictManager;
        let show_hi = self.active_tab == TabPage::History;
        let show_sy = self.active_tab == TabPage::Sync;
        let show_up = self.active_tab == TabPage::Updates;

        for h in self.overview.all_hwnds() {
            show_control(h, show_ov);
        }
        for h in self.ime.subtab_hwnds() {
            show_control(h, show_im);
        }
        for h in self.ime.action_hwnds() {
            show_control(h, show_im);
        }
        for h in self.ime.general_hwnds() {
            show_control(h, show_im && self.ime_subtab == 0);
        }
        for h in self.ime.appearance_hwnds() {
            show_control(h, show_im && self.ime_subtab == 1);
        }
        for h in self.ime.fuzzy_hwnds() {
            show_control(h, show_im && self.ime_subtab == 2);
        }
        for h in self.ime.update_hwnds() {
            show_control(h, show_im && self.ime_subtab == 3);
        }
        for h in self.dicts.all_hwnds() {
            show_control(h, show_di);
        }
        for h in self.history.all_hwnds() {
            show_control(h, show_hi);
        }
        for h in self.sync.always_visible_hwnds() {
            show_control(h, show_sy);
        }
        let show_deploy = show_sy && self.sync_cloud_mode == CloudSetupMode::Deploy;
        let show_cf_token_edit = show_deploy && combo_get_cur_sel(self.sync.cmb_cf_method) == 1;
        for h in self.sync.deploy_hwnds() {
            let vis = if h == self.sync.edt_cf_token || h == self.sync.lbl_cf_token {
                show_cf_token_edit
            } else {
                show_deploy
            };
            show_control(h, vis);
        }
        let show_manual = show_sy && self.sync_cloud_mode == CloudSetupMode::Manual;
        for h in self.sync.manual_hwnds() {
            show_control(h, show_manual);
        }
        for h in self.sync.advanced_hwnds() {
            show_control(h, show_sy && self.sync_advanced_expanded);
        }
        for h in self.updates.main_hwnds() {
            show_control(h, show_up);
        }
        for h in self.updates.advanced_hwnds() {
            show_control(h, show_up && self.update_advanced_expanded);
        }
    }

    fn layout(&mut self) {
        let mut client = RECT::default();
        // SAFETY: Reading client area of valid main window.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let cw = (client.right - client.left).max(480);
        let ch = (client.bottom - client.top).max(400);
        let dpi = self.dpi;
        let s = |px: i32| scale_for_dpi(px, dpi);

        let sb_w = s(210);
        self.sidebar_width = sb_w;

        // Sidebar navigation buttons (6 tabs)
        let nav_x = s(14);
        let nav_w = sb_w - s(28);
        let nav_h = s(40);
        let nav_top = s(96);
        let nav_gap = s(8);
        for (i, btn) in self.nav.all_hwnds().into_iter().enumerate() {
            move_ctrl(
                btn,
                nav_x,
                nav_top + (nav_h + nav_gap) * i as i32,
                nav_w,
                nav_h,
            );
        }
        move_ctrl(self.nav.btn_theme_toggle, nav_x, ch - s(84), nav_w, s(30));

        // Main canvas area
        let pad = s(28);
        let cx = sb_w + pad;
        let cw_inner = (cw - sb_w - pad * 2).max(s(360));
        let status_h = s(22);
        move_ctrl(
            self.lbl_status_bar,
            cx,
            ch - status_h - s(12),
            cw_inner,
            status_h,
        );

        let content_top = s(84);
        let content_bottom = ch - status_h - s(22);
        let content_h = (content_bottom - content_top).max(s(260));

        self.visible_cards.clear();
        self.row_dividers.clear();
        self.overview_well_rect = None;
        self.subtab_track_rect = None;
        self.sync_qr_rect = None;

        match self.active_tab {
            TabPage::Overview => self.layout_overview(cx, content_top, cw_inner, content_h),
            TabPage::ImeSettings => self.layout_ime_settings(cx, content_top, cw_inner, content_h),
            TabPage::DictManager => self.layout_dict_manager(cx, content_top, cw_inner, content_h),
            TabPage::History => self.layout_history(cx, content_top, cw_inner, content_h),
            TabPage::Sync => self.layout_sync(cx, content_top, cw_inner, content_h),
            TabPage::Updates => self.layout_updates(cx, content_top, cw_inner, content_h),
        }

        if let Some((slot_x, slot_w)) = self.subtab_slot_geometry(self.ime_subtab) {
            if self.subtab_x_spring.is_settled() {
                self.subtab_x_spring.snap(slot_x as f32);
            }
            if self.subtab_w_spring.is_settled() {
                self.subtab_w_spring.snap(slot_w as f32);
            }
        }
    }

    fn layout_ime_settings(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let pad = s(22);
        let gx = cx + pad;
        let gw = (cw - pad * 2).max(s(320));

        // 4 top sub-tabs rendered inside a sleek Fluent segmented pill track.
        let track_h = s(40);
        let track_pad = s(4);
        self.subtab_track_rect = Some(RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + track_h,
        });
        let tab_h = track_h - track_pad * 2;
        let tab_gap = s(6);
        let tab_w = ((cw - track_pad * 2 - tab_gap * 3) / 4).max(s(84));
        for (idx, btn) in self.ime.subtab_hwnds().into_iter().enumerate() {
            move_ctrl(
                btn,
                cx + track_pad + (tab_w + tab_gap) * idx as i32,
                top + track_pad,
                tab_w,
                tab_h,
            );
        }

        let cards_top = top + track_h + s(16);
        let action_h = s(36);
        let cards_bottom = (top + ch - action_h - s(14)).max(cards_top + s(360));
        let cards_total_h = cards_bottom - cards_top;
        let card_gap = s(16);
        let col_gap = s(28);
        let half_w = ((gw - col_gap) / 2).max(s(155));
        let right_x = gx + half_w + col_gap;

        match self.ime_subtab {
            0 => {
                // Sub-tab 0: 常规与按键 (2 grouped cards, airy 2-row grid + row dividers)
                let card1_h = s(146).min((cards_total_h * 38 / 100).max(s(138)));
                let card1_bottom = cards_top + card1_h;
                let card2_top = card1_bottom + card_gap;
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: cards_top,
                        right: cx + cw,
                        bottom: card1_bottom,
                    },
                    title: "模式、热键与候选数量",
                    status_dot: None,
                });
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: card2_top,
                        right: cx + cw,
                        bottom: cards_bottom,
                    },
                    title: "按键习惯与智能组词",
                    status_dot: None,
                });

                let row_h = s(22);
                let lbl_w = s(112);
                let cmb_w = (half_w - lbl_w - s(8)).max(s(110));
                let y_row1 = cards_top + s(58);
                let y_row2 = cards_top + s(100);
                move_ctrl(self.ime.lbl_default_mode, gx, y_row1 + s(3), lbl_w, row_h);
                move_ctrl(
                    self.ime.cmb_default_mode,
                    gx + lbl_w + s(6),
                    y_row1,
                    cmb_w,
                    s(160),
                );
                move_ctrl(self.ime.lbl_page_size, right_x, y_row1 + s(3), lbl_w, row_h);
                move_ctrl(
                    self.ime.cmb_page_size,
                    right_x + lbl_w + s(6),
                    y_row1,
                    cmb_w,
                    s(200),
                );

                move_ctrl(self.ime.lbl_shift_mode, gx, y_row2 + s(3), lbl_w, row_h);
                move_ctrl(
                    self.ime.cmb_shift_mode,
                    gx + lbl_w + s(6),
                    y_row2,
                    cmb_w,
                    s(180),
                );
                move_ctrl(
                    self.ime.lbl_chinese_script,
                    right_x,
                    y_row2 + s(3),
                    lbl_w,
                    row_h,
                );
                move_ctrl(
                    self.ime.cmb_chinese_script,
                    right_x + lbl_w + s(6),
                    y_row2,
                    cmb_w,
                    s(160),
                );

                let toggles = [
                    self.ime.chk_shift_raw,
                    self.ime.chk_minus_equal_paging,
                    self.ime.chk_comma_paging,
                    self.ime.chk_bracket_select,
                    self.ime.chk_auto_word,
                    self.ime.chk_contextual_prediction,
                    self.ime.chk_ime_autostart,
                ];
                let count = toggles.len();
                let card2_h = (cards_bottom - card2_top).max(s(220));
                let step = ((card2_h - s(60)) / count as i32).clamp(s(24), s(44));
                let toggle_h = s(28).min(step - s(3)).max(s(20));
                let y2_start = card2_top + s(50);
                for (i, ctrl) in toggles.into_iter().enumerate() {
                    let y2 = y2_start + step * i as i32;
                    move_ctrl(ctrl, gx, y2, gw, toggle_h);
                    if i + 1 < count {
                        let div_y = y2 + toggle_h + (step - toggle_h) / 2;
                        self.row_dividers.push((gx + s(6), gx + gw - s(6), div_y));
                    }
                }
            }
            1 => {
                // Sub-tab 1: 外观与标点 (2 grouped cards, larger column & row breathing room)
                let card1_h = s(188).min((cards_total_h * 45 / 100).max(s(168)));
                let card1_bottom = cards_top + card1_h;
                let card2_top = card1_bottom + card_gap;
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: cards_top,
                        right: cx + cw,
                        bottom: card1_bottom,
                    },
                    title: "候选框外观与显示",
                    status_dot: None,
                });
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: card2_top,
                        right: cx + cw,
                        bottom: cards_bottom,
                    },
                    title: "中文标点与中英混输",
                    status_dot: None,
                });

                let row_h = s(22);
                let c1_step = ((card1_h - s(64)) / 3).clamp(s(32), s(44));
                let toggle_h = s(30).min(c1_step - s(4)).max(s(24));
                let y = cards_top + s(54);
                let lbl_w = s(112);
                let cmb_w = (half_w - lbl_w - s(8)).max(s(110));
                move_ctrl(self.ime.lbl_orientation, gx, y + s(3), lbl_w, row_h);
                move_ctrl(
                    self.ime.cmb_orientation,
                    gx + lbl_w + s(6),
                    y,
                    cmb_w,
                    s(140),
                );
                move_ctrl(self.ime.lbl_theme, right_x, y + s(3), lbl_w, row_h);
                move_ctrl(self.ime.cmb_theme, right_x + lbl_w + s(6), y, cmb_w, s(140));

                let y_r2 = y + c1_step;
                move_ctrl(self.ime.lbl_font_size, gx, y_r2 + s(3), lbl_w, row_h);
                move_ctrl(
                    self.ime.cmb_font_size,
                    gx + lbl_w + s(6),
                    y_r2,
                    cmb_w,
                    s(160),
                );
                move_ctrl(
                    self.ime.chk_show_mode_badge,
                    right_x,
                    y_r2,
                    half_w,
                    toggle_h,
                );

                let y_r3 = y + c1_step * 2;
                move_ctrl(
                    self.ime.chk_show_comments,
                    gx,
                    y_r3,
                    half_w.max(s(260)).min(gw),
                    toggle_h,
                );

                let card2_h = (cards_bottom - card2_top).max(s(160));
                let step = ((card2_h - s(64)) / 4).clamp(s(30), s(50));
                let c2_toggle_h = s(32).min(step - s(5)).max(s(24));
                let y2_start = card2_top + s(54);
                let pairs = [
                    (self.ime.chk_chinese_punct, self.ime.chk_digit_punct),
                    (self.ime.chk_auto_pair_punct, self.ime.chk_en_punct_after_en),
                    (self.ime.chk_mixed_en, self.ime.chk_auto_promote_en),
                    (self.ime.chk_inline_cap_en, self.ime.chk_auto_space),
                ];
                let count = pairs.len();
                for (i, (left_chk, right_chk)) in pairs.into_iter().enumerate() {
                    let y2 = y2_start + step * i as i32;
                    move_ctrl(left_chk, gx, y2, half_w, c2_toggle_h);
                    move_ctrl(right_chk, right_x, y2, half_w, c2_toggle_h);
                    if i + 1 < count {
                        let div_y = y2 + c2_toggle_h + (step - c2_toggle_h) / 2;
                        self.row_dividers.push((gx + s(6), gx + gw - s(6), div_y));
                    }
                }
            }
            2 => {
                // Sub-tab 2: 模糊音纠错 (2 grouped cards)
                let card1_h = s(148);
                let card1_bottom = cards_top + card1_h;
                let card2_top = card1_bottom + card_gap;
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: cards_top,
                        right: cx + cw,
                        bottom: card1_bottom,
                    },
                    title: "模糊音开关与快捷预设",
                    status_dot: None,
                });
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: card2_top,
                        right: cx + cw,
                        bottom: cards_bottom,
                    },
                    title: "模糊音音节配对（点击药丸即可切换，精确拼写始终优先）",
                    status_dot: None,
                });

                let y = cards_top + s(56);
                move_ctrl(self.ime.chk_fuzzy_master, gx, y, gw, s(32));
                let pb_y = cards_top + s(100);

                let pb_w = s(124);
                let pb_h = s(32);
                let pb_gap = s(12);
                move_ctrl(self.ime.btn_fuzzy_southern, gx, pb_y, pb_w, pb_h);
                move_ctrl(
                    self.ime.btn_fuzzy_all,
                    gx + pb_w + pb_gap,
                    pb_y,
                    s(94),
                    pb_h,
                );
                move_ctrl(
                    self.ime.btn_fuzzy_clear,
                    gx + pb_w + pb_gap * 2 + s(94),
                    pb_y,
                    s(94),
                    pb_h,
                );

                let cols = 4;
                let gap_x = s(16);
                let col_w = ((gw - gap_x * (cols - 1)) / cols).max(s(88));
                let card2_h = (cards_bottom - card2_top).max(s(160));
                let step_y = ((card2_h - s(68)) / 4).clamp(s(36), s(58));
                let chip_h = s(36).min(step_y - s(8)).max(s(28));
                let y2 = card2_top + s(56);
                let fz_pairs = [
                    self.ime.chk_z_zh,
                    self.ime.chk_c_ch,
                    self.ime.chk_s_sh,
                    self.ime.chk_l_n,
                    self.ime.chk_f_h,
                    self.ime.chk_r_l,
                    self.ime.chk_k_g,
                    self.ime.chk_u_v,
                    self.ime.chk_an_ang,
                    self.ime.chk_en_eng,
                    self.ime.chk_in_ing,
                    self.ime.chk_ian_iang,
                    self.ime.chk_uan_uang,
                ];
                for (idx, chk) in fz_pairs.into_iter().enumerate() {
                    let r = (idx as i32) / cols;
                    let c = (idx as i32) % cols;
                    move_ctrl(
                        chk,
                        gx + c * (col_w + gap_x),
                        y2 + r * step_y,
                        col_w,
                        chip_h,
                    );
                }
            }
            _ => {
                // Sub-tab 3: 软件更新 (2 grouped cards)
                let card1_h = s(230);
                let card1_bottom = cards_top + card1_h;
                let card2_top = card1_bottom + card_gap;
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: cards_top,
                        right: cx + cw,
                        bottom: card1_bottom,
                    },
                    title: "软件版本与自动更新",
                    status_dot: None,
                });
                self.visible_cards.push(CardSpec {
                    rect: RECT {
                        left: cx,
                        top: card2_top,
                        right: cx + cw,
                        bottom: cards_bottom,
                    },
                    title: "配置与词库存储目录",
                    status_dot: None,
                });

                let row_h = s(22);
                let mut y = cards_top + s(56);
                move_ctrl(self.ime.lbl_settings_ver, gx, y, gw, row_h);
                y += s(34);
                move_ctrl(self.ime.lbl_settings_upd_status, gx, y, gw, row_h);
                y += s(36);
                move_ctrl(self.ime.chk_settings_auto_update, gx, y, gw, s(32));
                y += s(44);

                let b1_w = s(134);
                let b2_w = s(172);
                move_ctrl(self.ime.btn_settings_check_update, gx, y, b1_w, s(34));
                move_ctrl(
                    self.ime.btn_settings_open_updates,
                    gx + b1_w + s(12),
                    y,
                    b2_w,
                    s(34),
                );
                move_ctrl(
                    self.ime.btn_open_data_dir,
                    gx,
                    card2_top + s(58),
                    s(158),
                    s(34),
                );
            }
        }

        let btn_y = cards_bottom + s(14);
        let b1_w = s(146);
        let b2_w = s(108);
        move_ctrl(self.ime.btn_apply, cx, btn_y, b1_w, action_h);
        move_ctrl(self.ime.btn_reset, cx + b1_w + s(12), btn_y, b2_w, action_h);
    }

    fn layout_dict_manager(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let pad = s(22);
        let gx = cx + pad;
        let gw = cw - pad * 2;
        let card_gap = s(16);

        let c1_h = ((ch - card_gap) / 2).max(s(200));
        let c1 = RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + c1_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c1,
            title: "已安装与内置词库（热更新切换）",
            status_dot: None,
        });

        let lv1_y = top + s(54);
        let btn_h = s(30);
        let sync_h = s(30);
        let lv1_h = (c1.bottom - s(14) - sync_h - s(10) - btn_h - s(10) - lv1_y).max(s(66));
        move_ctrl(self.dicts.lv_installed, gx, lv1_y, gw, lv1_h);

        let row1_y = lv1_y + lv1_h + s(10);
        let bw1 = s(98);
        let bw2 = s(88);
        let bw3 = s(88);
        let bw_imp = s(196);
        move_ctrl(self.dicts.btn_toggle, gx, row1_y, bw1, btn_h);
        move_ctrl(
            self.dicts.btn_priority,
            gx + bw1 + s(10),
            row1_y,
            bw2,
            btn_h,
        );
        move_ctrl(
            self.dicts.btn_remove,
            gx + bw1 + bw2 + s(20),
            row1_y,
            bw3,
            btn_h,
        );
        move_ctrl(
            self.dicts.btn_import,
            (gx + gw - bw_imp).max(gx + bw1 + bw2 + bw3 + s(28)),
            row1_y,
            bw_imp,
            btn_h,
        );

        let row2_y = row1_y + btn_h + s(10);
        let sync_btn_w = s(124);
        move_ctrl(
            self.dicts.chk_auto_update_dicts,
            gx,
            row2_y,
            (gw - sync_btn_w - s(14)).max(s(160)),
            sync_h,
        );
        move_ctrl(
            self.dicts.btn_sync_dicts_now,
            gx + gw - sync_btn_w,
            row2_y,
            sync_btn_w,
            sync_h,
        );

        let c2_top = c1.bottom + card_gap;
        let c2_h = (top + ch - c2_top).max(s(180));
        let c2 = RECT {
            left: cx,
            top: c2_top,
            right: cx + cw,
            bottom: c2_top + c2_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c2,
            title: "开源精选词库订阅（静态 HTTPS + SHA-256 校验）",
            status_dot: None,
        });

        let bar_y = c2_top + s(54);
        let ref_w = s(92);
        move_ctrl(self.dicts.lbl_manifest_url, gx, bar_y + s(4), s(88), s(20));
        move_ctrl(
            self.dicts.edt_manifest_url,
            gx + s(92),
            bar_y,
            (gw - s(92) - ref_w - s(10)).max(s(120)),
            s(28),
        );
        move_ctrl(
            self.dicts.btn_refresh_remote,
            gx + gw - ref_w,
            bar_y - s(1),
            ref_w,
            s(30),
        );

        let lv2_y = bar_y + s(38);
        let hint_h = s(18);
        let lv2_h = (c2.bottom - s(14) - hint_h - s(8) - btn_h - s(10) - lv2_y).max(s(58));
        move_ctrl(self.dicts.lv_remote, gx, lv2_y, gw, lv2_h);

        let act2_y = lv2_y + lv2_h + s(10);
        move_ctrl(self.dicts.btn_install_remote, gx, act2_y, s(148), btn_h);
        move_ctrl(
            self.dicts.lbl_dict_hint,
            gx,
            act2_y + btn_h + s(8),
            gw,
            hint_h,
        );
    }

    fn layout_overview(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let gap = s(16);
        let pad = s(22);
        let gx = cx + pad;
        let gw = cw - pad * 2;

        // Card 1: 输入法状态
        let c1_h = s(158);
        let c1 = RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + c1_h,
        };
        let ime_dot = if self.ime_fully_ready {
            self.palette.success_dot
        } else {
            self.palette.warning_dot
        };
        self.visible_cards.push(CardSpec {
            rect: c1,
            title: "输入法状态",
            status_dot: Some(ime_dot),
        });
        move_ctrl(
            self.overview.lbl_ime_status,
            gx + s(16),
            top + s(54),
            gw - s(16),
            s(22),
        );
        move_ctrl(self.overview.lbl_ime_detail, gx, top + s(82), gw, s(18));

        let by1 = top + s(110);
        let bh = s(34);
        let b_reg_w = s(168);
        let b_def_w = s(118);
        let b_lang_w = s(128);
        let b_rm_w = s(92);
        let bgap = s(10);
        move_ctrl(self.overview.btn_register_ime, gx, by1, b_reg_w, bh);
        move_ctrl(
            self.overview.btn_set_default_ime,
            gx + b_reg_w + bgap,
            by1,
            b_def_w,
            bh,
        );
        move_ctrl(
            self.overview.btn_open_lang_settings,
            gx + b_reg_w + b_def_w + bgap * 2,
            by1,
            b_lang_w,
            bh,
        );
        move_ctrl(
            self.overview.btn_unregister_ime,
            cx + cw - pad - b_rm_w,
            by1,
            b_rm_w,
            bh,
        );

        // Card 2: 快速上手 & 体验区
        let c2_top = c1.bottom + gap;
        let c2_h = s(176).min((ch - s(332)).max(s(158)));
        let c2 = RECT {
            left: cx,
            top: c2_top,
            right: cx + cw,
            bottom: c2_top + c2_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c2,
            title: "快速上手 & 体验区",
            status_dot: None,
        });
        move_ctrl(
            self.overview.lbl_guide_lines,
            gx,
            c2_top + s(50),
            gw,
            (c2_h - s(100)).max(s(58)),
        );
        let well_rc = RECT {
            left: gx,
            top: c2_top + c2_h - s(48),
            right: gx + gw,
            bottom: c2_top + c2_h - s(8),
        };
        self.overview_well_rect = Some(well_rc);
        move_ctrl(
            self.overview.edt_typing_sandbox,
            gx + s(8),
            c2_top + c2_h - s(42),
            (gw - s(16)).max(s(120)),
            s(28),
        );

        // Card 3: 后台剪贴板同步服务
        let c3_top = c2.bottom + gap;
        let c3_h = (top + ch - c3_top).max(s(146));
        let c3 = RECT {
            left: cx,
            top: c3_top,
            right: cx + cw,
            bottom: c3_top + c3_h,
        };
        let daemon_dot = if self.daemon_running {
            self.palette.success_dot
        } else {
            self.palette.offline_dot
        };
        self.visible_cards.push(CardSpec {
            rect: c3,
            title: "后台剪贴板同步服务",
            status_dot: Some(daemon_dot),
        });
        move_ctrl(
            self.overview.lbl_daemon_status,
            gx + s(16),
            c3_top + s(54),
            gw - s(16),
            s(22),
        );
        move_ctrl(
            self.overview.lbl_daemon_detail,
            gx,
            c3_top + s(82),
            gw,
            s(18),
        );
        let by3 = c3_top + s(106).min((c3_h - bh - s(12)).max(s(98)));
        let b_tog_w = s(108);
        let b_ref_w = s(98);
        move_ctrl(self.overview.btn_toggle_daemon, gx, by3, b_tog_w, bh);
        move_ctrl(
            self.overview.btn_refresh_overview,
            gx + b_tog_w + bgap,
            by3,
            b_ref_w,
            bh,
        );
        move_ctrl(
            self.overview.chk_autostart,
            gx + b_tog_w + b_ref_w + s(24),
            by3 + s(5),
            s(170),
            s(24),
        );
    }

    fn layout_history(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let pad = s(22);
        let gx = cx + pad;
        let gw = cw - pad * 2;

        let card = RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + ch,
        };
        self.visible_cards.push(CardSpec {
            rect: card,
            title: "已解密剪贴板记录",
            status_dot: None,
        });

        let bar_y = top + s(54);
        let ref_w = s(88);
        move_ctrl(self.history.lbl_search, gx, bar_y + s(4), s(48), s(20));
        move_ctrl(
            self.history.edt_search,
            gx + s(52),
            bar_y,
            (gw - s(52) - ref_w - s(12)).max(s(120)),
            s(28),
        );
        move_ctrl(
            self.history.btn_refresh_history,
            gx + gw - ref_w,
            bar_y - s(1),
            ref_w,
            s(30),
        );

        let lv_y = bar_y + s(40);
        let btn_h = s(34);
        let preview_h = s(96);
        let lv_h = (card.bottom - pad - btn_h - s(14) - preview_h - s(14) - lv_y).max(s(120));
        move_ctrl(self.history.lv_history, gx, lv_y, gw, lv_h);

        let prev_y = lv_y + lv_h + s(14);
        move_ctrl(self.history.edt_preview, gx, prev_y, gw, preview_h);

        let act_y = prev_y + preview_h + s(14);
        let b_copy_w = s(124);
        let b_del_w = s(100);
        let b_clr_w = s(100);
        move_ctrl(self.history.btn_copy_selected, gx, act_y, b_copy_w, btn_h);
        move_ctrl(
            self.history.btn_delete_selected,
            gx + b_copy_w + s(10),
            act_y,
            b_del_w,
            btn_h,
        );
        move_ctrl(
            self.history.btn_clear_history,
            gx + gw - b_clr_w,
            act_y,
            b_clr_w,
            btn_h,
        );
    }

    fn layout_sync(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let pad = s(22);
        let gx = cx + pad;
        let gw = cw - pad * 2;
        let lbl_w = s(124);

        // Card 1: 1-Click Enable + QR Code Pairing
        let qr_box_sz = s(134);
        let c1_h = if self.sync_advanced_expanded {
            s(190)
        } else {
            s(202)
        };
        let has_secret = self
            .daemon_cfg
            .secret
            .as_deref()
            .is_some_and(|sec| !sec.trim().is_empty());
        let c1 = RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + c1_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c1,
            title: "一键开启与设备配对",
            status_dot: Some(if has_secret {
                self.palette.success_dot
            } else {
                self.palette.warning_dot
            }),
        });

        let qr_x = cx + cw - pad - qr_box_sz;
        let qr_y = top + s(52);
        self.sync_qr_rect = Some(RECT {
            left: qr_x,
            top: qr_y,
            right: qr_x + qr_box_sz,
            bottom: qr_y + qr_box_sz,
        });

        let left_w = (qr_x - gx - s(20)).max(s(220));
        let mut y = top + s(54);
        move_ctrl(
            self.sync.lbl_sync_summary,
            gx + s(16),
            y,
            left_w - s(16),
            s(22),
        );
        y += s(28);
        move_ctrl(self.sync.lbl_sync_hint, gx, y, left_w, s(34));
        y += s(42);

        let b1_w = s(126);
        let b2_w = s(112);
        let b3_w = s(122);
        move_ctrl(self.sync.btn_quick_enable_sync, gx, y, b1_w, s(32));
        move_ctrl(
            self.sync.btn_copy_pairing_uri,
            gx + b1_w + s(8),
            y,
            b2_w,
            s(32),
        );
        move_ctrl(
            self.sync.btn_import_pairing,
            gx + b1_w + b2_w + s(16),
            y,
            b3_w,
            s(32),
        );
        y += s(38);
        move_ctrl(self.sync.btn_toggle_sync_adv, gx, y, s(116), s(24));

        // Card 2: Cross-network Cloud Relay (TokenVane 2-mode switch)
        let c2_top = c1.bottom + s(14);
        let c2_h = if self.sync_advanced_expanded {
            s(176)
        } else {
            (top + ch - c2_top).clamp(s(186), s(228))
        };
        let c2 = RECT {
            left: cx,
            top: c2_top,
            right: cx + cw,
            bottom: c2_top + c2_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c2,
            title: "跨网云端中继（可选）",
            status_dot: None,
        });

        let mut cy = c2_top + s(54);
        let mode_btn_w = s(172);
        move_ctrl(self.sync.btn_cloud_mode_deploy, gx, cy, mode_btn_w, s(30));
        move_ctrl(
            self.sync.btn_cloud_mode_manual,
            gx + mode_btn_w + s(10),
            cy,
            s(132),
            s(30),
        );
        cy += s(40);

        let fx = gx + lbl_w + s(10);
        let fw = (gw - lbl_w - s(10)).max(s(180));
        if self.sync_cloud_mode == CloudSetupMode::Deploy {
            let half = (fw - s(124) - s(10)).max(s(140));
            move_ctrl(self.sync.cmb_cf_method, gx, cy, s(230), s(120));
            move_ctrl(
                self.sync.lbl_cf_worker_name,
                gx + s(242),
                cy + s(4),
                s(88),
                s(20),
            );
            move_ctrl(
                self.sync.edt_cf_worker_name,
                gx + s(332),
                cy,
                (gw - s(332)).max(half.min(s(220))),
                s(26),
            );
            cy += s(36);

            let deploy_w = s(134);
            let show_tok = combo_get_cur_sel(self.sync.cmb_cf_method) == 1;
            if show_tok {
                move_ctrl(self.sync.lbl_cf_token, gx, cy + s(4), lbl_w, s(20));
                let tok_w = (fw - deploy_w - s(12)).max(s(120));
                move_ctrl(self.sync.edt_cf_token, fx, cy, tok_w, s(26));
                move_ctrl(
                    self.sync.btn_cf_deploy,
                    fx + tok_w + s(10),
                    cy - s(1),
                    deploy_w,
                    s(30),
                );
            } else {
                move_ctrl(self.sync.btn_cf_deploy, gx, cy - s(1), deploy_w, s(30));
                move_ctrl(
                    self.sync.lbl_cf_progress,
                    gx + deploy_w + s(12),
                    cy + s(4),
                    (gw - deploy_w - s(12)).max(s(160)),
                    s(24),
                );
            }
            if show_tok {
                cy += s(32);
                move_ctrl(self.sync.lbl_cf_progress, gx, cy, gw, s(20));
            }
        } else {
            move_ctrl(self.sync.lbl_relay_url, gx, cy + s(4), lbl_w, s(20));
            move_ctrl(self.sync.edt_relay_url, fx, cy, fw, s(26));
            cy += s(36);
            let save_w = s(134);
            let tok_w = (fw - save_w - s(12)).max(s(120));
            move_ctrl(self.sync.lbl_auth_secret, gx, cy + s(4), lbl_w, s(20));
            move_ctrl(self.sync.edt_auth_secret, fx, cy, tok_w, s(26));
            move_ctrl(
                self.sync.btn_save_sync,
                fx + tok_w + s(10),
                cy - s(1),
                save_w,
                s(30),
            );
        }

        // Card 3: Advanced Network Settings (only when expanded)
        if self.sync_advanced_expanded {
            let c3_top = c2.bottom + s(14);
            let c3_h = (top + ch - c3_top).max(s(226));
            let c3 = RECT {
                left: cx,
                top: c3_top,
                right: cx + cw,
                bottom: c3_top + c3_h,
            };
            self.visible_cards.push(CardSpec {
                rect: c3,
                title: "高级同步设置",
                status_dot: None,
            });

            let mut ay = c3_top + s(50);
            let show_w = s(52);
            let gen_w = s(78);
            let copy_w = s(78);
            let sec_w = (fw - show_w - gen_w - copy_w - s(22)).max(s(90));
            move_ctrl(self.sync.lbl_secret, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.sync.edt_secret, fx, ay, sec_w, s(26));
            move_ctrl(
                self.sync.chk_show_secret,
                fx + sec_w + s(6),
                ay + s(2),
                show_w,
                s(22),
            );
            move_ctrl(
                self.sync.btn_gen_secret,
                fx + sec_w + show_w + s(12),
                ay - s(1),
                gen_w,
                s(28),
            );
            move_ctrl(
                self.sync.btn_copy_secret,
                fx + sec_w + show_w + gen_w + s(18),
                ay - s(1),
                copy_w,
                s(28),
            );
            ay += s(34);

            let half_w = (fw - lbl_w - s(16)).max(s(120)) / 2;
            move_ctrl(self.sync.lbl_device_id, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.sync.edt_device_id, fx, ay, half_w, s(26));
            move_ctrl(
                self.sync.lbl_room,
                fx + half_w + s(12),
                ay + s(4),
                s(88),
                s(20),
            );
            move_ctrl(
                self.sync.edt_room,
                fx + half_w + s(102),
                ay,
                (fw - half_w - s(102)).max(s(90)),
                s(26),
            );
            ay += s(32);

            move_ctrl(self.sync.lbl_room_id_preview, fx, ay, fw, s(18));
            ay += s(24);

            let port_lbl_w = s(88);
            let port_edt_w = s(56);
            let r_w = (fw - port_lbl_w - port_edt_w - s(16)).max(s(120));
            move_ctrl(self.sync.lbl_routing, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.sync.cmb_routing, fx, ay, r_w, s(120));
            move_ctrl(
                self.sync.lbl_lan_port,
                fx + r_w + s(10),
                ay + s(4),
                port_lbl_w,
                s(20),
            );
            move_ctrl(
                self.sync.edt_lan_port,
                fx + r_w + s(10) + port_lbl_w + s(4),
                ay,
                port_edt_w,
                s(26),
            );
            ay += s(34);

            move_ctrl(self.sync.lbl_auth_mode, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.sync.cmb_auth_mode, fx, ay, s(190), s(120));
            move_ctrl(
                self.sync.chk_lan_discovery,
                fx + s(200),
                ay + s(2),
                (fw - s(200) - s(118)).max(s(120)),
                s(22),
            );
            move_ctrl(
                self.sync.btn_save_adv_sync,
                cx + cw - pad - s(110),
                ay - s(1),
                s(110),
                s(28),
            );
        }
    }

    fn layout_updates(&mut self, cx: i32, top: i32, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let pad = s(22);
        let gx = cx + pad;
        let gw = cw - pad * 2;

        let adv_h = if self.update_advanced_expanded {
            s(188)
        } else {
            0
        };
        let adv_gap = if self.update_advanced_expanded {
            s(16)
        } else {
            0
        };
        let main_h = (ch - adv_h - adv_gap).max(s(260));
        let c1 = RECT {
            left: cx,
            top,
            right: cx + cw,
            bottom: top + main_h,
        };
        self.visible_cards.push(CardSpec {
            rect: c1,
            title: "软件版本与更新",
            status_dot: None,
        });

        let mut uy = top + s(54);
        move_ctrl(self.updates.lbl_current_version, gx, uy, s(210), s(22));
        move_ctrl(
            self.updates.chk_auto_updates,
            gx + gw - s(166),
            uy,
            s(166),
            s(24),
        );
        uy += s(34);

        move_ctrl(self.updates.lbl_update_status, gx, uy, gw, s(22));
        uy += s(36);

        let b_chk_w = s(114);
        let b_dl_w = s(142);
        let b_adv_w = s(152);
        move_ctrl(self.updates.btn_check_updates, gx, uy, b_chk_w, s(34));
        move_ctrl(
            self.updates.btn_download_install,
            gx + b_chk_w + s(12),
            uy,
            b_dl_w,
            s(34),
        );
        move_ctrl(
            self.updates.btn_toggle_update_adv,
            gx + gw - b_adv_w,
            uy + s(2),
            b_adv_w,
            s(30),
        );
        uy += s(48);

        move_ctrl(self.updates.pb_download, gx, uy, gw, s(18));
        uy += s(28);
        move_ctrl(self.updates.lbl_sha256_status, gx, uy, gw, s(20));
        uy += s(30);

        let notes_h = (c1.bottom - pad - uy).max(s(64));
        move_ctrl(self.updates.edt_release_notes, gx, uy, gw, notes_h);

        if self.update_advanced_expanded {
            let c2_top = c1.bottom + adv_gap;
            let c2 = RECT {
                left: cx,
                top: c2_top,
                right: cx + cw,
                bottom: c2_top + adv_h,
            };
            self.visible_cards.push(CardSpec {
                rect: c2,
                title: "高级更新源设置",
                status_dot: None,
            });

            let lbl_w = s(124);
            let fx = gx + lbl_w + s(10);
            let fw = (gw - lbl_w - s(10)).max(s(160));
            let mut ay = c2_top + s(54);
            move_ctrl(self.updates.lbl_github_repo, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.updates.edt_github_repo, fx, ay, fw, s(28));
            ay += s(40);

            move_ctrl(self.updates.lbl_manifest_url, gx, ay + s(4), lbl_w, s(20));
            move_ctrl(self.updates.edt_manifest_url, fx, ay, fw, s(28));
            ay += s(42);

            move_ctrl(self.updates.chk_silent_update, fx, ay + s(4), s(168), s(24));
            move_ctrl(
                self.updates.btn_save_update_settings,
                gx + gw - s(118),
                ay,
                s(118),
                s(30),
            );
        }
    }

    fn set_status(&self, msg: &str) {
        set_text(self.lbl_status_bar, msg);
    }

    fn invalidate(&self) {
        // SAFETY: Requesting repaint on valid main window without synchronous erase flicker.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn refresh_overview(&mut self) {
        // 1. TSF IME status
        let tsf = query_tsf_status();
        self.ime_fully_ready = tsf.is_fully_ready();
        set_text(self.overview.lbl_ime_status, tsf.friendly_status_zh());

        let dll_info = tsf
            .registered_dll_path
            .clone()
            .or_else(|| {
                tsf.sibling_dll_path
                    .as_ref()
                    .map(|p| p.display().to_string())
            })
            .unwrap_or_else(|| format!("未在安装目录找到 {TSF_DLL_NAME}"));
        set_text(
            self.overview.lbl_ime_detail,
            &format!("{}  |  {}", tsf.scope_label(), dll_info),
        );

        if !self.ime_busy {
            set_text(
                self.overview.btn_register_ime,
                if self.ime_fully_ready {
                    "重新注册输入法"
                } else {
                    "一键添加到系统输入法"
                },
            );
            set_enabled(self.overview.btn_set_default_ime, tsf.is_registered());
        }

        // 2. Daemon status
        let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 250);
        match pipe.get_status() {
            Ok(st) => {
                self.daemon_running = true;
                let mode_zh = match st.state {
                    SyncConnectionState::Disconnected => "仅本地加密缓存".to_string(),
                    SyncConnectionState::LanDirect { peer_count } => {
                        format!("局域网直连（{peer_count} 台设备）")
                    }
                    SyncConnectionState::RelayConnected => "中继服务器已连接（E2EE）".to_string(),
                    SyncConnectionState::LanAndRelay { peer_count } => {
                        format!("局域网（{peer_count} 台）+ 中继在线")
                    }
                };
                set_text(
                    self.overview.lbl_daemon_status,
                    &format!("运行中 · {mode_zh}"),
                );
                set_text(
                    self.overview.lbl_daemon_detail,
                    &format!(
                        "设备：{}   |   历史条数：{}   |   收发包：{} / {}",
                        st.device_id, st.history_count, st.inbound_packets, st.outbound_packets
                    ),
                );
                set_text(self.overview.btn_toggle_daemon, "停止服务");
            }
            Err(_) => {
                self.daemon_running = false;
                set_text(
                    self.overview.lbl_daemon_status,
                    "未启动 · 离线输入法仍可独立使用",
                );
                set_text(
                    self.overview.lbl_daemon_detail,
                    "点击「启动服务」开启后台端到端加密剪贴板同步",
                );
                set_text(self.overview.btn_toggle_daemon, "启动服务");
            }
        }

        let autostart = is_autostart_enabled();
        set_checked(self.overview.chk_autostart, autostart);
        set_checked(self.ime.chk_ime_autostart, autostart);
        self.invalidate();
    }

    fn trigger_ime_registration(&mut self, register: bool) {
        if self.ime_busy {
            return;
        }
        let Some(dll) = find_sibling_binary(TSF_DLL_NAME) else {
            self.set_status(&format!("未在程序目录找到 {TSF_DLL_NAME}，无法执行注册。"));
            return;
        };

        self.ime_busy = true;
        set_enabled(self.overview.btn_register_ime, false);
        set_enabled(self.overview.btn_unregister_ime, false);
        set_enabled(self.overview.btn_set_default_ime, false);
        self.set_status(if register {
            "正在注册 TactInput 拼音输入法（如弹出管理员授权请点击「是」）..."
        } else {
            "正在移除 TactInput 拼音输入法..."
        });

        let hwnd_raw = self.hwnd.0 as isize;
        let results = Arc::clone(&self.worker_results);
        thread::spawn(move || {
            let outcome = if register {
                register_tsf_ime(&dll).map_err(|e| e.to_string())
            } else {
                unregister_tsf_ime(&dll).map_err(|e| e.to_string())
            };
            if let Ok(mut guard) = results.lock() {
                guard.ime_result = Some(outcome);
            }
            // SAFETY: Posting completion notification to main UI window handle.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_IME_ACTION_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_ime_action_done(&mut self) {
        self.ime_busy = false;
        set_enabled(self.overview.btn_register_ime, true);
        set_enabled(self.overview.btn_unregister_ime, true);

        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.ime_result.take());

        match result {
            Some(Ok(msg)) => self.set_status(&msg),
            Some(Err(err)) => self.set_status(&format!("输入法操作未完成：{err}")),
            None => {}
        }
        self.refresh_overview();
    }

    fn update_room_id_preview(&self) {
        let secret = get_text(self.sync.edt_secret);
        let room = get_text(self.sync.edt_room);
        let preview = match derive_room_id_preview(&secret, &room) {
            Some(id) => format!("派生房间 ID：{id}"),
            None => "派生房间 ID：请输入或随机生成同步密钥".to_string(),
        };
        set_text(self.sync.lbl_room_id_preview, &preview);
    }

    fn current_pairing_bundle(&self) -> Option<SyncPairingBundle> {
        let secret = get_text(self.sync.edt_secret);
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return None;
        }
        let room = opt_non_empty(&get_text(self.sync.edt_room));
        let relay_url = opt_non_empty(&get_text(self.sync.edt_relay_url));
        let (_, auth_val) = self.daemon_cfg.relay_auth_view();
        let edited_auth = get_text(self.sync.edt_auth_secret);
        let relay_token = opt_non_empty(if edited_auth.trim().is_empty() {
            auth_val
        } else {
            &edited_auth
        });
        let routing = Some(
            match RoutingMode::from_index(combo_get_cur_sel(self.sync.cmb_routing)) {
                RoutingMode::LanFirst => "lan-first",
                RoutingMode::LanOnly => "lan-only",
                RoutingMode::RelayOnly => "relay-only",
            }
            .to_string(),
        );
        Some(SyncPairingBundle {
            version: 1,
            secret: trimmed.to_string(),
            room,
            relay_url,
            relay_token,
            routing,
        })
    }

    fn refresh_sync_qr_and_summary(&mut self) {
        let bundle_opt = self.current_pairing_bundle();
        let has_secret = bundle_opt.is_some();
        self.sync_qr_matrix = bundle_opt
            .as_ref()
            .and_then(|b| b.encode_uri().ok())
            .and_then(|uri| QrMatrix::encode_str(&uri).ok());

        let has_relay = bundle_opt
            .as_ref()
            .and_then(|b| b.relay_url.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let room_short = bundle_opt
            .as_ref()
            .and_then(|b| derive_room_id_preview(&b.secret, b.room.as_deref().unwrap_or("")))
            .map(|id| id.chars().take(10).collect::<String>());

        let summary = match (has_secret, has_relay, room_short) {
            (true, true, Some(rid)) => {
                format!("已开启端到端同步（局域网 + 云端中继 · 房间 {rid}...）")
            }
            (true, false, Some(rid)) => {
                format!("已开启局域网自动同步（房间 {rid}...，可直接扫码配对）")
            }
            _ => "尚未开启同步：点击「一键开启同步」自动生成 256 位密钥与配对二维码".to_string(),
        };
        set_text(self.sync.lbl_sync_summary, &summary);
        set_enabled(self.sync.btn_copy_pairing_uri, has_secret);
        set_text(
            self.sync.btn_quick_enable_sync,
            if has_secret {
                "重启同步服务"
            } else {
                "一键开启同步"
            },
        );
        self.invalidate();
    }

    fn set_sync_cloud_mode(&mut self, mode: CloudSetupMode) {
        self.sync_cloud_mode = mode;
        self.update_visibility();
        self.layout();
        for h in [
            self.sync.btn_cloud_mode_deploy,
            self.sync.btn_cloud_mode_manual,
        ] {
            // SAFETY: Repainting mode switch buttons.
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        self.invalidate();
    }

    fn quick_enable_sync(&mut self) {
        if get_text(self.sync.edt_secret).trim().is_empty() {
            let new_secret = generate_room_secret();
            set_text(self.sync.edt_secret, &new_secret);
        }
        if get_text(self.sync.edt_device_id).trim().is_empty() {
            let dev = crate::config::default_device_id();
            set_text(self.sync.edt_device_id, &dev);
        }
        set_checked(self.sync.chk_lan_discovery, true);
        self.save_sync_settings_ex(true);
    }

    fn copy_pairing_uri(&mut self) {
        let Some(bundle) = self.current_pairing_bundle() else {
            self.set_status("请先点击「一键开启同步」生成同步密钥与配对二维码。");
            return;
        };
        match bundle.encode_uri() {
            Ok(uri) => match copy_text_to_clipboard(&uri) {
                Ok(()) => self.set_status(
                    "已复制一键配对链接（tactinput://pair?...），可直接粘贴到其他设备导入。",
                ),
                Err(err) => self.set_status(&format!("复制配对链接失败：{err}")),
            },
            Err(err) => self.set_status(&format!("生成配对链接失败：{err}")),
        }
    }

    fn import_pairing_from_clipboard(&mut self) {
        let raw = match read_text_from_clipboard() {
            Ok(s) => s,
            Err(err) => {
                self.set_status(&format!("无法读取剪贴板：{err}"));
                return;
            }
        };
        let bundle = match SyncPairingBundle::decode_input(&raw) {
            Ok(b) => b,
            Err(err) => {
                self.set_status(&format!("剪贴板内容不是有效的配对链接或密钥：{err}"));
                return;
            }
        };

        set_text(self.sync.edt_secret, &bundle.secret);
        set_text(self.sync.edt_room, bundle.room.as_deref().unwrap_or(""));
        if let Some(ref relay) = bundle.relay_url {
            set_text(self.sync.edt_relay_url, relay);
            self.sync_cloud_mode = CloudSetupMode::Manual;
        }
        if let Some(ref tok) = bundle.relay_token {
            combo_set_cur_sel(
                self.sync.cmb_auth_mode,
                RelayAuthMode::BearerToken.to_index(),
            );
            set_text(self.sync.edt_auth_secret, tok);
        }
        if let Some(ref routing_str) = bundle.routing {
            let routing = match routing_str.as_str() {
                "lan-only" => RoutingMode::LanOnly,
                "relay-only" => RoutingMode::RelayOnly,
                _ => RoutingMode::LanFirst,
            };
            combo_set_cur_sel(self.sync.cmb_routing, routing.to_index());
        }
        set_checked(self.sync.chk_lan_discovery, true);
        self.update_visibility();
        self.layout();
        self.save_sync_settings_ex(true);
        self.set_status("已从剪贴板导入配对配置并自动启用同步！");
    }

    fn trigger_cloud_provision(&mut self) {
        if self.cloud_provision_busy {
            return;
        }
        let method_idx = combo_get_cur_sel(self.sync.cmb_cf_method);
        let mode = if method_idx == 1 {
            ProvisionMode::CloudflareApi
        } else {
            ProvisionMode::WranglerCli
        };
        let cf_token = opt_non_empty(&get_text(self.sync.edt_cf_token));
        if mode == ProvisionMode::CloudflareApi && cf_token.is_none() {
            self.set_status("请先粘贴您的 Cloudflare API 令牌，或切换为 Wrangler 浏览器一键授权。");
            return;
        }
        let worker_name = opt_non_empty(&get_text(self.sync.edt_cf_worker_name));
        let existing_secret = opt_non_empty(&get_text(self.sync.edt_secret));
        let existing_token = opt_non_empty(&get_text(self.sync.edt_auth_secret));

        self.cloud_provision_busy = true;
        set_enabled(self.sync.btn_cf_deploy, false);
        set_text(
            self.sync.lbl_cf_progress,
            ProvisionStep::Preparing.status_label(),
        );
        self.set_status("正在一键部署个人 Cloudflare 零知识中继 Worker...");

        let req = CloudSyncProvisionRequest {
            mode,
            worker_name,
            cf_api_token: cf_token,
            cf_account_id: None,
            existing_relay_token: existing_token,
            existing_room_secret: existing_secret,
        };
        let hwnd_raw = self.hwnd.0 as isize;
        let results = Arc::clone(&self.worker_results);
        thread::spawn(move || {
            let res = provision_worker_sync(&req, |step| {
                if let Ok(mut guard) = results.lock() {
                    guard.cloud_provision_step = Some(step);
                }
                // SAFETY: Posting custom `WM_APP_CLOUD_PROVISION_STEP` to live UI window.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_CLOUD_PROVISION_STEP,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
            if let Ok(mut guard) = results.lock() {
                guard.cloud_provision_result = Some(res);
            }
            // SAFETY: Posting custom `WM_APP_CLOUD_PROVISION_DONE` to live UI window.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_CLOUD_PROVISION_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_cloud_provision_step(&mut self) {
        let step_opt = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.cloud_provision_step.take());
        if let Some(step) = step_opt {
            set_text(self.sync.lbl_cf_progress, step.status_label());
            self.set_status(step.status_label());
        }
    }

    fn on_cloud_provision_done(&mut self) {
        self.cloud_provision_busy = false;
        set_enabled(self.sync.btn_cf_deploy, true);
        let res_opt = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.cloud_provision_result.take());
        match res_opt {
            Some(Ok(artifacts)) => {
                apply_provisioned_to_daemon_config(&mut self.daemon_cfg, &artifacts);
                set_text(self.sync.edt_secret, &artifacts.room_secret);
                set_text(self.sync.edt_relay_url, &artifacts.ws_url);
                combo_set_cur_sel(
                    self.sync.cmb_auth_mode,
                    RelayAuthMode::BearerToken.to_index(),
                );
                set_text(self.sync.edt_auth_secret, &artifacts.relay_token);
                set_checked(self.sync.chk_lan_discovery, true);

                let _ = self.daemon_cfg.save(&self.config.config_path);
                let pipe = self.daemon_cfg.effective_pipe_name().to_string();
                if is_daemon_running(&pipe) {
                    let _ = stop_daemon(&pipe, DAEMON_SHUTDOWN_EVENT_NAME, Duration::from_secs(3));
                }
                let _ = start_daemon(&self.config.config_path);

                let health_txt = if artifacts.health_ok {
                    "健康检查通过"
                } else {
                    "Worker 已部署（DNS/路由生效中）"
                };
                set_text(
                    self.sync.lbl_cf_progress,
                    &format!("已连接：{} ({health_txt})", artifacts.ws_url),
                );
                self.update_room_id_preview();
                self.refresh_sync_qr_and_summary();
                self.refresh_overview();
                self.set_status(&format!(
                    "Cloudflare 中继部署成功（{}），配对二维码已更新！",
                    artifacts.ws_url
                ));
            }
            Some(Err(err)) => {
                set_text(self.sync.lbl_cf_progress, &format!("部署失败：{err}"));
                self.set_status(&format!("Cloudflare 中继部署失败：{err}"));
            }
            None => {}
        }
    }

    fn save_sync_settings(&mut self) {
        self.save_sync_settings_ex(false);
    }

    fn save_sync_settings_ex(&mut self, ensure_daemon_started: bool) {
        let device_id = get_text(self.sync.edt_device_id);
        let room = get_text(self.sync.edt_room);
        let secret = get_text(self.sync.edt_secret);
        let relay = get_text(self.sync.edt_relay_url);
        let mut auth_mode = RelayAuthMode::from_index(combo_get_cur_sel(self.sync.cmb_auth_mode));
        let auth_secret = get_text(self.sync.edt_auth_secret);
        if auth_mode == RelayAuthMode::None && !auth_secret.trim().is_empty() {
            auth_mode = RelayAuthMode::BearerToken;
            combo_set_cur_sel(self.sync.cmb_auth_mode, auth_mode.to_index());
        }
        let routing = RoutingMode::from_index(combo_get_cur_sel(self.sync.cmb_routing));
        let lan_discovery = is_checked(self.sync.chk_lan_discovery);
        let lan_port_str = get_text(self.sync.edt_lan_port);
        let lan_port = match lan_port_str.trim().parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                self.set_status("局域网端口号无效（请输入 0~65535 的整数）。");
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
            self.set_status(&format!("保存同步配置失败：{err}"));
            return;
        }

        let pipe = self.daemon_cfg.effective_pipe_name().to_string();
        if is_daemon_running(&pipe) {
            let _ = stop_daemon(&pipe, DAEMON_SHUTDOWN_EVENT_NAME, Duration::from_secs(3));
            match start_daemon(&self.config.config_path) {
                Ok(pid) => {
                    self.set_status(&format!("同步配置已保存并自动重启后台服务（PID {pid}）。"))
                }
                Err(err) => self.set_status(&format!("同步配置已保存，但重启后台服务失败：{err}")),
            }
        } else if ensure_daemon_started {
            match start_daemon(&self.config.config_path) {
                Ok(pid) => {
                    self.set_status(&format!("已生成配对密钥并启动后台同步服务（PID {pid}）。"))
                }
                Err(err) => self.set_status(&format!(
                    "配置与配对二维码已就绪（启动后台服务失败：{err}）。"
                )),
            }
        } else {
            self.set_status("同步配置已保存。");
        }
        self.update_room_id_preview();
        self.refresh_sync_qr_and_summary();
        self.refresh_overview();
    }

    fn refresh_history(&mut self) {
        let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 500);
        match pipe.get_history(200, 0) {
            Ok((entries, total)) => {
                self.all_history = entries;
                self.apply_history_filter();
                self.set_status(&format!(
                    "已加载 {} / {} 条本地加密剪贴板记录。",
                    self.all_history.len(),
                    total
                ));
            }
            Err(_) => {
                self.all_history.clear();
                self.apply_history_filter();
                self.set_status("后台同步服务未运行，请在「开始使用」页启动服务后刷新。");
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
                format!("{} (本机)", entry.source_device_id)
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
        set_checked(
            self.ime.chk_settings_auto_update,
            self.app_settings.auto_check_updates,
        );

        match self.app_settings.save(&self.config.settings_path) {
            Ok(()) => self.set_status("更新源设置已保存。"),
            Err(err) => self.set_status(&format!("保存更新源设置失败：{err}")),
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
        set_enabled(self.ime.btn_settings_check_update, false);
        set_enabled(self.updates.btn_download_install, false);
        set_text(self.updates.lbl_update_status, "正在检查新版本...");
        set_text(
            self.ime.lbl_settings_upd_status,
            "更新状态：正在检查新版本...",
        );
        self.set_status("正在通过 WinHTTP 查询最新版本...");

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
        set_enabled(self.ime.btn_settings_check_update, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.check_result.take());

        match result {
            Some(Ok(UpdateCheckResult::UpToDate { current, latest })) => {
                self.available_manifest = None;
                set_enabled(self.updates.btn_download_install, false);
                let msg = format!("已是最新版本（当前 v{current}，最新 v{latest}）");
                set_text(self.updates.lbl_update_status, &msg);
                set_text(
                    self.ime.lbl_settings_upd_status,
                    &format!("更新状态：{msg}"),
                );
                set_text(self.updates.lbl_sha256_status, "SHA-256 校验：无需下载");
                set_text(
                    self.updates.edt_release_notes,
                    "当前安装的已是最新官方版本。",
                );
                self.set_status("TactInput 已是最新版本。");
            }
            Some(Ok(UpdateCheckResult::UpdateAvailable(manifest))) => {
                let msg = format!(
                    "发现新版本 v{}（{}，{} 字节）",
                    manifest.version, manifest.installer_name, manifest.installer_size
                );
                set_text(self.updates.lbl_update_status, &msg);
                set_text(
                    self.ime.lbl_settings_upd_status,
                    &format!("更新状态：{msg}，可前往更新页一键安装"),
                );
                set_text(
                    self.updates.lbl_sha256_status,
                    &format!("预期 SHA-256：{}", manifest.installer_sha256),
                );
                let notes = if manifest.notes.trim().is_empty() {
                    format!(
                        "版本 v{}（发布于 {}）",
                        manifest.version, manifest.published_at
                    )
                } else {
                    manifest.notes.replace('\n', "\r\n")
                };
                set_text(self.updates.edt_release_notes, &notes);
                self.available_manifest = Some(manifest);
                set_enabled(self.updates.btn_download_install, true);
                self.set_status("发现新版本，点击「立即下载并更新」自动校验安装。");
            }
            Some(Err(err)) => {
                self.available_manifest = None;
                set_enabled(self.updates.btn_download_install, false);
                let msg = format!("检查更新失败：{err}");
                set_text(self.updates.lbl_update_status, &msg);
                set_text(
                    self.ime.lbl_settings_upd_status,
                    &format!("更新状态：{msg}"),
                );
                self.set_status(&msg);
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
            "SHA-256 校验：正在流式下载并实时计算摘要...",
        );
        self.set_status("正在下载官方安装程序...");

        thread::spawn(move || {
            let outcome = download_and_verify(&manifest, &dest_dir, |progress| {
                let pct = progress.percent().unwrap_or(0);
                if let Ok(mut guard) = results.lock() {
                    guard.download_progress =
                        Some((progress.downloaded_bytes, progress.total_bytes.unwrap_or(0)));
                }
                // SAFETY: Posting progress percentage to main window thread.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_DOWNLOAD_PROGRESS,
                        WPARAM(pct as usize),
                        LPARAM(0),
                    );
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
                    "SHA-256 校验：通过（完全匹配）",
                );
                let silent = is_checked(self.updates.chk_silent_update);
                let install_dir = current_install_dir();
                match launch_installer_update_ex(&verified_exe, &install_dir, silent, !silent) {
                    Ok(pid) => {
                        self.set_status(&format!(
                            "校验通过，已启动安装程序（PID {pid}），正在退出以完成更新..."
                        ));
                        // SAFETY: Posting WM_CLOSE to our own window.
                        unsafe {
                            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    Err(err) => {
                        set_enabled(self.updates.btn_download_install, true);
                        self.set_status(&format!("安装包校验通过，但启动失败：{err}"));
                    }
                }
            }
            Some(Err(err)) => {
                set_enabled(self.updates.btn_download_install, true);
                set_text(
                    self.updates.lbl_sha256_status,
                    &format!("SHA-256 校验失败：{err}"),
                );
                self.set_status(&format!("下载更新失败：{err}"));
            }
            None => {}
        }
    }

    fn sync_ime_controls_from_config(&self) {
        let cfg = &self.ime_config;
        combo_set_cur_sel(
            self.ime.cmb_default_mode,
            match cfg.default_input_mode {
                InputMode::Chinese => 0,
                InputMode::English => 1,
            },
        );
        combo_set_cur_sel(
            self.ime.cmb_shift_mode,
            match cfg.shift_toggle_mode {
                ShiftToggleMode::ShiftTap => 0,
                ShiftToggleMode::LeftShiftOnly => 1,
                ShiftToggleMode::RightShiftOnly => 2,
                ShiftToggleMode::CtrlSpaceOnly => 3,
                ShiftToggleMode::Disabled => 4,
            },
        );
        combo_set_cur_sel(
            self.ime.cmb_chinese_script,
            match cfg.chinese_script {
                ChineseScriptMode::Simplified => 0,
                ChineseScriptMode::Traditional => 1,
            },
        );
        combo_set_cur_sel(
            self.ime.cmb_page_size,
            cfg.page_size.saturating_sub(1).min(8),
        );
        combo_set_cur_sel(
            self.ime.cmb_orientation,
            match cfg.candidate_ui.orientation {
                CandidateOrientation::Horizontal => 0,
                CandidateOrientation::Vertical => 1,
            },
        );
        combo_set_cur_sel(
            self.ime.cmb_theme,
            match cfg.candidate_ui.theme {
                CandidateTheme::Light => 0,
                CandidateTheme::Dark => 1,
                CandidateTheme::System => 2,
            },
        );
        combo_set_cur_sel(
            self.ime.cmb_font_size,
            match cfg.candidate_ui.font_size_pt {
                0..=12 => 0,
                13..=14 => 1,
                15..=16 => 2,
                17..=18 => 3,
                19..=20 => 4,
                21..=22 => 5,
                _ => 6,
            },
        );

        set_checked(self.ime.chk_shift_raw, cfg.shift_commit_raw_preedit);
        set_checked(self.ime.chk_minus_equal_paging, cfg.minus_equal_paging);
        set_checked(
            self.ime.chk_comma_paging,
            cfg.punctuation.comma_period_paging,
        );
        set_checked(self.ime.chk_bracket_select, cfg.bracket_char_select);
        set_checked(self.ime.chk_auto_word, cfg.auto_word_formation);
        set_checked(
            self.ime.chk_contextual_prediction,
            cfg.contextual_prediction,
        );

        set_checked(
            self.ime.chk_show_comments,
            cfg.candidate_ui.show_candidate_comments,
        );
        set_checked(
            self.ime.chk_show_mode_badge,
            cfg.candidate_ui.show_mode_badge,
        );
        set_checked(
            self.ime.chk_chinese_punct,
            cfg.punctuation.chinese_punctuation,
        );
        set_checked(
            self.ime.chk_digit_punct,
            cfg.punctuation.smart_digit_halfwidth,
        );
        set_checked(
            self.ime.chk_auto_pair_punct,
            cfg.punctuation.auto_pair_quotes_and_brackets,
        );
        set_checked(
            self.ime.chk_en_punct_after_en,
            cfg.mixed_en.english_punct_after_inline_en,
        );
        set_checked(self.ime.chk_mixed_en, cfg.mixed_en.enabled);
        set_checked(
            self.ime.chk_auto_promote_en,
            cfg.mixed_en.auto_promote_non_pinyin,
        );
        set_checked(
            self.ime.chk_inline_cap_en,
            cfg.mixed_en.inline_capital_english,
        );
        set_checked(
            self.ime.chk_auto_space,
            cfg.mixed_en.auto_space_between_zh_en,
        );

        set_checked(self.ime.chk_fuzzy_master, cfg.fuzzy.enabled);
        set_checked(self.ime.chk_z_zh, cfg.fuzzy.z_zh);
        set_checked(self.ime.chk_c_ch, cfg.fuzzy.c_ch);
        set_checked(self.ime.chk_s_sh, cfg.fuzzy.s_sh);
        set_checked(self.ime.chk_l_n, cfg.fuzzy.l_n);
        set_checked(self.ime.chk_f_h, cfg.fuzzy.f_h);
        set_checked(self.ime.chk_r_l, cfg.fuzzy.r_l);
        set_checked(self.ime.chk_k_g, cfg.fuzzy.k_g);
        set_checked(self.ime.chk_an_ang, cfg.fuzzy.an_ang);
        set_checked(self.ime.chk_en_eng, cfg.fuzzy.en_eng);
        set_checked(self.ime.chk_in_ing, cfg.fuzzy.in_ing);
        set_checked(self.ime.chk_ian_iang, cfg.fuzzy.ian_iang);
        set_checked(self.ime.chk_uan_uang, cfg.fuzzy.uan_uang);
        set_checked(self.ime.chk_u_v, cfg.fuzzy.u_v);
    }

    fn save_ime_settings_from_ui(&mut self) {
        let mut cfg = self.ime_config.clone();
        cfg.default_input_mode = match combo_get_cur_sel(self.ime.cmb_default_mode) {
            1 => InputMode::English,
            _ => InputMode::Chinese,
        };
        cfg.shift_toggle_mode = match combo_get_cur_sel(self.ime.cmb_shift_mode) {
            1 => ShiftToggleMode::LeftShiftOnly,
            2 => ShiftToggleMode::RightShiftOnly,
            3 => ShiftToggleMode::CtrlSpaceOnly,
            4 => ShiftToggleMode::Disabled,
            _ => ShiftToggleMode::ShiftTap,
        };
        cfg.chinese_script = match combo_get_cur_sel(self.ime.cmb_chinese_script) {
            1 => ChineseScriptMode::Traditional,
            _ => ChineseScriptMode::Simplified,
        };
        cfg.page_size = (combo_get_cur_sel(self.ime.cmb_page_size) + 1).clamp(1, 9);
        cfg.candidate_ui.orientation = match combo_get_cur_sel(self.ime.cmb_orientation) {
            1 => CandidateOrientation::Vertical,
            _ => CandidateOrientation::Horizontal,
        };
        cfg.candidate_ui.theme = match combo_get_cur_sel(self.ime.cmb_theme) {
            1 => CandidateTheme::Dark,
            2 => CandidateTheme::System,
            _ => CandidateTheme::Light,
        };
        cfg.candidate_ui.font_size_pt = match combo_get_cur_sel(self.ime.cmb_font_size) {
            0 => 12,
            1 => 14,
            3 => 18,
            4 => 20,
            5 => 22,
            6 => 24,
            _ => 16,
        };
        cfg.candidate_ui.show_candidate_comments = is_checked(self.ime.chk_show_comments);
        cfg.candidate_ui.show_mode_badge = is_checked(self.ime.chk_show_mode_badge);

        cfg.shift_commit_raw_preedit = is_checked(self.ime.chk_shift_raw);
        cfg.minus_equal_paging = is_checked(self.ime.chk_minus_equal_paging);
        cfg.punctuation.comma_period_paging = is_checked(self.ime.chk_comma_paging);
        cfg.bracket_char_select = is_checked(self.ime.chk_bracket_select);
        cfg.auto_word_formation = is_checked(self.ime.chk_auto_word);
        cfg.contextual_prediction = is_checked(self.ime.chk_contextual_prediction);

        cfg.punctuation.chinese_punctuation = is_checked(self.ime.chk_chinese_punct);
        cfg.punctuation.smart_digit_halfwidth = is_checked(self.ime.chk_digit_punct);
        cfg.punctuation.auto_pair_quotes_and_brackets = is_checked(self.ime.chk_auto_pair_punct);
        cfg.mixed_en.english_punct_after_inline_en = is_checked(self.ime.chk_en_punct_after_en);
        cfg.mixed_en.enabled = is_checked(self.ime.chk_mixed_en);
        cfg.mixed_en.auto_promote_non_pinyin = is_checked(self.ime.chk_auto_promote_en);
        cfg.mixed_en.inline_capital_english = is_checked(self.ime.chk_inline_cap_en);
        cfg.mixed_en.auto_space_between_zh_en = is_checked(self.ime.chk_auto_space);

        cfg.fuzzy.enabled = is_checked(self.ime.chk_fuzzy_master);
        cfg.fuzzy.z_zh = is_checked(self.ime.chk_z_zh);
        cfg.fuzzy.c_ch = is_checked(self.ime.chk_c_ch);
        cfg.fuzzy.s_sh = is_checked(self.ime.chk_s_sh);
        cfg.fuzzy.l_n = is_checked(self.ime.chk_l_n);
        cfg.fuzzy.f_h = is_checked(self.ime.chk_f_h);
        cfg.fuzzy.r_l = is_checked(self.ime.chk_r_l);
        cfg.fuzzy.k_g = is_checked(self.ime.chk_k_g);
        cfg.fuzzy.an_ang = is_checked(self.ime.chk_an_ang);
        cfg.fuzzy.en_eng = is_checked(self.ime.chk_en_eng);
        cfg.fuzzy.in_ing = is_checked(self.ime.chk_in_ing);
        cfg.fuzzy.ian_iang = is_checked(self.ime.chk_ian_iang);
        cfg.fuzzy.uan_uang = is_checked(self.ime.chk_uan_uang);
        cfg.fuzzy.u_v = is_checked(self.ime.chk_u_v);

        self.ime_config = cfg.normalized();
        let path = ime_config_path_in(&self.config.data_dir);
        match save_ime_config(&path, &self.ime_config) {
            Ok(()) => self.set_status("已保存输入法配置并写入 ime_config.json（自动热生效）。"),
            Err(err) => self.set_status(&format!("保存输入法配置失败：{err}")),
        }
    }

    fn apply_fuzzy_preset(&mut self, fuzzy: FuzzyPinyinConfig, status_msg: &str) {
        self.ime_config.fuzzy = fuzzy;
        self.sync_ime_controls_from_config();
        let path = ime_config_path_in(&self.config.data_dir);
        match save_ime_config(&path, &self.ime_config) {
            Ok(()) => self.set_status(status_msg),
            Err(err) => self.set_status(&format!("保存模糊音预设失败：{err}")),
        }
    }

    fn toggle_autostart(&mut self, enable: bool) {
        let daemon_exe = find_sibling_binary(DAEMON_EXE_NAME)
            .unwrap_or_else(|| current_install_dir().join(DAEMON_EXE_NAME));
        match set_autostart_enabled(enable, &daemon_exe, &self.config.config_path) {
            Ok(()) => {
                set_checked(self.overview.chk_autostart, enable);
                set_checked(self.ime.chk_ime_autostart, enable);
                self.set_status(if enable {
                    "已开启登录 Windows 时自动运行后台服务。"
                } else {
                    "已关闭开机自动运行。"
                });
            }
            Err(err) => {
                set_checked(self.overview.chk_autostart, !enable);
                set_checked(self.ime.chk_ime_autostart, !enable);
                self.set_status(&format!("更新开机自启设置失败：{err}"));
            }
        }
    }

    fn reset_ime_settings(&mut self) {
        self.ime_config = ImeConfig::default();
        self.sync_ime_controls_from_config();
        let path = ime_config_path_in(&self.config.data_dir);
        match save_ime_config(&path, &self.ime_config) {
            Ok(()) => self.set_status("已恢复默认输入法配置。"),
            Err(err) => self.set_status(&format!("重置输入法配置失败：{err}")),
        }
    }

    fn selected_listview_index(lv: HWND) -> Option<usize> {
        // SAFETY: Querying single-selection row index on valid ListView.
        let idx = unsafe {
            SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0
        };
        if idx >= 0 {
            Some(idx as usize)
        } else {
            None
        }
    }

    fn refresh_dict_installed_list(&mut self) {
        self.effective_dicts = list_effective_installed_packs(
            &self.config.data_dir,
            self.config.install_dicts_dir.as_deref(),
        );
        // SAFETY: Clearing and repopulating installed & built-in packs ListView on UI thread.
        unsafe {
            SendMessageW(
                self.dicts.lv_installed,
                LVM_DELETEALLITEMS,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        let mut builtin_count = 0usize;
        for (i, entry) in self.effective_dicts.iter().enumerate() {
            let pack = &entry.record;
            if entry.is_builtin {
                builtin_count += 1;
            }
            let row = i as i32;
            insert_listview_row(self.dicts.lv_installed, row, &pack.name);
            let cat_label = match entry.source {
                EffectivePackSource::Builtin => format!("内置 · {}", pack.category),
                EffectivePackSource::BuiltinUpdated => format!("内置(云端) · {}", pack.category),
                EffectivePackSource::Local => format!("本地 · {}", pack.category),
                EffectivePackSource::Subscribed => pack.category.clone(),
            };
            set_listview_subitem(self.dicts.lv_installed, row, 1, &cat_label);
            set_listview_subitem(
                self.dicts.lv_installed,
                row,
                2,
                &pack.entry_count.to_string(),
            );
            let bias_str = if pack.priority_bias >= 1200 {
                format!("强优 (+{})", pack.priority_bias)
            } else if pack.priority_bias > 0 {
                format!("优先 (+{})", pack.priority_bias)
            } else if pack.priority_bias == 0 {
                "标准 (0)".to_string()
            } else {
                format!("低干扰 ({})", pack.priority_bias)
            };
            set_listview_subitem(self.dicts.lv_installed, row, 3, &bias_str);
            set_listview_subitem(
                self.dicts.lv_installed,
                row,
                4,
                if pack.enabled {
                    "已启用"
                } else {
                    "已停用"
                },
            );
        }
        let hint = format!(
            "当前代次 v{} | 已加载 {} 个扩展词库（含 {} 个内置词库）| base_zh / base_en 始终作为只读底座加载。",
            self.active_dicts.generation,
            self.effective_dicts.len(),
            builtin_count
        );
        set_text(self.dicts.lbl_dict_hint, &hint);
    }

    fn refresh_dict_remote_list(&self) {
        // SAFETY: Clearing and repopulating remote manifest ListView on UI thread.
        unsafe {
            SendMessageW(
                self.dicts.lv_remote,
                LVM_DELETEALLITEMS,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        for (i, pack) in self.remote_dict_packs.iter().enumerate() {
            let row = i as i32;
            insert_listview_row(self.dicts.lv_remote, row, &pack.name);
            set_listview_subitem(self.dicts.lv_remote, row, 1, &pack.version);
            set_listview_subitem(self.dicts.lv_remote, row, 2, &pack.entry_count.to_string());
            set_listview_subitem(self.dicts.lv_remote, row, 3, &pack.license);
            let status = match self.effective_dicts.iter().find(|e| e.record.id == pack.id) {
                Some(local) if local.record.sha256.eq_ignore_ascii_case(&pack.sha256) => "已是最新",
                Some(_) => "可更新",
                None => "未安装",
            };
            set_listview_subitem(self.dicts.lv_remote, row, 4, status);
        }
    }

    fn toggle_selected_installed_pack(&mut self) {
        let Some(idx) = Self::selected_listview_index(self.dicts.lv_installed) else {
            self.set_status("请先在「已安装与内置词库」列表中选中一行。");
            return;
        };
        let Some(entry) = self.effective_dicts.get(idx).cloned() else {
            return;
        };
        let pack = &entry.record;
        match set_pack_enabled_with_builtin(
            &self.config.data_dir,
            self.config.install_dicts_dir.as_deref(),
            &pack.id,
            !pack.enabled,
        ) {
            Ok(updated) => {
                self.active_dicts = updated;
                self.refresh_dict_installed_list();
                self.refresh_dict_remote_list();
                self.set_status(&format!(
                    "词库「{}」已{}。",
                    pack.name,
                    if !pack.enabled { "启用" } else { "停用" }
                ));
            }
            Err(err) => self.set_status(&format!("切换词库状态失败：{err}")),
        }
    }

    fn cycle_selected_pack_priority(&mut self) {
        let Some(idx) = Self::selected_listview_index(self.dicts.lv_installed) else {
            self.set_status("请先选中一个词库。");
            return;
        };
        let Some(entry) = self.effective_dicts.get(idx).cloned() else {
            return;
        };
        let pack = &entry.record;
        let new_bias = match pack.priority_bias {
            b if b < 0 => 0,
            0..=799 => 800,
            800..=1499 => 1500,
            _ => -1000,
        };
        match set_pack_priority_bias_with_builtin(
            &self.config.data_dir,
            self.config.install_dicts_dir.as_deref(),
            &pack.id,
            new_bias,
        ) {
            Ok(updated) => {
                self.active_dicts = updated;
                self.refresh_dict_installed_list();
                self.set_status(&format!("已更新词库「{}」权重。", pack.name));
            }
            Err(err) => self.set_status(&format!("调整权重失败：{err}")),
        }
    }

    fn remove_selected_installed_pack(&mut self) {
        let Some(idx) = Self::selected_listview_index(self.dicts.lv_installed) else {
            self.set_status("请先选中要删除的扩展词库。");
            return;
        };
        let Some(entry) = self.effective_dicts.get(idx).cloned() else {
            return;
        };
        let pack = &entry.record;
        match remove_or_reset_pack_with_builtin(
            &self.config.data_dir,
            self.config.install_dicts_dir.as_deref(),
            &pack.id,
        ) {
            Ok((updated, reset_to_builtin)) => {
                self.active_dicts = updated;
                self.refresh_dict_installed_list();
                self.refresh_dict_remote_list();
                if reset_to_builtin {
                    self.set_status(&format!(
                        "已清除词库「{}」的云端更新缓存并恢复为随程序内置版本。",
                        pack.name
                    ));
                } else {
                    self.set_status(&format!("已移除词库「{}」。", pack.name));
                }
            }
            Err(err) => self.set_status(&format!("移除词库失败：{err}")),
        }
    }

    fn trigger_local_dict_import(&mut self) {
        let Some(path) = self.browse_local_dict_file() else {
            return;
        };
        match import_local_dict_file(&self.config.data_dir, &path, None) {
            Ok(rec) => {
                if let Ok(m) =
                    load_active_dict_manifest(&dicts_active_path_in(&self.config.data_dir))
                {
                    self.active_dicts = m;
                }
                self.refresh_dict_installed_list();
                self.set_status(&format!(
                    "成功导入词库「{}」({} 条)，已原子写入并热更新！",
                    rec.name, rec.entry_count
                ));
            }
            Err(err) => self.set_status(&format!("导入本地词库失败：{err}")),
        }
    }

    fn browse_local_dict_file(&self) -> Option<PathBuf> {
        let filter: Vec<u16> =
            "词库文件 (*.scel;*.dict.yaml;*.yaml;*.txt)\0*.scel;*.dict.yaml;*.yaml;*.txt\0所有文件 (*.*)\0*.*\0\0"
                .encode_utf16()
                .collect();
        let mut buf = vec![0u16; 1024];
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        // SAFETY: Standard synchronous Win32 common file open dialog with valid owner HWND and buffer.
        if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = PathBuf::from(String::from_utf16_lossy(&buf[..end]));
            Some(path)
        } else {
            None
        }
    }

    fn trigger_dict_manifest_fetch(&mut self) {
        if self.dict_busy {
            return;
        }
        let url = get_text(self.dicts.edt_manifest_url).trim().to_string();
        let effective_url = if url.is_empty() {
            default_dict_manifest_url()
        } else {
            url
        };
        self.dict_busy = true;
        set_enabled(self.dicts.btn_refresh_remote, false);
        self.set_status("正在拉取静态词库订阅列表...");

        let results = Arc::clone(&self.worker_results);
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let outcome = fetch_dict_manifest(&effective_url).map_err(|e| e.to_string());
            if let Ok(mut guard) = results.lock() {
                guard.dict_manifest_result = Some(outcome);
            }
            // SAFETY: Posting completion notification back to main UI HWND.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_DICT_MANIFEST_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_dict_manifest_done(&mut self) {
        self.dict_busy = false;
        set_enabled(self.dicts.btn_refresh_remote, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.dict_manifest_result.take());
        match result {
            Some(Ok(manifest)) => {
                self.remote_dict_packs = manifest.packs;
                self.refresh_dict_remote_list();
                self.set_status(&format!(
                    "已拉取 {} 个可用开源词库包（SHA-256 校验就绪）。",
                    self.remote_dict_packs.len()
                ));
            }
            Some(Err(err)) => {
                self.set_status(&format!("获取词库清单失败：{err}"));
            }
            None => {}
        }
    }

    fn trigger_dict_pack_install(&mut self) {
        if self.dict_busy {
            return;
        }
        let Some(idx) = Self::selected_listview_index(self.dicts.lv_remote) else {
            self.set_status("请先在「开源精选词库订阅」列表中选择一个词库包。");
            return;
        };
        let Some(pack) = self.remote_dict_packs.get(idx).cloned() else {
            return;
        };
        self.dict_busy = true;
        set_enabled(self.dicts.btn_install_remote, false);
        self.set_status(&format!("正在下载并校验「{}」...", pack.name));

        let data_dir = self.config.data_dir.clone();
        let results = Arc::clone(&self.worker_results);
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let outcome =
                install_or_update_pack_from_manifest(&data_dir, &pack).map_err(|e| e.to_string());
            if let Ok(mut guard) = results.lock() {
                guard.dict_install_result = Some(outcome);
            }
            // SAFETY: Posting completion notification back to main UI HWND.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_DICT_INSTALL_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_dict_install_done(&mut self) {
        self.dict_busy = false;
        set_enabled(self.dicts.btn_install_remote, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.dict_install_result.take());
        match result {
            Some(Ok(rec)) => {
                if let Ok(m) =
                    load_active_dict_manifest(&dicts_active_path_in(&self.config.data_dir))
                {
                    self.active_dicts = m;
                }
                self.refresh_dict_installed_list();
                self.refresh_dict_remote_list();
                self.set_status(&format!(
                    "词库「{}」已完成 SHA-256 校验并热更新切换！",
                    rec.name
                ));
            }
            Some(Err(err)) => {
                self.set_status(&format!("下载/安装词库失败：{err}"));
            }
            None => {}
        }
    }

    fn trigger_dict_auto_sync(&mut self, force: bool, silent: bool) {
        if self.dict_busy {
            return;
        }
        let ui_url = get_text(self.dicts.edt_manifest_url);
        let effective_url = resolve_dict_manifest_url(
            if ui_url.trim().is_empty() {
                None
            } else {
                Some(ui_url.trim())
            },
            &self.app_settings,
        );
        self.dict_busy = true;
        self.dict_auto_sync_silent = silent;
        set_enabled(self.dicts.btn_sync_dicts_now, false);
        if !silent {
            self.set_status("正在自动检查并同步内置/订阅词库...");
        }
        let _ = force;
        let data_dir = self.config.data_dir.clone();
        let install_dicts_dir = self.config.install_dicts_dir.clone();
        let results = Arc::clone(&self.worker_results);
        let hwnd_raw = self.hwnd.0 as isize;
        thread::spawn(move || {
            let outcome = sync_builtin_and_subscribed_packs(
                &data_dir,
                install_dicts_dir.as_deref(),
                &effective_url,
            )
            .map_err(|e| e.to_string());
            if let Ok(mut guard) = results.lock() {
                guard.dict_auto_sync_result = Some(outcome);
            }
            // SAFETY: Posting completion notification back to main UI HWND.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut c_void)),
                    WM_APP_DICT_AUTO_SYNC_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn on_dict_auto_sync_done(&mut self) {
        self.dict_busy = false;
        let silent = self.dict_auto_sync_silent;
        self.dict_auto_sync_silent = false;
        set_enabled(self.dicts.btn_sync_dicts_now, true);
        let result = self
            .worker_results
            .lock()
            .ok()
            .and_then(|mut g| g.dict_auto_sync_result.take());
        match result {
            Some(Ok(report)) => {
                self.app_settings.last_dict_sync_unix_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let _ = self.app_settings.save(&self.config.settings_path);
                if let Ok(m) =
                    load_active_dict_manifest(&dicts_active_path_in(&self.config.data_dir))
                {
                    self.active_dicts = m;
                }
                self.refresh_dict_installed_list();
                self.refresh_dict_remote_list();
                if !report.updated_packs.is_empty() {
                    self.set_status(&format!(
                        "已自动更新 {} 个词库（{}）并热加载生效！",
                        report.updated_packs.len(),
                        report.updated_packs.join("、")
                    ));
                } else if !silent {
                    self.set_status(&format!(
                        "内置与订阅词库已是最新（已核验 {} 个词库包）。",
                        report.checked_packs
                    ));
                }
            }
            Some(Err(err)) if !silent => {
                self.set_status(&format!("自动同步词库失败：{err}"));
            }
            Some(Err(_)) | None => {}
        }
    }

    fn button_style(&self, control_id: usize) -> ButtonStyle {
        match control_id {
            IDC_NAV_OVERVIEW => ButtonStyle::NavItem(TabPage::Overview),
            IDC_NAV_IME => ButtonStyle::NavItem(TabPage::ImeSettings),
            IDC_NAV_DICTS => ButtonStyle::NavItem(TabPage::DictManager),
            IDC_NAV_HISTORY => ButtonStyle::NavItem(TabPage::History),
            IDC_NAV_SYNC => ButtonStyle::NavItem(TabPage::Sync),
            IDC_NAV_UPDATES => ButtonStyle::NavItem(TabPage::Updates),

            IDC_BTN_IME_TAB_GENERAL => ButtonStyle::SubTab(0),
            IDC_BTN_IME_TAB_APPEAR => ButtonStyle::SubTab(1),
            IDC_BTN_IME_TAB_FUZZY => ButtonStyle::SubTab(2),
            IDC_BTN_IME_TAB_UPDATE => ButtonStyle::SubTab(3),
            IDC_BTN_THEME_TOGGLE => ButtonStyle::ThemeToggle,

            IDC_BTN_REGISTER_IME => {
                if self.ime_fully_ready {
                    ButtonStyle::Secondary
                } else {
                    ButtonStyle::Primary
                }
            }
            IDC_BTN_TOGGLE_DAEMON => {
                if self.daemon_running {
                    ButtonStyle::SubtleDanger
                } else {
                    ButtonStyle::Primary
                }
            }
            IDC_BTN_SAVE_SYNC
            | IDC_BTN_QUICK_ENABLE_SYNC
            | IDC_BTN_CF_DEPLOY
            | IDC_BTN_SAVE_ADV_SYNC
            | IDC_BTN_COPY_SELECTED
            | IDC_BTN_CHECK_UPDATES
            | IDC_BTN_DOWNLOAD_INSTALL
            | IDC_BTN_IME_APPLY
            | IDC_BTN_IME_CHECK_UPDATE
            | IDC_BTN_DICT_INSTALL_REMOTE => ButtonStyle::Primary,

            IDC_BTN_CLOUD_MODE_DEPLOY => {
                if self.sync_cloud_mode == CloudSetupMode::Deploy {
                    ButtonStyle::Primary
                } else {
                    ButtonStyle::Secondary
                }
            }
            IDC_BTN_CLOUD_MODE_MANUAL => {
                if self.sync_cloud_mode == CloudSetupMode::Manual {
                    ButtonStyle::Primary
                } else {
                    ButtonStyle::Secondary
                }
            }

            IDC_BTN_UNREGISTER_IME | IDC_BTN_CLEAR_HISTORY | IDC_BTN_DICT_REMOVE => {
                ButtonStyle::SubtleDanger
            }

            IDC_BTN_TOGGLE_SYNC_ADV | IDC_BTN_TOGGLE_UPDATE_ADV => ButtonStyle::Link,

            IDC_CHK_IME_MIXED_EN
            | IDC_CHK_IME_AUTO_PROMOTE_EN
            | IDC_CHK_IME_INLINE_EN
            | IDC_CHK_IME_AUTO_SPACE
            | IDC_CHK_IME_CHINESE_PUNCT
            | IDC_CHK_IME_DIGIT_PUNCT
            | IDC_CHK_IME_AUTO_PAIR_PUNCT
            | IDC_CHK_IME_EN_PUNCT
            | IDC_CHK_IME_COMMA_PAGING
            | IDC_CHK_IME_MINUS_PAGING
            | IDC_CHK_IME_BRACKET_SELECT
            | IDC_CHK_IME_SHIFT_RAW
            | IDC_CHK_IME_AUTO_WORD
            | IDC_CHK_IME_CONTEXTUAL
            | IDC_CHK_IME_AUTOSTART
            | IDC_CHK_IME_SHOW_COMMENTS
            | IDC_CHK_IME_SHOW_BADGE
            | IDC_CHK_IME_FUZZY_MASTER
            | IDC_CHK_IME_AUTO_UPDATE
            | IDC_CHK_DICT_AUTO_UPDATE => ButtonStyle::ToggleSwitch,

            IDC_CHK_IME_FZ_ZH | IDC_CHK_IME_FZ_CH | IDC_CHK_IME_FZ_SH | IDC_CHK_IME_FZ_NL
            | IDC_CHK_IME_FZ_FH | IDC_CHK_IME_FZ_RL | IDC_CHK_IME_FZ_KG | IDC_CHK_IME_FZ_AN
            | IDC_CHK_IME_FZ_EN | IDC_CHK_IME_FZ_IN | IDC_CHK_IME_FZ_IAN | IDC_CHK_IME_FZ_UAN
            | IDC_CHK_IME_FZ_UV => ButtonStyle::FilterChip,

            _ => ButtonStyle::Secondary,
        }
    }

    fn handle_command(&mut self, control_id: usize, notify_code: u16) {
        match control_id {
            IDC_NAV_OVERVIEW => self.select_tab(TabPage::Overview),
            IDC_NAV_IME => self.select_tab(TabPage::ImeSettings),
            IDC_NAV_DICTS => self.select_tab(TabPage::DictManager),
            IDC_NAV_HISTORY => self.select_tab(TabPage::History),
            IDC_NAV_SYNC => self.select_tab(TabPage::Sync),
            IDC_NAV_UPDATES => self.select_tab(TabPage::Updates),
            IDC_BTN_THEME_TOGGLE => {
                self.app_settings.app_theme = self.app_settings.app_theme.next();
                let _ = self.app_settings.save(&self.config.settings_path);
                self.apply_theme();
                self.set_status(&format!(
                    "界面主题已切换为「{}」。",
                    self.app_settings.app_theme.button_label()
                ));
            }

            IDC_BTN_IME_TAB_GENERAL => self.select_ime_subtab(0),
            IDC_BTN_IME_TAB_APPEAR => self.select_ime_subtab(1),
            IDC_BTN_IME_TAB_FUZZY => self.select_ime_subtab(2),
            IDC_BTN_IME_TAB_UPDATE => self.select_ime_subtab(3),

            IDC_CMB_IME_PAGE_SIZE
            | IDC_CMB_IME_DEFAULT_MODE
            | IDC_CMB_IME_SHIFT_MODE
            | IDC_CMB_IME_CHINESE_SCRIPT
            | IDC_CMB_IME_ORIENTATION
            | IDC_CMB_IME_THEME
            | IDC_CMB_IME_FONT_SIZE
                if notify_code == 1 =>
            {
                self.save_ime_settings_from_ui()
            }
            IDC_CHK_IME_MIXED_EN
            | IDC_CHK_IME_AUTO_PROMOTE_EN
            | IDC_CHK_IME_INLINE_EN
            | IDC_CHK_IME_AUTO_SPACE
            | IDC_CHK_IME_CHINESE_PUNCT
            | IDC_CHK_IME_DIGIT_PUNCT
            | IDC_CHK_IME_AUTO_PAIR_PUNCT
            | IDC_CHK_IME_EN_PUNCT
            | IDC_CHK_IME_COMMA_PAGING
            | IDC_CHK_IME_MINUS_PAGING
            | IDC_CHK_IME_BRACKET_SELECT
            | IDC_CHK_IME_SHOW_COMMENTS
            | IDC_CHK_IME_SHOW_BADGE
            | IDC_CHK_IME_SHIFT_RAW
            | IDC_CHK_IME_AUTO_WORD
            | IDC_CHK_IME_CONTEXTUAL
            | IDC_CHK_IME_FUZZY_MASTER
            | IDC_CHK_IME_FZ_ZH
            | IDC_CHK_IME_FZ_CH
            | IDC_CHK_IME_FZ_SH
            | IDC_CHK_IME_FZ_NL
            | IDC_CHK_IME_FZ_FH
            | IDC_CHK_IME_FZ_RL
            | IDC_CHK_IME_FZ_KG
            | IDC_CHK_IME_FZ_AN
            | IDC_CHK_IME_FZ_EN
            | IDC_CHK_IME_FZ_IN
            | IDC_CHK_IME_FZ_IAN
            | IDC_CHK_IME_FZ_UAN
            | IDC_CHK_IME_FZ_UV => self.save_ime_settings_from_ui(),
            IDC_BTN_IME_APPLY => {
                self.save_ime_settings_from_ui();
                self.trigger_inline_confirm(IDC_BTN_IME_APPLY, "✓ 已热生效");
            }
            IDC_BTN_IME_RESET => self.reset_ime_settings(),
            IDC_BTN_IME_FUZZY_SOUTH => self.apply_fuzzy_preset(
                FuzzyPinyinConfig::southern_preset(),
                "已应用南方常用模糊音预设。",
            ),
            IDC_BTN_IME_FUZZY_ALL => self
                .apply_fuzzy_preset(FuzzyPinyinConfig::all_enabled(), "已开启全部 13 组模糊音。"),
            IDC_BTN_IME_FUZZY_CLEAR => {
                self.apply_fuzzy_preset(FuzzyPinyinConfig::default(), "已关闭全部模糊音。")
            }
            IDC_CHK_IME_AUTOSTART => {
                let enable = is_checked(self.ime.chk_ime_autostart);
                self.toggle_autostart(enable);
            }
            IDC_CHK_IME_AUTO_UPDATE => {
                let auto = is_checked(self.ime.chk_settings_auto_update);
                set_checked(self.updates.chk_auto_updates, auto);
                self.save_update_settings();
            }
            IDC_BTN_IME_CHECK_UPDATE => self.trigger_update_check(),
            IDC_BTN_IME_OPEN_UPDATES => self.select_tab(TabPage::Updates),
            IDC_BTN_IME_OPEN_DATA_DIR => match open_directory_in_explorer(&self.config.data_dir) {
                Ok(()) => self.set_status("已在资源管理器中打开配置数据目录。"),
                Err(err) => self.set_status(&format!("打开目录失败：{err}")),
            },

            IDC_BTN_DICT_TOGGLE => self.toggle_selected_installed_pack(),
            IDC_BTN_DICT_PRIORITY => self.cycle_selected_pack_priority(),
            IDC_BTN_DICT_REMOVE => self.remove_selected_installed_pack(),
            IDC_BTN_DICT_IMPORT => self.trigger_local_dict_import(),
            IDC_BTN_DICT_REFRESH_REMOTE => self.trigger_dict_manifest_fetch(),
            IDC_BTN_DICT_INSTALL_REMOTE => self.trigger_dict_pack_install(),
            IDC_CHK_DICT_AUTO_UPDATE => {
                self.app_settings.auto_update_dicts = is_checked(self.dicts.chk_auto_update_dicts);
                match self.app_settings.save(&self.config.settings_path) {
                    Ok(()) => self.set_status(if self.app_settings.auto_update_dicts {
                        "已开启内置与订阅词库自动同步更新。"
                    } else {
                        "已关闭词库自动同步更新。"
                    }),
                    Err(err) => self.set_status(&format!("保存词库自动更新设置失败：{err}")),
                }
            }
            IDC_BTN_DICT_SYNC_NOW => self.trigger_dict_auto_sync(true, false),

            IDC_BTN_REGISTER_IME => self.trigger_ime_registration(true),
            IDC_BTN_UNREGISTER_IME => self.trigger_ime_registration(false),
            IDC_BTN_SET_DEFAULT_IME => match set_as_default_ime() {
                Ok(()) => {
                    self.set_status("已将 TactInput 拼音设为默认输入法。");
                    self.refresh_overview();
                }
                Err(err) => self.set_status(&format!("设为默认输入法失败：{err}")),
            },
            IDC_BTN_OPEN_LANG_SETTINGS => match open_windows_language_settings() {
                Ok(()) => self.set_status("已打开 Windows 系统语言设置。"),
                Err(err) => self.set_status(&format!("打开系统设置失败：{err}")),
            },
            IDC_BTN_TOGGLE_DAEMON => {
                let pipe = self.daemon_cfg.effective_pipe_name().to_string();
                if self.daemon_running || is_daemon_running(&pipe) {
                    match stop_daemon(&pipe, DAEMON_SHUTDOWN_EVENT_NAME, Duration::from_secs(3)) {
                        Ok(true) => self.set_status("后台剪贴板同步服务已停止。"),
                        Ok(false) => self.set_status("后台同步服务当前未在运行。"),
                        Err(err) => self.set_status(&format!("停止服务失败：{err}")),
                    }
                } else {
                    if !self.config.config_path.exists() {
                        let _ = self.daemon_cfg.save(&self.config.config_path);
                    }
                    match start_daemon(&self.config.config_path) {
                        Ok(pid) => {
                            self.set_status(&format!("已启动后台剪贴板同步服务（PID {pid}）。"));
                            thread::sleep(Duration::from_millis(180));
                        }
                        Err(err) => self.set_status(&format!("启动服务失败：{err}")),
                    }
                }
                self.refresh_overview();
            }
            IDC_BTN_REFRESH_OVERVIEW => {
                self.refresh_overview();
                self.set_status("状态已刷新。");
            }
            IDC_CHK_AUTOSTART => {
                let enable = is_checked(self.overview.chk_autostart);
                self.toggle_autostart(enable);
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
                self.refresh_sync_qr_and_summary();
                self.set_status("已生成 256 位随机同步密钥，请点击「保存高级设置」。");
            }
            IDC_BTN_COPY_SECRET => {
                let secret = get_text(self.sync.edt_secret);
                if secret.trim().is_empty() {
                    self.set_status("当前尚未设置同步密钥，可点击「随机生成」。");
                } else {
                    match copy_text_to_clipboard(&secret) {
                        Ok(()) => {
                            self.set_status("已复制同步密钥到系统剪贴板。");
                            self.trigger_inline_confirm(IDC_BTN_COPY_SECRET, "✓ 已复制");
                        }
                        Err(err) => self.set_status(&format!("复制密钥失败：{err}")),
                    }
                }
            }
            IDC_EDT_SECRET | IDC_EDT_ROOM if notify_code == EN_CHANGE as u16 => {
                self.update_room_id_preview();
                self.refresh_sync_qr_and_summary();
            }
            IDC_BTN_QUICK_ENABLE_SYNC => self.quick_enable_sync(),
            IDC_BTN_COPY_PAIRING_URI => {
                self.copy_pairing_uri();
                if self.current_pairing_bundle().is_some() {
                    self.trigger_inline_confirm(IDC_BTN_COPY_PAIRING_URI, "✓ 已复制");
                }
            }
            IDC_BTN_IMPORT_PAIRING => self.import_pairing_from_clipboard(),
            IDC_BTN_CLOUD_MODE_DEPLOY => self.set_sync_cloud_mode(CloudSetupMode::Deploy),
            IDC_BTN_CLOUD_MODE_MANUAL => self.set_sync_cloud_mode(CloudSetupMode::Manual),
            IDC_CMB_CF_METHOD if notify_code == 1 => {
                self.update_visibility();
                self.layout();
                self.invalidate();
            }
            IDC_BTN_CF_DEPLOY => self.trigger_cloud_provision(),
            IDC_BTN_SAVE_SYNC | IDC_BTN_SAVE_ADV_SYNC => {
                self.save_sync_settings();
                self.trigger_inline_confirm(control_id, "✓ 已保存");
            }
            IDC_BTN_TOGGLE_SYNC_ADV => {
                self.set_sync_advanced_expanded(!self.sync_advanced_expanded);
            }

            IDC_EDT_SEARCH if notify_code == EN_CHANGE as u16 => self.apply_history_filter(),
            IDC_BTN_REFRESH_HISTORY => self.refresh_history(),
            IDC_BTN_COPY_SELECTED => {
                if let Some(entry) = self.selected_history_entry().cloned() {
                    match copy_text_to_clipboard(&entry.text) {
                        Ok(()) => self.set_status("已复制选中内容到系统剪贴板。"),
                        Err(err) => self.set_status(&format!("复制失败：{err}")),
                    }
                } else {
                    self.set_status("请先在列表中选择一条剪贴板记录。");
                }
            }
            IDC_BTN_DELETE_SELECTED => {
                if let Some(entry) = self.selected_history_entry().cloned() {
                    let pipe = PipeClient::with_timeout(self.daemon_cfg.effective_pipe_name(), 500);
                    match pipe.delete_entry(&entry.id) {
                        Ok(()) => {
                            self.set_status("已删除选中的剪贴板记录。");
                            self.refresh_history();
                        }
                        Err(err) => self.set_status(&format!("删除失败：{err}")),
                    }
                } else {
                    self.set_status("请先选择要删除的记录。");
                }
            }
            IDC_BTN_CLEAR_HISTORY => {
                let msg_w = to_wide_null("确定要清空全部本地加密剪贴板历史记录吗？");
                let cap_w = to_wide_null("TactInput — 清空历史");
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
                            self.set_status("已清空全部剪贴板历史记录。");
                            self.refresh_history();
                        }
                        Err(err) => self.set_status(&format!("清空失败：{err}")),
                    }
                }
            }

            IDC_CHK_AUTO_UPDATES => self.save_update_settings(),
            IDC_BTN_SAVE_UPDATE_SETTINGS => {
                self.save_update_settings();
                self.trigger_inline_confirm(IDC_BTN_SAVE_UPDATE_SETTINGS, "✓ 已保存");
            }
            IDC_BTN_CHECK_UPDATES => self.trigger_update_check(),
            IDC_BTN_DOWNLOAD_INSTALL => self.trigger_download_and_install(),
            IDC_BTN_TOGGLE_UPDATE_ADV => {
                self.set_update_advanced_expanded(!self.update_advanced_expanded);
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
        if nmhdr.idFrom == IDC_LV_HISTORY && nmhdr.code == LVN_ITEMCHANGED {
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
        self.nav_pill_spring
            .snap(nav_item_y_for_tab(self.active_tab, new_dpi) as f32);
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
        self.invalidate();
    }

    fn handle_ctlcolor(&self, hdc: HDC, child: HWND) -> LRESULT {
        let on_canvas = child == self.lbl_status_bar;
        let (bg_col, brush) = if on_canvas {
            (self.palette.bg, self.brushes.canvas)
        } else {
            (self.palette.card, self.brushes.card)
        };

        let text_col = if child == self.lbl_status_bar
            || child == self.overview.lbl_ime_detail
            || child == self.overview.lbl_daemon_detail
            || child == self.sync.lbl_room_id_preview
            || child == self.sync.lbl_sync_hint
            || child == self.sync.lbl_cf_progress
            || child == self.updates.lbl_sha256_status
        {
            self.palette.text_muted
        } else if (child == self.overview.lbl_ime_status && self.ime_fully_ready)
            || (child == self.overview.lbl_daemon_status && self.daemon_running)
        {
            self.palette.success
        } else if child == self.overview.lbl_guide_lines {
            self.palette.text_sec
        } else {
            self.palette.ink
        };

        // SAFETY: Configuring colors on GDI device context provided by `WM_CTLCOLOR*`.
        unsafe {
            SetBkMode(hdc, OPAQUE);
            SetBkColor(hdc, COLORREF(bg_col));
            SetTextColor(hdc, COLORREF(text_col));
        }
        LRESULT(brush.0 as isize)
    }

    fn handle_ctlcolor_edit(&self, hdc: HDC) -> LRESULT {
        // SAFETY: Configuring edit/combo control colors on GDI device context provided by `WM_CTLCOLOR*`.
        unsafe {
            SetBkMode(hdc, OPAQUE);
            SetBkColor(hdc, COLORREF(self.palette.edit_bg));
            SetTextColor(hdc, COLORREF(self.palette.edit_text));
        }
        LRESULT(self.brushes.edit.0 as isize)
    }

    fn handle_paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: Standard `BeginPaint` / `EndPaint` pair with double-buffered offscreen DC.
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        if hdc.is_invalid() {
            return;
        }

        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let cw = (client.right - client.left).max(1);
        let ch = (client.bottom - client.top).max(1);

        // SAFETY: Offscreen memory DC prevents all resize/tab-switch flicker.
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let mem_bmp = CreateCompatibleBitmap(hdc, cw, ch);
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

            self.paint_surface(mem_dc, cw, ch);

            let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
            let _ = DeleteDC(mem_dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    unsafe fn paint_surface(&self, hdc: HDC, cw: i32, ch: i32) {
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let sb_w = self.sidebar_width;
        let p = &self.palette;

        // 1. Sidebar background (--canvas) + 1px hairline right divider (--line)
        let sb_rect = RECT {
            left: 0,
            top: 0,
            right: sb_w,
            bottom: ch,
        };
        FillRect(hdc, &sb_rect, self.brushes.sidebar);

        let div_pen = CreatePen(PS_SOLID, 1, COLORREF(p.sidebar_div));
        let old_pen = SelectObject(hdc, HGDIOBJ(div_pen.0));
        let _ = MoveToEx(hdc, sb_w - 1, 0, None);
        let _ = LineTo(hdc, sb_w - 1, ch);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(div_pen.0));

        // 2. Sidebar Brand Header: Keep embedded blue TactInput icon + "TactInput" + version pill
        let icon_sz = s(36);
        let logo_rect = RECT {
            left: s(18),
            top: s(20),
            right: s(18) + icon_sz,
            bottom: s(20) + icon_sz,
        };
        if !self.hicon_brand.is_invalid()
            && DrawIconEx(
                hdc,
                logo_rect.left,
                logo_rect.top,
                self.hicon_brand,
                icon_sz,
                icon_sz,
                0,
                None,
                DI_NORMAL,
            )
            .is_ok()
        {
            // Drawn via crisp multi-resolution embedded blue ceramic icon resource.
        } else {
            draw_rounded_rect(hdc, &logo_rect, s(9), p.primary_bg, p.primary_bg);
            draw_text_aligned(
                hdc,
                "T",
                &logo_rect,
                self.fonts.logo,
                p.primary_fg,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        let brand_rect = RECT {
            left: s(62),
            top: s(18),
            right: s(138),
            bottom: s(42),
        };
        draw_text_aligned(
            hdc,
            "TactInput",
            &brand_rect,
            self.fonts.brand,
            p.ink,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let ver_pill = RECT {
            left: s(140),
            top: s(22),
            right: sb_w - s(14),
            bottom: s(40),
        };
        draw_rounded_rect(hdc, &ver_pill, s(18), p.sage_soft_bg, p.sage_soft_border);
        let ver_badge_text = format!("v{}", self.config.current_version);
        draw_text_aligned(
            hdc,
            &ver_badge_text,
            &ver_pill,
            self.fonts.small,
            p.sage_text,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        let ver_rect = RECT {
            left: s(62),
            top: s(42),
            right: sb_w - s(10),
            bottom: s(58),
        };
        draw_text_aligned(
            hdc,
            "离线安全 · 触感顺手",
            &ver_rect,
            self.fonts.small,
            p.text_muted,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        // 3. Sidebar Bottom Privacy Badge (theme toggle sits above at ch - s(84))
        let badge_rect = RECT {
            left: s(14),
            top: ch - s(46),
            right: sb_w - s(14),
            bottom: ch - s(16),
        };
        draw_rounded_rect(hdc, &badge_rect, s(16), p.sage_soft_bg, p.sage_soft_border);
        draw_text_aligned(
            hdc,
            "纯离线内核 · 零联网权限",
            &badge_rect,
            self.fonts.small,
            p.sage_text,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        // 4. Main Canvas background (--bg)
        let canvas_rect = RECT {
            left: sb_w,
            top: 0,
            right: cw,
            bottom: ch,
        };
        FillRect(hdc, &canvas_rect, self.brushes.canvas);

        // 5. Editorial Eyebrow + Page Header Title & Subtitle
        let cx = sb_w + s(28);
        let eye_rc = RECT {
            left: cx,
            top: s(10),
            right: cw - s(28),
            bottom: s(22),
        };
        draw_text_aligned(
            hdc,
            self.active_tab.eyebrow_en(),
            &eye_rc,
            self.fonts.eyebrow,
            p.text_muted,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let title_rc = RECT {
            left: cx,
            top: s(22),
            right: cw - s(28),
            bottom: s(50),
        };
        draw_text_aligned(
            hdc,
            self.active_tab.title_zh(),
            &title_rc,
            self.fonts.page_title,
            p.ink,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let sub_rc = RECT {
            left: cx,
            top: s(51),
            right: cw - s(28),
            bottom: s(70),
        };
        draw_text_aligned(
            hdc,
            self.active_tab.subtitle_zh(),
            &sub_rc,
            self.fonts.small,
            p.text_muted,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        // 6. Segmented Pill Track for IME Settings Sub-Tabs
        if let Some(track) = self.subtab_track_rect {
            draw_rounded_rect(hdc, &track, s(12), p.seg_track, p.card_border);
        }

        // 7. Elevated Interact® Surface Cards (--surface + 1px --line border + bottom shadow rule)
        for card in &self.visible_cards {
            let shadow_pen = CreatePen(PS_SOLID, 1, COLORREF(p.card_shadow));
            let old_shadow_pen = SelectObject(hdc, HGDIOBJ(shadow_pen.0));
            let _ = MoveToEx(hdc, card.rect.left + s(12), card.rect.bottom, None);
            let _ = LineTo(hdc, card.rect.right - s(12), card.rect.bottom);
            SelectObject(hdc, old_shadow_pen);
            let _ = DeleteObject(HGDIOBJ(shadow_pen.0));

            draw_rounded_rect(hdc, &card.rect, s(16), p.card, p.card_border);

            let ctitle_rc = RECT {
                left: card.rect.left + s(22),
                top: card.rect.top + s(12),
                right: card.rect.right - s(22),
                bottom: card.rect.top + s(36),
            };
            draw_text_aligned(
                hdc,
                card.title,
                &ctitle_rc,
                self.fonts.card_title,
                p.ink,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            let div_y = card.rect.top + s(43);
            if div_y + s(14) < card.rect.bottom {
                let div_pen = CreatePen(PS_SOLID, 1, COLORREF(p.row_div));
                let old_div_pen = SelectObject(hdc, HGDIOBJ(div_pen.0));
                let _ = MoveToEx(hdc, card.rect.left + s(20), div_y, None);
                let _ = LineTo(hdc, card.rect.right - s(20), div_y);
                SelectObject(hdc, old_div_pen);
                let _ = DeleteObject(HGDIOBJ(div_pen.0));
            }

            if let Some(dot_color) = card.status_dot {
                let dx = card.rect.left + s(22);
                let dy = card.rect.top + s(60);
                let d = s(9);
                draw_filled_circle(hdc, dx, dy, d, dot_color);
            }
        }

        if let Some(well_rc) = self.overview_well_rect {
            draw_rounded_rect(hdc, &well_rc, s(12), p.well, p.line);
        }

        if !self.row_dividers.is_empty() {
            let row_pen = CreatePen(PS_SOLID, 1, COLORREF(p.row_div));
            let old_row_pen = SelectObject(hdc, HGDIOBJ(row_pen.0));
            for &(x1, x2, y) in &self.row_dividers {
                let _ = MoveToEx(hdc, x1, y, None);
                let _ = LineTo(hdc, x2, y);
            }
            SelectObject(hdc, old_row_pen);
            let _ = DeleteObject(HGDIOBJ(row_pen.0));
        }

        // 8. Native Win32 GDI Pairing QR Code inside Sync Tab (keep warm light QR contrast even in dark theme)
        if self.active_tab == TabPage::Sync {
            if let Some(qr_box) = self.sync_qr_rect {
                let qr_paper = rgb(0xFF, 0xFE, 0xF9);
                let qr_ink = rgb(0x24, 0x27, 0x1F);
                draw_rounded_rect(hdc, &qr_box, s(12), qr_paper, p.card_border);
                if let Some(ref qr) = self.sync_qr_matrix {
                    let quiet = 4usize;
                    let total_mods = qr.size + quiet * 2;
                    let inner_pad = s(6);
                    let avail = ((qr_box.right - qr_box.left).min(qr_box.bottom - qr_box.top)
                        - inner_pad * 2)
                        .max(total_mods as i32);
                    let cell = (avail / total_mods as i32).max(2);
                    let draw_sz = cell * total_mods as i32;
                    let ox = qr_box.left + ((qr_box.right - qr_box.left) - draw_sz) / 2;
                    let oy = qr_box.top + ((qr_box.bottom - qr_box.top) - draw_sz) / 2;
                    let dark_br = CreateSolidBrush(COLORREF(qr_ink));
                    for my in 0..qr.size {
                        for mx in 0..qr.size {
                            if qr.get(mx, my) {
                                let rx = ox + (mx + quiet) as i32 * cell;
                                let ry = oy + (my + quiet) as i32 * cell;
                                let cell_rc = RECT {
                                    left: rx,
                                    top: ry,
                                    right: rx + cell,
                                    bottom: ry + cell,
                                };
                                FillRect(hdc, &cell_rc, dark_br);
                            }
                        }
                    }
                    let _ = DeleteObject(HGDIOBJ(dark_br.0));
                } else {
                    draw_rounded_rect(hdc, &qr_box, s(12), p.well, p.line);
                    draw_text_aligned(
                        hdc,
                        "开启同步后\n自动生成二维码",
                        &qr_box,
                        self.fonts.small,
                        p.text_muted,
                        DT_CENTER | DT_VCENTER,
                    );
                }
            }
        }
    }

    fn handle_draw_item(&self, lparam: LPARAM) -> LRESULT {
        if lparam.0 == 0 {
            return LRESULT(0);
        }
        // SAFETY: `lparam` points to `DRAWITEMSTRUCT` passed by Windows `WM_DRAWITEM`.
        let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
        let ctl_id = dis.CtlID as usize;
        let style = self.button_style(ctl_id);
        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let raw_text = get_text(dis.hwndItem);
        let confirm_text = self.active_confirm_label(ctl_id);
        let text = confirm_text.unwrap_or(raw_text.as_str());
        let is_confirming = confirm_text.is_some();
        let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
        let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
        // SAFETY: Reading hover & check bitflags stored in `GWLP_USERDATA`.
        let flags = unsafe { GetWindowLongPtrW(dis.hwndItem, GWLP_USERDATA) };
        let hovered = (flags & BTN_FLAG_HOVERED) != 0;
        let checked = (flags & BTN_FLAG_CHECKED) != 0;
        let s = |px: i32| scale_for_dpi(px, self.dpi);
        let p = &self.palette;
        let press_dy = if pressed && !disabled { s(1).max(1) } else { 0 };
        let shifted_rc = |base: RECT| RECT {
            left: base.left,
            top: base.top + press_dy,
            right: base.right,
            bottom: base.bottom + press_dy,
        };

        // SAFETY: Custom GDI owner-draw rendering into `dis.hDC`.
        unsafe {
            match style {
                ButtonStyle::NavItem(page) => {
                    let active = self.active_tab == page;
                    FillRect(hdc, &rc, self.brushes.sidebar);

                    let btn_y = nav_item_y_for_tab(page, self.dpi) as f32;
                    let pill_y = self.current_nav_pill_y();
                    let btn_h = (rc.bottom - rc.top) as f32;
                    let inter_top = (pill_y - btn_y).max(0.0);
                    let inter_bot = (pill_y + btn_h - btn_y).min(btn_h);

                    if hovered || pressed {
                        draw_rounded_rect(hdc, &rc, s(10), p.nav_hover_bg, p.nav_hover_bg);
                    }
                    if inter_bot - inter_top > 2.0 {
                        let slice_rc = RECT {
                            left: rc.left,
                            top: rc.top + inter_top.round() as i32,
                            right: rc.right,
                            bottom: rc.top + inter_bot.round() as i32,
                        };
                        draw_rounded_rect(
                            hdc,
                            &slice_rc,
                            s(10),
                            p.nav_active_bg,
                            p.nav_active_border,
                        );
                        let bar_top = (slice_rc.top + s(7)).min(slice_rc.bottom);
                        let bar_bot = (slice_rc.bottom - s(7)).max(bar_top);
                        if bar_bot > bar_top {
                            let bar = RECT {
                                left: rc.left + 1,
                                top: bar_top,
                                right: rc.left + s(3).max(3),
                                bottom: bar_bot,
                            };
                            let accent_br = CreateSolidBrush(COLORREF(p.sage));
                            FillRect(hdc, &bar, accent_br);
                            let _ = DeleteObject(HGDIOBJ(accent_br.0));
                        }
                    }

                    let text_rc = RECT {
                        left: rc.left + s(16),
                        top: rc.top + press_dy,
                        right: rc.right - s(8),
                        bottom: rc.bottom + press_dy,
                    };
                    let font = if active {
                        self.fonts.bold
                    } else {
                        self.fonts.ui
                    };
                    let col = if active { p.ink } else { p.text_sec };
                    draw_text_aligned(
                        hdc,
                        text,
                        &text_rc,
                        font,
                        col,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                ButtonStyle::ThemeToggle => {
                    FillRect(hdc, &rc, self.brushes.sidebar);
                    let fill = if pressed {
                        p.sec_down
                    } else if hovered {
                        p.surface_raised
                    } else {
                        p.nav_hover_bg
                    };
                    draw_rounded_rect(hdc, &rc, s(10), fill, p.line);
                    draw_text_aligned(
                        hdc,
                        text,
                        &shifted_rc(rc),
                        self.fonts.small,
                        p.text_sec,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }
                ButtonStyle::SubTab(idx) => {
                    let active = self.ime_subtab == idx;
                    let track_br = CreateSolidBrush(COLORREF(p.seg_track));
                    FillRect(hdc, &rc, track_br);
                    let _ = DeleteObject(HGDIOBJ(track_br.0));

                    if pressed {
                        draw_rounded_rect(hdc, &rc, s(8), p.sec_down, p.sec_down);
                    } else if hovered && !active {
                        draw_rounded_rect(hdc, &rc, s(8), p.nav_hover_bg, p.nav_hover_bg);
                    }

                    if let Some((btn_x, _btn_w)) = self.subtab_slot_geometry(idx) {
                        let pill_l = self.subtab_x_spring.value();
                        let pill_r = pill_l + self.subtab_w_spring.value();
                        let btn_xf = btn_x as f32;
                        let btn_wf = (rc.right - rc.left) as f32;
                        let inter_l = (pill_l - btn_xf).max(0.0);
                        let inter_r = (pill_r - btn_xf).min(btn_wf);
                        if inter_r - inter_l > 2.0 {
                            let slice_rc = RECT {
                                left: rc.left + inter_l.round() as i32,
                                top: rc.top,
                                right: rc.left + inter_r.round() as i32,
                                bottom: rc.bottom,
                            };
                            draw_rounded_rect(hdc, &slice_rc, s(8), p.surface_raised, p.line);
                            let ind_w = ((slice_rc.right - slice_rc.left) / 3).max(s(14));
                            let ind_x =
                                slice_rc.left + ((slice_rc.right - slice_rc.left) - ind_w) / 2;
                            if ind_w > 2 {
                                let ind = RECT {
                                    left: ind_x,
                                    top: rc.bottom - s(3).max(2),
                                    right: ind_x + ind_w,
                                    bottom: rc.bottom - 1,
                                };
                                let accent_br = CreateSolidBrush(COLORREF(p.sage));
                                FillRect(hdc, &ind, accent_br);
                                let _ = DeleteObject(HGDIOBJ(accent_br.0));
                            }
                        }
                    }

                    let text_col = if active { p.ink } else { p.text_sec };
                    let font = if active {
                        self.fonts.bold
                    } else {
                        self.fonts.ui
                    };
                    draw_text_aligned(
                        hdc,
                        text,
                        &shifted_rc(rc),
                        font,
                        text_col,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                ButtonStyle::ToggleSwitch => {
                    FillRect(hdc, &rc, self.brushes.card);
                    if hovered || pressed {
                        let wash = if pressed { p.sec_down } else { p.sec_hover };
                        draw_rounded_rect(hdc, &rc, s(8), wash, wash);
                    }
                    let track_w = s(40);
                    let track_h = s(22);
                    let right_pad = s(10);
                    let track = RECT {
                        left: rc.right - right_pad - track_w,
                        top: rc.top + ((rc.bottom - rc.top) - track_h) / 2,
                        right: rc.right - right_pad,
                        bottom: rc.top + ((rc.bottom - rc.top) + track_h) / 2,
                    };
                    let text_rc = RECT {
                        left: rc.left + s(10),
                        top: rc.top,
                        right: track.left - s(14),
                        bottom: rc.bottom,
                    };
                    let label_col = if disabled { p.text_muted } else { p.ink };
                    draw_text_aligned(
                        hdc,
                        text,
                        &text_rc,
                        self.fonts.ui,
                        label_col,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    let off_fill = if hovered {
                        p.nav_hover_bg
                    } else {
                        p.toggle_off_bg
                    };
                    let on_fill = if disabled { p.primary_disabled } else { p.sage };
                    let sw_t = self.current_switch_t(dis.hwndItem, checked);
                    let track_fill = lerp_colorref(off_fill, on_fill, sw_t);
                    let track_border = lerp_colorref(p.toggle_off_border, on_fill, sw_t);
                    let thumb_on = rgb(0xFF, 0xFE, 0xF9);
                    let thumb_col = lerp_colorref(p.text_muted, thumb_on, sw_t);
                    draw_toggle_pill(
                        hdc,
                        &track,
                        sw_t,
                        pressed && !disabled,
                        TogglePillColors {
                            track_fill,
                            track_border,
                            thumb_color: thumb_col,
                        },
                        self.dpi,
                    );
                }
                ButtonStyle::FilterChip => {
                    FillRect(hdc, &rc, self.brushes.card);
                    let fill = if checked {
                        if pressed {
                            p.nav_active_bg
                        } else {
                            p.chip_on_bg
                        }
                    } else if pressed {
                        p.sec_down
                    } else if hovered {
                        p.sec_hover
                    } else {
                        p.sec_bg
                    };
                    let border = if checked {
                        p.chip_on_border
                    } else {
                        p.sec_border
                    };
                    let text_col = if checked { p.chip_on_text } else { p.text_sec };
                    let font = if checked {
                        self.fonts.bold
                    } else {
                        self.fonts.ui
                    };
                    let chip_h = rc.bottom - rc.top;
                    draw_rounded_rect(hdc, &rc, chip_h, fill, border);
                    if checked {
                        let d = s(7);
                        draw_filled_circle(
                            hdc,
                            rc.left + s(12),
                            rc.top + (chip_h - d) / 2,
                            d,
                            p.sage,
                        );
                    }
                    let label_rc = RECT {
                        left: rc.left + if checked { s(16) } else { s(6) },
                        top: rc.top + press_dy,
                        right: rc.right - s(6),
                        bottom: rc.bottom + press_dy,
                    };
                    draw_text_aligned(
                        hdc,
                        text,
                        &label_rc,
                        font,
                        text_col,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                ButtonStyle::Primary => {
                    FillRect(hdc, &rc, self.brushes.card);
                    let (fill, fg) = if is_confirming {
                        (p.sage, rgb(0xFF, 0xFE, 0xF9))
                    } else if disabled {
                        (p.primary_disabled, p.primary_fg)
                    } else if pressed {
                        (p.primary_down, p.primary_fg)
                    } else if hovered {
                        (p.primary_hover, p.primary_fg)
                    } else {
                        (p.primary_bg, p.primary_fg)
                    };
                    draw_rounded_rect(hdc, &rc, s(8), fill, fill);
                    draw_text_aligned(
                        hdc,
                        text,
                        &shifted_rc(rc),
                        self.fonts.bold,
                        fg,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                ButtonStyle::Secondary => {
                    FillRect(hdc, &rc, self.brushes.card);
                    if is_confirming {
                        draw_rounded_rect(hdc, &rc, s(8), p.sage_soft_bg, p.sage_soft_border);
                        draw_text_aligned(
                            hdc,
                            text,
                            &shifted_rc(rc),
                            self.fonts.bold,
                            p.sage_text,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                    } else {
                        let fill = if disabled {
                            p.bg
                        } else if pressed {
                            p.sec_down
                        } else if hovered {
                            p.sec_hover
                        } else {
                            p.sec_bg
                        };
                        let text_col = if disabled { p.text_muted } else { p.ink };
                        draw_rounded_rect(hdc, &rc, s(8), fill, p.sec_border);
                        draw_text_aligned(
                            hdc,
                            text,
                            &shifted_rc(rc),
                            self.fonts.ui,
                            text_col,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                    }
                }
                ButtonStyle::SubtleDanger => {
                    FillRect(hdc, &rc, self.brushes.card);
                    let fill = if disabled {
                        p.bg
                    } else if pressed {
                        p.danger_down
                    } else if hovered {
                        p.danger_hover
                    } else {
                        p.card
                    };
                    let text_col = if disabled {
                        p.text_muted
                    } else {
                        p.danger_text
                    };
                    draw_rounded_rect(hdc, &rc, s(8), fill, p.danger_border);
                    draw_text_aligned(
                        hdc,
                        text,
                        &shifted_rc(rc),
                        self.fonts.ui,
                        text_col,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                ButtonStyle::Link => {
                    FillRect(hdc, &rc, self.brushes.card);
                    let col = if pressed || hovered {
                        p.ink
                    } else {
                        p.sage_text
                    };
                    draw_text_aligned(
                        hdc,
                        text,
                        &shifted_rc(rc),
                        self.fonts.ui,
                        col,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
        }
        LRESULT(1)
    }
}

// ============================================================================
// Window Procedures (Main + Owner-Draw Button Hover Tracker)
// ============================================================================

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds null before attachment or a live `Box<WindowState>` pointer.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState };

    match msg {
        WM_GETMINMAXINFO => {
            if lparam.0 != 0 {
                let dpi = unsafe { state_ptr.as_ref() }.map(|s| s.dpi).unwrap_or(96);
                // SAFETY: `lparam` points to `MINMAXINFO` supplied by Windows.
                let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                mmi.ptMinTrackSize.x = scale_for_dpi(880, dpi);
                mmi.ptMinTrackSize.y = scale_for_dpi(660, dpi);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if let Some(state) = unsafe { state_ptr.as_ref() } {
                state.handle_paint();
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if let Some(state) = unsafe { state_ptr.as_ref() } {
                let hdc = HDC(wparam.0 as *mut c_void);
                let child = HWND(lparam.0 as *mut c_void);
                return state.handle_ctlcolor(hdc, child);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            if let Some(state) = unsafe { state_ptr.as_ref() } {
                let hdc = HDC(wparam.0 as *mut c_void);
                return state.handle_ctlcolor_edit(hdc);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETTINGCHANGE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                if state.app_settings.app_theme == AppThemeMode::System {
                    state.apply_theme();
                }
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            if let Some(state) = unsafe { state_ptr.as_ref() } {
                return state.handle_draw_item(lparam);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.layout();
                state.invalidate();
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
                if notify_code == 0 && lparam.0 != 0 {
                    let child = HWND(lparam.0 as *mut c_void);
                    // SAFETY: Checking whether clicked owner-draw button is an interactive toggle/chip.
                    unsafe {
                        let flags = GetWindowLongPtrW(child, GWLP_USERDATA);
                        if (flags & BTN_FLAG_OWNER_TOGGLE) != 0 {
                            let new_flags = flags ^ BTN_FLAG_CHECKED;
                            SetWindowLongPtrW(child, GWLP_USERDATA, new_flags);
                            if matches!(state.button_style(control_id), ButtonStyle::ToggleSwitch) {
                                state.start_switch_anim(child, (new_flags & BTN_FLAG_CHECKED) != 0);
                            }
                            let _ = InvalidateRect(Some(child), None, false);
                        }
                    }
                }
                state.handle_command(control_id, notify_code);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_UI_ANIM {
                if let Some(state) = unsafe { state_ptr.as_mut() } {
                    state.tick_animations();
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NOTIFY => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.handle_notify(lparam);
            }
            LRESULT(0)
        }
        WM_APP_IME_ACTION_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_ime_action_done();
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
                if let Ok(guard) = state.worker_results.lock() {
                    if let Some((downloaded, total)) = guard.download_progress {
                        let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
                        let msg = if total > 0 {
                            let total_mb = total as f64 / (1024.0 * 1024.0);
                            format!("正在下载官方安装包：{pct}%（{dl_mb:.1} / {total_mb:.1} MB）")
                        } else {
                            format!("正在下载官方安装包：{dl_mb:.1} MB")
                        };
                        set_text(state.updates.lbl_update_status, &msg);
                        state.set_status(&msg);
                    }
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
        WM_APP_DICT_MANIFEST_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_dict_manifest_done();
            }
            LRESULT(0)
        }
        WM_APP_DICT_INSTALL_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_dict_install_done();
            }
            LRESULT(0)
        }
        WM_APP_DICT_AUTO_SYNC_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_dict_auto_sync_done();
            }
            LRESULT(0)
        }
        WM_APP_CLOUD_PROVISION_STEP => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_cloud_provision_step();
            }
            LRESULT(0)
        }
        WM_APP_CLOUD_PROVISION_DONE => {
            if let Some(state) = unsafe { state_ptr.as_mut() } {
                state.on_cloud_provision_done();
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
            // SAFETY: Ensure animation timer is stopped cleanly before destruction.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_UI_ANIM);
            }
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

unsafe extern "system" fn button_hover_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let flags = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if (flags & BTN_FLAG_HOVERED) == 0 {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags | BTN_FLAG_HOVERED);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
        WM_MOUSELEAVE => unsafe {
            let flags = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if (flags & BTN_FLAG_HOVERED) != 0 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags & !BTN_FLAG_HOVERED);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        },
        _ => {}
    }

    let orig_raw = ORIG_BUTTON_WNDPROC.load(Ordering::Acquire);
    if orig_raw != 0 {
        // SAFETY: Calling original Win32 standard `BUTTON` window procedure.
        let orig: WNDPROC = unsafe { std::mem::transmute(orig_raw) };
        unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

// ============================================================================
// GDI Drawing & Win32 Helper Primitives
// ============================================================================

fn apply_win11_caption(hwnd: HWND, dark: bool, caption_col: u32, text_col: u32) {
    let dark_mode: u32 = u32::from(dark);
    let corner_pref: u32 = DWMWCP_ROUND;
    // SAFETY: Best-effort Windows 11 DWM caption & rounded-corner customization; ignored on Windows 10.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_col as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            (&text_col as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[inline]
fn colorref_to_rgb(color: u32) -> (f32, f32, f32) {
    // Win32 `COLORREF` stores channels as `0x00BBGGRR`.
    let r = (color & 0xFF) as f32;
    let g = ((color >> 8) & 0xFF) as f32;
    let b = ((color >> 16) & 0xFF) as f32;
    (r, g, b)
}

#[inline]
fn pack_premul_bgra(r: f32, g: f32, b: f32, alpha: f32) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    let a_u8 = (255.0 * a).round() as u32;
    let r_u8 = (r * a).round().clamp(0.0, 255.0) as u32;
    let g_u8 = (g * a).round().clamp(0.0, 255.0) as u32;
    let b_u8 = (b * a).round().clamp(0.0, 255.0) as u32;
    (a_u8 << 24) | (r_u8 << 16) | (g_u8 << 8) | b_u8
}

#[inline]
fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Rasterize a horizontal slice `[y_start .. y_start + strip_h)` of an anti-aliased
/// rounded rectangle (`COLORREF` colors) into top-down premultiplied BGRA pixels.
fn rasterize_rounded_rect_strip(
    w: i32,
    full_h: i32,
    y_range: (i32, i32),
    radius_diam: i32,
    fill: u32,
    border: u32,
    border_w: f32,
) -> Vec<u32> {
    let (y_start, strip_h) = y_range;
    if w <= 0 || full_h <= 0 || strip_h <= 0 {
        return Vec::new();
    }
    let cx = w as f32 * 0.5;
    let cy = full_h as f32 * 0.5;
    let r = (radius_diam.max(0) as f32 * 0.5).clamp(0.0, cx.min(cy));
    let has_border = border != fill && border_w > 0.0;
    let (fr, fg, fb) = colorref_to_rgb(fill);
    let (br, bg, bb) = colorref_to_rgb(border);

    let mut out = Vec::with_capacity((w * strip_h) as usize);
    for ly in 0..strip_h {
        let y = (y_start + ly) as f32 + 0.5;
        for px in 0..w {
            let x = px as f32 + 0.5;
            let dist = sdf_rounded_box(x, y, cx, cy, cx, cy, r);
            let outer_a = (0.5 - dist).clamp(0.0, 1.0);
            if outer_a <= 0.0 {
                out.push(0);
                continue;
            }
            let (rc, gc, bc) = if has_border {
                let fill_t = (-border_w - dist + 0.5).clamp(0.0, 1.0);
                (
                    br + (fr - br) * fill_t,
                    bg + (fg - bg) * fill_t,
                    bb + (fb - bb) * fill_t,
                )
            } else {
                (fr, fg, fb)
            };
            out.push(pack_premul_bgra(rc, gc, bc, outer_a));
        }
    }
    out
}

/// Rasterize an analytical SDF anti-aliased solid circle into top-down premultiplied BGRA pixels.
fn rasterize_filled_circle(diameter: i32, color: u32) -> Vec<u32> {
    if diameter <= 0 {
        return Vec::new();
    }
    let r = diameter as f32 * 0.5;
    let (cr, cg, cb) = colorref_to_rgb(color);
    let mut out = Vec::with_capacity((diameter * diameter) as usize);
    for py in 0..diameter {
        let y = py as f32 + 0.5;
        for px in 0..diameter {
            let x = px as f32 + 0.5;
            let dist = (x - r).hypot(y - r) - r;
            let alpha = (0.5 - dist).clamp(0.0, 1.0);
            out.push(if alpha <= 0.0 {
                0
            } else {
                pack_premul_bgra(cr, cg, cb, alpha)
            });
        }
    }
    out
}

#[derive(Clone, Copy)]
struct TogglePillColors {
    track_fill: u32,
    track_border: u32,
    thumb_color: u32,
}

/// Rasterize a single-pass concentric Fluent toggle pill (capsule track + optional DPI-scaled
/// border + sub-pixel anti-aliased thumb) into top-down premultiplied BGRA pixels.
#[cfg(test)]
fn rasterize_toggle_pill(
    w: i32,
    h: i32,
    checked: bool,
    track_fill: u32,
    track_border: u32,
    thumb_color: u32,
    dpi: u32,
) -> Vec<u32> {
    rasterize_toggle_pill_t(
        w,
        h,
        if checked { 1.0 } else { 0.0 },
        false,
        TogglePillColors {
            track_fill,
            track_border,
            thumb_color,
        },
        dpi,
    )
}

fn rasterize_toggle_pill_t(
    w: i32,
    h: i32,
    t: f32,
    pressed: bool,
    colors: TogglePillColors,
    dpi: u32,
) -> Vec<u32> {
    let TogglePillColors {
        track_fill,
        track_border,
        thumb_color,
    } = colors;
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let r = cy.min(cx);
    let bw = if track_border == track_fill {
        0.0
    } else {
        (dpi as f32 / 96.0).clamp(1.0, 2.0)
    };
    let thumb_r = (h as f32 * 0.31).clamp(4.5, (r - bw - 1.5).max(4.0));
    let thumb_hx = if pressed { thumb_r * 1.12 } else { thumb_r };
    let tc = t.clamp(0.0, 1.0);
    let thumb_cx = r + tc * (w as f32 - 2.0 * r);
    let thumb_cy = cy;

    let (fr, fg, fb) = colorref_to_rgb(track_fill);
    let (br, bg, bb) = colorref_to_rgb(track_border);
    let (thr, thg, thb) = colorref_to_rgb(thumb_color);

    let mut out = Vec::with_capacity((w * h) as usize);
    for py in 0..h {
        let y = py as f32 + 0.5;
        for px in 0..w {
            let x = px as f32 + 0.5;
            let dist = sdf_rounded_box(x, y, cx, cy, cx, cy, r);
            let outer_a = (0.5 - dist).clamp(0.0, 1.0);
            let d_thumb = sdf_rounded_box(x, y, thumb_cx, thumb_cy, thumb_hx, thumb_r, thumb_r);
            let thumb_a = (0.5 - d_thumb).clamp(0.0, 1.0);
            if outer_a <= 0.0 && thumb_a <= 0.0 {
                out.push(0);
                continue;
            }

            let (tr, tg, tb) = if bw > 0.0 {
                let fill_t = (-bw - dist + 0.5).clamp(0.0, 1.0);
                (
                    br + (fr - br) * fill_t,
                    bg + (fg - bg) * fill_t,
                    bb + (fb - bb) * fill_t,
                )
            } else {
                (fr, fg, fb)
            };
            let r_out = tr + (thr - tr) * thumb_a;
            let g_out = tg + (thg - tg) * thumb_a;
            let b_out = tb + (thb - tb) * thumb_a;
            let a_out = outer_a.max(thumb_a);
            out.push(pack_premul_bgra(r_out, g_out, b_out, a_out));
        }
    }
    out
}

unsafe fn blit_premul_bgra(hdc: HDC, dst_rect: (i32, i32, i32, i32), pixels: &[u32]) {
    let (x, y, w, h) = dst_rect;
    if w <= 0 || h <= 0 || pixels.len() < (w * h) as usize {
        return;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down scanlines matching `rasterize_*` row order
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let Ok(hbmp) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        return;
    };
    if !bits_ptr.is_null() {
        let count = (w * h) as usize;
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr.cast::<u32>(), count);
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = GdiAlphaBlend(hdc, x, y, w, h, mem_dc, 0, 0, w, h, blend);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteDC(mem_dc);
    }
    let _ = DeleteObject(HGDIOBJ(hbmp.0));
}

unsafe fn draw_rounded_rect(hdc: HDC, rc: &RECT, radius: i32, fill: u32, border: u32) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }

    let r = (radius.max(0) as f32 * 0.5).clamp(0.0, 0.5 * (w.min(h) as f32));
    let cap_h = (r.ceil() as i32 + 2).min(h);
    if cap_h * 2 >= h {
        let pixels = rasterize_rounded_rect_strip(w, h, (0, h), radius, fill, border, 1.0);
        blit_premul_bgra(hdc, (rc.left, rc.top, w, h), &pixels);
        return;
    }

    let top_pixels = rasterize_rounded_rect_strip(w, h, (0, cap_h), radius, fill, border, 1.0);
    blit_premul_bgra(hdc, (rc.left, rc.top, w, cap_h), &top_pixels);

    let bot_pixels =
        rasterize_rounded_rect_strip(w, h, (h - cap_h, cap_h), radius, fill, border, 1.0);
    blit_premul_bgra(hdc, (rc.left, rc.bottom - cap_h, w, cap_h), &bot_pixels);

    let mid_top = rc.top + cap_h;
    let mid_bot = rc.bottom - cap_h;
    if mid_top < mid_bot {
        let fill_br = CreateSolidBrush(COLORREF(fill));
        let mid_rc = RECT {
            left: rc.left,
            top: mid_top,
            right: rc.right,
            bottom: mid_bot,
        };
        FillRect(hdc, &mid_rc, fill_br);
        let _ = DeleteObject(HGDIOBJ(fill_br.0));

        if border != fill && w >= 2 {
            let border_br = CreateSolidBrush(COLORREF(border));
            let left_edge = RECT {
                left: rc.left,
                top: mid_top,
                right: rc.left + 1,
                bottom: mid_bot,
            };
            let right_edge = RECT {
                left: rc.right - 1,
                top: mid_top,
                right: rc.right,
                bottom: mid_bot,
            };
            FillRect(hdc, &left_edge, border_br);
            FillRect(hdc, &right_edge, border_br);
            let _ = DeleteObject(HGDIOBJ(border_br.0));
        }
    }
}

unsafe fn draw_filled_circle(hdc: HDC, x: i32, y: i32, diameter: i32, color: u32) {
    if diameter <= 0 {
        return;
    }
    let pixels = rasterize_filled_circle(diameter, color);
    blit_premul_bgra(hdc, (x, y, diameter, diameter), &pixels);
}

unsafe fn draw_toggle_pill(
    hdc: HDC,
    rc: &RECT,
    t: f32,
    pressed: bool,
    colors: TogglePillColors,
    dpi: u32,
) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let pixels = rasterize_toggle_pill_t(w, h, t, pressed, colors, dpi);
    blit_premul_bgra(hdc, (rc.left, rc.top, w, h), &pixels);
}

const fn nav_item_y_for_tab(tab: TabPage, dpi: u32) -> i32 {
    let visual_idx = match tab {
        TabPage::Overview => 0,
        TabPage::ImeSettings => 1,
        TabPage::DictManager => 2,
        TabPage::History => 3,
        TabPage::Sync => 4,
        TabPage::Updates => 5,
    };
    let nav_top = scale_for_dpi(96, dpi);
    let nav_h = scale_for_dpi(40, dpi);
    let nav_gap = scale_for_dpi(8, dpi);
    nav_top + (nav_h + nav_gap) * visual_idx
}

fn lerp_colorref(c0: u32, c1: u32, t: f32) -> u32 {
    let tc = t.clamp(0.0, 1.0);
    let r0 = (c0 & 0xFF) as f32;
    let g0 = ((c0 >> 8) & 0xFF) as f32;
    let b0 = ((c0 >> 16) & 0xFF) as f32;
    let r1 = (c1 & 0xFF) as f32;
    let g1 = ((c1 >> 8) & 0xFF) as f32;
    let b1 = ((c1 >> 16) & 0xFF) as f32;
    rgb(
        (r0 + (r1 - r0) * tc).round().clamp(0.0, 255.0) as u8,
        (g0 + (g1 - g0) * tc).round().clamp(0.0, 255.0) as u8,
        (b0 + (b1 - b0) * tc).round().clamp(0.0, 255.0) as u8,
    )
}

unsafe fn load_embedded_icon(hinstance: HINSTANCE, big: bool) -> HICON {
    let (cx, cy) = if big {
        (
            GetSystemMetrics(SM_CXICON).max(32),
            GetSystemMetrics(SM_CYICON).max(32),
        )
    } else {
        (
            GetSystemMetrics(SM_CXSMICON).max(16),
            GetSystemMetrics(SM_CYSMICON).max(16),
        )
    };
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

unsafe fn load_brand_header_icon(hinstance: HINSTANCE, size_px: i32) -> HICON {
    if let Ok(h) = LoadImageW(
        Some(hinstance),
        PCWSTR(std::ptr::without_provenance(1)),
        IMAGE_ICON,
        size_px.max(24),
        size_px.max(24),
        LR_DEFAULTCOLOR | LR_SHARED,
    ) {
        if !h.is_invalid() {
            return HICON(h.0);
        }
    }
    HICON::default()
}

unsafe fn draw_text_aligned(
    hdc: HDC,
    text: &str,
    rc: &RECT,
    font: HFONT,
    color: u32,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut draw_rc = *rc;
    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, COLORREF(color));
    DrawTextW(hdc, &mut wide, &mut draw_rc, flags);
    SelectObject(hdc, old_font);
}

fn init_dpi_and_common_controls() {
    // SAFETY: Best-effort DPI awareness call (manifest already requests PerMonitorV2).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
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
    visible: bool,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("STATIC");
    let mut style = WS_CHILD;
    if visible {
        style |= WS_VISIBLE;
    }
    create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        style,
        WINDOW_EX_STYLE(0),
        id,
    )
}

fn create_owner_button(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
    visible: bool,
) -> Result<HWND, UiError> {
    let cls = to_wide_null("BUTTON");
    let mut style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32);
    if visible {
        style |= WS_VISIBLE;
    }
    let hwnd = create_control(
        parent,
        hinstance,
        PCWSTR(cls.as_ptr()),
        text,
        style,
        WINDOW_EX_STYLE(0),
        id,
    )?;

    // Subclass standard `BUTTON` proc once to track smooth hover states.
    // SAFETY: Installing our thin hover wrapper over standard Win32 `BUTTON` class proc.
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            button_hover_wnd_proc as *const () as isize,
        );
        let _ = ORIG_BUTTON_WNDPROC.compare_exchange(0, prev, Ordering::AcqRel, Ordering::Acquire);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    Ok(hwnd)
}

fn create_toggle_switch(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    create_owner_toggle_button(parent, hinstance, text, id)
}

fn create_filter_chip(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    create_owner_toggle_button(parent, hinstance, text, id)
}

fn create_owner_toggle_button(
    parent: HWND,
    hinstance: HINSTANCE,
    text: &str,
    id: usize,
) -> Result<HWND, UiError> {
    let hwnd = create_owner_button(parent, hinstance, text, id, false)?;
    // SAFETY: Marking this owner-draw button with `BTN_FLAG_OWNER_TOGGLE` for switch/chip state.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, BTN_FLAG_OWNER_TOGGLE);
    }
    Ok(hwnd)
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

fn set_cue_banner(edit: HWND, placeholder: &str) {
    let wide = to_wide_null(placeholder);
    // SAFETY: `EM_SETCUEBANNER` copies UTF-16 placeholder text synchronously inside `SendMessageW`.
    unsafe {
        SendMessageW(
            edit,
            EM_SETCUEBANNER_MSG,
            Some(WPARAM(1)),
            Some(LPARAM(wide.as_ptr() as isize)),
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
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let wide = to_wide_null(text);
    // SAFETY: Setting UTF-16 text on valid control window.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
        let _ = InvalidateRect(Some(hwnd), None, false);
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
    // SAFETY: Reading `GWLP_USERDATA` flags on valid `BUTTON` HWND.
    let flags = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if (flags & BTN_FLAG_OWNER_TOGGLE) != 0 {
        let next = if checked {
            flags | BTN_FLAG_CHECKED
        } else {
            flags & !BTN_FLAG_CHECKED
        };
        if next != flags {
            // SAFETY: Updating owner-drawn toggle/chip checked bit and redrawing.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, next);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        return;
    }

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
    // SAFETY: Reading `GWLP_USERDATA` flags on valid `BUTTON` HWND.
    let flags = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if (flags & BTN_FLAG_OWNER_TOGGLE) != 0 {
        return (flags & BTN_FLAG_CHECKED) != 0;
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_pill_rasterizer_produces_smooth_aa_edges_and_concentric_thumb() {
        let p = AppPalette::light();
        for dpi in [96u32, 144u32, 192u32] {
            let w = scale_for_dpi(40, dpi);
            let h = scale_for_dpi(22, dpi);
            for checked in [false, true] {
                let thumb_on = rgb(0xFF, 0xFE, 0xF9);
                let (fill, border, thumb) = if checked {
                    (p.sage, p.sage, thumb_on)
                } else {
                    (p.toggle_off_bg, p.toggle_off_border, p.text_muted)
                };
                let pixels = rasterize_toggle_pill(w, h, checked, fill, border, thumb, dpi);
                assert_eq!(pixels.len(), (w * h) as usize);

                // Corner pixel outside capsule must be completely transparent.
                assert_eq!(pixels[0] >> 24, 0, "corner pixel must be transparent");

                // Curved boundary must contain sub-pixel anti-aliased alpha levels (0 < alpha < 255).
                let aa_count = pixels
                    .iter()
                    .filter(|&&px| {
                        let a = px >> 24;
                        a > 0 && a < 255
                    })
                    .count();
                assert!(
                    aa_count >= 16,
                    "expected smooth AA edge pixels at dpi={dpi} checked={checked}, got {aa_count}"
                );

                // Thumb geometric center must be fully opaque and match `thumb` color channels.
                let r = (h as f32 * 0.5).min(w as f32 * 0.5);
                let thumb_cx = if checked { w as f32 - r } else { r };
                let tx = (thumb_cx.floor() as i32).clamp(0, w - 1) as usize;
                let ty = ((h as f32 * 0.5).floor() as i32).clamp(0, h - 1) as usize;
                let center_px = pixels[ty * (w as usize) + tx];
                assert_eq!(center_px >> 24, 255, "thumb center must be opaque");
                let (tr, tg, tb) = colorref_to_rgb(thumb);
                assert_eq!((center_px >> 16) & 0xFF, tr as u32);
                assert_eq!((center_px >> 8) & 0xFF, tg as u32);
                assert_eq!(center_px & 0xFF, tb as u32);
            }
        }
    }

    #[test]
    fn rounded_rect_and_circle_rasterizers_have_smooth_aa_and_crisp_straight_edges() {
        let light = AppPalette::light();
        let dark = AppPalette::dark();
        assert_ne!(light.bg, dark.bg);
        assert_ne!(light.ink, dark.ink);

        let diameter = 21;
        let circle = rasterize_filled_circle(diameter, light.sage);
        assert_eq!(circle.len(), (diameter * diameter) as usize);
        assert_eq!(circle[0] >> 24, 0);
        let center_px =
            circle[(diameter as usize / 2) * (diameter as usize) + (diameter as usize / 2)];
        assert_eq!(center_px >> 24, 255);
        let circle_aa = circle
            .iter()
            .filter(|&&px| {
                let a = px >> 24;
                a > 0 && a < 255
            })
            .count();
        assert!(circle_aa >= 12, "circle edge must be anti-aliased");

        let w = 120;
        let full_h = 80;
        let cap_h = 8;
        let strip = rasterize_rounded_rect_strip(
            w,
            full_h,
            (0, cap_h),
            12,
            light.card,
            light.card_border,
            1.0,
        );
        assert_eq!(strip.len(), (w * cap_h) as usize);
        assert_eq!(
            strip[0] >> 24,
            0,
            "rounded rect corner should be transparent"
        );
        let strip_aa = strip
            .iter()
            .filter(|&&px| {
                let a = px >> 24;
                a > 0 && a < 255
            })
            .count();
        assert!(strip_aa >= 8, "rounded rect corner must be anti-aliased");

        // Straight vertical edge pixel at bottom of cap strip (`py = cap_h - 1`, `px = 0`)
        // must be an opaque 1px border matching `light.card_border`.
        let edge_px = strip[((cap_h - 1) * w) as usize];
        assert_eq!(edge_px >> 24, 255);
        let (br, bg, bb) = colorref_to_rgb(light.card_border);
        assert_eq!((edge_px >> 16) & 0xFF, br as u32);
        assert_eq!((edge_px >> 8) & 0xFF, bg as u32);
        assert_eq!(edge_px & 0xFF, bb as u32);
    }
}
