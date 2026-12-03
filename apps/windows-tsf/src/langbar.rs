//! Windows Taskbar / Language Bar Chinese/English mode indicator button (`ITfLangBarItemButton`).
//!
//! Displays the live `"中"` / `"英"` mode icon alongside TactInput's registered TIP brand icon
//! in the Windows 10/11 system tray IME area (`TF_LBI_STYLE_SHOWNINTRAY`), adapts glyph contrast
//! to the Windows taskbar theme (`SystemUsesLightTheme`), and allows left-clicking to toggle
//! between Chinese and English input modes.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use tact_core::ime::InputMode;
use windows::core::{implement, Error, Interface, BSTR, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{BOOL, E_FAIL, E_POINTER, HINSTANCE, POINT, RECT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
};
use windows::Win32::UI::TextServices::{
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl, TfLBIClick, GUID_LBI_INPUTMODE,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_ICON, TF_LBI_STATUS, TF_LBI_STATUS_HIDDEN,
    TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_TEXT, TF_LBI_TOOLTIP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, GetSystemMetrics, LoadIconW, LoadImageW, HICON, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTCOLOR, SM_CXSMICON, SM_CYSMICON,
};

use crate::com::{dll_instance, CLSID_TACTINPUT_TEXT_SERVICE};

/// Resource IDs embedded in `tactinput_tsf.dll` via `apps/windows-tsf/build.rs`.
pub const IDI_MODE_ZH_LIGHT: u16 = 101;
pub const IDI_MODE_EN_LIGHT: u16 = 102;
pub const IDI_MODE_ZH_DARK: u16 = 103;
pub const IDI_MODE_EN_DARK: u16 = 104;

const CONNECT_E_NOCONNECTION: HRESULT = HRESULT(0x8004_0200u32 as i32);
const CONNECT_E_CANNOTCONNECT: HRESULT = HRESULT(0x8004_0202u32 as i32);

/// Callback invoked when the user left-clicks the taskbar `"中"`/`"英"` mode button.
pub type ModeToggleCallback = Arc<dyn Fn() + Send + Sync>;

struct InnerState {
    mode: InputMode,
    status_flags: u32,
    next_cookie: u32,
    sinks: Vec<(u32, ITfLangBarItemSink)>,
}

// SAFETY: `InnerState` holds TSF COM sinks accessed on the owning STA thread and protected by `Mutex`.
unsafe impl Send for InnerState {}

/// Shared handle allowing [`crate::tsf::TactTextService`] to update mode and broadcast
/// `ITfLangBarItemSink::OnUpdate` notifications without COM downcasting.
pub struct LangBarController {
    inner: Mutex<InnerState>,
    on_toggle: ModeToggleCallback,
}

impl LangBarController {
    fn new(initial_mode: InputMode, on_toggle: ModeToggleCallback) -> Self {
        Self {
            inner: Mutex::new(InnerState {
                mode: initial_mode,
                status_flags: 0,
                next_cookie: 1,
                sinks: Vec::new(),
            }),
            on_toggle,
        }
    }

    /// Current mode reflected by the taskbar indicator (`Chinese` -> `"中"`, `English` -> `"英"`).
    pub fn mode(&self) -> InputMode {
        self.inner
            .lock()
            .map(|g| g.mode)
            .unwrap_or(InputMode::Chinese)
    }

    /// Update the active input mode and notify all advised `ITfLangBarItemSink` listeners
    /// (Windows Shell / Explorer taskbar tray) when the mode changes.
    pub fn set_mode(&self, mode: InputMode) {
        let changed = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            if g.mode == mode {
                false
            } else {
                g.mode = mode;
                true
            }
        };
        if changed {
            self.notify_update(TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_STATUS);
        }
    }

    /// Update mode and unconditionally push `TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_STATUS`
    /// to Windows 10/11 `InputIndicator` (essential when switching focus from another IME).
    pub fn force_refresh(&self, mode: InputMode) {
        if let Ok(mut g) = self.inner.lock() {
            g.mode = mode;
        }
        self.notify_update(TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_STATUS);
    }

    /// Broadcast `ITfLangBarItemSink::OnUpdate` flags to all registered listeners.
    pub fn notify_update(&self, flags: u32) {
        let sinks: Vec<ITfLangBarItemSink> = self
            .inner
            .lock()
            .map(|g| g.sinks.iter().map(|(_, s)| s.clone()).collect())
            .unwrap_or_default();
        for sink in sinks {
            // SAFETY: Calling `ITfLangBarItemSink::OnUpdate` on valid advised COM sink.
            unsafe {
                let _ = sink.OnUpdate(flags);
            }
        }
    }
}

