//! Core Windows installation, safe in-place update, and clean uninstallation engine.
//!
//! Upholds TactInput's shared contracts:
//! - Default per-user zero-UAC install directory: `%LOCALAPPDATA%\TactInput`.
//! - Persistent user data directory (`<install_dir>\data\`, default `%LOCALAPPDATA%\TactInput\data\`)
//!   is ALWAYS preserved across updates and across uninstall unless `--purge-data` is requested.
//! - Graceful daemon shutdown via Win32 named event `Local\TactInputDaemonShutdown` + up to 5s wait.
//! - Safe locked-DLL replacement: if `tactinput_tsf.dll` (or any binary) is loaded by another process,
//!   atomically rotates the locked file to `<name>.old.<timestamp>`, schedules deletion via
//!   `MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)`, and places the new verified binary cleanly.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use windows::core::{s, w, Interface, BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND,
    ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, E_ACCESSDENIED, HWND, LPARAM, MAX_PATH,
    RPC_E_CHANGED_MODE, S_FALSE, S_OK, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, MoveFileExW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenEventW, OpenProcess, QueryFullProcessImageNameW, SetEvent,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, EVENT_MODIFY_STATE, INFINITE,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, SHChangeNotify,
    SHGetKnownFolderPath, ShellExecuteExW, ShellLink, KF_FLAG_DEFAULT, SEE_MASK_NOCLOSEPROCESS,
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, PostMessageW, SendNotifyMessageW, HWND_BROADCAST,
    SW_HIDE, WM_CLOSE, WM_SETTINGCHANGE,
};

use crate::payload::{extract_stub_only, read_embedded_payload, PayloadError};

/// Desktop GUI client filename.
pub const APP_EXE_NAME: &str = "TactInput.exe";
/// Background E2EE clipboard sync daemon filename.
pub const DAEMON_EXE_NAME: &str = "tactinput-daemon.exe";
/// Pure-offline out-of-process IME engine filename.
pub const IME_ENGINE_EXE_NAME: &str = "tactinput-ime-engine.exe";
/// Pure-offline TSF IME COM DLL filename.
pub const TSF_DLL_NAME: &str = "tactinput_tsf.dll";
/// Payload-stripped uninstaller filename copied into `<install_dir>`.
pub const UNINSTALL_EXE_NAME: &str = "Uninstall.exe";
/// Installation metadata filename written into `<install_dir>`.
pub const INSTALLED_VERSION_FILE: &str = "installed_version.json";
/// Subdirectory under `<install_dir>` holding persistent user config & encrypted clipboard DB.
pub const DATA_DIR_NAME: &str = "data";
/// Win32 named manual-reset event watched by `tactinput-daemon.exe` for graceful shutdown.
pub const DAEMON_SHUTDOWN_EVENT: &str = "Local\\TactInputDaemonShutdown";
/// Win32 named manual-reset event watched by `tactinput-ime-engine.exe` for graceful shutdown.
pub const IME_ENGINE_SHUTDOWN_EVENT: &str = "Local\\TactInputImeEngineShutdown";
/// Per-user Add/Remove Programs registry subkey under `HKCU`.
pub const ARP_REG_SUBKEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\TactInput";
/// Per-user Windows startup registry subkey under `HKCU`.
pub const RUN_REG_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Registry value name under `RUN_REG_SUBKEY` (shared contract with `windows-app`).
pub const RUN_VALUE_NAME: &str = "TactInputDaemon";
/// Registry value name under `RUN_REG_SUBKEY` for `tactinput-ime-engine.exe`.
pub const RUN_IME_ENGINE_VALUE_NAME: &str = "TactInputImeEngine";
/// COM CLSID for TactInput's pure-offline TSF Text Service (`windows-tsf`).
pub const TSF_CLSID_BRACED: &str = "{7A4C5419-6E10-4B8E-9C21-107A0C700001}";
/// TSF Profile GUID for TactInput Simplified Chinese (`zh-CN`).
pub const TSF_PROFILE_GUID_BRACED: &str = "{7A4C5419-6E10-4B8E-9C21-107A0C700002}";
/// Canonical `input.dll!InstallLayoutOrTip` TIP identifier for TactInput (`zh-CN`).
pub const TSF_TIP_STRING: &str =
    "0804:{7A4C5419-6E10-4B8E-9C21-107A0C700001}{7A4C5419-6E10-4B8E-9C21-107A0C700002}";
/// `ILOT_UNINSTALL` flag passed to `input.dll!InstallLayoutOrTip` when removing a TIP.
pub const ILOT_UNINSTALL: u32 = 0x0000_0001;

/// Maximum time to wait for running daemon/app processes inside `<install_dir>` to exit cleanly.
const PROCESS_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors returned by the install/update/uninstall engine.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("payload error: {0}")]
    Payload(#[from] PayloadError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Win32 error ({context}): {message}")]
    Win32 { context: String, message: String },
    #[error("invalid install directory '{0}'")]
    InvalidInstallDir(PathBuf),
}

/// Progress callback invoked by engine operations: `(percent 0..=100, status_message)`.
pub type ProgressCallback<'a> = &'a mut dyn FnMut(u32, &str);

/// Metadata stored at `<install_dir>\installed_version.json` (shared contract).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledVersionInfo {
    pub version: String,
    pub install_dir: String,
    pub installed_at_unix: u64,
    pub files: Vec<String>,
}

/// Record of a locked file rotated aside during update or uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatedFile {
    pub original: PathBuf,
    pub rotated_to: PathBuf,
    pub reboot_cleanup_scheduled: bool,
}

/// Outcome of registering or unregistering `tactinput_tsf.dll` with Windows TSF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TsfRegistrationOutcome {
    Skipped,
    Succeeded,
    NeedsElevation(i32),
    UserCancelled,
    MissingDll,
    Failed(i32),
}

/// Options for [`install`].
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub installer_exe: PathBuf,
    pub install_dir: PathBuf,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcuts: bool,
    pub register_tsf: bool,
    pub allow_uac_elevation: bool,
    pub enable_autostart: bool,
    pub register_arp: bool,
    pub launch_after: bool,
    pub shutdown_event_name: String,
}

impl InstallOptions {
    /// Construct defaults for a standard per-user installation.
    ///
    /// `allow_uac_elevation` defaults to `false` so headless/silent runs never block on UAC;
    /// interactive GUI mode sets it to `true`.
    pub fn defaults(installer_exe: PathBuf, install_dir: PathBuf) -> Self {
        Self {
            installer_exe,
            install_dir,
            create_desktop_shortcut: true,
            create_start_menu_shortcuts: true,
            register_tsf: true,
            allow_uac_elevation: false,
            enable_autostart: true,
            register_arp: true,
            launch_after: true,
            shutdown_event_name: DAEMON_SHUTDOWN_EVENT.to_string(),
        }
    }
}

/// Summary returned by [`install`].
#[derive(Debug, Clone)]
pub struct InstallReport {
    pub version: String,
    pub install_dir: PathBuf,
    pub installed_files: Vec<String>,
    pub uninstall_exe_size: u64,
    pub rotated_files: Vec<RotatedFile>,
    pub tsf_status: TsfRegistrationOutcome,
    pub shortcuts_created: Vec<PathBuf>,
    pub launched_processes: Vec<String>,
}

/// Options for [`update`].
#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub installer_exe: PathBuf,
    pub install_dir: PathBuf,
    pub register_tsf: bool,
    pub allow_uac_elevation: bool,
    pub update_arp: bool,
    pub launch_after: bool,
    pub shutdown_event_name: String,
}

impl UpdateOptions {
    /// Construct defaults for an in-place upgrade.
    pub fn defaults(installer_exe: PathBuf, install_dir: PathBuf) -> Self {
        Self {
            installer_exe,
            install_dir,
            register_tsf: true,
            allow_uac_elevation: false,
            update_arp: true,
            launch_after: true,
            shutdown_event_name: DAEMON_SHUTDOWN_EVENT.to_string(),
        }
    }
}

