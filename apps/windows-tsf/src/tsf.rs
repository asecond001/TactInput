//! Core Windows Text Services Framework (TSF) COM implementation for TactInput.
//!
//! Implements:
//! - [`TactTextService`]: `ITfTextInputProcessor`, `ITfTextInputProcessorEx`,
//!   `ITfKeyEventSink`, `ITfCompositionSink`, `ITfThreadMgrEventSink`
//! - [`TactEditSession`]: `ITfEditSession` using `ITfInsertAtSelection` and
//!   `ITfContextComposition` to update preedit compositions and commit UTF-16 text
//!   into host applications (Notepad, Chrome, VS Code).
//!
//! Every COM entrypoint is wrapped in `catch_unwind` so host processes never crash.

use std::mem::ManuallyDrop;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use tact_core::ime::InputMode;
use windows::core::{implement, Error, Interface, GUID, VARIANT};
use windows::Win32::Foundation::{
    BOOL, E_FAIL, E_INVALIDARG, E_POINTER, FALSE, LPARAM, RECT, S_FALSE, TRUE, WPARAM,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, MapVirtualKeyW, MAPVK_VSC_TO_VK_EX, VK_CAPITAL, VK_CONTROL, VK_MENU,
    VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl, ITfCompartmentMgr,
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext, ITfContextComposition,
    ITfDisplayAttributeInfo, ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl,
    ITfDocumentMgr, ITfEditSession, ITfEditSession_Impl, ITfInsertAtSelection, ITfKeyEventSink,
    ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemMgr, ITfSource,
    ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl,
    ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START,
    TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_FULLSHAPE, TF_CONVERSIONMODE_NATIVE,
    TF_DEFAULT_SELECTION, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC, TF_IAS_QUERYONLY,
    TF_INVALID_COOKIE, TF_SELECTION, TF_SELECTIONSTYLE,
};

use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, SendMessageW, WM_GETTEXT, WM_GETTEXTLENGTH,
};

use crate::com::{DllRefGuard, CLIPBOARD_PRESERVED_KEY, GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD};
use crate::engine_client::{ImeBackend, RemoteImeClient};
use crate::hot_reload::HotReloadWatcher;
use crate::langbar::{LangBarController, TactLangBarButton};
use crate::pipe_client::{ClipboardSource, PipeClient};
use crate::session::{ImeSession, KeyModifiers, SessionAction};
use crate::ui::model::UiCommand;
use crate::ui::window::TactPopupWindow;

/// Thread-affine wrapper enforcing Windows STA (Apartment) thread affinity for HWND/Direct2D UI
/// while permitting safe storage inside a COM object (`ThreadingModel = "Apartment"`).
struct StaPopupSlot {
    owner_thread_id: u32,
    popup: Option<TactPopupWindow>,
}

// SAFETY: Access to `popup` is strictly gated on `GetCurrentThreadId() == self.owner_thread_id`,
// matching COM `Apartment` threading rules.
unsafe impl Send for StaPopupSlot {}

impl StaPopupSlot {
    fn empty() -> Self {
        Self {
            owner_thread_id: 0,
            popup: None,
        }
    }

    fn init_on_current_thread(&mut self, popup: TactPopupWindow) {
        // SAFETY: Reading Win32 current thread ID is always safe.
        self.owner_thread_id = unsafe { GetCurrentThreadId() };
        self.popup = Some(popup);
    }

    fn get_on_owner_thread(&self) -> Option<&TactPopupWindow> {
        // SAFETY: Reading Win32 current thread ID is always safe.
        let tid = unsafe { GetCurrentThreadId() };
        if self.owner_thread_id == tid {
            self.popup.as_ref()
        } else {
            None
        }
    }

    fn clear_on_owner_thread(&mut self) {
        // SAFETY: Reading Win32 current thread ID is always safe.
        let tid = unsafe { GetCurrentThreadId() };
        if self.owner_thread_id == tid {
            self.popup = None;
            self.owner_thread_id = 0;
        }
    }
}

/// Shared active TSF composition and caret geometry state accessed by `TactEditSession`.
#[derive(Default)]
struct SharedCompositionState {
    composition: Option<ITfComposition>,
    last_caret_rect: Option<RECT>,
}

// SAFETY: `SharedCompositionState` is exclusively accessed on the STA TSF UI thread within COM callbacks.
unsafe impl Send for SharedCompositionState {}

struct ServiceState {
    thread_mgr: Option<ITfThreadMgr>,
    client_id: u32,
    activate_flags: u32,
    thread_mgr_sink_cookie: u32,
    key_sink_advised: bool,
    preserved_key_registered: bool,
    has_focus: bool,
    enable_popup_window: bool,
    modifier_override: Option<KeyModifiers>,
    session: ImeSession,
    popup_slot: StaPopupSlot,
    langbar_item: Option<ITfLangBarItem>,
    langbar_ctrl: Option<Arc<LangBarController>>,
    last_synced_mode: Option<InputMode>,
}

// SAFETY: `ServiceState` holds TSF COM interfaces only used on the owning STA thread and protected by `Mutex`.
unsafe impl Send for ServiceState {}

/// Minimal empty COM enumerator returned by `ITfDisplayAttributeProvider::EnumDisplayAttributeInfo`.
#[implement(IEnumTfDisplayAttributeInfo)]
struct TactEmptyDisplayAttrEnum;

