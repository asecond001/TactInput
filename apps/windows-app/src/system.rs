//! Windows system integration helpers: daemon lifecycle, Win32 shutdown event,
//! real-machine TSF IME registry/profile inspection, AppContainer ACL + UAC-elevated
//! registration, `input.dll!InstallLayoutOrTip`/`SetDefaultLayoutOrTip`, Windows
//! Language Settings launcher, auto-start, and clipboard write.

use crate::ipc_client::PipeClient;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use windows::core::{BOOL, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, GlobalFree, ERROR_ACCESS_DENIED, ERROR_CANCELLED,
    ERROR_FILE_NOT_FOUND, E_ACCESSDENIED, HANDLE, HGLOBAL, HMODULE, S_OK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_ENUMERATE_SUB_KEYS, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_InputProcessorProfiles, ITfInputProcessorProfileMgr, TF_INPUTPROCESSORPROFILE,
    TF_IPP_FLAG_ENABLED,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

/// Shared Win32 named manual-reset Event signaled to stop `tactinput-daemon.exe` cleanly.
pub const DAEMON_SHUTDOWN_EVENT_NAME: &str = r"Local\TactInputDaemonShutdown";

/// Shared Win32 named manual-reset Event signaled to stop `tactinput-ime-engine.exe` cleanly.
pub const IME_ENGINE_SHUTDOWN_EVENT_NAME: &str = r"Local\TactInputImeEngineShutdown";

/// TactInput TSF COM Text Service CLSID (matches `apps/windows-tsf/src/com.rs`).
pub const TSF_CLSID_BRACED: &str = "{7A4C5419-6E10-4B8E-9C21-107A0C700001}";

/// TactInput TSF Simplified Chinese (`zh-CN`) Profile GUID (matches `apps/windows-tsf/src/com.rs`).
pub const TSF_PROFILE_GUID_BRACED: &str = "{7A4C5419-6E10-4B8E-9C21-107A0C700002}";

/// Canonical Windows `input.dll` TIP identifier (`<LANGID>:<CLSID><ProfileGUID>`).
pub const TSF_TIP_STRING: &str =
    "0804:{7A4C5419-6E10-4B8E-9C21-107A0C700001}{7A4C5419-6E10-4B8E-9C21-107A0C700002}";

/// Windows current-user sign-in auto-start registry subkey.
pub const AUTOSTART_RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Value name stored under `HKCU\...\Run` for TactInput daemon auto-start.
pub const AUTOSTART_VALUE_NAME: &str = "TactInputDaemon";

/// Value name stored under `HKCU\...\Run` for TactInput out-of-process IME engine auto-start.
pub const AUTOSTART_IME_ENGINE_VALUE_NAME: &str = "TactInputImeEngine";

/// Sibling daemon executable name.
pub const DAEMON_EXE_NAME: &str = "tactinput-daemon.exe";

/// Sibling out-of-process pure-offline IME engine executable name.
pub const IME_ENGINE_EXE_NAME: &str = "tactinput-ime-engine.exe";

/// Sibling pure-offline TSF IME DLL name.
pub const TSF_DLL_NAME: &str = "tactinput_tsf.dll";

const CLSID_TACTINPUT_TEXT_SERVICE: GUID = GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700001);
const GUID_TACTINPUT_PROFILE_ZH_CN: GUID = GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700002);
const LANGID_ZH_CN: u16 = 0x0804;
const ILOT_UNINSTALL: u32 = 0x0000_0001;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CF_UNICODETEXT: u32 = 13;

