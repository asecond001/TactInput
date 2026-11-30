//! Native Win32 Clipboard watcher and UTF-16 / sensitive-format I/O helpers.
//!
//! Uses a hidden message-only window (`HWND_MESSAGE`) registered with
//! `AddClipboardFormatListener` to receive real-time `WM_CLIPBOARDUPDATE`
//! notifications from Windows without polling.
//!
//! # Privacy Redline
//! Before reading `CF_UNICODETEXT`, all present clipboard formats are inspected
//! via `EnumClipboardFormats` + `GetClipboardFormatNameW`, including DWORD flags
//! for `CanIncludeInClipboardHistory` and `CanUploadClipboardContentToCloud`, and
//! marker formats `ExcludeClipboardContentFromMonitorProcessing` and
//! `Clipboard Viewer Ignore`. If `tact_core::sensitive::is_clipboard_sensitive`
//! rejects the metadata, the text payload is NOT even copied out of the OS
//! clipboard into daemon heap memory.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tact_core::sensitive::{
    is_clipboard_sensitive, ClipboardMetadata, WIN_CAN_INCLUDE_IN_HISTORY, WIN_CAN_UPLOAD_TO_CLOUD,
    WIN_CLIPBOARD_VIEWER_IGNORE, WIN_EXCLUDE_FROM_MONITOR,
};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardFormatNameW, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowLongPtrW,
    TranslateMessage, UnregisterClassW, CREATESTRUCTW, GWLP_USERDATA, HWND_MESSAGE, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_NCCREATE,
    WNDCLASSW,
};

const OPEN_CLIPBOARD_MAX_ATTEMPTS: usize = 25;
const OPEN_CLIPBOARD_RETRY_BASE_MS: u64 = 5;
const REGISTERED_FORMAT_THRESHOLD: u32 = 0xC000;

static NEXT_CLASS_ID: AtomicU64 = AtomicU64::new(1);

/// Errors returned by Win32 clipboard operations or watcher initialization.
#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("failed to acquire Win32 clipboard lock after retries: {0}")]
    OpenBusy(String),
    #[error("Win32 clipboard operation failed: {0}")]
    Win32(String),
    #[error("clipboard watcher thread terminated prematurely")]
    WatcherThreadExited,
}

/// Snapshot captured from a `WM_CLIPBOARDUPDATE` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    /// Decoded UTF-16 text from `CF_UNICODETEXT`, or `None` if no Unicode text
    /// was present OR if the clipboard was marked sensitive and skipped.
    pub text: Option<String>,
    /// Collected Windows clipboard format metadata for `SensitiveFilter`.
    pub metadata: ClipboardMetadata,
    /// Clipboard sequence number reported by `GetClipboardSequenceNumber()`.
    pub sequence_number: u32,
}

/// Additional Windows clipboard format payload attached alongside text
/// (primarily used for automated sensitive-format verification tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardFormatPayload {
    /// Presence-only marker format (allocated as a 4-byte zeroed `HGLOBAL`,
    /// avoiding delayed-rendering `NULL` handles).
    Marker(String),
    /// 32-bit little-endian `DWORD` format value (e.g., `CanIncludeInClipboardHistory`).
    Dword { name: String, value: u32 },
}

impl ClipboardFormatPayload {
    pub fn marker(name: impl Into<String>) -> Self {
        Self::Marker(name.into())
    }

    pub fn dword(name: impl Into<String>, value: u32) -> Self {
        Self::Dword {
            name: name.into(),
            value,
        }
    }
}

