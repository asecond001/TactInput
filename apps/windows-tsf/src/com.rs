//! Standard Windows COM server plumbing, GUIDs, `IClassFactory`, and TSF profile/category
//! registration for `tactinput_tsf.dll`.
//!
//! All COM entrypoints are strictly panic-safe (`catch_unwind`) and track live references via
//! [`DllRefGuard`] so [`dll_can_unload_now`] reports accurate unload safety.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::core::{implement, s, w, Error, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    FreeLibrary, BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, ERROR_ACCESS_DENIED,
    E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_POINTER, HINSTANCE, HMODULE, LPARAM, MAX_PATH, S_FALSE,
    S_OK, TRUE, WPARAM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IClassFactory, IClassFactory_Impl, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{HKL, VK_V};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER, GUID_TFCAT_TIPCAP_COMLESS,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_SECUREMODE, GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD, TF_MOD_CONTROL, TF_MOD_SHIFT,
    TF_PRESERVEDKEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendNotifyMessageW, HWND_BROADCAST, WM_SETTINGCHANGE,
};

use crate::tsf::TactTextService;

/// Unique COM CLSID for TactInput's pure-offline TSF Text Service (`{7A4C5419-6E10-4B8E-9C21-107A0C700001}`).
pub const CLSID_TACTINPUT_TEXT_SERVICE: GUID =
    GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700001);

/// Unique TSF Profile GUID for TactInput Simplified Chinese (`zh-CN`) (`{7A4C5419-6E10-4B8E-9C21-107A0C700002}`).
pub const GUID_TACTINPUT_PROFILE_ZH_CN: GUID =
    GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700002);

/// Unique Preserved Key GUID for TactInput's `Ctrl+Shift+V` E2EE Clipboard History popup (`{7A4C5419-6E10-4B8E-9C21-107A0C700003}`).
pub const GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD: GUID =
    GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700003);

/// Simplified Chinese (PRC) `LANGID` (`zh-CN`).
pub const LANGID_ZH_CN: u16 = 0x0804;

/// Human-readable display name for the registered TSF keyboard profile.
pub const TACTINPUT_PROFILE_DESC: &str = "TactInput 拼音输入法";

/// Canonical Windows `InstallLayoutOrTip` descriptor string (`<LANGID>:<CLSID><ProfileGUID>`).
pub const TACTINPUT_TIP_STRING: &str =
    "0804:{7A4C5419-6E10-4B8E-9C21-107A0C700001}{7A4C5419-6E10-4B8E-9C21-107A0C700002}";

/// Flag passed to `input.dll!InstallLayoutOrTip` to uninstall the TIP from the active user profile.
pub const ILOT_UNINSTALL: u32 = 0x0000_0001;

/// Preserved key definition for `Ctrl+Shift+V` clipboard popup activation.
pub const CLIPBOARD_PRESERVED_KEY: TF_PRESERVEDKEY = TF_PRESERVEDKEY {
    uVKey: VK_V.0 as u32,
    uModifiers: TF_MOD_CONTROL | TF_MOD_SHIFT,
};

/// TSF capability categories registered for TactInput.
pub const TSF_CATEGORIES: &[GUID] = &[
    GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_COMLESS,
    GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
    GUID_TFCAT_TIPCAP_SECUREMODE,
];

static DLL_MODULE: AtomicIsize = AtomicIsize::new(0);
static DLL_REF_COUNT: AtomicU32 = AtomicU32::new(0);
static DLL_LOCK_COUNT: AtomicU32 = AtomicU32::new(0);

/// Record the DLL's `HINSTANCE` during `DllMain(DLL_PROCESS_ATTACH)`.
pub fn set_dll_instance(instance: HINSTANCE) {
    DLL_MODULE.store(instance.0 as isize, Ordering::SeqCst);
}

/// Retrieve the stored DLL `HINSTANCE`.
pub fn dll_instance() -> HINSTANCE {
    HINSTANCE(DLL_MODULE.load(Ordering::SeqCst) as *mut c_void)
}

/// Current number of live COM objects plus server locks.
pub fn active_ref_count() -> u32 {
    DLL_REF_COUNT.load(Ordering::SeqCst) + DLL_LOCK_COUNT.load(Ordering::SeqCst)
}

/// RAII reference guard embedded inside every COM object served by this DLL.
#[derive(Debug)]
pub struct DllRefGuard;