impl IEnumTfDisplayAttributeInfo_Impl for TactEmptyDisplayAttrEnum_Impl {
    fn Clone(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        Ok(TactEmptyDisplayAttrEnum.into())
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn Next(
        &self,
        ulcount: u32,
        rginfo: *mut Option<ITfDisplayAttributeInfo>,
        pceltfetched: *mut u32,
    ) -> windows::core::Result<()> {
        if rginfo.is_null() && ulcount > 0 {
            return Err(Error::from(E_POINTER));
        }
        if !pceltfetched.is_null() {
            // SAFETY: `pceltfetched` was verified non-null.
            unsafe {
                *pceltfetched = 0;
            }
        }
        Err(Error::from(S_FALSE))
    }

    fn Reset(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn Skip(&self, ulcount: u32) -> windows::core::Result<()> {
        if ulcount == 0 {
            Ok(())
        } else {
            Err(Error::from(S_FALSE))
        }
    }
}

/// TactInput Pure-Offline TSF COM Text Input Processor (`ITfTextInputProcessorEx` + sinks).
#[implement(
    ITfTextInputProcessorEx,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfThreadMgrEventSink,
    ITfDisplayAttributeProvider
)]
pub struct TactTextService {
    _ref_guard: DllRefGuard,
    state: Arc<Mutex<ServiceState>>,
    composition: Arc<Mutex<SharedCompositionState>>,
}

impl Default for TactTextService {
    fn default() -> Self {
        Self::new()
    }
}

impl TactTextService {
    /// Create a production `TactTextService` wired to the out-of-process `windows-ime-engine`
    /// Named Pipe server (zero-restart upgrades), `windows-daemon`, and layered Direct2D UI.
    pub fn new() -> Self {
        Self::with_remote_engine(
            Arc::new(PipeClient::default_daemon()),
            Arc::new(RemoteImeClient::default_engine()),
            true,
        )
    }

    /// Create a `TactTextService` wired to a custom [`ImeBackend`] (e.g. test Named Pipe server).
    pub fn with_remote_engine(
        clipboard_source: Arc<dyn ClipboardSource>,
        engine_backend: Arc<dyn ImeBackend>,
        enable_popup_window: bool,
    ) -> Self {
        Self::with_session(
            ImeSession::with_remote_engine(clipboard_source, engine_backend),
            enable_popup_window,
        )
    }

    /// Create a `TactTextService` with a custom [`ClipboardSource`] and optional popup window toggle.
    pub fn with_options(
        clipboard_source: Arc<dyn ClipboardSource>,
        enable_popup_window: bool,
    ) -> Self {
        Self::with_session(ImeSession::new(clipboard_source), enable_popup_window)
    }

    /// Create a `TactTextService` with explicit hot-reload dictionary watcher (used by tests & production).
    pub fn with_hot_reload(
        clipboard_source: Arc<dyn ClipboardSource>,
        enable_popup_window: bool,
        watcher: HotReloadWatcher,
    ) -> Self {
        Self::with_session(
            ImeSession::with_hot_reload(clipboard_source, watcher),
            enable_popup_window,
        )
    }

    fn with_session(session: ImeSession, enable_popup_window: bool) -> Self {
        Self {
            _ref_guard: DllRefGuard::acquire(),
            state: Arc::new(Mutex::new(ServiceState {
                thread_mgr: None,
                client_id: 0,
                activate_flags: 0,
                thread_mgr_sink_cookie: TF_INVALID_COOKIE,
                key_sink_advised: false,
                preserved_key_registered: false,
                has_focus: true,
                enable_popup_window,
                modifier_override: None,
                session,
                popup_slot: StaPopupSlot::empty(),
                langbar_item: None,
                langbar_ctrl: None,
                last_synced_mode: None,
            })),
            composition: Arc::new(Mutex::new(SharedCompositionState::default())),
        }
    }

    /// Replace the clipboard source at runtime (e.g., to bind a test Named Pipe).
    pub fn set_clipboard_source(&self, source: Arc<dyn ClipboardSource>) {
        if let Ok(mut st) = self.state.lock() {
            st.session.set_clipboard_source(source);
        }
    }

    /// Override keyboard modifier polling (`GetKeyState`) for deterministic headless tests.
    pub fn set_modifier_override(&self, mods: Option<KeyModifiers>) {
        if let Ok(mut st) = self.state.lock() {
            st.modifier_override = mods;
        }
    }

    /// Snapshot the current Direct2D UI command for diagnostics or headless verification.
    pub fn current_ui_command(&self) -> UiCommand {
        self.state
            .lock()
            .map(|st| st.session.current_ui_command())
            .unwrap_or(UiCommand::Hide)
    }

    /// Current active input mode (`Chinese` or `English`).
    pub fn current_mode(&self) -> InputMode {
        self.state
            .lock()
            .map(|st| st.session.mode())
            .unwrap_or(InputMode::Chinese)
    }

    /// Handle to the live taskbar language bar button controller (if activated).
    pub fn langbar_controller(&self) -> Option<Arc<LangBarController>> {
        self.state
            .lock()
            .ok()
            .and_then(|st| st.langbar_ctrl.as_ref().map(Arc::clone))
    }

    fn sync_mode_indicators(&self) {
        sync_mode_indicators_shared_ex(&self.state, false);
    }

    fn sync_mode_indicators_force(&self) {
        sync_mode_indicators_shared_ex(&self.state, true);
    }

    /// Trigger a popup item click (0-based candidate or clipboard entry index) and commit into `context`.
    pub fn trigger_popup_click(&self, context: Option<&ITfContext>, index: usize) -> SessionAction {
        let (action, client_id) = match self.state.lock() {
            Ok(mut st) => (st.session.handle_popup_item_click(index), st.client_id),
            Err(_) => {
                return SessionAction {
                    eaten: false,
                    commit_text: None,
                    commit_caret_back: 0,
                    preedit_text: String::new(),
                    caret_pos: 0,
                    ui_command: UiCommand::Hide,
                };
            }
        };

        if let Some(ctx) = context {
            self.apply_edit_action(ctx, client_id, &action, None);
        }
        self.update_popup_ui(&action.ui_command);
        action
    }

