//! TactInput Pure-Offline Windows TSF Input Method Editor (`tactinput_tsf.dll`).
//!
//! Strictly zero-network by construction:
//! - Depends ONLY on `tact-core` (offline) + offline Win32 COM/TSF/User32/Direct2D/Named Pipe APIs.
//! - Contains ZERO `WS2_32.dll`, `WINHTTP.dll`, or `WININET.dll` imports.
//! - Communicates with the local `windows-daemon` exclusively over Windows Named Pipes (`kernel32.dll`).

#![cfg(windows)]

pub mod com;
pub mod engine_client;
pub mod hot_reload;
pub mod langbar;
pub mod pipe_client;
pub mod session;
pub mod tsf;
pub mod ui;

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::core::{GUID, HRESULT};
use windows::Win32::Foundation::{BOOL, HINSTANCE, HMODULE, TRUE};
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

/// Standard Win32 DLL entrypoint. Stores `HINSTANCE` and disables thread notifications.
#[no_mangle]
#[allow(non_snake_case)]
pub extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if reason == DLL_PROCESS_ATTACH {
            com::set_dll_instance(module);
            // SAFETY: Valid `HMODULE` provided by the OS loader during `DLL_PROCESS_ATTACH`.
            unsafe {
                let _ = DisableThreadLibraryCalls(HMODULE(module.0));
            }
        }
    }));
    TRUE
}

/// Standard COM class factory export for `CLSID_TACTINPUT_TEXT_SERVICE`.
///
/// # Safety
/// Called by the Windows COM runtime with valid `rclsid`, `riid`, and `ppv` pointers.
#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    com::dll_get_class_object(rclsid, riid, ppv)
}

/// Standard COM unload query export (`S_OK` when active objects and locks drop to zero).
#[no_mangle]
#[allow(non_snake_case)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    com::dll_can_unload_now()
}

/// Standard COM self-registration export (`regsvr32 tactinput_tsf.dll`).
#[no_mangle]
#[allow(non_snake_case)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    com::dll_register_server()
}

/// Standard COM self-unregistration export (`regsvr32 /u tactinput_tsf.dll`).
#[no_mangle]
#[allow(non_snake_case)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    com::dll_unregister_server()
}