/// Summary returned by [`update`].
#[derive(Debug, Clone)]
pub struct UpdateReport {
    pub previous_version: Option<String>,
    pub new_version: String,
    pub install_dir: PathBuf,
    pub installed_files: Vec<String>,
    pub cleaned_stale_files: Vec<PathBuf>,
    pub rotated_files: Vec<RotatedFile>,
    pub tsf_status: TsfRegistrationOutcome,
    pub launched_processes: Vec<String>,
}

/// Options for [`uninstall`].
#[derive(Debug, Clone)]
pub struct UninstallOptions {
    pub install_dir: PathBuf,
    pub purge_data: bool,
    pub unregister_tsf: bool,
    pub allow_uac_elevation: bool,
    pub remove_arp: bool,
    pub remove_shortcuts: bool,
    pub remove_autostart: bool,
    pub shutdown_event_name: String,
    /// Optional override for self-executable detection (used in tests).
    pub current_exe_override: Option<PathBuf>,
}

impl UninstallOptions {
    /// Construct defaults for a clean uninstall that preserves `data\`.
    pub fn defaults(install_dir: PathBuf) -> Self {
        Self {
            install_dir,
            purge_data: false,
            unregister_tsf: true,
            allow_uac_elevation: false,
            remove_arp: true,
            remove_shortcuts: true,
            remove_autostart: true,
            shutdown_event_name: DAEMON_SHUTDOWN_EVENT.to_string(),
            current_exe_override: None,
        }
    }
}

/// Summary returned by [`uninstall`].
#[derive(Debug, Clone)]
pub struct UninstallReport {
    pub install_dir: PathBuf,
    pub removed_files: Vec<PathBuf>,
    pub rotated_files: Vec<RotatedFile>,
    pub data_preserved: bool,
    pub tsf_status: TsfRegistrationOutcome,
    pub self_delete_scheduled: bool,
}

/// Resolve the default per-user zero-UAC install directory: `%LOCALAPPDATA%\TactInput`.
pub fn default_install_dir() -> PathBuf {
    if let Ok(local_app_data) = known_folder_path(&FOLDERID_LocalAppData) {
        return local_app_data.join("TactInput");
    }
    if let Ok(env_dir) = std::env::var("LOCALAPPDATA") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir).join("TactInput");
        }
    }
    PathBuf::from("C:\\TactInput")
}

/// Read `<install_dir>\installed_version.json` if an installation already exists there.
pub fn read_installed_version(install_dir: &Path) -> Option<InstalledVersionInfo> {
    let path = install_dir.join(INSTALLED_VERSION_FILE);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Return the Desktop known folder path.
pub fn desktop_dir() -> Result<PathBuf, EngineError> {
    known_folder_path(&FOLDERID_Desktop)
}

/// Return the per-user Start Menu Programs known folder path.
pub fn start_menu_programs_dir() -> Result<PathBuf, EngineError> {
    known_folder_path(&FOLDERID_Programs)
}

/// Perform a full installation of TactInput from an SFX executable.
pub fn install(
    opts: &InstallOptions,
    progress: Option<ProgressCallback<'_>>,
) -> Result<InstallReport, EngineError> {
    validate_install_dir(&opts.install_dir)?;
    let mut cb = progress;
    emit(&mut cb, 5, "正在读取并校验安装包完整性...");

    let archive = read_embedded_payload(&opts.installer_exe)?;
    let version = archive.manifest.version.clone();

    emit(&mut cb, 12, "正在安全关闭运行中的 TactInput 进程...");
    let _ = stop_installed_processes(&opts.install_dir, &opts.shutdown_event_name);

    fs::create_dir_all(&opts.install_dir)?;
    fs::create_dir_all(opts.install_dir.join(DATA_DIR_NAME))?;
    fs::create_dir_all(
        opts.install_dir
            .join(DATA_DIR_NAME)
            .join("dicts")
            .join("packs"),
    )?;
    let _ = cleanup_stale_old_files(&opts.install_dir);

    emit(&mut cb, 20, "正在解压并校验 TactInput 程序文件...");
    let mut installed_files = Vec::new();
    let mut rotated_files = Vec::new();
    let mut total_bytes: u64 = 0;

    let file_count = archive.manifest.files.len().max(1);
    for (idx, entry) in archive.manifest.files.iter().enumerate() {
        let pct = 20 + ((idx + 1) * 40 / file_count) as u32;
        emit(&mut cb, pct, &format!("正在写入 {}...", entry.name));
        let bytes = archive.extract_file_bytes(entry)?;
        total_bytes += bytes.len() as u64;
        let dest_path = rel_name_to_dest(&opts.install_dir, &entry.name);
        if let Some(rot) = replace_file_safely(&dest_path, &bytes)? {
            emit(
                &mut cb,
                pct,
                &format!(
                    "检测到占用中的 {}，已安全轮换为 {}",
                    entry.name,
                    rot.rotated_to
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                ),
            );
            rotated_files.push(rot);
        }
        installed_files.push(entry.name.clone());
    }

    emit(&mut cb, 65, "正在写入精简卸载程序 Uninstall.exe...");
    let uninstall_exe = opts.install_dir.join(UNINSTALL_EXE_NAME);
    let uninstall_exe_size = write_stripped_uninstaller(&opts.installer_exe, &uninstall_exe)?;
    total_bytes += uninstall_exe_size;
    if !installed_files
        .iter()
        .any(|f| f.eq_ignore_ascii_case(UNINSTALL_EXE_NAME))
    {
        installed_files.push(UNINSTALL_EXE_NAME.to_string());
    }

    emit(&mut cb, 72, "正在记录版本信息 installed_version.json...");
    write_installed_version(&opts.install_dir, &version, &installed_files)?;

    let mut shortcuts_created = Vec::new();
    let app_exe = opts.install_dir.join(APP_EXE_NAME);
    if opts.create_desktop_shortcut {
        emit(&mut cb, 76, "正在创建桌面快捷方式...");
        if let Ok(desk) = desktop_dir() {
            let lnk = desk.join("TactInput.lnk");
            create_shortcut(
                &lnk,
                &app_exe,
                None,
                Some(&opts.install_dir),
                "TactInput 拼音输入法 — 纯离线输入与端到端加密剪贴板同步",
                Some(&app_exe),
            )?;
            shortcuts_created.push(lnk);
        }
    }

    if opts.create_start_menu_shortcuts {
        emit(&mut cb, 80, "正在创建开始菜单快捷方式...");
        if let Ok(programs) = start_menu_programs_dir() {
            let folder = programs.join("TactInput");
            fs::create_dir_all(&folder)?;
            let app_lnk = folder.join("TactInput.lnk");
            create_shortcut(
                &app_lnk,
                &app_exe,
                None,
                Some(&opts.install_dir),
                "TactInput 拼音输入法 — 纯离线输入与端到端加密剪贴板同步",
                Some(&app_exe),
            )?;
            shortcuts_created.push(app_lnk);

            let uninst_lnk = folder.join("Uninstall TactInput.lnk");
            create_shortcut(
                &uninst_lnk,
                &uninstall_exe,
                None,
                Some(&opts.install_dir),
                "卸载 TactInput",
                Some(&uninstall_exe),
            )?;
            shortcuts_created.push(uninst_lnk);
        }
    }

    if opts.register_arp {
        emit(&mut cb, 84, "正在注册 Windows 应用卸载入口...");
        register_arp_entry(&opts.install_dir, &version, total_bytes)?;
    }

    if opts.enable_autostart {
        emit(&mut cb, 88, "正在配置开机自动启动后台同步服务...");
        set_autostart_entry(&opts.install_dir)?;
    }

    let tsf_status = if opts.register_tsf {
        emit(
            &mut cb,
            92,
            "正在配置 AppContainer 权限并注册 TactInput 拼音输入法...",
        );
        register_tsf_dll_with_options(
            &opts.install_dir.join(TSF_DLL_NAME),
            &opts.install_dir,
            opts.allow_uac_elevation,
        )
    } else {
        TsfRegistrationOutcome::Skipped
    };

    let launched_processes = if opts.launch_after {
        emit(&mut cb, 96, "正在启动 TactInput 后台服务与桌面主界面...");
        launch_installed_apps(&opts.install_dir)
    } else {
        Vec::new()
    };

    emit(
        &mut cb,
        100,
        &format!("TactInput v{version} 文件部署完成。"),
    );

    Ok(InstallReport {
        version,
        install_dir: opts.install_dir.clone(),
        installed_files,
        uninstall_exe_size,
        rotated_files,
        tsf_status,
        shortcuts_created,
        launched_processes,
    })
}

/// Perform a safe in-place upgrade of TactInput, preserving `<install_dir>\data\` 100% untouched
/// and handling locked `tactinput_tsf.dll` via atomic rename + `MoveFileExW` reboot cleanup.
pub fn update(
    opts: &UpdateOptions,
    progress: Option<ProgressCallback<'_>>,
) -> Result<UpdateReport, EngineError> {
    validate_install_dir(&opts.install_dir)?;
    let mut cb = progress;
    emit(&mut cb, 5, "正在校验更新包完整性...");

    let archive = read_embedded_payload(&opts.installer_exe)?;
    let new_version = archive.manifest.version.clone();
    let previous_version = read_installed_version(&opts.install_dir).map(|v| v.version);

    emit(&mut cb, 15, "正在通知后台服务安全退出并关闭主程序...");
    let _ = stop_installed_processes(&opts.install_dir, &opts.shutdown_event_name);

    fs::create_dir_all(&opts.install_dir)?;
    fs::create_dir_all(opts.install_dir.join(DATA_DIR_NAME))?;
    fs::create_dir_all(
        opts.install_dir
            .join(DATA_DIR_NAME)
            .join("dicts")
            .join("packs"),
    )?;

    emit(&mut cb, 22, "正在清理历史遗留的旧版本备份文件...");
    let cleaned_stale_files = cleanup_stale_old_files(&opts.install_dir);

    emit(&mut cb, 28, "正在安全更新程序文件（自动处理已加载 DLL）...");
    let mut installed_files = Vec::new();
    let mut rotated_files = Vec::new();
    let mut total_bytes: u64 = 0;

    let file_count = archive.manifest.files.len().max(1);
    for (idx, entry) in archive.manifest.files.iter().enumerate() {
        let pct = 28 + ((idx + 1) * 42 / file_count) as u32;
        emit(&mut cb, pct, &format!("正在更新 {}...", entry.name));
        let bytes = archive.extract_file_bytes(entry)?;
        total_bytes += bytes.len() as u64;
        let dest_path = rel_name_to_dest(&opts.install_dir, &entry.name);
        if let Some(rot) = replace_file_safely(&dest_path, &bytes)? {
            emit(
                &mut cb,
                pct,
                &format!(
                    "已将占用中的 {} 轮换为 {}（新版本 v{} 已就绪）",
                    entry.name,
                    rot.rotated_to
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                    new_version
                ),
            );
            rotated_files.push(rot);
        }
        installed_files.push(entry.name.clone());
    }

    emit(&mut cb, 74, "正在更新卸载程序 Uninstall.exe...");
    let uninstall_exe = opts.install_dir.join(UNINSTALL_EXE_NAME);
    let uninstall_exe_size = write_stripped_uninstaller(&opts.installer_exe, &uninstall_exe)?;
    total_bytes += uninstall_exe_size;
    if !installed_files
        .iter()
        .any(|f| f.eq_ignore_ascii_case(UNINSTALL_EXE_NAME))
    {
        installed_files.push(UNINSTALL_EXE_NAME.to_string());
    }

    emit(&mut cb, 80, "正在更新 installed_version.json...");
    write_installed_version(&opts.install_dir, &new_version, &installed_files)?;

    if opts.update_arp {
        emit(&mut cb, 85, "正在更新 Windows 应用版本信息...");
        register_arp_entry(&opts.install_dir, &new_version, total_bytes)?;
        // Keep Run autostart path synchronized only if the user already had autostart enabled.
        if query_reg_sz(HKEY_CURRENT_USER, RUN_REG_SUBKEY, RUN_VALUE_NAME).is_some() {
            let _ = set_autostart_entry(&opts.install_dir);
        }
    }

    let tsf_status = if opts.register_tsf {
        emit(&mut cb, 90, "正在重新注册 TactInput 拼音输入法...");
        let res = register_tsf_dll_with_options(
            &opts.install_dir.join(TSF_DLL_NAME),
            &opts.install_dir,
            opts.allow_uac_elevation,
        );
        // When `tactinput_tsf.dll` was in use during update, refresh ctfmon.exe & Shell icon cache
        // so Windows 11 InputIndicator loads the updated DLL & task-bar "中/英" icon immediately.
        let tsf_rotated = rotated_files.iter().any(|r| {
            r.original
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(TSF_DLL_NAME))
        });
        if tsf_rotated {
            refresh_ctfmon_and_shell_icons();
        } else {
            notify_shell_profile_change();
        }
        res
    } else {
        TsfRegistrationOutcome::Skipped
    };

    let launched_processes = if opts.launch_after {
        emit(&mut cb, 95, "正在重启 TactInput 后台服务与主界面...");
        launch_installed_apps(&opts.install_dir)
    } else {
        Vec::new()
    };

    emit(
        &mut cb,
        100,
        &format!("已更新至 TactInput v{new_version}（用户数据已完整保留）。"),
    );

    Ok(UpdateReport {
        previous_version,
        new_version,
        install_dir: opts.install_dir.clone(),
        installed_files,
        cleaned_stale_files,
        rotated_files,
        tsf_status,
        launched_processes,
    })
}