    fn effective_modifiers(&self) -> KeyModifiers {
        if let Ok(st) = self.state.lock() {
            if let Some(ov) = st.modifier_override {
                return ov;
            }
        }
        poll_win32_modifiers()
    }

    fn apply_edit_action(
        &self,
        context: &ITfContext,
        client_id: u32,
        action: &SessionAction,
        comp_sink: Option<ITfCompositionSink>,
    ) {
        apply_edit_action_shared(&self.composition, context, client_id, action, comp_sink);
    }

    fn update_popup_ui(&self, ui_cmd: &UiCommand) {
        let caret_rect = self
            .composition
            .lock()
            .ok()
            .and_then(|c| c.last_caret_rect)
            .unwrap_or(RECT {
                left: 160,
                top: 160,
                right: 162,
                bottom: 184,
            });

        if let Ok(mut st) = self.state.lock() {
            if !st.enable_popup_window {
                return;
            }
            if matches!(ui_cmd, UiCommand::Hide) {
                if let Some(popup) = st.popup_slot.get_on_owner_thread() {
                    popup.hide();
                }
                return;
            }

            if st.popup_slot.get_on_owner_thread().is_none() {
                let state_arc = Arc::clone(&self.state);
                let comp_arc = Arc::clone(&self.composition);
                let click_cb = Arc::new(move |index: usize| {
                    let (action, client_id, focused_ctx) = match state_arc.lock() {
                        Ok(mut s) => {
                            let act = s.session.handle_popup_item_click(index);
                            let cid = s.client_id;
                            let ctx = s
                                .thread_mgr
                                .as_ref()
                                .and_then(|tm| unsafe { tm.GetFocus().ok()?.GetTop().ok() });
                            (act, cid, ctx)
                        }
                        Err(_) => return,
                    };
                    if let Some(ctx) = focused_ctx {
                        apply_edit_action_shared(&comp_arc, &ctx, client_id, &action, None);
                    }
                    if let Ok(s) = state_arc.lock() {
                        if let Some(popup) = s.popup_slot.get_on_owner_thread() {
                            if matches!(action.ui_command, UiCommand::Hide) {
                                popup.hide();
                            } else {
                                let rc = comp_arc
                                    .lock()
                                    .ok()
                                    .and_then(|c| c.last_caret_rect)
                                    .unwrap_or(RECT {
                                        left: 160,
                                        top: 160,
                                        right: 162,
                                        bottom: 184,
                                    });
                                let _ = popup.apply_ui_command(&action.ui_command, rc);
                            }
                        }
                    }
                });
                if let Ok(popup) = TactPopupWindow::create(Some(click_cb)) {
                    st.popup_slot.init_on_current_thread(popup);
                }
            }

            if let Some(popup) = st.popup_slot.get_on_owner_thread() {
                let _ = popup.apply_ui_command(ui_cmd, caret_rect);
            }
        }
    }
}

