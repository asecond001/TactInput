//! Windows system integration helpers: daemon lifecycle, Win32 shutdown event,
//! TSF IME registry inspection/registration, Windows auto-start, and clipboard write.

use crate::ipc_client::PipeClient;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use windows::core::{HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, GlobalFree, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
    E_ACCESSDENIED, HANDLE, HGLOBAL, HMODULE, S_OK,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Shared Win32 named manual-reset Event signaled to stop `tactinput-daemon.exe` cleanly.
pub const DAEMON_SHUTDOWN_EVENT_NAME: &str = r"Local\TactInputDaemonShutdown";

/// TactInput TSF COM Text Service CLSID (matches `apps/windows-tsf/src/com.rs`).
pub const TSF_CLSID_BRACED: &str = "{7A4C5419-6E10-4B8E-9C21-107A0C700001}";

/// Windows current-user sign-in auto-start registry subkey.
pub const AUTOSTART_RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Value name stored under `HKCU\...\Run` for TactInput daemon auto-start.
pub const AUTOSTART_VALUE_NAME: &str = "TactInputDaemon";

/// Sibling daemon executable name.
pub const DAEMON_EXE_NAME: &str = "tactinput-daemon.exe";

/// Sibling pure-offline TSF IME DLL name.
pub const TSF_DLL_NAME: &str = "tactinput_tsf.dll";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CF_UNICODETEXT: u32 = 13;

/// Errors returned by Windows system integration operations.
#[derive(Debug, Error)]
pub enum SystemError {
    #[error("required sibling binary '{name}' not found next to TactInput.exe ({searched_dir})")]
    SiblingNotFound { name: String, searched_dir: PathBuf },
    #[error("failed to launch process '{path}': {source}")]
    ProcessLaunch {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Win32 API error during {op}: {message}")]
    Win32 { op: &'static str, message: String },
    #[error("TSF registration entrypoint {entrypoint} returned HRESULT 0x{hr:08X}")]
    TsfRegistration { entrypoint: &'static str, hr: u32 },
}

/// Snapshot of TactInput TSF IME COM registration state on the current machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsfRegistrationStatus {
    pub registered_hklm: bool,
    pub registered_hkcu: bool,
    pub registered_dll_path: Option<String>,
    pub sibling_dll_path: Option<PathBuf>,
}

impl TsfRegistrationStatus {
    /// True when the TactInput TSF CLSID is registered in either HKLM or HKCU.
    pub fn is_registered(&self) -> bool {
        self.registered_hklm || self.registered_hkcu
    }

    /// Human-readable registration scope summary for the Overview UI.
    pub fn scope_label(&self) -> &'static str {
        match (self.registered_hklm, self.registered_hkcu) {
            (true, true) => "Registered (System HKLM + User HKCU)",
            (true, false) => "Registered (System HKLM)",
            (false, true) => "Registered (Current User HKCU)",
            (false, false) => "Not Registered",
        }
    }
}

/// Resolve the installation directory (parent folder of the currently running executable).
pub fn current_install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("TactInput")
        })
}

/// Find a sibling binary (e.g., `tactinput-daemon.exe` or `tactinput_tsf.dll`) next to `TactInput.exe`.
pub fn find_sibling_binary(file_name: &str) -> Option<PathBuf> {
    let exe_dir = current_install_dir();
    let direct = exe_dir.join(file_name);
    if direct.is_file() {
        return Some(direct);
    }
    None
}

/// Check if the TactInput sync daemon is currently reachable over its Named Pipe.
pub fn is_daemon_running(pipe_name: &str) -> bool {
    PipeClient::with_timeout(pipe_name, 250).ping().is_ok()
}

/// Spawn sibling `tactinput-daemon.exe --config <config_path>` silently without a console window.
pub fn start_daemon(config_path: &Path) -> Result<u32, SystemError> {
    let exe_dir = current_install_dir();
    let daemon_exe =
        find_sibling_binary(DAEMON_EXE_NAME).ok_or_else(|| SystemError::SiblingNotFound {
            name: DAEMON_EXE_NAME.to_string(),
            searched_dir: exe_dir,
        })?;

    let mut cmd = Command::new(&daemon_exe);
    cmd.arg("--config")
        .arg(config_path)
        .creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn().map_err(|source| SystemError::ProcessLaunch {
        path: daemon_exe,
        source,
    })?;
    Ok(child.id())
}