/// Perform a clean uninstall of TactInput, preserving `<install_dir>\data\` unless `opts.purge_data` is true.
pub fn uninstall(
    opts: &UninstallOptions,
    progress: Option<ProgressCallback<'_>>,
) -> Result<UninstallReport, EngineError> {
    validate_install_dir(&opts.install_dir)?;
    let mut cb = progress;
    emit(&mut cb, 10, "正在关闭运行中的 TactInput 进程...");
    let _ = stop_installed_processes(&opts.install_dir, &opts.shutdown_event_name);

    let tsf_status = if opts.unregister_tsf {
        emit(&mut cb, 22, "正在从系统输入法移除并注销 TactInput...");
        unregister_tsf_dll_with_options(
            &opts.install_dir.join(TSF_DLL_NAME),
            opts.allow_uac_elevation,
        )
    } else {
        TsfRegistrationOutcome::Skipped
    };

    if opts.remove_shortcuts {
        emit(&mut cb, 35, "正在移除桌面与开始菜单快捷方式...");
        remove_installed_shortcuts(&opts.install_dir);
    }

    if opts.remove_arp {
        emit(&mut cb, 45, "正在移除 Windows 应用卸载入口...");
        let _ = unregister_arp_entry();
    }

    if opts.remove_autostart {
        emit(&mut cb, 52, "正在移除开机自启动项...");
        let _ = remove_autostart_entry_for_dir(&opts.install_dir);
    }

    let current_exe = opts
        .current_exe_override
        .clone()
        .or_else(|| std::env::current_exe().ok());
    let uninstall_exe_path = opts.install_dir.join(UNINSTALL_EXE_NAME);
    let running_from_self = current_exe
        .as_deref()
        .map(|cur| paths_refer_to_same_file(cur, &uninstall_exe_path))
        .unwrap_or(false);

    // Gather files to delete: standard installed binaries + manifest-recorded files + stale *.old.*.
    let mut candidate_files: Vec<PathBuf> = vec![
        opts.install_dir.join(APP_EXE_NAME),
        opts.install_dir.join(DAEMON_EXE_NAME),
        opts.install_dir.join(TSF_DLL_NAME),
        opts.install_dir.join(INSTALLED_VERSION_FILE),
    ];
    if let Some(info) = read_installed_version(&opts.install_dir) {
        for rel in info.files {
            if !rel.eq_ignore_ascii_case(UNINSTALL_EXE_NAME) {
                let path = rel_name_to_dest(&opts.install_dir, &rel);
                if !candidate_files.iter().any(|p| p == &path) {
                    candidate_files.push(path);
                }
            }
        }
    }
    for dir in [
        opts.install_dir.clone(),
        opts.install_dir.join("dicts"),
        opts.install_dir.join("dicts").join("packs"),
    ] {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(".old.") || name.contains(".new.") {
                    candidate_files.push(entry.path());
                }
            }
        }
    }

    emit(&mut cb, 62, "正在删除已安装的程序文件...");
    let mut removed_files = Vec::new();
    let mut rotated_files = Vec::new();

    for path in candidate_files {
        if !path.exists() {
            continue;
        }
        // Never touch anything inside `data\` here.
        if is_inside_dir(&path, &opts.install_dir.join(DATA_DIR_NAME)) {
            continue;
        }
        match remove_file_safely(&path)? {
            RemoveFileResult::Removed => removed_files.push(path),
            RemoveFileResult::Rotated(rot) => rotated_files.push(rot),
        }
    }
    let install_dicts_dir = opts.install_dir.join("dicts");
    let install_packs_dir = install_dicts_dir.join("packs");
    if install_packs_dir.is_dir() {
        let _ = fs::remove_dir(&install_packs_dir);
    }
    if install_dicts_dir.is_dir() {
        let _ = fs::remove_dir(&install_dicts_dir);
    }

    let data_dir = opts.install_dir.join(DATA_DIR_NAME);
    let data_preserved = if opts.purge_data {
        emit(&mut cb, 80, "正在删除用户数据目录（data\\）...");
        if data_dir.exists() {
            fs::remove_dir_all(&data_dir)?;
        }
        false
    } else {
        emit(&mut cb, 80, "正在保留剪贴板历史与同步配置（data\\）...");
        true
    };

    let mut self_delete_scheduled = false;
    if uninstall_exe_path.exists() {
        if running_from_self {
            emit(&mut cb, 90, "正在安排卸载程序自清理...");
            schedule_self_delete(&uninstall_exe_path, &opts.install_dir);
            self_delete_scheduled = true;
        } else {
            emit(&mut cb, 90, "正在移除 Uninstall.exe...");
            match remove_file_safely(&uninstall_exe_path)? {
                RemoveFileResult::Removed => removed_files.push(uninstall_exe_path),
                RemoveFileResult::Rotated(rot) => rotated_files.push(rot),
            }
        }
    }

    // Attempt to remove empty install directory (non-recursive so preserved `data\` is untouched).
    if !running_from_self && opts.install_dir.exists() {
        let _ = fs::remove_dir(&opts.install_dir);
    }

    emit(&mut cb, 100, "TactInput 已卸载完成。");

    Ok(UninstallReport {
        install_dir: opts.install_dir.clone(),
        removed_files,
        rotated_files,
        data_preserved,
        tsf_status,
        self_delete_scheduled,
    })
}