impl ITfTextInputProcessor_Impl for TactTextService_Impl {
    fn Activate(&self, ptim: Option<&ITfThreadMgr>, tid: u32) -> windows::core::Result<()> {
        self.ActivateEx(ptim, tid, 0)
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        guard_com(|| {
            let (thread_mgr, client_id, tm_cookie, key_advised, preserved_reg, langbar_item) = {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                st.session.reset();
                st.popup_slot.clear_on_owner_thread();
                let tm = st.thread_mgr.take();
                let cid = st.client_id;
                let cookie = st.thread_mgr_sink_cookie;
                let ka = st.key_sink_advised;
                let pr = st.preserved_key_registered;
                let lb = st.langbar_item.take();
                st.langbar_ctrl = None;
                st.last_synced_mode = None;
                st.client_id = 0;
                st.activate_flags = 0;
                st.thread_mgr_sink_cookie = TF_INVALID_COOKIE;
                st.key_sink_advised = false;
                st.preserved_key_registered = false;
                (tm, cid, cookie, ka, pr, lb)
            };

            if let Ok(mut comp) = self.composition.lock() {
                comp.composition = None;
                comp.last_caret_rect = None;
            }

            if let Some(tm) = thread_mgr {
                // SAFETY: Unadvising our previously registered TSF sinks, preserved keys, and LangBar item.
                unsafe {
                    if let Some(ref item) = langbar_item {
                        if let Ok(lb_mgr) = tm.cast::<ITfLangBarItemMgr>() {
                            let _ = lb_mgr.RemoveItem(item);
                        }
                    }
                    if let Ok(keystroke_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                        if preserved_reg {
                            let _ = keystroke_mgr.UnpreserveKey(
                                &GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD,
                                &CLIPBOARD_PRESERVED_KEY,
                            );
                        }
                        if key_advised {
                            let _ = keystroke_mgr.UnadviseKeyEventSink(client_id);
                        }
                    }
                    if tm_cookie != TF_INVALID_COOKIE {
                        if let Ok(source) = tm.cast::<ITfSource>() {
                            let _ = source.UnadviseSink(tm_cookie);
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

impl ITfTextInputProcessorEx_Impl for TactTextService_Impl {
    fn ActivateEx(
        &self,
        ptim: Option<&ITfThreadMgr>,
        tid: u32,
        dwflags: u32,
    ) -> windows::core::Result<()> {
        guard_com(|| {
            let Some(tm) = ptim else {
                return Err(Error::from(windows::Win32::Foundation::E_INVALIDARG));
            };

            {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                st.thread_mgr = Some(tm.clone());
                st.client_id = tid;
                st.activate_flags = dwflags;
                st.has_focus = true;
            }

            // Advise ITfThreadMgrEventSink if the ThreadMgr exposes ITfSource.
            // SAFETY: `self` is a valid live `TactTextService_Impl` COM object implementing both sinks.
            let tm_sink: ITfThreadMgrEventSink = unsafe { self.cast()? };
            let mut tm_cookie = TF_INVALID_COOKIE;
            // SAFETY: Standard TSF source advisement on live `ITfThreadMgr`.
            unsafe {
                if let Ok(source) = tm.cast::<ITfSource>() {
                    if let Ok(cookie) = source.AdviseSink(&ITfThreadMgrEventSink::IID, &tm_sink) {
                        tm_cookie = cookie;
                    }
                }
            }

            // Advise ITfKeyEventSink & register Ctrl+Shift+V preserved key on ITfKeystrokeMgr.
            // SAFETY: `self` implements `ITfKeyEventSink`.
            let key_sink: ITfKeyEventSink = unsafe { self.cast()? };
            let mut key_advised = false;
            let mut preserved_reg = false;
            let desc_utf16: Vec<u16> = "TactInput Clipboard History".encode_utf16().collect();
            // SAFETY: Standard TSF keystroke manager advisement on live `ITfThreadMgr`.
            unsafe {
                if let Ok(keystroke_mgr) = tm.cast::<ITfKeystrokeMgr>() {
                    if keystroke_mgr
                        .AdviseKeyEventSink(tid, &key_sink, TRUE)
                        .is_ok()
                    {
                        key_advised = true;
                    }
                    if keystroke_mgr
                        .PreserveKey(
                            tid,
                            &GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD,
                            &CLIPBOARD_PRESERVED_KEY,
                            &desc_utf16,
                        )
                        .is_ok()
                    {
                        preserved_reg = true;
                    }
                }
            }

            let initial_mode = self
                .state
                .lock()
                .map(|st| st.session.mode())
                .unwrap_or(InputMode::Chinese);
            let state_for_lb = Arc::clone(&self.state);
            let comp_for_lb = Arc::clone(&self.composition);
            let (lb_item, lb_ctrl) = TactLangBarButton::create(
                initial_mode,
                Arc::new(move || {
                    let (client_id, focused_ctx, action_opt) = match state_for_lb.lock() {
                        Ok(mut st) => {
                            let next = match st.session.mode() {
                                InputMode::Chinese => InputMode::English,
                                InputMode::English => InputMode::Chinese,
                            };
                            st.session.set_mode(next);
                            let act = st.session.reset();
                            let cid = st.client_id;
                            let ctx = st
                                .thread_mgr
                                .as_ref()
                                .and_then(|t| unsafe { t.GetFocus().ok()?.GetTop().ok() });
                            (cid, ctx, Some(act))
                        }
                        Err(_) => (0, None, None),
                    };
                    if let (Some(ctx), Some(act)) = (focused_ctx, action_opt) {
                        apply_edit_action_shared(&comp_for_lb, &ctx, client_id, &act, None);
                    }
                    if let Ok(st) = state_for_lb.lock() {
                        if let Some(popup) = st.popup_slot.get_on_owner_thread() {
                            popup.hide();
                        }
                    }
                    sync_mode_indicators_shared(&state_for_lb);
                }),
            );

            // Register ITfLangBarItemButton on Windows taskbar / language bar if supported by host.
            // SAFETY: Standard TSF `ITfLangBarItemMgr::AddItem` on live `ITfThreadMgr`.
            let registered_lb = unsafe {
                tm.cast::<ITfLangBarItemMgr>()
                    .is_ok_and(|mgr| mgr.AddItem(&lb_item).is_ok())
            };

            if let Ok(mut st) = self.state.lock() {
                st.thread_mgr_sink_cookie = tm_cookie;
                st.key_sink_advised = key_advised;
                st.preserved_key_registered = preserved_reg;
                st.langbar_item = registered_lb.then_some(lb_item);
                st.langbar_ctrl = Some(lb_ctrl);
                st.last_synced_mode = None;
            }
            self.sync_mode_indicators();

            Ok(())
        })
    }
}

impl ITfKeyEventSink_Impl for TactTextService_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> windows::core::Result<()> {
        guard_com(|| {
            let should_hide = {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                st.has_focus = fforeground.as_bool();
                if !st.has_focus {
                    st.session.reset();
                    true
                } else {
                    st.session.on_focus_gained();
                    false
                }
            };
            if should_hide {
                if let Ok(mut comp) = self.composition.lock() {
                    comp.composition = None;
                }
                self.update_popup_ui(&UiCommand::Hide);
            } else {
                self.sync_mode_indicators_force();
            }
            Ok(())
        })
    }

    fn OnTestKeyDown(
        &self,
        _pic: Option<&ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::core::Result<BOOL> {
        guard_com(|| {
            let vk = disambiguate_shift_vk((wparam.0 & 0xFFFF) as u16, lparam);
            let mods = self.effective_modifiers();
            let eaten = self
                .state
                .lock()
                .map(|mut st| {
                    let eaten = st.session.would_eat_key_down(vk, mods);
                    if !eaten {
                        st.session.observe_passthrough_key_down(vk, mods);
                    }
                    eaten
                })
                .unwrap_or(false);
            Ok(BOOL::from(eaten))
        })
    }

    fn OnTestKeyUp(
        &self,
        _pic: Option<&ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::core::Result<BOOL> {
        guard_com(|| {
            let vk = disambiguate_shift_vk((wparam.0 & 0xFFFF) as u16, lparam);
            let mods = self.effective_modifiers();
            let eaten = self
                .state
                .lock()
                .map(|st| st.session.would_eat_key_up(vk, mods))
                .unwrap_or(false);
            Ok(BOOL::from(eaten))
        })
    }

    fn OnKeyDown(
        &self,
        pic: Option<&ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::core::Result<BOOL> {
        guard_com(|| {
            let vk = disambiguate_shift_vk((wparam.0 & 0xFFFF) as u16, lparam);
            let mods = self.effective_modifiers();
            let (should_query, client_id) = {
                let st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                (
                    st.session.should_query_surrounding_context(vk, mods),
                    st.client_id,
                )
            };
            let preceding_text = if should_query {
                let tsf_res = pic.and_then(|ctx| query_surrounding_prefix(ctx, client_id));
                match tsf_res {
                    Some(s) if !s.is_empty() => Some(s),
                    _ => query_win32_edit_surrounding_prefix().or(tsf_res),
                }
            } else {
                None
            };
            let (action, client_id) = {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                (
                    st.session
                        .handle_key_down_with_context(vk, mods, preceding_text),
                    st.client_id,
                )
            };

            if let Some(ctx) = pic {
                // SAFETY: `self` implements `ITfCompositionSink`.
                let comp_sink: Option<ITfCompositionSink> = unsafe { self.cast().ok() };
                self.apply_edit_action(ctx, client_id, &action, comp_sink);
            }
            self.update_popup_ui(&action.ui_command);
            self.sync_mode_indicators();
            Ok(BOOL::from(action.eaten))
        })
    }

    fn OnKeyUp(
        &self,
        pic: Option<&ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::core::Result<BOOL> {
        guard_com(|| {
            let vk = disambiguate_shift_vk((wparam.0 & 0xFFFF) as u16, lparam);
            let mods = self.effective_modifiers();
            let (action, client_id) = {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                (st.session.handle_key_up(vk, mods), st.client_id)
            };

            if let Some(ctx) = pic {
                if action.eaten || action.commit_text.is_some() {
                    // SAFETY: `self` implements `ITfCompositionSink`.
                    let comp_sink: Option<ITfCompositionSink> = unsafe { self.cast().ok() };
                    self.apply_edit_action(ctx, client_id, &action, comp_sink);
                }
            }
            self.update_popup_ui(&action.ui_command);
            self.sync_mode_indicators();
            Ok(BOOL::from(action.eaten))
        })
    }

    // Trait signature generated by `windows` crate passes raw GUID pointer to a non-unsafe fn.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn OnPreservedKey(
        &self,
        pic: Option<&ITfContext>,
        rguid: *const GUID,
    ) -> windows::core::Result<BOOL> {
        guard_com(|| {
            if rguid.is_null() {
                return Ok(FALSE);
            }
            // SAFETY: `rguid` was verified non-null.
            let guid = unsafe { *rguid };
            if guid != GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD {
                return Ok(FALSE);
            }

            let (action, client_id) = {
                let mut st = self.state.lock().map_err(|_| Error::from(E_FAIL))?;
                (st.session.toggle_clipboard_popup(), st.client_id)
            };

            if let Some(ctx) = pic {
                // SAFETY: `self` implements `ITfCompositionSink`.
                let comp_sink: Option<ITfCompositionSink> = unsafe { self.cast().ok() };
                self.apply_edit_action(ctx, client_id, &action, comp_sink);
            }
            self.update_popup_ui(&action.ui_command);
            Ok(TRUE)
        })
    }
}

impl ITfCompositionSink_Impl for TactTextService_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        _pcomposition: Option<&ITfComposition>,
    ) -> windows::core::Result<()> {
        guard_com(|| {
            if let Ok(mut comp) = self.composition.lock() {
                comp.composition = None;
            }
            if let Ok(mut st) = self.state.lock() {
                st.session.reset();
            }
            self.update_popup_ui(&UiCommand::Hide);
            Ok(())
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TactTextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Option<&ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: Option<&ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        _pdimfocus: Option<&ITfDocumentMgr>,
        _pdimprevfocus: Option<&ITfDocumentMgr>,
    ) -> windows::core::Result<()> {
        guard_com(|| {
            if let Ok(mut st) = self.state.lock() {
                st.session.reset();
            }
            if let Ok(mut comp) = self.composition.lock() {
                comp.composition = None;
            }
            self.update_popup_ui(&UiCommand::Hide);
            if _pdimfocus.is_some() {
                self.sync_mode_indicators_force();
            }
            Ok(())
        })
    }

    fn OnPushContext(&self, _pic: Option<&ITfContext>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnPopContext(&self, _pic: Option<&ITfContext>) -> windows::core::Result<()> {
        Ok(())
    }
}

impl ITfDisplayAttributeProvider_Impl for TactTextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        Ok(TactEmptyDisplayAttrEnum.into())
    }

    fn GetDisplayAttributeInfo(
        &self,
        _guid: *const GUID,
    ) -> windows::core::Result<ITfDisplayAttributeInfo> {
        Err(Error::from(E_INVALIDARG))
    }
}

fn apply_edit_action_shared(
    composition: &Arc<Mutex<SharedCompositionState>>,
    context: &ITfContext,
    client_id: u32,
    action: &SessionAction,
    comp_sink: Option<ITfCompositionSink>,
) {
    let edit_op = if let Some(ref commit) = action.commit_text {
        Some(EditOp::CommitText {
            text: commit.clone(),
            next_preedit: action.preedit_text.clone(),
            next_caret_pos: action.caret_pos,
            caret_back: action.commit_caret_back,
        })
    } else if !action.preedit_text.is_empty() {
        Some(EditOp::UpdatePreedit {
            preedit: action.preedit_text.clone(),
            caret_pos: action.caret_pos,
        })
    } else {
        let has_comp = composition
            .lock()
            .map(|c| c.composition.is_some())
            .unwrap_or(false);
        if has_comp {
            Some(EditOp::CancelComposition)
        } else {
            None
        }
    };

    let Some(op) = edit_op else {
        return;
    };

    let session: ITfEditSession = TactEditSession {
        context: context.clone(),
        composition: Arc::clone(composition),
        comp_sink,
        op,
    }
    .into();

    // SAFETY: Standard synchronous TSF read-write edit session request.
    unsafe {
        let _ = context.RequestEditSession(client_id, &session, TF_ES_SYNC | TF_ES_READWRITE);
    }
}

enum EditOp {
    UpdatePreedit {
        preedit: String,
        caret_pos: usize,
    },
    CommitText {
        text: String,
        next_preedit: String,
        next_caret_pos: usize,
        caret_back: u8,
    },
    CancelComposition,
}

const SURROUNDING_CONTEXT_MAX_CHARS: usize = 96;
const EM_GETSEL: u32 = 0x00B0;

fn sanitize_surrounding_text(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0')
        .map(|c| match c {
            '\r' | '\n' | '\u{FFFC}' => ' ',
            _ => c,
        })
        .collect();
    let count = cleaned.chars().count();
    if count > SURROUNDING_CONTEXT_MAX_CHARS {
        let drop_cnt = count - SURROUNDING_CONTEXT_MAX_CHARS;
        if let Some((idx, _)) = cleaned.char_indices().nth(drop_cnt) {
            cleaned.drain(..idx);
        }
    }
    cleaned
}

/// Safe same-thread fallback for classic Win32 `Edit` / `RichEdit` controls when TSF's
/// `ITfContext` text store does not expose surrounding text.
fn query_win32_edit_surrounding_prefix() -> Option<String> {
    // SAFETY: Standard read-only UI queries on the focused HWND belonging to the active STA thread.
    unsafe {
        let hwnd = GetFocus();
        if hwnd.0.is_null() {
            return None;
        }
        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf);
        if cls_len <= 0 {
            return None;
        }
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]).to_ascii_lowercase();
        if cls != "edit" && !cls.contains("richedit") {
            return None;
        }
        let text_len = SendMessageW(hwnd, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)).0;
        if text_len <= 0 || text_len > 8192 {
            return None;
        }
        let mut sel_start = 0u32;
        let mut sel_end = 0u32;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            WPARAM((&mut sel_start as *mut u32) as usize),
            LPARAM((&mut sel_end as *mut u32) as isize),
        );
        if sel_start == 0 {
            return None;
        }
        let mut text_buf = vec![0u16; (text_len as usize) + 2];
        let copied = SendMessageW(
            hwnd,
            WM_GETTEXT,
            WPARAM(text_buf.len()),
            LPARAM(text_buf.as_mut_ptr() as isize),
        )
        .0;
        if copied <= 0 {
            return None;
        }
        let end_u16 = (sel_start as usize).min(copied as usize);
        let start_u16 = end_u16.saturating_sub(SURROUNDING_CONTEXT_MAX_CHARS);
        let raw = String::from_utf16_lossy(&text_buf[start_u16..end_u16]);
        Some(sanitize_surrounding_text(&raw))
    }
}

/// Read up to 96 UTF-16 code units immediately preceding the current caret selection
/// using a read-only synchronous TSF edit session (`TF_ES_SYNC | TF_ES_READ`).
fn query_surrounding_prefix(context: &ITfContext, client_id: u32) -> Option<String> {
    let out = Arc::new(Mutex::new(None));
    let session: ITfEditSession = ReadSurroundingEditSession {
        context: context.clone(),
        out: Arc::clone(&out),
    }
    .into();
    // SAFETY: Standard synchronous read-only TSF edit session query; failures are safely ignored.
    unsafe {
        if context
            .RequestEditSession(client_id, &session, TF_ES_SYNC | TF_ES_READ)
            .is_err()
        {
            return None;
        }
    }
    out.lock().ok().and_then(|mut g| g.take())
}

#[implement(ITfEditSession)]
struct ReadSurroundingEditSession {
    context: ITfContext,
    out: Arc<Mutex<Option<String>>>,
}

// SAFETY: `ReadSurroundingEditSession` executes synchronously on the STA TSF thread.
unsafe impl Send for ReadSurroundingEditSession {}

impl ITfEditSession_Impl for ReadSurroundingEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        guard_com(|| {
            let mut selections = [TF_SELECTION::default()];
            let mut fetched = 0u32;
            // SAFETY: Valid edit cookie `ec`; `ManuallyDrop` range is dropped immediately after cloning.
            unsafe {
                if self
                    .context
                    .GetSelection(ec, TF_DEFAULT_SELECTION, &mut selections, &mut fetched)
                    .is_err()
                    || fetched == 0
                {
                    return Ok(());
                }
                let cloned = selections[0].range.as_ref().and_then(|r| r.Clone().ok());
                ManuallyDrop::drop(&mut selections[0].range);
                let Some(probe) = cloned else {
                    return Ok(());
                };
                let _ = probe.Collapse(ec, TF_ANCHOR_START);
                let mut shifted = 0i32;
                if probe
                    .ShiftStart(
                        ec,
                        -(SURROUNDING_CONTEXT_MAX_CHARS as i32),
                        &mut shifted,
                        std::ptr::null(),
                    )
                    .is_err()
                    || shifted >= 0
                {
                    // Guard against synthetic/stub TSF stores (Chrome/Electron/WeChat) whose
                    // virtual text store looks completely empty: preserve in-session context.
                    let mut has_after = false;
                    if let Ok(after_probe) = probe.Clone() {
                        let mut end_shifted = 0i32;
                        if after_probe
                            .ShiftEnd(ec, 1, &mut end_shifted, std::ptr::null())
                            .is_ok()
                            && end_shifted > 0
                        {
                            has_after = true;
                        }
                    }
                    if has_after {
                        if let Ok(mut guard) = self.out.lock() {
                            *guard = Some(String::new());
                        }
                    }
                    return Ok(());
                }
                let mut buf = [0u16; SURROUNDING_CONTEXT_MAX_CHARS];
                let mut cch = 0u32;
                if probe.GetText(ec, 0, &mut buf, &mut cch).is_ok() {
                    let take = (cch as usize).min(buf.len());
                    let raw = String::from_utf16_lossy(&buf[..take]);
                    let sanitized = sanitize_surrounding_text(&raw);
                    if let Ok(mut guard) = self.out.lock() {
                        *guard = Some(sanitized);
                    }
                }
            }
            Ok(())
        })
    }
}

/// Atomic TSF `ITfEditSession` manipulating `ITfComposition` and `ITfInsertAtSelection`.
#[implement(ITfEditSession)]
struct TactEditSession {
    context: ITfContext,
    composition: Arc<Mutex<SharedCompositionState>>,
    comp_sink: Option<ITfCompositionSink>,
    op: EditOp,
}

// SAFETY: `TactEditSession` is created and executed synchronously on the STA TSF thread.
unsafe impl Send for TactEditSession {}

impl ITfEditSession_Impl for TactEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        guard_com(|| match &self.op {
            EditOp::UpdatePreedit { preedit, caret_pos } => {
                self.do_update_preedit(ec, preedit, *caret_pos)
            }
            EditOp::CommitText {
                text,
                next_preedit,
                next_caret_pos,
                caret_back,
            } => self.do_commit_text(ec, text, next_preedit, *next_caret_pos, *caret_back),
            EditOp::CancelComposition => self.do_cancel_composition(ec),
        })
    }
}