/// Errors returned by Windows system integration operations.
#[derive(Debug, Error)]
pub enum SystemError {
    #[error("未在安装目录找到组件 '{name}' ({searched_dir})")]
    SiblingNotFound { name: String, searched_dir: PathBuf },
    #[error("启动进程失败 '{path}': {source}")]
    ProcessLaunch {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Win32 调用失败 ({op}): {message}")]
    Win32 { op: &'static str, message: String },
    #[error("已取消管理员授权")]
    UserCancelled,
    #[error("TSF 注册入口 {entrypoint} 返回错误码 0x{hr:08X}")]
    TsfRegistration { entrypoint: &'static str, hr: u32 },
}

/// Snapshot of TactInput TSF IME COM, CTF TIP, and current-user enabled state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsfRegistrationStatus {
    /// True only when `HKLM\Software\Classes\CLSID\{CLSID}\InprocServer32` exists AND points
    /// to an existing DLL file on disk.
    pub registered_hklm: bool,
    /// True when a legacy/stale `HKCU\Software\Classes\CLSID\{CLSID}\InprocServer32` key exists.
    pub registered_hkcu: bool,
    /// True when `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}\LanguageProfile\0x00000804\{ProfileGUID}` exists.
    pub ctf_tip_registered: bool,
    /// True when TactInput is enabled in the current user's TSF profile list (`Win + Space`).
    pub enabled_for_current_user: bool,
    /// Registered `InprocServer32` DLL path (preferring HKLM over HKCU).
    pub registered_dll_path: Option<String>,
    /// Sibling `tactinput_tsf.dll` located next to `TactInput.exe`, if present.
    pub sibling_dll_path: Option<PathBuf>,
    /// True when one or more `tactinput_tsf.dll.old.*` rotated files exist beside the DLL,
    /// meaning pre-upgrade processes still hold the older TSF DLL in memory.
    pub has_rotated_tsf_dll: bool,
}

impl TsfRegistrationStatus {
    /// True only when system COM (`HKLM` + existing DLL), CTF TIP, AND current-user profile
    /// enablement are all active so TactInput is immediately selectable via `Win + 空格`.
    pub fn is_fully_ready(&self) -> bool {
        self.registered_hklm && self.ctf_tip_registered && self.enabled_for_current_user
    }

    /// True when system-wide COM (`HKLM` + existing DLL) and CTF TIP registration are present.
    ///
    /// Note: `HKCU`-only registration is intentionally NOT considered registered/ready because
    /// modern Windows TSF hosts (including Settings, Notepad, and UWP/AppContainer apps) ignore
    /// HKCU-only TIPs.
    pub fn is_registered(&self) -> bool {
        self.registered_hklm && self.ctf_tip_registered
    }

    /// Consumer-friendly Chinese status label for the desktop UI.
    pub fn friendly_status_zh(&self) -> &'static str {
        if self.is_fully_ready() {
            if self.has_rotated_tsf_dll {
                "已就绪 · 检测到旧版占用残留，重启已打开的应用后生效新版引擎"
            } else {
                "已就绪 · 按 Win + 空格 即可切换至 TactInput 拼音"
            }
        } else if self.is_registered() && !self.enabled_for_current_user {
            "已完成系统注册，点击「一键添加到系统输入法」启用到当前账户"
        } else if self.registered_hkcu && !self.registered_hklm {
            "检测到旧版单用户注册，需要管理员授权完成系统级注册"
        } else if self.sibling_dll_path.is_none() {
            "未找到输入法核心组件 (tactinput_tsf.dll)"
        } else {
            "尚未添加到 Windows 系统输入法"
        }
    }

    /// Detailed diagnostic scope label.
    pub fn scope_label(&self) -> &'static str {
        if self.is_fully_ready() {
            "系统已注册且当前用户已启用 (HKLM + CTF + User TIP)"
        } else if self.is_registered() {
            "系统已注册，待当前用户启用 (HKLM + CTF)"
        } else if self.registered_hkcu {
            "仅当前用户残留注册 (HKCU-only，未就绪)"
        } else {
            "未注册"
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

/// Inspect HKLM COM (`InprocServer32` + existing DLL), HKCU legacy COM, HKLM CTF TIP profile,
/// and current-user TSF profile enablement for TactInput.
pub fn query_tsf_status() -> TsfRegistrationStatus {
    let inproc_subkey = format!("Software\\Classes\\CLSID\\{TSF_CLSID_BRACED}\\InprocServer32");
    let hklm_path = read_reg_sz(HKEY_LOCAL_MACHINE, &inproc_subkey, None);
    let hkcu_path = read_reg_sz(HKEY_CURRENT_USER, &inproc_subkey, None);

    let registered_hklm = hklm_path
        .as_deref()
        .map(|p| !p.trim().is_empty() && Path::new(p.trim()).is_file())
        .unwrap_or(false);
    let registered_hkcu = hkcu_path.is_some();

    let ctf_tip_subkey = format!(
        "SOFTWARE\\Microsoft\\CTF\\TIP\\{TSF_CLSID_BRACED}\\LanguageProfile\\0x00000804\\{TSF_PROFILE_GUID_BRACED}"
    );
    let ctf_tip_registered = reg_key_exists(HKEY_LOCAL_MACHINE, &ctf_tip_subkey);

    let enabled_for_current_user = query_tip_enabled_via_com() || query_tip_enabled_via_sortorder();

    let registered_dll_path = hklm_path.or(hkcu_path);
    let sibling_dll_path = find_sibling_binary(TSF_DLL_NAME);
    let has_rotated_tsf_dll = detect_rotated_tsf_dll(sibling_dll_path.as_deref());

    TsfRegistrationStatus {
        registered_hklm,
        registered_hkcu,
        ctf_tip_registered,
        enabled_for_current_user,
        registered_dll_path,
        sibling_dll_path,
        has_rotated_tsf_dll,
    }
}

fn detect_rotated_tsf_dll(sibling_dll_path: Option<&Path>) -> bool {
    let dir = sibling_dll_path
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(current_install_dir);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("tactinput_tsf.dll.old."))
    })
}