/// Signal the Win32 named event (`Local\TactInputDaemonShutdown` by default) to ask `tactinput-daemon.exe`
/// to exit gracefully. Returns `Ok(true)` if the event existed and was signaled, `Ok(false)` if not found.
pub fn signal_shutdown_event(event_name: &str) -> Result<bool, EngineError> {
    let wide = to_wide_null(event_name);
    // SAFETY: Opening a named Win32 event with null-terminated UTF-16 name and closing the handle immediately.
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) {
            Ok(handle) => {
                let res = SetEvent(handle);
                let _ = CloseHandle(handle);
                res.map_err(|e| EngineError::Win32 {
                    context: format!("SetEvent({event_name})"),
                    message: e.to_string(),
                })?;
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }
}

/// Stop running `tactinput-daemon.exe` and `TactInput.exe` processes located inside `install_dir`.
///
/// Signals `shutdown_event_name`, posts `WM_CLOSE` to `TactInput.exe` windows belonging to
/// `<install_dir>`, and waits up to 5 seconds for clean exit before falling back to termination
/// of any stubborn process strictly inside `<install_dir>`.
pub fn stop_installed_processes(install_dir: &Path, shutdown_event_name: &str) -> usize {
    let _ = signal_shutdown_event(shutdown_event_name);
    let _ = signal_shutdown_event(IME_ENGINE_SHUTDOWN_EVENT);

    let targets = find_processes_in_dir(
        install_dir,
        &[DAEMON_EXE_NAME, IME_ENGINE_EXE_NAME, APP_EXE_NAME],
    );
    if targets.is_empty() {
        return 0;
    }

    let app_pids: HashSet<u32> = targets
        .iter()
        .filter(|(_, name)| name.eq_ignore_ascii_case(APP_EXE_NAME))
        .map(|(pid, _)| *pid)
        .collect();
    if !app_pids.is_empty() {
        close_windows_for_pids(&app_pids);
    }

    let deadline = Instant::now() + PROCESS_STOP_TIMEOUT;
    let mut remaining: Vec<u32> = targets.iter().map(|(pid, _)| *pid).collect();

    while !remaining.is_empty() && Instant::now() < deadline {
        remaining.retain(|&pid| is_process_alive(pid));
        if !remaining.is_empty() {
            thread::sleep(Duration::from_millis(50));
        }
    }

    // Fallback: terminate any process strictly inside `install_dir` that did not exit within 5s.
    for pid in remaining {
        // SAFETY: Only terminating processes previously verified to have image path inside `install_dir`.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _ = TerminateProcess(h, 0);
                let _ = WaitForSingleObject(h, 1_000);
                let _ = CloseHandle(h);
            }
        }
    }

    targets.len()
}

/// Create a Windows `.lnk` Shell shortcut via Win32 COM `IShellLinkW` + `IPersistFile`.
pub fn create_shortcut(
    lnk_path: &Path,
    target_path: &Path,
    args: Option<&str>,
    working_dir: Option<&Path>,
    description: &str,
    icon_path: Option<&Path>,
) -> Result<(), EngineError> {
    if let Some(parent) = lnk_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let _com = ComApartmentGuard::init()?;

    let target_w = to_wide_null(&target_path.to_string_lossy());
    let desc_w = to_wide_null(description);
    let lnk_w = to_wide_null(&lnk_path.to_string_lossy());
    let args_w = args.map(to_wide_null);
    let work_w = working_dir.map(|p| to_wide_null(&p.to_string_lossy()));
    let icon_w = icon_path.map(|p| to_wide_null(&p.to_string_lossy()));

    // SAFETY: Standard Win32 COM `IShellLinkW` and `IPersistFile::Save` calls with valid null-terminated UTF-16 buffers.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                EngineError::Win32 {
                    context: "CoCreateInstance(ShellLink)".into(),
                    message: e.to_string(),
                }
            })?;

        link.SetPath(PCWSTR(target_w.as_ptr()))
            .map_err(|e| EngineError::Win32 {
                context: "IShellLinkW::SetPath".into(),
                message: e.to_string(),
            })?;

        if let Some(ref a) = args_w {
            link.SetArguments(PCWSTR(a.as_ptr()))
                .map_err(|e| EngineError::Win32 {
                    context: "IShellLinkW::SetArguments".into(),
                    message: e.to_string(),
                })?;
        }

        if let Some(ref w) = work_w {
            link.SetWorkingDirectory(PCWSTR(w.as_ptr()))
                .map_err(|e| EngineError::Win32 {
                    context: "IShellLinkW::SetWorkingDirectory".into(),
                    message: e.to_string(),
                })?;
        }

        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .map_err(|e| EngineError::Win32 {
                context: "IShellLinkW::SetDescription".into(),
                message: e.to_string(),
            })?;

        if let Some(ref ic) = icon_w {
            link.SetIconLocation(PCWSTR(ic.as_ptr()), 0)
                .map_err(|e| EngineError::Win32 {
                    context: "IShellLinkW::SetIconLocation".into(),
                    message: e.to_string(),
                })?;
        }

        let persist: IPersistFile = link.cast().map_err(|e| EngineError::Win32 {
            context: "IShellLinkW::cast(IPersistFile)".into(),
            message: e.to_string(),
        })?;

        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .map_err(|e| EngineError::Win32 {
                context: "IPersistFile::Save".into(),
                message: e.to_string(),
            })?;
    }

    Ok(())
}