impl TactEditSession {
    fn do_update_preedit(
        &self,
        ec: u32,
        preedit: &str,
        caret_pos: usize,
    ) -> windows::core::Result<()> {
        let utf16: Vec<u16> = preedit.encode_utf16().collect();
        let mut clamped_caret = caret_pos.min(preedit.len());
        while clamped_caret > 0 && !preedit.is_char_boundary(clamped_caret) {
            clamped_caret -= 1;
        }
        let utf16_caret = preedit[..clamped_caret].encode_utf16().count() as i32;
        let mut comp_guard = self.composition.lock().map_err(|_| Error::from(E_FAIL))?;

        if comp_guard.composition.is_none() {
            if let Ok(insert_at_sel) = self.context.cast::<ITfInsertAtSelection>() {
                // SAFETY: Querying insertion range and starting a TSF composition under valid edit cookie `ec`.
                unsafe {
                    if let Ok(range) =
                        insert_at_sel.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[])
                    {
                        if let Ok(ctx_comp) = self.context.cast::<ITfContextComposition>() {
                            let comp = match &self.comp_sink {
                                Some(sink) => ctx_comp.StartComposition(ec, &range, sink)?,
                                None => ctx_comp.StartComposition(ec, &range, None)?,
                            };
                            comp_guard.composition = Some(comp);
                        }
                    }
                }
            }
        }