/// Register `tactinput_tsf.dll` system-wide and activate it in the current user session:
/// 1. Grant `*S-1-15-2-1:(OI)(CI)RX` (`ALL APPLICATION PACKAGES`) ACL on the DLL directory.
/// 2. Call `DllRegisterServer` in-process, escalating to elevated `regsvr32 /s` + wait on access denied.
/// 3. Remove any stale `HKCU\Software\Classes\CLSID\{CLSID}` shadow.
/// 4. Call `input.dll!InstallLayoutOrTip` in the current non-elevated user session.
pub fn register_tsf_ime(dll_path: &Path) -> Result<String, SystemError> {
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

    if let Some(dir) = dll_path.parent() {
        grant_app_container_rx_acl(dir);
    }

    match invoke_dll_entrypoint(dll_path, "DllRegisterServer") {
        Ok(()) => {}
        Err(SystemError::TsfRegistration { hr, .. }) if is_access_denied_hr(hr) => {
            run_elevated_regsvr32_and_wait(dll_path, false)?;
        }
        Err(other) => return Err(other),
    }

    remove_stale_hkcu_clsid();
    let tip_ok = install_layout_or_tip(false);

    if tip_ok {
        Ok("TactInput 拼音输入法已成功添加到系统输入法，按 Win + 空格 即可切换。".to_string())
    } else {
        Ok("系统组件已注册；如未立即出现在任务栏，请点击「打开系统语言设置」确认。".to_string())
    }
}

/// Unregister `tactinput_tsf.dll` cleanly:
/// 1. Uninstall TIP from current user session via `input.dll!InstallLayoutOrTip(..., ILOT_UNINSTALL)`.
/// 2. Remove any stale `HKCU` CLSID key.
/// 3. Call `DllUnregisterServer` in-process, escalating to elevated `regsvr32 /s /u` + wait on access denied.
pub fn unregister_tsf_ime(dll_path: &Path) -> Result<String, SystemError> {
    let _ = install_layout_or_tip(true);
    remove_stale_hkcu_clsid();

    match invoke_dll_entrypoint(dll_path, "DllUnregisterServer") {
        Ok(()) => Ok("已从 Windows 系统输入法移除 TactInput。".to_string()),
        Err(SystemError::TsfRegistration { hr, .. }) if is_access_denied_hr(hr) => {
            run_elevated_regsvr32_and_wait(dll_path, true)?;
            Ok("已通过管理员授权移除 TactInput 系统输入法。".to_string())
        }
        Err(other) => Err(other),
    }
}

/// Install and set `TactInput 拼音输入法` as the default Windows input method for the current user
/// via `input.dll!InstallLayoutOrTip` and `input.dll!SetDefaultLayoutOrTip`.
pub fn set_as_default_ime() -> Result<(), SystemError> {
    let _ = install_layout_or_tip(false);
    if invoke_input_dll_bool("SetDefaultLayoutOrTip", 0) {
        Ok(())
    } else {
        Err(SystemError::Win32 {
            op: "input.dll!SetDefaultLayoutOrTip",
            message: "设置默认输入法失败，请确认 TactInput 已完成系统注册。".into(),
        })
    }
}

/// Open Windows Language & Region settings (`ms-settings:regionlanguage`).
pub fn open_windows_language_settings() -> Result<(), SystemError> {
    let verb_w = to_wide_null("open");
    let target_w = to_wide_null("ms-settings:regionlanguage");
    // SAFETY: Standard `ShellExecuteW` launching Windows Settings URI with valid UTF-16 pointers.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(target_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err(SystemError::Win32 {
            op: "ShellExecuteW(ms-settings:regionlanguage)",
            message: format!("ShellExecuteW 返回代码 {}", res.0 as isize),
        });
    }
    Ok(())
}