/// Read the target executable path of an existing `.lnk` file via Win32 COM `IShellLinkW`.
pub fn read_shortcut_target(lnk_path: &Path) -> Result<PathBuf, EngineError> {
    let _com = ComApartmentGuard::init()?;
    let lnk_w = to_wide_null(&lnk_path.to_string_lossy());
    let mut target_buf = vec![0u16; (MAX_PATH as usize) * 4];

    // SAFETY: Loading an existing `.lnk` file into `IShellLinkW` and reading its target path into `target_buf`.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                EngineError::Win32 {
                    context: "CoCreateInstance(ShellLink)".into(),
                    message: e.to_string(),
                }
            })?;
        let persist: IPersistFile = link.cast().map_err(|e| EngineError::Win32 {
            context: "IShellLinkW::cast(IPersistFile)".into(),
            message: e.to_string(),
        })?;
        persist
            .Load(PCWSTR(lnk_w.as_ptr()), STGM_READ)
            .map_err(|e| EngineError::Win32 {
                context: "IPersistFile::Load".into(),
                message: e.to_string(),
            })?;
        link.GetPath(&mut target_buf, std::ptr::null_mut(), 0)
            .map_err(|e| EngineError::Win32 {
                context: "IShellLinkW::GetPath".into(),
                message: e.to_string(),
            })?;
    }

    let len = target_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(target_buf.len());
    Ok(PathBuf::from(String::from_utf16_lossy(&target_buf[..len])))
}

/// Grant `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) read+execute ACL on `install_dir` so UWP /
/// AppContainer processes (Modern Notepad, Windows Search, Edge, Settings) can load
/// `tactinput_tsf.dll` from a per-user directory like `%LOCALAPPDATA%\TactInput`.
///
/// Best-effort, runs hidden without UAC elevation.
pub fn grant_app_container_rx_acl(install_dir: &Path) -> bool {
    if !install_dir.exists() {
        return false;
    }
    let dir_str = strip_verbatim_prefix(install_dir);
    Command::new("icacls")
        .args([
            dir_str.as_str(),
            "/grant",
            "*S-1-15-2-1:(OI)(CI)RX",
            "/T",
            "/Q",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Enable or uninstall TactInput's TSF Text Input Processor (`0804:{CLSID}{ProfileGUID}`) for the
/// current non-elevated Windows user session via `input.dll!InstallLayoutOrTip`.
pub fn install_or_uninstall_layout_tip(uninstall: bool) -> bool {
    let tip_w = to_wide_null(TSF_TIP_STRING);
    let flags = if uninstall { ILOT_UNINSTALL } else { 0 };
    // SAFETY: Dynamically loading system `input.dll`, resolving `InstallLayoutOrTip`
    // (`BOOL WINAPI InstallLayoutOrTip(LPCWSTR psz, DWORD dwFlags)`), invoking with a
    // null-terminated UTF-16 TIP string, and immediately freeing the library.
    unsafe {
        let Ok(hmod) = LoadLibraryW(w!("input.dll")) else {
            return false;
        };
        let result = if let Some(addr) = GetProcAddress(hmod, s!("InstallLayoutOrTip")) {
            let func: unsafe extern "system" fn(PCWSTR, u32) -> BOOL = std::mem::transmute(addr);
            func(PCWSTR(tip_w.as_ptr()), flags).as_bool()
        } else {
            false
        };
        let _ = FreeLibrary(hmod);
        result
    }
}

/// Launch elevated `regsvr32.exe` (`runas`) via `ShellExecuteExW`, wait until it exits, and map
/// `ERROR_CANCELLED` to [`TsfRegistrationOutcome::UserCancelled`].
pub fn run_elevated_regsvr32_and_wait(dll_path: &Path, unregister: bool) -> TsfRegistrationOutcome {
    if !dll_path.is_file() {
        return TsfRegistrationOutcome::MissingDll;
    }
    let clean_path = strip_verbatim_prefix(dll_path);
    let params = if unregister {
        format!("/s /u \"{clean_path}\"")
    } else {
        format!("/s \"{clean_path}\"")
    };
    let verb_w = to_wide_null("runas");
    let file_w = to_wide_null("regsvr32.exe");
    let params_w = to_wide_null(&params);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: Standard Win32 `ShellExecuteExW` with `SEE_MASK_NOCLOSEPROCESS` + synchronous wait
    // and immediate `CloseHandle` on the returned process handle.
    unsafe {
        if let Err(err) = ShellExecuteExW(&mut sei) {
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return TsfRegistrationOutcome::UserCancelled;
            }
            return TsfRegistrationOutcome::Failed(err.code().0);
        }
        if sei.hProcess.is_invalid() {
            return TsfRegistrationOutcome::Failed(-3);
        }
        let _ = WaitForSingleObject(sei.hProcess, INFINITE);
        let mut exit_code = 1u32;
        let got_exit = GetExitCodeProcess(sei.hProcess, &mut exit_code).is_ok();
        let _ = CloseHandle(sei.hProcess);
        if got_exit && exit_code == 0 {
            TsfRegistrationOutcome::Succeeded
        } else {
            TsfRegistrationOutcome::Failed(exit_code as i32)
        }
    }
}

/// Register `tactinput_tsf.dll` with full Windows 10/11 TSF visibility:
/// 1. Grants `ALL APPLICATION PACKAGES` (`*S-1-15-2-1:(OI)(CI)RX`) ACL on `install_dir`.
/// 2. Attempts in-process `DllRegisterServer`.
/// 3. If `NeedsElevation` and `allow_uac == true`, invokes elevated `regsvr32 /s` and waits.
/// 4. On success, cleans any stale `HKCU` CLSID residue and activates the TIP in the current
///    non-elevated user session via `input.dll!InstallLayoutOrTip`.
pub fn register_tsf_dll_with_options(
    dll_path: &Path,
    install_dir: &Path,
    allow_uac: bool,
) -> TsfRegistrationOutcome {
    if !dll_path.is_file() {
        return TsfRegistrationOutcome::MissingDll;
    }

    let _ = grant_app_container_rx_acl(install_dir);

    let mut outcome = invoke_dll_com_entrypoint(dll_path, true);
    if matches!(outcome, TsfRegistrationOutcome::NeedsElevation(_)) && allow_uac {
        outcome = run_elevated_regsvr32_and_wait(dll_path, false);
    }

    if outcome == TsfRegistrationOutcome::Succeeded {
        cleanup_stale_hkcu_tsf_clsid();
        let _ = install_or_uninstall_layout_tip(false);
        notify_shell_profile_change();
    }

    outcome
}

fn notify_shell_profile_change() {
    // SAFETY: Standard Win32 shell & locale broadcast notifying Explorer / InputIndicator.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        let intl_w = to_wide_null("Intl");
        let _ = SendNotifyMessageW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(intl_w.as_ptr() as isize),
        );
    }
}