impl DllRefGuard {
    pub fn acquire() -> Self {
        DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Default for DllRefGuard {
    fn default() -> Self {
        Self::acquire()
    }
}

impl Drop for DllRefGuard {
    fn drop(&mut self) {
        DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Registry hive scope for COM `InprocServer32` registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryScope {
    /// System-wide registration (`HKLM\Software\Classes\CLSID\...`, requires Administrator).
    LocalMachine,
    /// Per-user registration (`HKCU\Software\Classes\CLSID\...`, no UAC required).
    CurrentUser,
}

impl RegistryScope {
    fn root_hkey(self) -> HKEY {
        match self {
            RegistryScope::LocalMachine => HKEY_LOCAL_MACHINE,
            RegistryScope::CurrentUser => HKEY_CURRENT_USER,
        }
    }
}

/// Standard COM `IClassFactory` producing [`TactTextService`] instances.
#[implement(IClassFactory)]
pub struct TactClassFactory {
    _ref_guard: DllRefGuard,
}

impl TactClassFactory {
    pub fn new() -> Self {
        Self {
            _ref_guard: DllRefGuard::acquire(),
        }
    }
}

impl Default for TactClassFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl IClassFactory_Impl for TactClassFactory_Impl {
    // Trait signature generated by `windows` crate passes raw COM pointers to a non-unsafe fn.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn CreateInstance(
        &self,
        punkouter: Option<&windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        let res = catch_unwind(AssertUnwindSafe(|| {
            if ppvobject.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: `ppvobject` was verified non-null; initialize out-param to null per COM rules.
            unsafe {
                *ppvobject = core::ptr::null_mut();
            }
            if riid.is_null() {
                return Err(Error::from(E_INVALIDARG));
            }
            if punkouter.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }

            let service: windows::core::IUnknown = TactTextService::new().into();
            // SAFETY: `riid` and `ppvobject` are validated non-null COM pointers.
            let hr = unsafe { service.query(riid, ppvobject) };
            hr.ok()
        }));

        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }

    fn LockServer(&self, flock: BOOL) -> windows::core::Result<()> {
        let res = catch_unwind(AssertUnwindSafe(|| {
            if flock.as_bool() {
                DLL_LOCK_COUNT.fetch_add(1, Ordering::SeqCst);
            } else {
                let mut current = DLL_LOCK_COUNT.load(Ordering::SeqCst);
                while current > 0 {
                    match DLL_LOCK_COUNT.compare_exchange_weak(
                        current,
                        current - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => current = actual,
                    }
                }
            }
            Ok(())
        }));
        match res {
            Ok(inner) => inner,
            Err(_) => Err(Error::from(E_FAIL)),
        }
    }
}

/// Panic-safe implementation backing exported `DllGetClassObject`.
///
/// # Safety
/// `rclsid`, `riid`, and `ppv` must either be null (rejected cleanly) or valid COM pointers
/// according to the Win32 `DllGetClassObject` ABI contract.
pub unsafe fn dll_get_class_object(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: `ppv` is non-null; initialize to null before querying.
        unsafe {
            *ppv = core::ptr::null_mut();
        }
        if rclsid.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `rclsid` was verified non-null.
        let clsid = unsafe { *rclsid };
        if clsid != CLSID_TACTINPUT_TEXT_SERVICE {
            return CLASS_E_CLASSNOTAVAILABLE;
        }

        let factory: IClassFactory = TactClassFactory::new().into();
        // SAFETY: `riid` and `ppv` are non-null valid pointers.
        unsafe { factory.query(riid, ppv) }
    }));

    res.unwrap_or(E_FAIL)
}

/// Panic-safe implementation backing exported `DllCanUnloadNow`.
pub fn dll_can_unload_now() -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if active_ref_count() == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }));
    res.unwrap_or(S_FALSE)
}