/// Windows TSF Language Bar input mode button (`ITfLangBarItemButton` + `ITfSource`).
#[implement(ITfLangBarItemButton, ITfSource)]
pub struct TactLangBarButton {
    ctrl: Arc<LangBarController>,
}

impl TactLangBarButton {
    /// Construct a new taskbar mode button paired with its [`LangBarController`] handle.
    pub fn create(
        initial_mode: InputMode,
        on_toggle: ModeToggleCallback,
    ) -> (ITfLangBarItem, Arc<LangBarController>) {
        let ctrl = Arc::new(LangBarController::new(initial_mode, on_toggle));
        let btn: ITfLangBarItemButton = Self {
            ctrl: Arc::clone(&ctrl),
        }
        .into();
        let item: ITfLangBarItem = btn.into();
        (item, ctrl)
    }
}

/// Choose the embedded resource ID (`101..=104`) matching the input mode and Windows taskbar theme.
pub const fn mode_icon_resource_id(mode: InputMode, light_taskbar: bool) -> u16 {
    match (mode, light_taskbar) {
        (InputMode::Chinese, true) => IDI_MODE_ZH_LIGHT,
        (InputMode::English, true) => IDI_MODE_EN_LIGHT,
        (InputMode::Chinese, false) => IDI_MODE_ZH_DARK,
        (InputMode::English, false) => IDI_MODE_EN_DARK,
    }
}

/// Display label shown on the language bar button (`"中"` or `"英"`).
pub const fn mode_button_text(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Chinese => "中",
        InputMode::English => "英",
    }
}

/// Tooltip shown when hovering over the taskbar `"中"`/`"英"` button.
pub const fn mode_tooltip_text(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Chinese => "TactInput：当前中文输入（点击或按 Shift 切换）",
        InputMode::English => "TactInput：当前英文输入（点击或按 Shift 切换）",
    }
}

/// Query Windows 10/11 taskbar theme (`SystemUsesLightTheme`). Defaults to `false` (dark taskbar).
pub fn taskbar_uses_light_theme() -> bool {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = "SystemUsesLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = HKEY::default();
    // SAFETY: Read-only HKCU Personalize query with null-terminated UTF-16 strings.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut data: u32 = 0;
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
        ok && data != 0
    }
}

/// Load a fresh **non-shared** `HICON` for `mode` because TSF's `ITfLangBarItemButton::GetIcon`
/// contract transfers ownership of the returned `HICON` to the caller (which calls `DestroyIcon`).
pub fn load_mode_hicon(mode: InputMode, light_taskbar: bool) -> windows::core::Result<HICON> {
    let res_id = mode_icon_resource_id(mode, light_taskbar);
    let hinst: HINSTANCE = dll_instance();
    // SAFETY: Loading non-shared HICON from DLL resource (or copying IDI_APPLICATION in headless tests).
    unsafe {
        if !hinst.is_invalid() {
            let cx = GetSystemMetrics(SM_CXSMICON).clamp(16, 48);
            let cy = GetSystemMetrics(SM_CYSMICON).clamp(16, 48);
            if let Ok(handle) = LoadImageW(
                hinst,
                PCWSTR(std::ptr::without_provenance(usize::from(res_id))),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) {
                if !handle.is_invalid() {
                    return Ok(HICON(handle.0));
                }
            }
        }
        let fallback = LoadIconW(None, IDI_APPLICATION)?;
        CopyIcon(fallback)
    }
}