        if let Some(ref comp) = comp_guard.composition {
            // SAFETY: Updating active composition range text and caret selection under edit cookie `ec`.
            unsafe {
                let range = comp.GetRange()?;
                range.SetText(ec, 0, &utf16)?;
                if let Some(rc) = query_range_rect(&self.context, ec, &range) {
                    comp_guard.last_caret_rect = Some(rc);
                }
                if let Ok(caret_range) = range.Clone() {
                    let _ = caret_range.Collapse(ec, TF_ANCHOR_START);
                    let mut shifted = 0i32;
                    let _ = caret_range.ShiftStart(ec, utf16_caret, &mut shifted, std::ptr::null());
                    let _ = caret_range.Collapse(ec, TF_ANCHOR_START);
                    let mut selection = [TF_SELECTION {
                        range: ManuallyDrop::new(Some(caret_range)),
                        style: TF_SELECTIONSTYLE {
                            ase: TF_AE_NONE,
                            fInterimChar: FALSE,
                        },
                    }];
                    let _ = self.context.SetSelection(ec, &selection);
                    ManuallyDrop::drop(&mut selection[0].range);
                } else {
                    collapse_and_select(&self.context, ec, &range);
                }
            }
        }
        Ok(())
    }

    fn do_commit_text(
        &self,
        ec: u32,
        text: &str,
        next_preedit: &str,
        next_caret_pos: usize,
        caret_back: u8,
    ) -> windows::core::Result<()> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let mut comp_guard = self.composition.lock().map_err(|_| Error::from(E_FAIL))?;
        let effective_back = if next_preedit.is_empty() {
            caret_back
        } else {
            0
        };

        if let Some(comp) = comp_guard.composition.take() {
            // SAFETY: Replacing composition range with committed UTF-16 text and ending composition.
            unsafe {
                let range = comp.GetRange()?;
                range.SetText(ec, 0, &utf16)?;
                if let Some(rc) = query_range_rect(&self.context, ec, &range) {
                    comp_guard.last_caret_rect = Some(rc);
                }
                collapse_and_select_with_back(&self.context, ec, &range, effective_back);
                let _ = comp.EndComposition(ec);
            }
        } else if let Ok(insert_at_sel) = self.context.cast::<ITfInsertAtSelection>() {
            // Direct insertion at selection (used for English mode & E2EE Clipboard Popup commits).
            // SAFETY: Inserting UTF-16 text directly via `ITfInsertAtSelection::InsertTextAtSelection`.
            unsafe {
                let range = insert_at_sel.InsertTextAtSelection(
                    ec,
                    INSERT_TEXT_AT_SELECTION_FLAGS(0),
                    &utf16,
                )?;
                if let Some(rc) = query_range_rect(&self.context, ec, &range) {
                    comp_guard.last_caret_rect = Some(rc);
                }
                collapse_and_select_with_back(&self.context, ec, &range, effective_back);
            }
        }

        drop(comp_guard);

        if !next_preedit.is_empty() {
            self.do_update_preedit(ec, next_preedit, next_caret_pos)?;
        }
        Ok(())
    }

    fn do_cancel_composition(&self, ec: u32) -> windows::core::Result<()> {
        let mut comp_guard = self.composition.lock().map_err(|_| Error::from(E_FAIL))?;
        if let Some(comp) = comp_guard.composition.take() {
            // SAFETY: Clearing and ending active composition cleanly.
            unsafe {
                if let Ok(range) = comp.GetRange() {
                    let _ = range.SetText(ec, 0, &[]);
                    collapse_and_select(&self.context, ec, &range);
                }
                let _ = comp.EndComposition(ec);
            }
        }
        Ok(())
    }
}