/// Open and signal a Win32 named shutdown event (default: `Local\TactInputDaemonShutdown`).
///
/// Returns `Ok(true)` if the event existed and was signaled, or `Ok(false)` if no running
/// daemon currently owns that named event (`ERROR_FILE_NOT_FOUND`).
pub fn signal_daemon_shutdown(event_name: &str) -> Result<bool, SystemError> {
    let wide = to_wide_null(event_name);
    // SAFETY: `wide` is null-terminated UTF-16 valid for the duration of `OpenEventW`.
    let handle_res = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) };

    match handle_res {
        Ok(handle) => {
            let guard = OwnedHandle(handle);
            // SAFETY: `guard.0` is a valid event handle opened with `EVENT_MODIFY_STATE`.
            unsafe { SetEvent(guard.0) }.map_err(|e| SystemError::Win32 {
                op: "SetEvent",
                message: e.to_string(),
            })?;
            Ok(true)
        }
        Err(err) => {
            // SAFETY: Inspect thread-local last error immediately after `OpenEventW`.
            let last = unsafe { GetLastError() };
            if last == ERROR_FILE_NOT_FOUND {
                Ok(false)
            } else {
                Err(SystemError::Win32 {
                    op: "OpenEventW",
                    message: err.to_string(),
                })
            }
        }
    }
}

/// Signal `Local\TactInputDaemonShutdown` and wait up to `timeout` for the Named Pipe to go down.
pub fn stop_daemon(
    pipe_name: &str,
    event_name: &str,
    timeout: Duration,
) -> Result<bool, SystemError> {
    let signaled = signal_daemon_shutdown(event_name)?;
    if !signaled {
        return Ok(false);
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_daemon_running(pipe_name) {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(60));
    }

    Ok(!is_daemon_running(pipe_name))
}

/// Inspect HKLM and HKCU COM `InprocServer32` keys for the TactInput TSF CLSID.
pub fn query_tsf_status() -> TsfRegistrationStatus {
    let inproc_subkey = format!("Software\\Classes\\CLSID\\{TSF_CLSID_BRACED}\\InprocServer32");
    let hklm_path = read_reg_sz(HKEY_LOCAL_MACHINE, &inproc_subkey, None);
    let hkcu_path = read_reg_sz(HKEY_CURRENT_USER, &inproc_subkey, None);

    let registered_hklm = hklm_path.is_some();
    let registered_hkcu = hkcu_path.is_some();
    let registered_dll_path = hklm_path.or(hkcu_path);
    let sibling_dll_path = find_sibling_binary(TSF_DLL_NAME);

    TsfRegistrationStatus {
        registered_hklm,
        registered_hkcu,
        registered_dll_path,
        sibling_dll_path,
    }
}

/// Register `tactinput_tsf.dll` via `DllRegisterServer` (with elevated `regsvr32` fallback).
pub fn register_tsf_ime(dll_path: &Path) -> Result<String, SystemError> {
    match invoke_dll_entrypoint(dll_path, "DllRegisterServer") {
        Ok(()) => Ok(format!("Registered TSF IME: {}", dll_path.display())),
        Err(SystemError::TsfRegistration { hr, .. })
            if hr == E_ACCESSDENIED.0 as u32
                || hr == HRESULT::from_win32(ERROR_ACCESS_DENIED.0).0 as u32 =>
        {
            launch_elevated_regsvr32(dll_path, false)?;
            Ok(format!(
                "Launched elevated regsvr32 to register {}",
                dll_path.display()
            ))
        }
        Err(other) => Err(other),
    }
}

/// Unregister `tactinput_tsf.dll` via `DllUnregisterServer` (with elevated `regsvr32 /u` fallback).
pub fn unregister_tsf_ime(dll_path: &Path) -> Result<String, SystemError> {
    match invoke_dll_entrypoint(dll_path, "DllUnregisterServer") {
        Ok(()) => Ok(format!("Unregistered TSF IME: {}", dll_path.display())),
        Err(SystemError::TsfRegistration { hr, .. })
            if hr == E_ACCESSDENIED.0 as u32
                || hr == HRESULT::from_win32(ERROR_ACCESS_DENIED.0).0 as u32 =>
        {
            launch_elevated_regsvr32(dll_path, true)?;
            Ok(format!(
                "Launched elevated regsvr32 /u to unregister {}",
                dll_path.display()
            ))
        }
        Err(other) => Err(other),
    }
}