impl ITfLangBarItem_Impl for TactLangBarButton_Impl {
    // Trait signature generated by `windows` crate passes raw pointer to non-unsafe fn.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> windows::core::Result<()> {
        guard_com(|| {
            if pinfo.is_null() {
                return Err(Error::from(E_POINTER));
            }
            let mut info = TF_LANGBARITEMINFO {
                clsidService: CLSID_TACTINPUT_TEXT_SERVICE,
                guidItem: GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY,
                ulSort: 0,
                szDescription: [0u16; 32],
            };
            let desc = "中/英模式切换";
            for (dst, ch) in info.szDescription[..31].iter_mut().zip(desc.encode_utf16()) {
                *dst = ch;
            }
            // SAFETY: `pinfo` was verified non-null above.
            unsafe {
                *pinfo = info;
            }
            Ok(())
        })
    }

    fn GetStatus(&self) -> windows::core::Result<u32> {
        guard_com(|| {
            let flags = self
                .ctrl
                .inner
                .lock()
                .map_err(|_| Error::from(E_FAIL))?
                .status_flags;
            Ok(flags)
        })
    }

    fn Show(&self, fshow: BOOL) -> windows::core::Result<()> {
        guard_com(|| {
            let changed = {
                let mut g = self.ctrl.inner.lock().map_err(|_| Error::from(E_FAIL))?;
                let prev = g.status_flags;
                if fshow.as_bool() {
                    g.status_flags &= !TF_LBI_STATUS_HIDDEN;
                } else {
                    g.status_flags |= TF_LBI_STATUS_HIDDEN;
                }
                g.status_flags != prev
            };
            if changed {
                self.ctrl.notify_update(TF_LBI_STATUS);
            }
            Ok(())
        })
    }

    fn GetTooltipString(&self) -> windows::core::Result<BSTR> {
        guard_com(|| {
            let mode = self.ctrl.mode();
            Ok(BSTR::from(mode_tooltip_text(mode)))
        })
    }
}

impl ITfLangBarItemButton_Impl for TactLangBarButton_Impl {
    fn OnClick(
        &self,
        click: TfLBIClick,
        _pt: &POINT,
        _prcarea: *const RECT,
    ) -> windows::core::Result<()> {
        guard_com(|| {
            if click == TF_LBI_CLK_LEFT {
                (self.ctrl.on_toggle)();
            }
            Ok(())
        })
    }

    fn InitMenu(&self, _pmenu: Option<&ITfMenu>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnMenuSelect(&self, _wid: u32) -> windows::core::Result<()> {
        Ok(())
    }

    fn GetIcon(&self) -> windows::core::Result<HICON> {
        guard_com(|| {
            let mode = self.ctrl.mode();
            load_mode_hicon(mode, taskbar_uses_light_theme())
        })
    }

    fn GetText(&self) -> windows::core::Result<BSTR> {
        guard_com(|| {
            let mode = self.ctrl.mode();
            Ok(BSTR::from(mode_button_text(mode)))
        })
    }
}

impl ITfSource_Impl for TactLangBarButton_Impl {
    // Trait signature generated by `windows` crate passes raw GUID pointer to non-unsafe fn.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<u32> {
        guard_com(|| {
            if riid.is_null() {
                return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
            }
            // SAFETY: `riid` was verified non-null.
            let iid = unsafe { *riid };
            if iid != ITfLangBarItemSink::IID {
                return Err(Error::from(CONNECT_E_CANNOTCONNECT));
            }
            let Some(unk) = punk else {
                return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
            };
            let sink: ITfLangBarItemSink = unk.cast()?;
            let init_sink = sink.clone();
            let cookie = {
                let mut g = self.ctrl.inner.lock().map_err(|_| Error::from(E_FAIL))?;
                let cookie = g.next_cookie;
                g.next_cookie = g.next_cookie.wrapping_add(1).max(1);
                g.sinks.push((cookie, sink));
                cookie
            };
            // Immediately push icon/text/status so Windows 11 InputIndicator renders "中"/"英" right away.
            // SAFETY: Calling `ITfLangBarItemSink::OnUpdate` outside lock on newly advised COM sink.
            unsafe {
                let _ =
                    init_sink.OnUpdate(TF_LBI_ICON | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_STATUS);
            }
            Ok(cookie)
        })
    }

    fn UnadviseSink(&self, dwcookie: u32) -> windows::core::Result<()> {
        guard_com(|| {
            let mut g = self.ctrl.inner.lock().map_err(|_| Error::from(E_FAIL))?;
            let prev_len = g.sinks.len();
            g.sinks.retain(|(c, _)| *c != dwcookie);
            if g.sinks.len() == prev_len {
                return Err(Error::from(CONNECT_E_NOCONNECTION));
            }
            Ok(())
        })
    }
}