/// Running Win32 clipboard format listener backed by a hidden `HWND_MESSAGE` thread.
pub struct ClipboardWatcher {
    hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    /// Spawn a dedicated Win32 message-loop thread hosting a hidden `HWND_MESSAGE`
    /// window registered with `AddClipboardFormatListener`.
    ///
    /// Returns `Ok(Self)` only AFTER the window is created and registered with
    /// Windows, guaranteeing zero startup race conditions.
    pub fn start(tx: mpsc::UnboundedSender<ClipboardSnapshot>) -> Result<Self, ClipboardError> {
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<isize, ClipboardError>>(1);
        let class_id = NEXT_CLASS_ID.fetch_add(1, Ordering::Relaxed);

        let thread = thread::Builder::new()
            .name(format!("tactinput-clipboard-{class_id}"))
            .spawn(move || {
                run_clipboard_message_loop(class_id, tx, ready_tx);
            })
            .map_err(|e| ClipboardError::Win32(format!("spawn watcher thread failed: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(hwnd_raw)) => Ok(Self {
                hwnd_raw,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err(ClipboardError::WatcherThreadExited)
            }
        }
    }

    /// Gracefully stop the clipboard listener and join its Win32 message thread.
    pub fn shutdown(&mut self) {
        if self.hwnd_raw != 0 {
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            // SAFETY: Posting WM_CLOSE to a valid HWND created by this watcher is thread-safe.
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

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WatcherWndState {
    tx: mpsc::UnboundedSender<ClipboardSnapshot>,
    last_sequence: u32,
}

fn run_clipboard_message_loop(
    class_id: u64,
    tx: mpsc::UnboundedSender<ClipboardSnapshot>,
    ready_tx: std_mpsc::SyncSender<Result<isize, ClipboardError>>,
) {
    let class_name = to_wide_null(&format!("TactInputClipboardWatcher_{class_id}"));
    let window_name = to_wide_null("TactInputClipboardWatcher");

    // SAFETY: Standard Win32 window class registration, creation, and message loop
    // confined strictly to this dedicated thread.
    unsafe {
        let hmodule = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready_tx.send(Err(ClipboardError::Win32(format!(
                    "GetModuleHandleW failed: {e}"
                ))));
                return;
            }
        };
        let hinstance = HINSTANCE(hmodule.0);

        let wc = WNDCLASSW {
            lpfnWndProc: Some(clipboard_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        if RegisterClassW(&wc) == 0 {
            let _ = ready_tx.send(Err(ClipboardError::Win32(
                "RegisterClassW returned 0".to_string(),
            )));
            return;
        }

        let initial_seq = GetClipboardSequenceNumber();
        let state = Box::new(WatcherWndState {
            tx,
            last_sequence: initial_seq,
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_name.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            Some(state_ptr.cast::<c_void>()),
        ) {
            Ok(h) => h,
            Err(e) => {
                // CreateWindowExW failed before WM_DESTROY could free state_ptr.
                drop(Box::from_raw(state_ptr));
                let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                let _ = ready_tx.send(Err(ClipboardError::Win32(format!(
                    "CreateWindowExW(HWND_MESSAGE) failed: {e}"
                ))));
                return;
            }
        };

        if let Err(e) = AddClipboardFormatListener(hwnd) {
            let _ = DestroyWindow(hwnd);
            let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
            let _ = ready_tx.send(Err(ClipboardError::Win32(format!(
                "AddClipboardFormatListener failed: {e}"
            ))));
            return;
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

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                let state_ptr = (*cs).lpCreateParams as isize;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLIPBOARDUPDATE => {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WatcherWndState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let seq = GetClipboardSequenceNumber();
                if seq != 0 && seq == state.last_sequence {
                    return LRESULT(0);
                }
                state.last_sequence = seq;

                match read_clipboard_snapshot(Some(hwnd), seq) {
                    Ok(snapshot) => {
                        let _ = state.tx.send(snapshot);
                    }
                    Err(err) => {
                        warn!("Failed to read Win32 clipboard on WM_CLIPBOARDUPDATE: {err}");
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let state_ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WatcherWndState;
            if !state_ptr.is_null() {
                drop(Box::from_raw(state_ptr));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// RAII guard guaranteeing `CloseClipboard` is always invoked on scope exit.
struct ClipboardOpenGuard;

impl ClipboardOpenGuard {
    fn open_with_retry(owner: Option<HWND>) -> Result<Self, ClipboardError> {
        let mut last_err = String::new();
        for attempt in 0..OPEN_CLIPBOARD_MAX_ATTEMPTS {
            // SAFETY: Win32 OpenClipboard with valid optional HWND.
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Self),
                Err(e) => {
                    last_err = e.to_string();
                    let backoff_ms =
                        OPEN_CLIPBOARD_RETRY_BASE_MS.saturating_mul((attempt as u64 + 1).min(4));
                    thread::sleep(Duration::from_millis(backoff_ms));
                }
            }
        }
        Err(ClipboardError::OpenBusy(last_err))
    }
}

impl Drop for ClipboardOpenGuard {
    fn drop(&mut self) {
        // SAFETY: Called only after a successful `OpenClipboard`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// RAII guard for `GlobalLock` / `GlobalUnlock`.
struct GlobalLockGuard {
    hglobal: HGLOBAL,
    ptr: *const u8,
    size: usize,
}

impl GlobalLockGuard {
    unsafe fn lock(handle: HANDLE) -> Option<Self> {
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let size = GlobalSize(hglobal);
        Some(Self {
            hglobal,
            ptr: ptr.cast::<u8>(),
            size,
        })
    }

    fn as_slice(&self) -> &[u8] {
        if self.size == 0 {
            return &[];
        }
        // SAFETY: Pointer is valid for `self.size` bytes until `GlobalUnlock` in Drop.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: `self.hglobal` was successfully locked by `GlobalLock`.
        unsafe {
            let _ = GlobalUnlock(self.hglobal);
        }
    }
}

/// Read the current Windows clipboard formats and (if non-sensitive) UTF-16 text.
pub fn read_clipboard_snapshot(
    owner: Option<HWND>,
    seq_hint: u32,
) -> Result<ClipboardSnapshot, ClipboardError> {
    let _guard = ClipboardOpenGuard::open_with_retry(owner)?;

    // SAFETY: Clipboard is currently locked by `_guard`.
    unsafe {
        let sequence_number = if seq_hint != 0 {
            seq_hint
        } else {
            GetClipboardSequenceNumber()
        };

        let mut metadata = ClipboardMetadata::new();
        let mut has_unicode_text = false;
        let mut fmt = EnumClipboardFormats(0);
        let mut name_buf = [0u16; 256];

        while fmt != 0 {
            if fmt == u32::from(CF_UNICODETEXT.0) {
                has_unicode_text = true;
            } else if fmt >= REGISTERED_FORMAT_THRESHOLD {
                let len = GetClipboardFormatNameW(fmt, &mut name_buf);
                if len > 0 {
                    let name = String::from_utf16_lossy(&name_buf[..len as usize]);
                    if is_dword_policy_format(&name) {
                        let dword = read_clipboard_dword_unlocked(fmt);
                        metadata = metadata.with_windows_format(name, dword);
                    } else {
                        metadata = metadata.with_windows_format_name(name);
                    }
                }
            }
            fmt = EnumClipboardFormats(fmt);
        }

        // Privacy redline: if OS markers indicate sensitive content, do NOT even
        // read `CF_UNICODETEXT` into process heap memory!
        if is_clipboard_sensitive(&metadata).is_sensitive() {
            debug!("Sensitive Windows clipboard metadata detected; skipping text read");
            return Ok(ClipboardSnapshot {
                text: None,
                metadata,
                sequence_number,
            });
        }

        let text = if has_unicode_text {
            read_unicode_text_unlocked()?
        } else {
            None
        };

        Ok(ClipboardSnapshot {
            text,
            metadata,
            sequence_number,
        })
    }
}

/// Read the current UTF-16 text from the Windows clipboard (convenience wrapper).
pub fn read_clipboard_text() -> Result<Option<String>, ClipboardError> {
    let snap = read_clipboard_snapshot(None, 0)?;
    Ok(snap.text)
}

/// Write UTF-16 plaintext to the Windows OS clipboard safely with retry-on-busy.
pub fn write_clipboard_text(text: &str) -> Result<(), ClipboardError> {
    write_clipboard_text_with_formats(text, &[])
}

/// Write UTF-16 text alongside additional custom Windows clipboard formats
/// (such as sensitive policy markers) inside a single atomic clipboard update.
pub fn write_clipboard_text_with_formats(
    text: &str,
    extra_formats: &[ClipboardFormatPayload],
) -> Result<(), ClipboardError> {
    let _guard = ClipboardOpenGuard::open_with_retry(None)?;

    // SAFETY: Clipboard is currently opened exclusively by `_guard`.
    unsafe {
        EmptyClipboard()
            .map_err(|e| ClipboardError::Win32(format!("EmptyClipboard failed: {e}")))?;

        // 1. Write UTF-16 NUL-terminated text as CF_UNICODETEXT.
        let utf16 = to_wide_null(text);
        let byte_len = utf16.len() * std::mem::size_of::<u16>();
        let raw_bytes = std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), byte_len);
        set_clipboard_bytes_unlocked(u32::from(CF_UNICODETEXT.0), raw_bytes)?;

        // 2. Attach any additional custom registered clipboard formats.
        for extra in extra_formats {
            match extra {
                ClipboardFormatPayload::Marker(name) => {
                    let fmt_id = register_format(name)?;
                    // Allocate a non-empty 4-byte zeroed HGLOBAL rather than NULL so
                    // Windows never treats it as delayed rendering.
                    set_clipboard_bytes_unlocked(fmt_id, &0u32.to_le_bytes())?;
                }
                ClipboardFormatPayload::Dword { name, value } => {
                    let fmt_id = register_format(name)?;
                    set_clipboard_bytes_unlocked(fmt_id, &value.to_le_bytes())?;
                }
            }
        }
    }

    Ok(())
}

/// Write text to the Windows clipboard marked with `ExcludeClipboardContentFromMonitorProcessing`.
pub fn write_clipboard_text_excluded_from_monitor(text: &str) -> Result<(), ClipboardError> {
    write_clipboard_text_with_formats(
        text,
        &[ClipboardFormatPayload::marker(WIN_EXCLUDE_FROM_MONITOR)],
    )
}

/// Write text to the Windows clipboard marked with `CanIncludeInClipboardHistory` = `0` or `1`.
pub fn write_clipboard_text_with_history_flag(
    text: &str,
    can_include: bool,
) -> Result<(), ClipboardError> {
    write_clipboard_text_with_formats(
        text,
        &[ClipboardFormatPayload::dword(
            WIN_CAN_INCLUDE_IN_HISTORY,
            u32::from(can_include),
        )],
    )
}

/// Write text to the Windows clipboard marked with `CanUploadClipboardContentToCloud` = `0` or `1`.
pub fn write_clipboard_text_with_cloud_flag(
    text: &str,
    can_upload: bool,
) -> Result<(), ClipboardError> {
    write_clipboard_text_with_formats(
        text,
        &[ClipboardFormatPayload::dword(
            WIN_CAN_UPLOAD_TO_CLOUD,
            u32::from(can_upload),
        )],
    )
}

/// Write text to the Windows clipboard marked with legacy `Clipboard Viewer Ignore`.
pub fn write_clipboard_text_viewer_ignore(text: &str) -> Result<(), ClipboardError> {
    write_clipboard_text_with_formats(
        text,
        &[ClipboardFormatPayload::marker(WIN_CLIPBOARD_VIEWER_IGNORE)],
    )
}

fn is_dword_policy_format(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case(WIN_CAN_INCLUDE_IN_HISTORY)
        || trimmed.eq_ignore_ascii_case(WIN_CAN_UPLOAD_TO_CLOUD)
}

unsafe fn read_clipboard_dword_unlocked(format: u32) -> Option<u32> {
    let handle = GetClipboardData(format).ok()?;
    let lock = GlobalLockGuard::lock(handle)?;
    let bytes = lock.as_slice();
    if bytes.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

unsafe fn read_unicode_text_unlocked() -> Result<Option<String>, ClipboardError> {
    let Ok(handle) = GetClipboardData(u32::from(CF_UNICODETEXT.0)) else {
        return Ok(None);
    };
    let Some(lock) = GlobalLockGuard::lock(handle) else {
        return Ok(None);
    };
    let bytes = lock.as_slice();
    let u16_count = bytes.len() / 2;
    if u16_count == 0 {
        return Ok(Some(String::new()));
    }

    // Decode little-endian UTF-16 code units safely without assuming pointer alignment.
    let mut units = Vec::with_capacity(u16_count);
    for &chunk in bytes.as_chunks::<2>().0 {
        let code = u16::from_le_bytes(chunk);
        if code == 0 {
            break;
        }
        units.push(code);
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

unsafe fn set_clipboard_bytes_unlocked(format: u32, data: &[u8]) -> Result<(), ClipboardError> {
    let alloc_len = data.len().max(1);
    let hglobal = GlobalAlloc(GMEM_MOVEABLE, alloc_len)
        .map_err(|e| ClipboardError::Win32(format!("GlobalAlloc({alloc_len}) failed: {e}")))?;

    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        let _ = GlobalFree(Some(hglobal));
        return Err(ClipboardError::Win32(
            "GlobalLock returned null".to_string(),
        ));
    }

    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
    let _ = GlobalUnlock(hglobal);

    if let Err(e) = SetClipboardData(format, Some(HANDLE(hglobal.0))) {
        // Ownership transfers to Windows ONLY when SetClipboardData succeeds.
        let _ = GlobalFree(Some(hglobal));
        return Err(ClipboardError::Win32(format!(
            "SetClipboardData(format={format}) failed: {e}"
        )));
    }
    Ok(())
}

unsafe fn register_format(name: &str) -> Result<u32, ClipboardError> {
    let wide = to_wide_null(name);
    let fmt = RegisterClipboardFormatW(PCWSTR(wide.as_ptr()));
    if fmt == 0 {
        return Err(ClipboardError::Win32(format!(
            "RegisterClipboardFormatW({name}) returned 0"
        )));
    }
    Ok(fmt)
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn copy_str_to_wide_buf(s: &str, dest: &mut [u16]) {
    if dest.is_empty() {
        return;
    }
    dest.fill(0);
    let max_units = dest.len() - 1;
    for (dst, unit) in dest.iter_mut().take(max_units).zip(s.encode_utf16()) {
        *dst = unit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dword_policy_format_detection_is_case_insensitive() {
        assert!(is_dword_policy_format("CanIncludeInClipboardHistory"));
        assert!(is_dword_policy_format("canincludeinclipboardhistory"));
        assert!(is_dword_policy_format("CanUploadClipboardContentToCloud"));
        assert!(!is_dword_policy_format(
            "ExcludeClipboardContentFromMonitorProcessing"
        ));
        assert!(!is_dword_policy_format("Clipboard Viewer Ignore"));
    }

    #[test]
    fn wide_buffer_copy_truncates_safely_with_nul() {
        let mut buf = [0u16; 6];
        copy_str_to_wide_buf("TactInput", &mut buf);
        assert_eq!(buf[5], 0);
        assert_eq!(String::from_utf16_lossy(&buf[..5]), "TactI");
    }
}