/// Open a local directory in Windows File Explorer (creating it if absent).
pub fn open_directory_in_explorer(dir: &Path) -> Result<(), SystemError> {
    let _ = std::fs::create_dir_all(dir);
    let verb_w = to_wide_null("open");
    let target_w = to_wide_null(&dir.to_string_lossy());
    // SAFETY: Standard `ShellExecuteW` opening a valid local directory path.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(target_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err(SystemError::Win32 {
            op: "ShellExecuteW(explorer)",
            message: format!("ShellExecuteW 返回代码 {}", res.0 as isize),
        });
    }
    Ok(())
}

/// Invoke `input.dll!InstallLayoutOrTip` for TactInput in the current user session.
pub fn install_layout_or_tip(uninstall: bool) -> bool {
    let flags = if uninstall { ILOT_UNINSTALL } else { 0 };
    invoke_input_dll_bool("InstallLayoutOrTip", flags)
}

/// Best-effort grant `ALL APPLICATION PACKAGES` (`*S-1-15-2-1`) read+execute ACL on `dir`
/// so UWP/AppContainer apps (Windows 11 Notepad, Edge, Settings) can load `tactinput_tsf.dll`.
pub fn grant_app_container_rx_acl(dir: &Path) {
    let _ = Command::new("icacls")
        .arg(dir)
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)RX", "/T", "/Q"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

fn invoke_input_dll_bool(proc_name: &str, flags: u32) -> bool {
    let dll_w = to_wide_null("input.dll");
    // SAFETY: Dynamically loading Windows system `input.dll`.
    let Ok(module) = (unsafe { LoadLibraryW(PCWSTR(dll_w.as_ptr())) }) else {
        return false;
    };
    let _guard = OwnedModule(module);

    let mut sym = proc_name.as_bytes().to_vec();
    sym.push(0);
    // SAFETY: Resolving standard Windows `input.dll` export by null-terminated ASCII name.
    let Some(proc) = (unsafe { GetProcAddress(module, PCSTR(sym.as_ptr())) }) else {
        return false;
    };

    // SAFETY: `InstallLayoutOrTip` and `SetDefaultLayoutOrTip` both use signature
    // `BOOL WINAPI (LPCWSTR psz, DWORD dwFlags)`.
    let func: unsafe extern "system" fn(PCWSTR, u32) -> BOOL = unsafe { std::mem::transmute(proc) };
    let tip_w = to_wide_null(TSF_TIP_STRING);
    // SAFETY: `tip_w` is null-terminated UTF-16 valid for the call duration.
    unsafe { func(PCWSTR(tip_w.as_ptr()), flags) }.as_bool()
}

fn query_tip_enabled_via_com() -> bool {
    // SAFETY: Initialize STA COM if not already initialized on this thread; balance only if we did.
    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    let enabled = (|| -> bool {
        // SAFETY: Querying standard Windows TSF `ITfInputProcessorProfileMgr` for `zh-CN` profiles.
        let Ok(mgr) = (unsafe {
            CoCreateInstance::<_, ITfInputProcessorProfileMgr>(
                &CLSID_TF_InputProcessorProfiles,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }) else {
            return false;
        };

        let Ok(enumerator) = (unsafe { mgr.EnumProfiles(LANGID_ZH_CN) }) else {
            return false;
        };

        let mut profiles = [TF_INPUTPROCESSORPROFILE::default(); 8];
        loop {
            let mut fetched = 0u32;
            // SAFETY: Enumerating `TF_INPUTPROCESSORPROFILE` records into valid stack array.
            let hr = unsafe { enumerator.Next(&mut profiles, &mut fetched) };
            if fetched == 0 {
                break;
            }
            for prof in &profiles[..(fetched as usize).min(profiles.len())] {
                if prof.clsid == CLSID_TACTINPUT_TEXT_SERVICE
                    && prof.guidProfile == GUID_TACTINPUT_PROFILE_ZH_CN
                    && (prof.dwFlags & TF_IPP_FLAG_ENABLED) != 0
                {
                    return true;
                }
            }
            if hr.is_err() || (fetched as usize) < profiles.len() {
                break;
            }
        }
        false
    })();

    if com_initialized {
        // SAFETY: Balances successful `CoInitializeEx` above.
        unsafe { CoUninitialize() };
    }
    enabled
}

fn query_tip_enabled_via_sortorder() -> bool {
    // Windows stores enabled TIP sort order entries under:
    // HKCU\Software\Microsoft\CTF\SortOrder\AssemblyItem\0x00000804\{34745C63-B2F0-4784-8B67-5E12C8701A31}\<index>
    let base = r"Software\Microsoft\CTF\SortOrder\AssemblyItem\0x00000804";
    for category in list_reg_subkeys(HKEY_CURRENT_USER, base) {
        let cat_path = format!("{base}\\{category}");
        for item in list_reg_subkeys(HKEY_CURRENT_USER, &cat_path) {
            let item_path = format!("{cat_path}\\{item}");
            let clsid = read_reg_sz(HKEY_CURRENT_USER, &item_path, Some("CLSID"));
            let profile = read_reg_sz(HKEY_CURRENT_USER, &item_path, Some("Profile"));
            if clsid
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(TSF_CLSID_BRACED))
                && profile
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(TSF_PROFILE_GUID_BRACED))
            {
                return true;
            }
        }
    }
    false
}