fn guard_com<T, F: FnOnce() -> windows::core::Result<T>>(f: F) -> windows::core::Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => Err(Error::from(E_FAIL)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::implement;
    use windows::Win32::UI::TextServices::{ITfLangBarItemSink_Impl, TF_LBI_STATUS};
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[implement(ITfLangBarItemSink)]
    struct TestSink {
        updates: Arc<AtomicU32>,
        last_flags: Arc<AtomicU32>,
    }

    impl ITfLangBarItemSink_Impl for TestSink_Impl {
        fn OnUpdate(&self, dwflags: u32) -> windows::core::Result<()> {
            self.updates.fetch_add(1, Ordering::SeqCst);
            self.last_flags.store(dwflags, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn langbar_button_exposes_inputmode_info_text_icons_and_sink_updates() {
        let toggled = Arc::new(AtomicU32::new(0));
        let toggled_c = Arc::clone(&toggled);
        let (item, ctrl) = TactLangBarButton::create(
            InputMode::Chinese,
            Arc::new(move || {
                toggled_c.fetch_add(1, Ordering::SeqCst);
            }),
        );

        let btn: ITfLangBarItemButton = item.cast().expect("cast to ITfLangBarItemButton");
        let source: ITfSource = item.cast().expect("cast to ITfSource");

        // Verify GetInfo metadata
        let mut info = TF_LANGBARITEMINFO::default();
        unsafe { item.GetInfo(&mut info) }.expect("GetInfo");
        assert_eq!(info.clsidService, CLSID_TACTINPUT_TEXT_SERVICE);
        assert_eq!(info.guidItem, GUID_LBI_INPUTMODE);
        assert_ne!(info.dwStyle & TF_LBI_STYLE_SHOWNINTRAY, 0);
        assert_ne!(info.dwStyle & TF_LBI_STYLE_BTN_BUTTON, 0);

        // Verify initial Chinese state
        assert_eq!(unsafe { btn.GetText() }.unwrap().to_string(), "中");
        assert!(unsafe { item.GetTooltipString() }
            .unwrap()
            .to_string()
            .contains("中文"));
        let icon = unsafe { btn.GetIcon() }.expect("GetIcon must return valid HICON");
        assert!(!icon.is_invalid());
        unsafe {
            let _ = DestroyIcon(icon);
        }

        // Verify sink advisement & mode updates
        let updates = Arc::new(AtomicU32::new(0));
        let last_flags = Arc::new(AtomicU32::new(0));
        let sink: ITfLangBarItemSink = TestSink {
            updates: Arc::clone(&updates),
            last_flags: Arc::clone(&last_flags),
        }
        .into();
        let sink_unk: windows::core::IUnknown = sink.cast().unwrap();
        let cookie = unsafe { source.AdviseSink(&ITfLangBarItemSink::IID, &sink_unk) }.unwrap();
        assert_eq!(updates.load(Ordering::SeqCst), 1);

        ctrl.set_mode(InputMode::English);
        assert_eq!(unsafe { btn.GetText() }.unwrap().to_string(), "英");
        assert_eq!(updates.load(Ordering::SeqCst), 2);
        assert_ne!(last_flags.load(Ordering::SeqCst) & TF_LBI_ICON, 0);
        assert_ne!(last_flags.load(Ordering::SeqCst) & TF_LBI_TEXT, 0);

        // Verify left-click callback invocation
        let pt = POINT { x: 10, y: 10 };
        let rc = RECT::default();
        unsafe { btn.OnClick(TF_LBI_CLK_LEFT, pt, &rc) }.expect("OnClick");
        assert_eq!(toggled.load(Ordering::SeqCst), 1);

        // Verify Show(false) sets TF_LBI_STATUS_HIDDEN and notifies TF_LBI_STATUS
        unsafe { item.Show(BOOL(0)) }.unwrap();
        assert_ne!(
            unsafe { item.GetStatus() }.unwrap() & TF_LBI_STATUS_HIDDEN,
            0
        );
        assert_eq!(last_flags.load(Ordering::SeqCst), TF_LBI_STATUS);

        unsafe { source.UnadviseSink(cookie) }.expect("UnadviseSink");
    }

    #[test]
    fn mode_icon_resource_ids_map_all_four_theme_combinations() {
        assert_eq!(
            mode_icon_resource_id(InputMode::Chinese, true),
            IDI_MODE_ZH_LIGHT
        );
        assert_eq!(
            mode_icon_resource_id(InputMode::English, true),
            IDI_MODE_EN_LIGHT
        );
        assert_eq!(
            mode_icon_resource_id(InputMode::Chinese, false),
            IDI_MODE_ZH_DARK
        );
        assert_eq!(
            mode_icon_resource_id(InputMode::English, false),
            IDI_MODE_EN_DARK
        );
    }
}