fn refresh_ctfmon_and_shell_icons() {
    notify_shell_profile_change();
    let _ = Command::new("taskkill")
        .args(["/IM", "ctfmon.exe", "/F"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let ctfmon = sys_root.join("System32").join("ctfmon.exe");
    if ctfmon.is_file() {
        let _ = Command::new(ctfmon)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Register `tactinput_tsf.dll` without triggering a UAC prompt (`allow_uac = false`).
pub fn register_tsf_dll(dll_path: &Path) -> TsfRegistrationOutcome {
    let install_dir = dll_path.parent().unwrap_or_else(|| Path::new("."));
    register_tsf_dll_with_options(dll_path, install_dir, false)
}

/// Unregister `tactinput_tsf.dll`:
/// 1. Removes TactInput from the current user session via `input.dll!InstallLayoutOrTip(ILOT_UNINSTALL)`.
/// 2. Attempts in-process `DllUnregisterServer`.
/// 3. If `NeedsElevation` and `allow_uac == true`, runs elevated `regsvr32 /s /u` and waits.
pub fn unregister_tsf_dll_with_options(dll_path: &Path, allow_uac: bool) -> TsfRegistrationOutcome {
    let _ = install_or_uninstall_layout_tip(true);

    if !dll_path.is_file() {
        return TsfRegistrationOutcome::MissingDll;
    }

    let mut outcome = invoke_dll_com_entrypoint(dll_path, false);
    if matches!(outcome, TsfRegistrationOutcome::NeedsElevation(_)) && allow_uac {
        outcome = run_elevated_regsvr32_and_wait(dll_path, true);
    }

    if outcome == TsfRegistrationOutcome::Succeeded {
        cleanup_stale_hkcu_tsf_clsid();
    }

    outcome
}

/// Unregister `tactinput_tsf.dll` without triggering a UAC prompt (`allow_uac = false`).
pub fn unregister_tsf_dll(dll_path: &Path) -> TsfRegistrationOutcome {
    unregister_tsf_dll_with_options(dll_path, false)
}

fn cleanup_stale_hkcu_tsf_clsid() {
    let subkey = format!("Software\\Classes\\CLSID\\{TSF_CLSID_BRACED}");
    let wide = to_wide_null(&subkey);
    // SAFETY: Removing any stale per-user COM CLSID key belonging solely to TactInput.
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()));
    }
}

/// Clean up any leftover `*.old.*` files in `install_dir`, `install_dir\dicts`, and
/// `install_dir\dicts\packs` from previous upgrades.
pub fn cleanup_stale_old_files(install_dir: &Path) -> Vec<PathBuf> {
    let mut cleaned = Vec::new();
    for dir in [
        install_dir.to_path_buf(),
        install_dir.join("dicts"),
        install_dir.join("dicts").join("packs"),
    ] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".old.") {
                let path = entry.path();
                if path.is_file() && fs::remove_file(&path).is_ok() {
                    cleaned.push(path);
                }
            }
        }
    }
    cleaned
}

/// Replace `target_path` with `new_bytes`, safely rotating aside any locked existing file
/// (such as a loaded `tactinput_tsf.dll`) and scheduling it for reboot deletion via `MoveFileExW`.
pub fn replace_file_safely(
    target_path: &Path,
    new_bytes: &[u8],
) -> Result<Option<RotatedFile>, EngineError> {
    if target_path.is_file() && fs::read(target_path).is_ok_and(|existing| existing == new_bytes) {
        return Ok(None);
    }
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = target_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = target_path.with_file_name(format!(
        "{file_name}.new.{}.{}",
        std::process::id(),
        unix_timestamp_millis()
    ));

    {
        let mut tmp = File::create(&tmp_path)?;
        tmp.write_all(new_bytes)?;
        tmp.sync_all()?;
    }

    if !target_path.exists() {
        fs::rename(&tmp_path, target_path)?;
        return Ok(None);
    }

    // Detect if the target file is locked (e.g. mapped Windows DLL or open handle without FILE_SHARE_WRITE).
    if !is_file_locked(target_path) {
        let src_w = to_wide_null(&tmp_path.to_string_lossy());
        let dst_w = to_wide_null(&target_path.to_string_lossy());
        // SAFETY: Atomic replacement of unlocked file in the same directory.
        let replaced = unsafe {
            MoveFileExW(
                PCWSTR(src_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            )
        };
        if replaced.is_ok() {
            return Ok(None);
        }
    }

    // Locked-file path: rename existing file to `<name>.old.<timestamp>`, schedule reboot deletion,
    // and move the new verified file into the now-free canonical path.
    let rotated_to = unique_old_path(target_path);
    fs::rename(target_path, &rotated_to)?;
    let reboot_cleanup_scheduled = schedule_delete_on_reboot(&rotated_to);

    if let Err(err) = fs::rename(&tmp_path, target_path) {
        // Best-effort rollback if moving new file fails.
        let _ = fs::remove_file(&tmp_path);
        let _ = fs::rename(&rotated_to, target_path);
        return Err(EngineError::Io(err));
    }

    Ok(Some(RotatedFile {
        original: target_path.to_path_buf(),
        rotated_to,
        reboot_cleanup_scheduled,
    }))
}

enum RemoveFileResult {
    Removed,
    Rotated(RotatedFile),
}

fn remove_file_safely(path: &Path) -> Result<RemoveFileResult, EngineError> {
    if !is_file_locked(path) && fs::remove_file(path).is_ok() {
        return Ok(RemoveFileResult::Removed);
    }

    // Fallback: rotate locked file aside and schedule reboot deletion.
    let rotated_to = unique_old_path(path);
    fs::rename(path, &rotated_to)?;
    let reboot_cleanup_scheduled = schedule_delete_on_reboot(&rotated_to);
    Ok(RemoveFileResult::Rotated(RotatedFile {
        original: path.to_path_buf(),
        rotated_to,
        reboot_cleanup_scheduled,
    }))
}

fn is_file_locked(path: &Path) -> bool {
    let wide = to_wide_null(&path.to_string_lossy());
    // SAFETY: Probing exclusive write access on an existing file and closing the handle immediately.
    unsafe {
        match CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            Ok(h) => {
                let _ = CloseHandle(h);
                false
            }
            Err(e) => {
                let code = e.code();
                code == HRESULT::from_win32(ERROR_SHARING_VIOLATION.0)
                    || code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
                    || code == HRESULT::from_win32(ERROR_LOCK_VIOLATION.0)
            }
        }
    }
}

fn unique_old_path(path: &Path) -> PathBuf {
    let base_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let ts = unix_timestamp_millis();
    let mut candidate = path.with_file_name(format!("{base_name}.old.{ts}"));
    let mut counter = 1u32;
    while candidate.exists() {
        candidate = path.with_file_name(format!("{base_name}.old.{ts}.{counter}"));
        counter += 1;
    }
    candidate
}

fn schedule_delete_on_reboot(path: &Path) -> bool {
    let wide = to_wide_null(&path.to_string_lossy());
    // SAFETY: Calling `MoveFileExW` with null destination and `MOVEFILE_DELAY_UNTIL_REBOOT`.
    // Returns `ERROR_ACCESS_DENIED` when non-elevated; callers treat this as best-effort.
    unsafe {
        MoveFileExW(
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
        .is_ok()
    }
}

fn write_stripped_uninstaller(
    installer_exe: &Path,
    uninstall_exe: &Path,
) -> Result<u64, EngineError> {
    let tmp = uninstall_exe.with_file_name(format!("Uninstall.exe.strip.{}", std::process::id()));
    let size = extract_stub_only(installer_exe, &tmp)?;
    let bytes = fs::read(&tmp)?;
    let _ = fs::remove_file(&tmp);
    let _ = replace_file_safely(uninstall_exe, &bytes)?;
    Ok(size)
}

fn write_installed_version(
    install_dir: &Path,
    version: &str,
    files: &[String],
) -> Result<(), EngineError> {
    let info = InstalledVersionInfo {
        version: version.to_string(),
        install_dir: install_dir.to_string_lossy().into_owned(),
        installed_at_unix: unix_timestamp_secs(),
        files: files.to_vec(),
    };
    let json = serde_json::to_string_pretty(&info)?;
    let dest = install_dir.join(INSTALLED_VERSION_FILE);
    let _ = replace_file_safely(&dest, format!("{json}\n").as_bytes())?;
    Ok(())
}

fn register_arp_entry(
    install_dir: &Path,
    version: &str,
    total_bytes: u64,
) -> Result<(), EngineError> {
    let dir_str = install_dir.to_string_lossy().into_owned();
    let uninstall_exe = install_dir
        .join(UNINSTALL_EXE_NAME)
        .to_string_lossy()
        .into_owned();
    let app_exe = install_dir
        .join(APP_EXE_NAME)
        .to_string_lossy()
        .into_owned();

    let uninstall_cmd = format!("\"{uninstall_exe}\" --uninstall --dir \"{dir_str}\"");
    let quiet_uninstall_cmd =
        format!("\"{uninstall_exe}\" --uninstall --dir \"{dir_str}\" --silent");
    let display_icon = format!("{app_exe},0");
    let estimated_kb = ((total_bytes / 1024).max(1)).min(u32::MAX as u64) as u32;

    write_reg_sz(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "DisplayName",
        "TactInput",
    )?;
    write_reg_sz(HKEY_CURRENT_USER, ARP_REG_SUBKEY, "DisplayVersion", version)?;
    write_reg_sz(HKEY_CURRENT_USER, ARP_REG_SUBKEY, "Publisher", "TactInput")?;
    write_reg_sz(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "InstallLocation",
        &dir_str,
    )?;
    write_reg_sz(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "UninstallString",
        &uninstall_cmd,
    )?;
    write_reg_sz(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "QuietUninstallString",
        &quiet_uninstall_cmd,
    )?;
    write_reg_sz(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "DisplayIcon",
        &display_icon,
    )?;
    write_reg_dword(
        HKEY_CURRENT_USER,
        ARP_REG_SUBKEY,
        "EstimatedSize",
        estimated_kb,
    )?;
    write_reg_dword(HKEY_CURRENT_USER, ARP_REG_SUBKEY, "NoModify", 1)?;
    write_reg_dword(HKEY_CURRENT_USER, ARP_REG_SUBKEY, "NoRepair", 1)?;
    Ok(())
}

fn unregister_arp_entry() -> Result<(), EngineError> {
    let wide = to_wide_null(ARP_REG_SUBKEY);
    // SAFETY: Deleting TactInput's own per-user ARP registry key tree.
    let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    if err.is_ok() || err == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(EngineError::Win32 {
            context: "RegDeleteTreeW(ARP)".into(),
            message: format!("{err:?}"),
        })
    }
}