fn remove_stale_hkcu_clsid() {
    let subkey = format!("Software\\Classes\\CLSID\\{TSF_CLSID_BRACED}");
    let wide = to_wide_null(&subkey);
    // SAFETY: Deleting only TactInput's own stale HKCU CLSID shadow key.
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()));
    }
}

fn is_access_denied_hr(hr: u32) -> bool {
    hr == E_ACCESSDENIED.0 as u32 || hr == HRESULT::from_win32(ERROR_ACCESS_DENIED.0).0 as u32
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
                message: format!("未在 {} 中找到导出函数 '{entrypoint}'", dll_path.display()),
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

fn run_elevated_regsvr32_and_wait(dll_path: &Path, unregister: bool) -> Result<(), SystemError> {
    let verb_w = to_wide_null("runas");
    let exe_w = to_wide_null("regsvr32.exe");
    let params = if unregister {
        format!("/s /u \"{}\"", dll_path.display())
    } else {
        format!("/s \"{}\"", dll_path.display())
    };
    let params_w = to_wide_null(&params);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: Standard `ShellExecuteExW` UAC launch with valid UTF-16 fields on stack.
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        // SAFETY: Inspect thread-local Win32 error immediately after failure.
        let last = unsafe { GetLastError() };
        if last == ERROR_CANCELLED {
            return Err(SystemError::UserCancelled);
        }
        return Err(SystemError::Win32 {
            op: "ShellExecuteExW(runas regsvr32)",
            message: err.to_string(),
        });
    }

    if !sei.hProcess.is_invalid() {
        let proc_guard = OwnedHandle(sei.hProcess);
        // SAFETY: Waiting for elevated `regsvr32.exe` process handle to finish.
        unsafe {
            let _ = WaitForSingleObject(proc_guard.0, INFINITE);
        }
        let mut exit_code = 0u32;
        // SAFETY: Reading exit code of finished child process.
        unsafe { GetExitCodeProcess(proc_guard.0, &mut exit_code) }.map_err(|e| {
            SystemError::Win32 {
                op: "GetExitCodeProcess",
                message: e.to_string(),
            }
        })?;
        if exit_code != 0 {
            return Err(SystemError::TsfRegistration {
                entrypoint: if unregister {
                    "regsvr32 /s /u"
                } else {
                    "regsvr32 /s"
                },
                hr: exit_code,
            });
        }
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

/// Enable or disable Windows sign-in auto-start for `tactinput-daemon.exe` and `tactinput-ime-engine.exe`.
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
        )?;
        if let Some(dir) = daemon_exe.parent() {
            let engine_exe = dir.join(IME_ENGINE_EXE_NAME);
            if engine_exe.is_file() {
                let eng_cmd = format!("\"{}\"", engine_exe.display());
                write_reg_sz(
                    HKEY_CURRENT_USER,
                    AUTOSTART_RUN_SUBKEY,
                    Some(AUTOSTART_IME_ENGINE_VALUE_NAME),
                    &eng_cmd,
                )?;
            }
        }
        Ok(())
    } else {
        let _ = delete_reg_value(
            HKEY_CURRENT_USER,
            AUTOSTART_RUN_SUBKEY,
            AUTOSTART_IME_ENGINE_VALUE_NAME,
        );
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
            message: "无法打开 Windows 系统剪贴板".into(),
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

/// Read UTF-8 text from the local Windows clipboard (`CF_UNICODETEXT`).
pub fn read_text_from_clipboard() -> Result<String, SystemError> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return Err(SystemError::Win32 {
            op: "IsClipboardFormatAvailable",
            message: "剪贴板中当前没有纯文本内容".into(),
        });
    }

    let mut opened = false;
    for _ in 0..8 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    if !opened {
        return Err(SystemError::Win32 {
            op: "OpenClipboard",
            message: "无法打开 Windows 系统剪贴板".into(),
        });
    }

    let result = (|| -> Result<String, SystemError> {
        let handle =
            unsafe { GetClipboardData(CF_UNICODETEXT) }.map_err(|e| SystemError::Win32 {
                op: "GetClipboardData",
                message: e.to_string(),
            })?;
        let hmem = HGLOBAL(handle.0);
        let size_bytes = unsafe { GlobalSize(hmem) };
        if size_bytes < 2 {
            return Ok(String::new());
        }
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            return Err(SystemError::Win32 {
                op: "GlobalLock",
                message: "GlobalLock returned null".into(),
            });
        }
        let u16_cap = size_bytes / 2;
        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), u16_cap) };
        let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..nul_pos]);
        unsafe {
            let _ = GlobalUnlock(hmem);
        }
        Ok(text)
    })();

    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// Check whether a Windows Registry key exists.