fn invoke_dll_entrypoint(dll_path: &Path, entrypoint: &'static str) -> Result<(), SystemError> {
    if !dll_path.is_file() {
        return Err(SystemError::SiblingNotFound {
            name: dll_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| TSF_DLL_NAME.to_string()),
            searched_dir: dll_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(current_install_dir),
        });
    }

    let path_w = to_wide_null(&dll_path.to_string_lossy());
    // SAFETY: Loading a verified local DLL path via null-terminated UTF-16 string.
    let module =
        unsafe { LoadLibraryW(PCWSTR(path_w.as_ptr())) }.map_err(|e| SystemError::Win32 {
            op: "LoadLibraryW",
            message: e.to_string(),
        })?;
    let _module_guard = OwnedModule(module);

    let mut symbol_bytes = entrypoint.as_bytes().to_vec();
    symbol_bytes.push(0);
    // SAFETY: `module` is loaded and `symbol_bytes` is null-terminated ASCII.
    let proc =
        unsafe { GetProcAddress(module, PCSTR(symbol_bytes.as_ptr())) }.ok_or_else(|| {
            SystemError::Win32 {
                op: "GetProcAddress",
                message: format!("export '{entrypoint}' not found in {}", dll_path.display()),
            }
        })?;

    // SAFETY: `DllRegisterServer` / `DllUnregisterServer` use standard Win32 `extern "system" fn() -> HRESULT`.
    let func: unsafe extern "system" fn() -> HRESULT = unsafe { std::mem::transmute(proc) };

    // SAFETY: Initialize STA COM on this thread before calling TSF registration APIs, uninitializing only if we initialized it.
    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let hr = unsafe { func() };
    if com_initialized {
        // SAFETY: Matches successful `CoInitializeEx` above on this thread.
        unsafe { CoUninitialize() };
    }

    if hr == S_OK || hr.is_ok() {
        Ok(())
    } else {
        Err(SystemError::TsfRegistration {
            entrypoint,
            hr: hr.0 as u32,
        })
    }
}

fn launch_elevated_regsvr32(dll_path: &Path, unregister: bool) -> Result<(), SystemError> {
    let verb_w = to_wide_null("runas");
    let exe_w = to_wide_null("regsvr32.exe");
    let params = if unregister {
        format!("/s /u \"{}\"", dll_path.display())
    } else {
        format!("/s \"{}\"", dll_path.display())
    };
    let params_w = to_wide_null(&params);

    // SAFETY: Standard `ShellExecuteW` UAC elevation call with null-terminated UTF-16 strings.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        return Err(SystemError::Win32 {
            op: "ShellExecuteW(runas regsvr32)",
            message: format!("ShellExecuteW failed with code {}", result.0 as isize),
        });
    }
    Ok(())
}

/// Check whether `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\TactInputDaemon` is present.
pub fn is_autostart_enabled() -> bool {
    read_reg_sz(
        HKEY_CURRENT_USER,
        AUTOSTART_RUN_SUBKEY,
        Some(AUTOSTART_VALUE_NAME),
    )
    .is_some()
}

/// Enable or disable Windows sign-in auto-start for `tactinput-daemon.exe`.
pub fn set_autostart_enabled(
    enabled: bool,
    daemon_exe: &Path,
    config_path: &Path,
) -> Result<(), SystemError> {
    if enabled {
        let cmdline = format!(
            "\"{}\" --config \"{}\"",
            daemon_exe.display(),
            config_path.display()
        );
        write_reg_sz(
            HKEY_CURRENT_USER,
            AUTOSTART_RUN_SUBKEY,
            Some(AUTOSTART_VALUE_NAME),
            &cmdline,
        )
    } else {
        delete_reg_value(
            HKEY_CURRENT_USER,
            AUTOSTART_RUN_SUBKEY,
            AUTOSTART_VALUE_NAME,
        )
    }
}