fn set_autostart_entry(install_dir: &Path) -> Result<(), EngineError> {
    let daemon_path = install_dir
        .join(DAEMON_EXE_NAME)
        .to_string_lossy()
        .into_owned();
    let cmd = format!("\"{daemon_path}\"");
    write_reg_sz(HKEY_CURRENT_USER, RUN_REG_SUBKEY, RUN_VALUE_NAME, &cmd)?;

    let engine_exe = install_dir.join(IME_ENGINE_EXE_NAME);
    if engine_exe.is_file() {
        let engine_cmd = format!("\"{}\"", engine_exe.to_string_lossy());
        write_reg_sz(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            RUN_IME_ENGINE_VALUE_NAME,
            &engine_cmd,
        )?;
    }
    Ok(())
}

fn remove_autostart_entry_for_dir(install_dir: &Path) -> Result<(), EngineError> {
    let delete_val_if_owned = |value_name: &str| {
        let Some(existing) = query_reg_sz(HKEY_CURRENT_USER, RUN_REG_SUBKEY, value_name) else {
            return;
        };
        if !autostart_command_belongs_to_dir(&existing, install_dir) {
            return;
        }
        let subkey_w = to_wide_null(RUN_REG_SUBKEY);
        let val_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        // SAFETY: Opening HKCU Run key to delete owned startup value and closing key handle immediately.
        unsafe {
            let open_err = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_WRITE,
                &mut hkey,
            );
            if open_err.is_ok() {
                let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
                let _ = RegCloseKey(hkey);
            }
        }
    };

    delete_val_if_owned(RUN_VALUE_NAME);
    delete_val_if_owned(RUN_IME_ENGINE_VALUE_NAME);
    Ok(())
}

fn remove_installed_shortcuts(install_dir: &Path) {
    if let Ok(desk) = desktop_dir() {
        let lnk = desk.join("TactInput.lnk");
        if shortcut_points_inside(&lnk, install_dir) {
            let _ = fs::remove_file(&lnk);
        }
    }

    if let Ok(programs) = start_menu_programs_dir() {
        let folder = programs.join("TactInput");
        if folder.is_dir() {
            for name in ["TactInput.lnk", "Uninstall TactInput.lnk"] {
                let lnk = folder.join(name);
                if shortcut_points_inside(&lnk, install_dir) {
                    let _ = fs::remove_file(&lnk);
                }
            }
            let _ = fs::remove_dir(&folder);
        }
    }
}

fn shortcut_points_inside(lnk_path: &Path, install_dir: &Path) -> bool {
    if !lnk_path.exists() {
        return false;
    }
    match read_shortcut_target(lnk_path) {
        Ok(target) => is_inside_dir(&target, install_dir),
        Err(_) => false,
    }
}

fn invoke_dll_com_entrypoint(dll_path: &Path, register: bool) -> TsfRegistrationOutcome {
    if !dll_path.is_file() {
        return TsfRegistrationOutcome::MissingDll;
    }
    let _com = ComApartmentGuard::init();
    let wide = to_wide_null(&dll_path.to_string_lossy());
    let proc_name = if register {
        s!("DllRegisterServer")
    } else {
        s!("DllUnregisterServer")
    };

    // SAFETY: Loading our verified `tactinput_tsf.dll`, invoking standard COM `DllRegisterServer`/
    // `DllUnregisterServer` (`extern "system" fn() -> HRESULT`), and immediately freeing the library.
    unsafe {
        let Ok(hmod) = LoadLibraryW(PCWSTR(wide.as_ptr())) else {
            return TsfRegistrationOutcome::Failed(-1);
        };
        let proc = GetProcAddress(hmod, proc_name);
        let outcome = if let Some(addr) = proc {
            let func: unsafe extern "system" fn() -> HRESULT = std::mem::transmute(addr);
            let hr = func();
            if hr == S_OK || hr == S_FALSE {
                TsfRegistrationOutcome::Succeeded
            } else if hr == E_ACCESSDENIED || hr == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
                TsfRegistrationOutcome::NeedsElevation(hr.0)
            } else {
                TsfRegistrationOutcome::Failed(hr.0)
            }
        } else {
            TsfRegistrationOutcome::Failed(-2)
        };
        let _ = FreeLibrary(hmod);
        outcome
    }
}

fn launch_installed_apps(install_dir: &Path) -> Vec<String> {
    let mut launched = Vec::new();
    let daemon = install_dir.join(DAEMON_EXE_NAME);
    if daemon.is_file()
        && Command::new(&daemon)
            .current_dir(install_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .is_ok()
    {
        launched.push(DAEMON_EXE_NAME.to_string());
    }

    let ime_engine = install_dir.join(IME_ENGINE_EXE_NAME);
    if ime_engine.is_file()
        && Command::new(&ime_engine)
            .current_dir(install_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .is_ok()
    {
        launched.push(IME_ENGINE_EXE_NAME.to_string());
    }

    let app = install_dir.join(APP_EXE_NAME);
    if app.is_file()
        && Command::new(&app)
            .current_dir(install_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    {
        launched.push(APP_EXE_NAME.to_string());
    }
    launched
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\")
        .unwrap_or(&raw)
        .replace(['"', '\r', '\n'], "")
}

fn schedule_self_delete(self_exe: &Path, install_dir: &Path) {
    let _ = schedule_delete_on_reboot(self_exe);

    let temp_dir = std::env::temp_dir();
    let exe_escaped = strip_verbatim_prefix(self_exe);
    let dir_escaped = strip_verbatim_prefix(install_dir);
    // `rmdir` without `/s` only removes `install_dir` if completely empty (never deletes preserved `data\`).
    // Use `raw_arg` with `/S /C "..."` so cmd.exe strips only the outer quotes (Rust `args` would emit `\"`,
    // which cmd.exe does not unescape), and detach stdio so pipe-capturing callers do not block on `ping`.
    let cmd_script = format!(
        "ping 127.0.0.1 -n 2 >nul & del /f /q \"{exe_escaped}\" 2>nul & rmdir \"{dir_escaped}\" 2>nul & ping 127.0.0.1 -n 2 >nul & del /f /q \"{exe_escaped}\" 2>nul & rmdir \"{dir_escaped}\" 2>nul"
    );
    let _ = Command::new("cmd.exe")
        .raw_arg("/S /C")
        .raw_arg(format!("\"{cmd_script}\""))
        .current_dir(temp_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
}

fn find_processes_in_dir(install_dir: &Path, names: &[&str]) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let my_pid = std::process::id();

    // SAFETY: Standard ToolHelp32 process enumeration with properly sized `PROCESSENTRY32W`.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                if pid != 0 && pid != my_pid {
                    let exe_len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe_name = String::from_utf16_lossy(&entry.szExeFile[..exe_len]);
                    if names.iter().any(|n| exe_name.eq_ignore_ascii_case(n)) {
                        if let Some(full_path) = query_process_image_path(pid) {
                            if is_inside_dir(&full_path, install_dir) {
                                found.push((pid, exe_name));
                            }
                        }
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    found
}

fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: Opening process with limited query rights and reading its full Win32 image path.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; (MAX_PATH as usize) * 4];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if ok && len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(
                &buf[..len as usize],
            )))
        } else {
            None
        }
    }
}