pub fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Opening a registry key read-only to test existence.
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_ok() {
        let _guard = OwnedRegKey(hkey);
        true
    } else {
        false
    }
}

fn list_reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Opening key with `KEY_ENUMERATE_SUB_KEYS` for read-only subkey listing.
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_ENUMERATE_SUB_KEYS,
            &mut hkey,
        )
    };
    if status.is_err() {
        return Vec::new();
    }
    let _guard = OwnedRegKey(hkey);

    let mut out = Vec::new();
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut name_len = name_buf.len() as u32;
        // SAFETY: Enumerating subkey names into valid stack UTF-16 buffer.
        let err = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if err.is_err() {
            break;
        }
        let len = (name_len as usize).min(name_buf.len());
        out.push(String::from_utf16_lossy(&name_buf[..len]));
        index += 1;
    }
    out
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

#[allow(dead_code)]
fn _assert_send_sync_status() {
    fn check<T: Send + Sync>() {}
    check::<TsfRegistrationStatus>();
    let _ = std::ptr::null::<c_void>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tip_string_matches_langid_clsid_and_profile_guid() {
        assert_eq!(
            TSF_TIP_STRING,
            format!("0804:{TSF_CLSID_BRACED}{TSF_PROFILE_GUID_BRACED}")
        );
    }

    #[test]
    fn hkcu_only_status_is_distinguished_from_fully_ready() {
        let hkcu_only = TsfRegistrationStatus {
            registered_hklm: false,
            registered_hkcu: true,
            ctf_tip_registered: false,
            enabled_for_current_user: false,
            registered_dll_path: Some(r"C:\Users\demo\tactinput_tsf.dll".to_string()),
            sibling_dll_path: Some(PathBuf::from(r"C:\Users\demo\tactinput_tsf.dll")),
            has_rotated_tsf_dll: false,
        };
        assert!(!hkcu_only.is_fully_ready());
        assert!(!hkcu_only.is_registered());
        assert!(hkcu_only.friendly_status_zh().contains("管理员授权"));

        let hklm_not_enabled = TsfRegistrationStatus {
            registered_hklm: true,
            registered_hkcu: false,
            ctf_tip_registered: true,
            enabled_for_current_user: false,
            registered_dll_path: Some(r"C:\Users\demo\tactinput_tsf.dll".to_string()),
            sibling_dll_path: Some(PathBuf::from(r"C:\Users\demo\tactinput_tsf.dll")),
            has_rotated_tsf_dll: false,
        };
        assert!(hklm_not_enabled.is_registered());
        assert!(!hklm_not_enabled.is_fully_ready());

        let fully_ready = TsfRegistrationStatus {
            registered_hklm: true,
            registered_hkcu: false,
            ctf_tip_registered: true,
            enabled_for_current_user: true,
            registered_dll_path: Some(r"C:\Users\demo\tactinput_tsf.dll".to_string()),
            sibling_dll_path: Some(PathBuf::from(r"C:\Users\demo\tactinput_tsf.dll")),
            has_rotated_tsf_dll: false,
        };
        assert!(fully_ready.is_registered());
        assert!(fully_ready.is_fully_ready());
        assert!(fully_ready.friendly_status_zh().contains("Win + 空格"));

        let rotated_ready = TsfRegistrationStatus {
            has_rotated_tsf_dll: true,
            ..fully_ready
        };
        assert!(rotated_ready.is_fully_ready());
        assert!(rotated_ready
            .friendly_status_zh()
            .contains("重启已打开的应用"));
    }
}