/// Format a COM `GUID` into canonical braced uppercase registry form `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`.
pub fn format_guid_braced(guid: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

/// Resolve the full filesystem path to the loaded `tactinput_tsf.dll` module.
pub fn current_module_path() -> windows::core::Result<PathBuf> {
    let mut buf = vec![0u16; (MAX_PATH as usize) * 4];
    let hmod = HMODULE(dll_instance().0);
    // SAFETY: `buf` is valid writable UTF-16 memory; null `hmod` falls back to current process exe.
    let len = unsafe { GetModuleFileNameW(hmod, &mut buf) } as usize;
    if len == 0 {
        return Err(Error::from_win32());
    }
    let path_str = String::from_utf16_lossy(&buf[..len]);
    Ok(PathBuf::from(path_str))
}

/// Register the COM `InprocServer32` keys under the requested hive (`HKLM` or `HKCU`).
pub fn register_com_server(dll_path: &str, scope: RegistryScope) -> windows::core::Result<()> {
    let clsid_subkey = format!(
        "Software\\Classes\\CLSID\\{}",
        format_guid_braced(&CLSID_TACTINPUT_TEXT_SERVICE)
    );
    let inproc_subkey = format!("{clsid_subkey}\\InprocServer32");

    write_reg_sz(
        scope.root_hkey(),
        &clsid_subkey,
        None,
        TACTINPUT_PROFILE_DESC,
    )?;
    write_reg_sz(scope.root_hkey(), &inproc_subkey, None, dll_path)?;
    write_reg_sz(
        scope.root_hkey(),
        &inproc_subkey,
        Some("ThreadingModel"),
        "Apartment",
    )?;
    Ok(())
}

/// Remove the COM `InprocServer32` keys from the requested hive (`HKLM` or `HKCU`).
pub fn unregister_com_server(scope: RegistryScope) -> windows::core::Result<()> {
    let clsid_subkey = format!(
        "Software\\Classes\\CLSID\\{}",
        format_guid_braced(&CLSID_TACTINPUT_TEXT_SERVICE)
    );
    let wide = to_wide_null(&clsid_subkey);
    // SAFETY: Deleting our own CLSID tree with null-terminated UTF-16 key name.
    let err = unsafe { RegDeleteTreeW(scope.root_hkey(), PCWSTR(wide.as_ptr())) };
    if err.is_ok() || err == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(Error::from(err))
    }
}

/// Register TactInput's Simplified Chinese (`zh-CN`) profile and keyboard capabilities with TSF.
pub fn register_tsf_profiles(dll_path: &str) -> windows::core::Result<()> {
    // SAFETY: Initialize STA COM if not already initialized on this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    // Prefer sibling standalone `tactinput.ico` so Explorer/InputIndicator never caches a
    // locked `.old` DLL handle across updates; fall back to the embedded DLL icon (#1).
    let icon_path = std::path::Path::new(dll_path)
        .parent()
        .map(|d| d.join("tactinput.ico"))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| dll_path.to_string());

    let desc_utf16: Vec<u16> = TACTINPUT_PROFILE_DESC.encode_utf16().collect();
    let icon_utf16: Vec<u16> = icon_path.encode_utf16().collect();

    // SAFETY: Standard TSF `ITfInputProcessorProfileMgr::RegisterProfile` and `ITfCategoryMgr::RegisterCategory`.
    unsafe {
        let profile_mgr: ITfInputProcessorProfileMgr =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
        profile_mgr.RegisterProfile(
            &CLSID_TACTINPUT_TEXT_SERVICE,
            LANGID_ZH_CN,
            &GUID_TACTINPUT_PROFILE_ZH_CN,
            &desc_utf16,
            &icon_utf16,
            0,
            HKL::default(),
            0,
            TRUE,
            0,
        )?;

        let cat_mgr: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        for cat_guid in TSF_CATEGORIES {
            cat_mgr.RegisterCategory(
                &CLSID_TACTINPUT_TEXT_SERVICE,
                cat_guid,
                &CLSID_TACTINPUT_TEXT_SERVICE,
            )?;
        }
    }

    // Populate `Display Description` (`@<dll_path>,-102`) & keep `IconFile` fresh in the
    // CTF LanguageProfile registry node (matching WeType / Microsoft Pinyin).
    let profile_subkey = format!(
        "SOFTWARE\\Microsoft\\CTF\\TIP\\{}\\LanguageProfile\\0x{:08X}\\{}",
        format_guid_braced(&CLSID_TACTINPUT_TEXT_SERVICE),
        u32::from(LANGID_ZH_CN),
        format_guid_braced(&GUID_TACTINPUT_PROFILE_ZH_CN),
    );
    let display_desc = format!("@{dll_path},-102");
    if write_reg_sz(
        HKEY_LOCAL_MACHINE,
        &profile_subkey,
        Some("Display Description"),
        &display_desc,
    )
    .is_ok()
    {
        let _ = write_reg_sz(
            HKEY_LOCAL_MACHINE,
            &profile_subkey,
            Some("IconFile"),
            &icon_path,
        );
    } else {
        let _ = write_reg_sz(
            HKEY_CURRENT_USER,
            &profile_subkey,
            Some("Display Description"),
            &display_desc,
        );
    }

    // Notify Windows Shell / InputIndicator to refresh cached TIP icons & profile display metadata.
    // SAFETY: Standard Win32 shell notification broadcasts.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        let setting_w = to_wide_null("Intl");
        let _ = SendNotifyMessageW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(setting_w.as_ptr() as isize),
        );
    }
    Ok(())
}