unsafe fn collapse_and_select(
    context: &ITfContext,
    ec: u32,
    range: &windows::Win32::UI::TextServices::ITfRange,
) {
    collapse_and_select_with_back(context, ec, range, 0);
}

unsafe fn collapse_and_select_with_back(
    context: &ITfContext,
    ec: u32,
    range: &windows::Win32::UI::TextServices::ITfRange,
    caret_back: u8,
) {
    let _ = range.Collapse(ec, TF_ANCHOR_END);
    if caret_back > 0 {
        let mut shifted = 0i32;
        let _ = range.ShiftStart(ec, -(caret_back as i32), &mut shifted, std::ptr::null());
        let _ = range.Collapse(ec, TF_ANCHOR_START);
    }
    let mut selection = [TF_SELECTION {
        range: ManuallyDrop::new(Some(range.clone())),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_NONE,
            fInterimChar: FALSE,
        },
    }];
    let _ = context.SetSelection(ec, &selection);
    ManuallyDrop::drop(&mut selection[0].range);
}

unsafe fn query_range_rect(
    context: &ITfContext,
    ec: u32,
    range: &windows::Win32::UI::TextServices::ITfRange,
) -> Option<RECT> {
    let view = context.GetActiveView().ok()?;
    let mut rc = RECT::default();
    let mut clipped = FALSE;
    view.GetTextExt(ec, range, &mut rc, &mut clipped).ok()?;
    if rc.right > rc.left || rc.bottom > rc.top {
        Some(rc)
    } else {
        None
    }
}