/// Write UTF-8 text into the local Windows clipboard (`CF_UNICODETEXT`).
pub fn copy_text_to_clipboard(text: &str) -> Result<(), SystemError> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    // Retry briefly in case another app temporarily holds the clipboard lock.
    let mut opened = false;
    for _ in 0..8 {
        // SAFETY: Passing `None` associates clipboard ownership with the current task.
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    if !opened {
        return Err(SystemError::Win32 {
            op: "OpenClipboard",
            message: "unable to open Windows clipboard".into(),
        });
    }

    let result = (|| -> Result<(), SystemError> {
        // SAFETY: Clipboard is open on this thread.
        unsafe { EmptyClipboard() }.map_err(|e| SystemError::Win32 {
            op: "EmptyClipboard",
            message: e.to_string(),
        })?;

        // SAFETY: Allocating `GMEM_MOVEABLE` memory block sized for UTF-16 text + NUL.
        let hmem: HGLOBAL =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }.map_err(|e| SystemError::Win32 {
                op: "GlobalAlloc",
                message: e.to_string(),
            })?;

        // SAFETY: Locking valid `HGLOBAL` to copy UTF-16 bytes.
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return Err(SystemError::Win32 {
                op: "GlobalLock",
                message: "GlobalLock returned null".into(),
            });
        }

        // SAFETY: `ptr` points to `byte_len` writable bytes; `wide` holds `byte_len` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), ptr.cast::<u8>(), byte_len);
            let _ = GlobalUnlock(hmem);
        }

        // SAFETY: On success, Windows takes ownership of `hmem`; on error we free it.
        if let Err(err) = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) } {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return Err(SystemError::Win32 {
                op: "SetClipboardData",
                message: err.to_string(),
            });
        }
        Ok(())
    })();

    // SAFETY: Always close the opened clipboard handle.
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// Read an optional `REG_SZ` string value from the Windows Registry.
pub fn read_reg_sz(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Opening a registry key for read access with null-terminated UTF-16 path.
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        return None;
    }
    let _key_guard = OwnedRegKey(hkey);

    let name_w = value_name.map(to_wide_null);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    // SAFETY: Size query for registry value.
    let probe = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    };
    if probe.is_err() || byte_len == 0 {
        return None;
    }

    let utf16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; utf16_len];
    let mut actual_bytes = (buf.len() * 2) as u32;
    // SAFETY: Reading registry value into sufficiently sized UTF-16 buffer.
    let read_status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual_bytes),
        )
    };
    if read_status.is_err() {
        return None;
    }

    let chars = (actual_bytes as usize) / 2;
    let slice = &buf[..chars.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

/// Create/open a registry key and write a `REG_SZ` string value.
pub fn write_reg_sz(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    data: &str,
) -> Result<(), SystemError> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Creating/opening a non-volatile registry key with null-terminated UTF-16 path.
    let status = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(SystemError::Win32 {
            op: "RegCreateKeyExW",
            message: format!("WIN32_ERROR({})", status.0),
        });
    }
    let _key_guard = OwnedRegKey(hkey);

    let name_w = value_name.map(to_wide_null);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let data_w = to_wide_null(data);
    // SAFETY: Reinterpreting contiguous UTF-16 buffer as bytes for `REG_SZ`.
    let data_bytes =
        unsafe { std::slice::from_raw_parts(data_w.as_ptr().cast::<u8>(), data_w.len() * 2) };

    // SAFETY: Writing `REG_SZ` to valid open registry key.
    let set_status = unsafe { RegSetValueExW(hkey, name_ptr, Some(0), REG_SZ, Some(data_bytes)) };
    if set_status.is_err() {
        return Err(SystemError::Win32 {
            op: "RegSetValueExW",
            message: format!("WIN32_ERROR({})", set_status.0),
        });
    }
    Ok(())
}

/// Delete a named value from a registry key (succeeds if the value or key is already absent).
pub fn delete_reg_value(root: HKEY, subkey: &str, value_name: &str) -> Result<(), SystemError> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Opening existing registry key for value deletion.
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if status.is_err() {
        return Err(SystemError::Win32 {
            op: "RegOpenKeyExW",
            message: format!("WIN32_ERROR({})", status.0),
        });
    }
    let _key_guard = OwnedRegKey(hkey);

    let name_w = to_wide_null(value_name);
    // SAFETY: Deleting named value from valid open registry key.
    let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr())) };
    if del_status.is_ok() || del_status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(SystemError::Win32 {
            op: "RegDeleteValueW",
            message: format!("WIN32_ERROR({})", del_status.0),
        })
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Exclusively owned Win32 kernel handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct OwnedModule(HMODULE);

impl Drop for OwnedModule {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Exclusively owned `LoadLibraryW` module handle.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

struct OwnedRegKey(HKEY);

impl Drop for OwnedRegKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Exclusively owned Win32 registry key handle.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Helper keeping `c_void` usage clean if needed by Win32 FFI pointers.
#[allow(dead_code)]
fn _assert_send_sync_status() {
    fn check<T: Send + Sync>() {}
    check::<TsfRegistrationStatus>();
    let _ = std::ptr::null::<c_void>();
}