/// Dynamically invoke `input.dll!InstallLayoutOrTip` to add or remove TactInput from the
/// current user's active Windows keyboard list (pure-offline dynamic lookup, zero static imports).
pub fn install_or_uninstall_layout_tip(uninstall: bool) -> bool {
    struct LoadedModule(HMODULE);
    impl Drop for LoadedModule {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid module handle returned by `LoadLibraryW`.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }

    type InstallLayoutOrTipFn = unsafe extern "system" fn(PCWSTR, u32) -> BOOL;

    // SAFETY: Loading standard Windows system library `input.dll` dynamically at runtime.
    let Ok(hmod) = (unsafe { LoadLibraryW(w!("input.dll")) }) else {
        return false;
    };
    let _module_guard = LoadedModule(hmod);

    // SAFETY: Resolving exported Win32 function `InstallLayoutOrTip` from live `hmod`.
    let Some(proc_addr) = (unsafe { GetProcAddress(hmod, s!("InstallLayoutOrTip")) }) else {
        return false;
    };

    // SAFETY: `InstallLayoutOrTip` ABI is `BOOL WINAPI InstallLayoutOrTip(LPCWSTR psz, DWORD dwFlags)`.
    let install_fn: InstallLayoutOrTipFn = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, InstallLayoutOrTipFn>(proc_addr)
    };

    let wide_tip = to_wide_null(TACTINPUT_TIP_STRING);
    let flags = if uninstall { ILOT_UNINSTALL } else { 0 };
    // SAFETY: `wide_tip` is null-terminated UTF-16 valid for the duration of the call.
    unsafe { install_fn(PCWSTR(wide_tip.as_ptr()), flags) }.as_bool()
}

/// Unregister TactInput's TSF profile and capability categories.
pub fn unregister_tsf_profiles() -> windows::core::Result<()> {
    // SAFETY: Initialize STA COM if not already initialized.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mut access_denied_err: Option<Error> = None;

    // SAFETY: Standard TSF unregistration calls; propagate access-denied while ignoring missing entries.
    unsafe {
        if let Ok(profile_mgr) = CoCreateInstance::<_, ITfInputProcessorProfileMgr>(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            if let Err(err) = profile_mgr.UnregisterProfile(
                &CLSID_TACTINPUT_TEXT_SERVICE,
                LANGID_ZH_CN,
                &GUID_TACTINPUT_PROFILE_ZH_CN,
                0,
            ) {
                if is_access_denied(&err) {
                    access_denied_err = Some(Error::from(E_ACCESSDENIED));
                }
            }
        }

        if let Ok(cat_mgr) =
            CoCreateInstance::<_, ITfCategoryMgr>(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
        {
            for cat_guid in TSF_CATEGORIES {
                if let Err(err) = cat_mgr.UnregisterCategory(
                    &CLSID_TACTINPUT_TEXT_SERVICE,
                    cat_guid,
                    &CLSID_TACTINPUT_TEXT_SERVICE,
                ) {
                    if is_access_denied(&err) && access_denied_err.is_none() {
                        access_denied_err = Some(Error::from(E_ACCESSDENIED));
                    }
                }
            }
        }
    }

    if let Some(err) = access_denied_err {
        return Err(err);
    }
    Ok(())
}

/// Panic-safe implementation backing exported `DllRegisterServer`.
///
/// Strictly registers COM `InprocServer32` in system-wide `HKLM` (never silently falling back to
/// `HKCU`, propagating `E_ACCESSDENIED` so callers trigger UAC elevation), cleans up any stale
/// `HKCU` CLSID residue, registers the TSF profile/categories, and calls `InstallLayoutOrTip`.
pub fn dll_register_server() -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| -> windows::core::Result<()> {
        let dll_path = current_module_path()?.to_string_lossy().into_owned();
        register_com_server(&dll_path, RegistryScope::LocalMachine)
            .map_err(normalize_access_denied)?;
        let _ = unregister_com_server(RegistryScope::CurrentUser);
        register_tsf_profiles(&dll_path).map_err(normalize_access_denied)?;
        let _ = install_or_uninstall_layout_tip(false);
        Ok(())
    }));

    match res {
        Ok(Ok(())) => S_OK,
        Ok(Err(e)) => e.code(),
        Err(_) => E_FAIL,
    }
}