fn is_process_alive(pid: u32) -> bool {
    // SAFETY: Checking non-blocking `WaitForSingleObject(..., 0)` on process handle.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let wait = WaitForSingleObject(h, 0);
        let _ = CloseHandle(h);
        wait != WAIT_OBJECT_0
    }
}

fn close_windows_for_pids(pids: &HashSet<u32>) {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let pids_ptr = lparam.0 as *const HashSet<u32>;
        if pids_ptr.is_null() {
            return BOOL(0);
        }
        let mut proc_id = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut proc_id));
        if (*pids_ptr).contains(&proc_id) {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        BOOL(1)
    }

    // SAFETY: `pids` lives for the entire synchronous duration of `EnumWindows`.
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(pids as *const HashSet<u32> as isize),
        );
    }
}

fn known_folder_path(folder_id: &windows::core::GUID) -> Result<PathBuf, EngineError> {
    // SAFETY: `SHGetKnownFolderPath` allocates a UTF-16 buffer freed immediately via `CoTaskMemFree`.
    unsafe {
        let pwstr = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).map_err(|e| {
            EngineError::Win32 {
                context: "SHGetKnownFolderPath".into(),
                message: e.to_string(),
            }
        })?;
        let s = pwstr.to_string().map_err(|e| EngineError::Win32 {
            context: "PWSTR::to_string".into(),
            message: e.to_string(),
        })?;
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        Ok(PathBuf::from(s))
    }
}

fn write_reg_sz(root: HKEY, subkey: &str, value_name: &str, data: &str) -> Result<(), EngineError> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Creating/opening a per-user registry key and writing a null-terminated `REG_SZ` value.
    unsafe {
        let err = RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err.is_err() {
            return Err(EngineError::Win32 {
                context: format!("RegCreateKeyExW({subkey})"),
                message: format!("{err:?}"),
            });
        }
        let name_w = to_wide_null(value_name);
        let data_w = to_wide_null(data);
        let data_bytes = std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2);
        let set_err = RegSetValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            Some(0),
            REG_SZ,
            Some(data_bytes),
        );
        let _ = RegCloseKey(hkey);
        if set_err.is_err() {
            return Err(EngineError::Win32 {
                context: format!("RegSetValueExW({subkey}\\{value_name})"),
                message: format!("{set_err:?}"),
            });
        }
    }
    Ok(())
}

fn write_reg_dword(
    root: HKEY,
    subkey: &str,
    value_name: &str,
    value: u32,
) -> Result<(), EngineError> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Creating/opening a per-user registry key and writing a 4-byte `REG_DWORD` value.
    unsafe {
        let err = RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err.is_err() {
            return Err(EngineError::Win32 {
                context: format!("RegCreateKeyExW({subkey})"),
                message: format!("{err:?}"),
            });
        }
        let name_w = to_wide_null(value_name);
        let bytes = value.to_le_bytes();
        let set_err = RegSetValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        );
        let _ = RegCloseKey(hkey);
        if set_err.is_err() {
            return Err(EngineError::Win32 {
                context: format!("RegSetValueExW({subkey}\\{value_name})"),
                message: format!("{set_err:?}"),
            });
        }
    }
    Ok(())
}

fn query_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let name_w = to_wide_null(value_name);
    let mut hkey = HKEY::default();
    // SAFETY: Reading a `REG_SZ` registry string value into an appropriately sized buffer.
    unsafe {
        if RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut reg_type = REG_VALUE_TYPE(0);
        let mut byte_len = 0u32;
        let query1 = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        );
        if query1.is_err() || reg_type != REG_SZ || byte_len == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; byte_len as usize];
        let query2 = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        );
        let _ = RegCloseKey(hkey);
        if query2.is_err() {
            return None;
        }
        let u16s: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        let trimmed_len = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..trimmed_len]))
    }
}

struct ComApartmentGuard {
    should_uninit: bool,
}

impl ComApartmentGuard {
    fn init() -> Result<Self, EngineError> {
        // SAFETY: Standard STA COM initialization on the calling thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(EngineError::Win32 {
                context: "CoInitializeEx".into(),
                message: format!("HRESULT 0x{:08X}", hr.0 as u32),
            })
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Balanced with `CoInitializeEx` on this same thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn validate_install_dir(dir: &Path) -> Result<(), EngineError> {
    if dir.as_os_str().is_empty() {
        return Err(EngineError::InvalidInstallDir(dir.to_path_buf()));
    }
    Ok(())
}

fn rel_name_to_dest(install_dir: &Path, rel_name: &str) -> PathBuf {
    let mut dest = install_dir.to_path_buf();
    for seg in rel_name.split('/') {
        if !seg.is_empty() {
            dest.push(seg);
        }
    }
    dest
}

fn normalize_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy().replace('/', "\\");
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.trim_end_matches('\\').to_ascii_lowercase()
}

fn is_inside_dir(path: &Path, dir: &Path) -> bool {
    let p = normalize_path_key(path);
    let d = normalize_path_key(dir);
    p == d || p.starts_with(&format!("{d}\\"))
}

fn autostart_command_belongs_to_dir(cmd: &str, install_dir: &Path) -> bool {
    let trimmed = cmd.trim();
    let exe_str = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        trimmed
    };
    if exe_str.is_empty() {
        return false;
    }
    let dir_norm = normalize_path_key(install_dir);
    let exe_norm = normalize_path_key(Path::new(exe_str));
    exe_norm.starts_with(&format!("{dir_norm}\\"))
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    normalize_path_key(a) == normalize_path_key(b)
}

fn emit(cb: &mut Option<ProgressCallback<'_>>, pct: u32, msg: &str) {
    if let Some(f) = cb.as_deref_mut() {
        f(pct.min(100), msg);
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Convert a Rust UTF-8 string into a null-terminated UTF-16 buffer for Win32 `*W` APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_containment_enforces_backslash_boundary() {
        let base = Path::new(r"C:\Users\Alice\AppData\Local\TactInput");
        assert!(is_inside_dir(
            Path::new(r"C:\Users\Alice\AppData\Local\TactInput\tactinput-daemon.exe"),
            base
        ));
        assert!(!is_inside_dir(
            Path::new(r"C:\Users\Alice\AppData\Local\TactInput-dev\tactinput-daemon.exe"),
            base
        ));

        assert!(autostart_command_belongs_to_dir(
            r#""C:\Users\Alice\AppData\Local\TactInput\tactinput-daemon.exe""#,
            base
        ));
        assert!(autostart_command_belongs_to_dir(
            r#""C:\Users\Alice\AppData\Local\TactInput\tactinput-daemon.exe" --headless"#,
            base
        ));
        assert!(!autostart_command_belongs_to_dir(
            r#""C:\Users\Alice\AppData\Local\TactInput-dev\tactinput-daemon.exe""#,
            base
        ));
    }

    #[test]
    fn cleanup_and_rel_path_handle_bundled_dicts_packs_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let install_dir = tmp.path();
        let manifest_dest = rel_name_to_dest(install_dir, "dicts/packs/builtin_manifest.json");
        let pack_dest = rel_name_to_dest(install_dir, "dicts/packs/builtin-games.tactdict");
        assert_eq!(
            manifest_dest,
            install_dir
                .join("dicts")
                .join("packs")
                .join("builtin_manifest.json")
        );
        assert_eq!(
            pack_dest,
            install_dir
                .join("dicts")
                .join("packs")
                .join("builtin-games.tactdict")
        );

        let stale = install_dir
            .join("dicts")
            .join("packs")
            .join("builtin-games.tactdict.old.1234");
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(&stale, b"old").unwrap();
        let cleaned = cleanup_stale_old_files(install_dir);
        assert!(cleaned.contains(&stale));
        assert!(!stale.exists());
    }
}