fn disambiguate_shift_vk(vk: u16, lparam: LPARAM) -> u16 {
    if vk != VK_SHIFT.0 {
        return vk;
    }
    let scancode = ((lparam.0 as usize >> 16) & 0xFF) as u32;
    if scancode == 0 {
        return vk;
    }
    // SAFETY: Standard Win32 stateless scan-code translation.
    let mapped = unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) };
    if mapped != 0 {
        mapped as u16
    } else {
        vk
    }
}

fn poll_win32_modifiers() -> KeyModifiers {
    // SAFETY: `GetKeyState` reads thread message-queue key status safely without side effects.
    unsafe {
        let shift = (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0;
        let ctrl = (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0;
        let alt = (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0;
        let caps_lock = (GetKeyState(i32::from(VK_CAPITAL.0)) as u16 & 0x0001) != 0;
        KeyModifiers {
            shift,
            ctrl,
            alt,
            caps_lock,
        }
    }
}

fn sync_mode_indicators_shared(state_arc: &Arc<Mutex<ServiceState>>) {
    sync_mode_indicators_shared_ex(state_arc, false);
}

fn sync_mode_indicators_shared_ex(state_arc: &Arc<Mutex<ServiceState>>, force: bool) {
    let (mode, thread_mgr, client_id, langbar_ctrl, should_sync_compartments) = {
        let Ok(mut st) = state_arc.lock() else {
            return;
        };
        let mode = st.session.mode();
        let changed = force || st.last_synced_mode != Some(mode);
        if changed {
            st.last_synced_mode = Some(mode);
        }
        (
            mode,
            st.thread_mgr.clone(),
            st.client_id,
            st.langbar_ctrl.as_ref().map(Arc::clone),
            changed,
        )
    };

    if let Some(ctrl) = langbar_ctrl {
        if force {
            ctrl.force_refresh(mode);
        } else {
            ctrl.set_mode(mode);
        }
    }

    if should_sync_compartments {
        if let Some(tm) = thread_mgr {
            sync_tsf_compartments(&tm, client_id, mode);
        }
    }
}

fn sync_tsf_compartments(tm: &ITfThreadMgr, client_id: u32, mode: InputMode) {
    // SAFETY: Standard TSF compartment updates on live `ITfThreadMgr`.
    unsafe {
        let Ok(comp_mgr) = tm.cast::<ITfCompartmentMgr>() else {
            return;
        };
        if let Ok(open_comp) = comp_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) {
            let val = VARIANT::from(1i32);
            let _ = open_comp.SetValue(client_id, &val);
        }
        if let Ok(conv_comp) =
            comp_mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)
        {
            let conv_bits = match mode {
                InputMode::Chinese => {
                    (TF_CONVERSIONMODE_NATIVE | TF_CONVERSIONMODE_FULLSHAPE) as i32
                }
                InputMode::English => TF_CONVERSIONMODE_ALPHANUMERIC as i32,
            };
            let val = VARIANT::from(conv_bits);
            let _ = conv_comp.SetValue(client_id, &val);
        }
    }
}

fn guard_com<T, F>(f: F) -> windows::core::Result<T>
where
    F: FnOnce() -> windows::core::Result<T>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => Err(Error::from(E_FAIL)),
    }
}