/// Panic-safe implementation backing exported `DllUnregisterServer`.
///
/// Uninstalls the active user TIP, unregisters TSF profiles/categories, cleans any stale `HKCU`
/// residue, and removes the `HKLM` COM CLSID — propagating `E_ACCESSDENIED` if `HKLM` removal
/// requires elevation so callers trigger elevated `regsvr32 /u`.
pub fn dll_unregister_server() -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| -> windows::core::Result<()> {
        let _ = install_or_uninstall_layout_tip(true);
        let tsf_res = unregister_tsf_profiles();
        let _ = unregister_com_server(RegistryScope::CurrentUser);
        unregister_com_server(RegistryScope::LocalMachine).map_err(normalize_access_denied)?;
        tsf_res.map_err(normalize_access_denied)?;
        Ok(())
    }));

    match res {
        Ok(Ok(())) => S_OK,
        Ok(Err(e)) => e.code(),
        Err(_) => E_FAIL,
    }
}

fn is_access_denied(err: &Error) -> bool {
    let code = err.code();
    code == E_ACCESSDENIED || code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
}

fn normalize_access_denied(err: Error) -> Error {
    if is_access_denied(&err) {
        Error::from(E_ACCESSDENIED)
    } else {
        err
    }
}

fn write_reg_sz(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    data: &str,
) -> windows::core::Result<()> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: Creating/opening a registry key with null-terminated UTF-16 path.
    let err = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if err.is_err() {
        return Err(Error::from(err));
    }

    let name_w = value_name.map(to_wide_null);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or(PCWSTR::null());
    let data_w = to_wide_null(data);
    // SAFETY: Reinterpreting UTF-16 slice bytes for `REG_SZ` with matching byte count.
    let data_bytes =
        unsafe { std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2) };

    // SAFETY: Writing REG_SZ to valid `hkey` and immediately closing `hkey`.
    let set_err = unsafe { RegSetValueExW(hkey, name_ptr, 0, REG_SZ, Some(data_bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if set_err.is_ok() {
        Ok(())
    } else {
        Err(Error::from(set_err))
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_guids_in_braced_uppercase_registry_form() {
        assert_eq!(
            format_guid_braced(&CLSID_TACTINPUT_TEXT_SERVICE),
            "{7A4C5419-6E10-4B8E-9C21-107A0C700001}"
        );
        assert_eq!(
            format_guid_braced(&GUID_TACTINPUT_PROFILE_ZH_CN),
            "{7A4C5419-6E10-4B8E-9C21-107A0C700002}"
        );
        assert_eq!(
            format_guid_braced(&GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD),
            "{7A4C5419-6E10-4B8E-9C21-107A0C700003}"
        );
    }

    #[test]
    fn tip_string_matches_langid_clsid_and_profile_guid() {
        let expected = format!(
            "{:04X}:{}{}",
            LANGID_ZH_CN,
            format_guid_braced(&CLSID_TACTINPUT_TEXT_SERVICE),
            format_guid_braced(&GUID_TACTINPUT_PROFILE_ZH_CN),
        );
        assert_eq!(TACTINPUT_TIP_STRING, expected);
        assert_eq!(TACTINPUT_PROFILE_DESC, "TactInput 拼音输入法");
        assert_eq!(ILOT_UNINSTALL, 0x0000_0001);
        assert_eq!(
            normalize_access_denied(Error::from(ERROR_ACCESS_DENIED)).code(),
            E_ACCESSDENIED
        );
    }
}
