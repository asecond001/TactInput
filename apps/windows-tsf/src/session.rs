//! Win32 virtual-key session controller bridging TSF key events, out-of-process
//! `windows-ime-engine` RPC (with seamless fallback), the pure-Win32 Named Pipe
//! clipboard client, and Direct2D popup view models.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tact_core::ime::{
    CandidateCommitOutcome, ImeConfig, InputContext, InputEngine, InputMode, KeyCode, KeyEvent,
    LayeredDictionary, PinyinEngineV2, PunctuationMapper, ShiftToggleMode,
};
use tact_core::ipc::{HostPassthroughEvent, ImeClientHints, ImeEngineAction, ImeKeyModifiers};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LSHIFT, VK_NEXT, VK_OEM_1,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RSHIFT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP, VK_V,
};

use crate::engine_client::{current_host_process_basename, ImeBackend};
use crate::hot_reload::HotReloadWatcher;
use crate::pipe_client::{ClipboardSnapshot, ClipboardSource, PipeClient};
use crate::ui::model::{CandidateViewModel, ClipboardViewModel, UiCommand};

const REMOTE_RETRY_COOLDOWN: Duration = Duration::from_secs(2);

/// Maximum number of clipboard entries displayed in the floating popup (`1..=9`).
pub const MAX_CLIPBOARD_POPUP_ITEMS: usize = 9;

/// Modifier key state queried at keystroke time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps_lock: bool,
}

/// Currently active floating popup mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePopup {
    None,
    Candidates,
    Clipboard,
}

/// Structured result of handling a key event or UI click inside [`ImeSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAction {
    /// Whether TSF should consume (`*pfEaten = TRUE`) this key event.
    pub eaten: bool,
    /// Text to commit into the host document via `ITfInsertAtSelection` / composition end.
    pub commit_text: Option<String>,
    /// Number of UTF-16 code units to step backward inside `commit_text` (e.g. `1` for `"“”"`).
    pub commit_caret_back: u8,
    /// Current preedit composition string (empty means no active composition).
    pub preedit_text: String,
    /// Caret position as UTF-8 byte offset within `preedit_text`.
    pub caret_pos: usize,
    /// Direct2D popup UI update command.
    pub ui_command: UiCommand,
}

impl SessionAction {
    fn pass_through(preedit_text: String, caret_pos: usize, ui_command: UiCommand) -> Self {
        Self {
            eaten: false,
            commit_text: None,
            commit_caret_back: 0,
            preedit_text,
            caret_pos,
            ui_command,
        }
    }
}

impl From<KeyModifiers> for ImeKeyModifiers {
    fn from(m: KeyModifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.ctrl,
            alt: m.alt,
            caps_lock: m.caps_lock,
        }
    }
}

struct RemoteSessionState {
    client: Arc<dyn ImeBackend>,
    hints: ImeClientHints,
    context: InputContext,
    fallback_engine: Option<Box<PinyinEngineV2>>,
    fallback_config: ImeConfig,
    degraded_until: Option<Instant>,
}

impl RemoteSessionState {
    fn ensure_fallback_engine(&mut self) -> &mut PinyinEngineV2 {
        if self.fallback_engine.is_none() {
            let mut watcher = HotReloadWatcher::default_paths();
            let (cfg, dict) = watcher.load_initial();
            self.fallback_config = cfg.clone();
            let mut engine = PinyinEngineV2::with_layered_dict(dict, cfg);
            if engine.mode() != self.hints.mode {
                engine.set_mode(self.hints.mode);
            }
            self.fallback_engine = Some(Box::new(engine));
        }
        self.fallback_engine.as_mut().expect("initialized above")
    }

    fn should_use_fallback(&self) -> bool {
        if self
            .fallback_engine
            .as_ref()
            .is_some_and(|e| e.has_active_composition())
        {
            return true;
        }
        self.degraded_until.is_some_and(|t| Instant::now() < t)
    }
}

enum EngineBackend {
    InProcess {
        engine: Box<PinyinEngineV2>,
        hot_reload: Option<HotReloadWatcher>,
        last_user_dict_version: u64,
    },
    Remote(RemoteSessionState),
}

fn empty_input_context() -> InputContext {
    InputContext {
        mode: InputMode::Chinese,
        preedit: String::new(),
        segmented_preedit: String::new(),
        caret_pos: 0,
        candidates: Vec::new(),
        page_index: 0,
        total_pages: 0,
        has_next_page: false,
        has_prev_page: false,
    }
}

/// Stateful per-processor session coordinating Pinyin composition and E2EE clipboard history popup.
pub struct ImeSession {
    backend: EngineBackend,
    clipboard_source: Arc<dyn ClipboardSource>,
    active_popup: ActivePopup,
    selected_candidate: usize,
    clipboard_snapshot: Option<ClipboardSnapshot>,
    selected_clipboard: usize,
    shift_tap_pending: bool,
    pending_passthrough: Option<HostPassthroughEvent>,
    host_app: Option<String>,
}

impl Default for ImeSession {
    fn default() -> Self {
        Self::new(Arc::new(PipeClient::default_daemon()))
    }
}

impl ImeSession {
    /// Construct an isolated session backed by the built-in dictionary and given IPC/clipboard source.
    pub fn new(clipboard_source: Arc<dyn ClipboardSource>) -> Self {
        let host_app = current_host_process_basename();
        let mut engine = PinyinEngineV2::new_builtin();
        engine.set_host_app(host_app.as_deref());
        Self {
            backend: EngineBackend::InProcess {
                engine: Box::new(engine),
                hot_reload: None,
                last_user_dict_version: 0,
            },
            clipboard_source,
            active_popup: ActivePopup::None,
            selected_candidate: 0,
            clipboard_snapshot: None,
            selected_clipboard: 0,
            shift_tap_pending: false,
            pending_passthrough: None,
            host_app,
        }
    }

    /// Construct an in-process session backed by disk `TACTDICT v2` layers and hot-reload polling.
    pub fn with_hot_reload(
        clipboard_source: Arc<dyn ClipboardSource>,
        mut watcher: HotReloadWatcher,
    ) -> Self {
        let host_app = current_host_process_basename();
        let (config, dict) = watcher.load_initial();
        let mut engine = PinyinEngineV2::with_layered_dict(dict, config);
        engine.set_host_app(host_app.as_deref());
        let mut last_ver = 0;
        if let Some(delta) = clipboard_source.query_user_dict_delta(0, 128) {
            last_ver = delta.current_version;
            engine.merge_user_dict_delta(&delta);
        }
        Self {
            backend: EngineBackend::InProcess {
                engine: Box::new(engine),
                hot_reload: Some(watcher),
                last_user_dict_version: last_ver,
            },
            clipboard_source,
            active_popup: ActivePopup::None,
            selected_candidate: 0,
            clipboard_snapshot: None,
            selected_clipboard: 0,
            shift_tap_pending: false,
            pending_passthrough: None,
            host_app,
        }
    }

    /// Construct a production thin-client session delegating Pinyin decoding to out-of-process
    /// `windows-ime-engine` (with seamless fallback if the engine EXE is temporarily absent).
    pub fn with_remote_engine(
        clipboard_source: Arc<dyn ClipboardSource>,
        client: Arc<dyn ImeBackend>,
    ) -> Self {
        Self {
            backend: EngineBackend::Remote(RemoteSessionState {
                client,
                hints: ImeClientHints::default(),
                context: empty_input_context(),
                fallback_engine: None,
                fallback_config: ImeConfig::default(),
                degraded_until: None,
            }),
            clipboard_source,
            active_popup: ActivePopup::None,
            selected_candidate: 0,
            clipboard_snapshot: None,
            selected_clipboard: 0,
            shift_tap_pending: false,
            pending_passthrough: None,
            host_app: current_host_process_basename(),
        }
    }

    /// Override the detected host application basename (useful for headless tests).
    pub fn set_host_app(&mut self, host_app: Option<String>) {
        self.host_app = host_app;
        if let EngineBackend::InProcess { ref mut engine, .. } = self.backend {
            engine.set_host_app(self.host_app.as_deref());
        }
    }

    /// Replace the clipboard/daemon IPC source (e.g., to point at a test Named Pipe).
    pub fn set_clipboard_source(&mut self, source: Arc<dyn ClipboardSource>) {
        self.clipboard_source = source;
    }

    /// Update IME runtime configuration immediately (for settings/hot-reload tests).
    pub fn update_config(&mut self, config: ImeConfig) {
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => engine.update_config(config),
            EngineBackend::Remote(r) => {
                r.fallback_config = config.clone();
                if let Some(ref mut fb) = r.fallback_engine {
                    fb.update_config(config);
                }
            }
        }
        self.sync_candidate_popup_state();
    }

    /// Swap the underlying layered dictionary immediately (for hot-reload tests).
    pub fn set_layered_dict(&mut self, dict: Arc<LayeredDictionary>) {
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => engine.set_layered_dict(dict),
            EngineBackend::Remote(r) => {
                if let Some(ref mut fb) = r.fallback_engine {
                    fb.set_layered_dict(dict);
                }
            }
        }
        self.sync_candidate_popup_state();
    }

    /// Current active IME runtime configuration.
    pub fn config(&self) -> &ImeConfig {
        match &self.backend {
            EngineBackend::InProcess { engine, .. } => engine.config(),
            EngineBackend::Remote(r) => {
                if let Some(ref fb) = r.fallback_engine {
                    fb.config()
                } else {
                    &r.fallback_config
                }
            }
        }
    }

    /// Whether Chinese fullwidth punctuation mapping is currently enabled (`Ctrl+.` toggles this).
    pub fn is_chinese_punctuation(&self) -> bool {
        self.current_hints().chinese_punctuation
    }

    /// Poll `ime_config.json`, `dicts_active.json`, and daemon deltas, or refresh out-of-process hints.
    pub fn on_focus_gained(&mut self) {
        self.pending_passthrough = None;
        self.shift_tap_pending = false;
        let host_app = self.host_app.clone();
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => {
                engine.notify_host_context_break();
                engine.set_host_app(host_app.as_deref());
                self.poll_hot_reload(false);
                self.sync_remote_user_dict_delta();
            }
            EngineBackend::Remote(r) => {
                r.degraded_until = None;
                let fb_busy = r
                    .fallback_engine
                    .as_ref()
                    .is_some_and(|e| e.has_active_composition());
                if !fb_busy {
                    if let Ok(hints) = r.client.focus_gained(host_app) {
                        r.hints = hints;
                        r.context.mode = hints.mode;
                        r.fallback_engine = None;
                    }
                }
            }
        }
    }

    /// Whether TSF `OnKeyDown` should query up to 16 chars of surrounding host text before
    /// the caret (true only when starting a new Chinese composition from idle).
    pub fn should_query_surrounding_context(&self, vk: u16, modifiers: KeyModifiers) -> bool {
        if self.active_popup != ActivePopup::None || modifiers.ctrl || modifiers.alt {
            return false;
        }
        let hints = self.current_hints();
        hints.mode == InputMode::Chinese && !hints.has_composition && (0x41..=0x5A).contains(&vk)
    }

    /// Force an immediate disk metadata check on `hot_reload` watcher (when attached).
    pub fn force_hot_reload(&mut self) -> bool {
        self.poll_hot_reload(true)
    }

    fn current_hints(&self) -> ImeClientHints {
        match &self.backend {
            EngineBackend::InProcess { engine, .. } => engine_hints(engine),
            EngineBackend::Remote(r) => {
                if let Some(ref fb) = r.fallback_engine {
                    if fb.has_active_composition() || r.degraded_until.is_some() {
                        return engine_hints(fb);
                    }
                }
                r.hints
            }
        }
    }

    fn poll_hot_reload(&mut self, force: bool) -> bool {
        let EngineBackend::InProcess {
            engine, hot_reload, ..
        } = &mut self.backend
        else {
            return false;
        };
        let Some(ref mut watcher) = hot_reload else {
            return false;
        };
        let update = if force {
            watcher.force_check()
        } else {
            watcher.poll_if_due()
        };
        let Some(upd) = update else {
            return false;
        };
        if let Some(cfg) = upd.new_config {
            engine.update_config(cfg);
        }
        if let Some(dict) = upd.new_dict {
            engine.set_layered_dict(dict);
        }
        self.sync_candidate_popup_state();
        true
    }

    fn sync_remote_user_dict_delta(&mut self) {
        let EngineBackend::InProcess {
            engine,
            last_user_dict_version,
            ..
        } = &mut self.backend
        else {
            return;
        };
        if let Some(delta) = self
            .clipboard_source
            .query_user_dict_delta(*last_user_dict_version, 64)
        {
            if delta.current_version > *last_user_dict_version {
                *last_user_dict_version = delta.current_version;
            }
            if !delta.entries.is_empty() {
                engine.merge_user_dict_delta(&delta);
            }
        }
    }

    fn flush_commit_side_effects(&mut self, had_commit: bool) {
        let rec = match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => engine.take_last_commit(),
            EngineBackend::Remote(r) => r
                .fallback_engine
                .as_mut()
                .and_then(|fb| fb.take_last_commit()),
        };
        if let Some(record) = rec {
            self.clipboard_source.record_ime_commit(&record);
        }
        if had_commit && matches!(self.backend, EngineBackend::InProcess { .. }) {
            self.poll_hot_reload(false);
            self.sync_remote_user_dict_delta();
        }
    }

    /// Current active input mode (`Chinese` or `English`).
    pub fn mode(&self) -> InputMode {
        self.current_hints().mode
    }

    /// Explicitly switch input mode.
    pub fn set_mode(&mut self, mode: InputMode) {
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => engine.set_mode(mode),
            EngineBackend::Remote(r) => {
                if let Ok(act) = r.client.set_mode(mode) {
                    r.hints = act.hints;
                    r.context = act.context;
                } else {
                    r.hints.mode = mode;
                    r.hints.has_composition = false;
                    r.hints.is_inline_english = false;
                    r.context = empty_input_context();
                    r.context.mode = mode;
                }
                if let Some(ref mut fb) = r.fallback_engine {
                    fb.set_mode(mode);
                }
            }
        }
        self.selected_candidate = 0;
        if self.active_popup == ActivePopup::Candidates {
            self.active_popup = ActivePopup::None;
        }
    }

    /// Current active popup state.
    pub fn active_popup(&self) -> ActivePopup {
        self.active_popup
    }

    /// Current underlying Pinyin engine context snapshot.
    pub fn context(&self) -> InputContext {
        match &self.backend {
            EngineBackend::InProcess { engine, .. } => engine.context(),
            EngineBackend::Remote(r) => {
                if let Some(ref fb) = r.fallback_engine {
                    if fb.has_active_composition() {
                        return fb.context();
                    }
                }
                r.context.clone()
            }
        }
    }

    /// Current UI command reflecting session state.
    pub fn current_ui_command(&self) -> UiCommand {
        match self.active_popup {
            ActivePopup::Clipboard => {
                if let Some(snap) = &self.clipboard_snapshot {
                    let theme = self.current_hints().candidate_ui.theme;
                    UiCommand::ShowClipboard(ClipboardViewModel::from_snapshot_with_theme(
                        snap,
                        self.selected_clipboard,
                        theme,
                    ))
                } else {
                    UiCommand::Hide
                }
            }
            ActivePopup::Candidates => {
                let ctx = self.context();
                if ctx.preedit.is_empty() {
                    UiCommand::Hide
                } else {
                    let ui = self.current_hints().candidate_ui;
                    UiCommand::ShowCandidates(CandidateViewModel::from_context_with_ui(
                        &ctx,
                        self.selected_candidate,
                        ui,
                    ))
                }
            }
            ActivePopup::None => UiCommand::Hide,
        }
    }

    /// Reset active composition and hide any popup (e.g., on focus loss or composition termination).
    pub fn reset(&mut self) -> SessionAction {
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => {
                engine.reset_focus_context();
                self.pending_passthrough = None;
            }
            EngineBackend::Remote(r) => {
                if r.hints.has_composition {
                    let _ = r.client.reset();
                } else {
                    self.pending_passthrough = Some(HostPassthroughEvent::BreakContext);
                }
                r.hints.has_composition = false;
                r.hints.is_inline_english = false;
                r.context = empty_input_context();
                r.context.mode = r.hints.mode;
                if let Some(ref mut fb) = r.fallback_engine {
                    fb.reset_focus_context();
                }
            }
        }
        self.selected_candidate = 0;
        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;
        self.shift_tap_pending = false;
        SessionAction {
            eaten: false,
            commit_text: None,
            commit_caret_back: 0,
            preedit_text: String::new(),
            caret_pos: 0,
            ui_command: UiCommand::Hide,
        }
    }

    /// Toggle the E2EE Clipboard History floating popup (`Ctrl+Shift+V`).
    pub fn toggle_clipboard_popup(&mut self) -> SessionAction {
        self.shift_tap_pending = false;
        if self.active_popup == ActivePopup::Clipboard {
            let ctx = self.context();
            self.active_popup = if ctx.preedit.is_empty() {
                ActivePopup::None
            } else {
                ActivePopup::Candidates
            };
            self.clipboard_snapshot = None;
            self.selected_clipboard = 0;
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: ctx.preedit,
                caret_pos: ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }

        // Clear any pending composition before opening clipboard history so committed
        // clipboard text inserts cleanly at the host caret.
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => engine.reset(),
            EngineBackend::Remote(r) => {
                if r.hints.has_composition {
                    let _ = r.client.reset();
                }
                r.hints.has_composition = false;
                r.hints.is_inline_english = false;
                r.context = empty_input_context();
                r.context.mode = r.hints.mode;
                if let Some(ref mut fb) = r.fallback_engine {
                    fb.reset();
                }
            }
        }
        self.selected_candidate = 0;

        let snapshot = self
            .clipboard_source
            .fetch_snapshot(MAX_CLIPBOARD_POPUP_ITEMS);
        self.selected_clipboard = 0;
        self.active_popup = ActivePopup::Clipboard;
        let theme = self.current_hints().candidate_ui.theme;
        let vm =
            ClipboardViewModel::from_snapshot_with_theme(&snapshot, self.selected_clipboard, theme);
        self.clipboard_snapshot = Some(snapshot);

        SessionAction {
            eaten: true,
            commit_text: None,
            commit_caret_back: 0,
            preedit_text: String::new(),
            caret_pos: 0,
            ui_command: UiCommand::ShowClipboard(vm),
        }
    }

    /// Side-effect-free prediction for TSF `ITfKeyEventSink::OnTestKeyDown` (zero IPC).
    pub fn would_eat_key_down(&self, vk: u16, modifiers: KeyModifiers) -> bool {
        if is_clipboard_hotkey(vk, modifiers) {
            return true;
        }

        if is_shift_vk(vk) {
            return false;
        }

        if self.active_popup == ActivePopup::Clipboard {
            return match vk {
                0x31..=0x39 => true,
                v if v == VK_RETURN.0
                    || v == VK_SPACE.0
                    || v == VK_ESCAPE.0
                    || v == VK_UP.0
                    || v == VK_DOWN.0
                    || v == VK_LEFT.0
                    || v == VK_RIGHT.0 =>
                {
                    true
                }
                _ => false,
            };
        }

        let hints = self.current_hints();
        if modifiers.ctrl || modifiers.alt {
            if hints.shift_toggle_mode == ShiftToggleMode::CtrlSpaceOnly
                && vk == VK_SPACE.0
                && modifiers.ctrl
                && !modifiers.shift
                && !modifiers.alt
            {
                return true;
            }
            return is_toggle_punctuation_hotkey(vk, modifiers);
        }

        if hints.mode == InputMode::English {
            return matches!(vk, 0x41..=0x5A) || vk == VK_SPACE.0;
        }

        if hints.has_composition && (vk == VK_SPACE.0 || vk == VK_DOWN.0 || vk == VK_UP.0) {
            return true;
        }
        translate_chinese_vk(
            vk,
            modifiers,
            hints.has_composition,
            hints.is_inline_english,
            hints.inline_capital_english,
            hints.minus_equal_paging,
        )
        .is_some()
    }

    /// Observe an uneaten keystroke during TSF `OnTestKeyDown` (zero IPC) so standalone
    /// `Shift` tap arming/cancellation and idle host characters (`3.14`, `Backspace`, etc.)
    /// work accurately in real TSF hosts where `OnKeyDown` is skipped when `!pfEaten`.
    pub fn observe_passthrough_key_down(&mut self, vk: u16, modifiers: KeyModifiers) {
        if is_shift_vk(vk) {
            let toggle_mode = self.current_hints().shift_toggle_mode;
            self.shift_tap_pending =
                !modifiers.ctrl && !modifiers.alt && is_shift_toggle_vk(vk, toggle_mode);
            return;
        }

        // Any other key cancels a standalone Shift tap.
        self.shift_tap_pending = false;

        if let Some(ev) =
            classify_host_passthrough_event(vk, modifiers, self.current_hints().has_composition)
        {
            self.pending_passthrough = Some(ev);
        }
    }

    /// Process a Win32 key-down event (`ITfKeyEventSink::OnKeyDown`).
    pub fn handle_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        self.handle_key_down_with_context(vk, modifiers, None)
    }

    /// Process a Win32 key-down event with optional host surrounding text preceding the caret.
    pub fn handle_key_down_with_context(
        &mut self,
        vk: u16,
        modifiers: KeyModifiers,
        preceding_text: Option<String>,
    ) -> SessionAction {
        if is_clipboard_hotkey(vk, modifiers) {
            self.pending_passthrough = None;
            return self.toggle_clipboard_popup();
        }

        if is_shift_vk(vk) {
            let toggle_mode = self.current_hints().shift_toggle_mode;
            if !modifiers.ctrl && !modifiers.alt && is_shift_toggle_vk(vk, toggle_mode) {
                self.shift_tap_pending = true;
            }
            if let EngineBackend::Remote(ref mut r) = self.backend {
                if !r.should_use_fallback() {
                    let _ = r.client.key_down(vk, modifiers.into(), None, None);
                }
            }
            let ctx = self.context();
            return SessionAction::pass_through(
                ctx.preedit,
                ctx.caret_pos,
                self.current_ui_command(),
            );
        }

        // Any other key cancels a standalone Shift tap.
        self.shift_tap_pending = false;

        if self.active_popup == ActivePopup::Clipboard {
            self.pending_passthrough = None;
            return self.handle_clipboard_key_down(vk, modifiers);
        }

        let pending_passthrough = self.pending_passthrough.take();

        let remote_action = match &mut self.backend {
            EngineBackend::InProcess { .. } => None,
            EngineBackend::Remote(r) => {
                if r.should_use_fallback() {
                    None
                } else {
                    match r.client.key_down(
                        vk,
                        modifiers.into(),
                        pending_passthrough,
                        preceding_text.clone(),
                    ) {
                        Ok(act) => Some(act),
                        Err(_) => {
                            r.degraded_until = Some(Instant::now() + REMOTE_RETRY_COOLDOWN);
                            None
                        }
                    }
                }
            }
        };

        if let Some(act) = remote_action {
            return self.finish_remote_action(act);
        }

        if let Some(ev) = pending_passthrough {
            self.with_local_engine_mut(|engine| engine.apply_host_passthrough(ev));
        }
        if let Some(ref ctx_text) = preceding_text {
            self.with_local_engine_mut(|engine| engine.set_surrounding_context(ctx_text));
        }

        if self.current_hints().shift_toggle_mode == ShiftToggleMode::CtrlSpaceOnly
            && vk == VK_SPACE.0
            && modifiers.ctrl
            && !modifiers.shift
            && !modifiers.alt
        {
            let res = self.with_local_engine_mut(|engine| {
                engine.process_key(KeyEvent::simple(KeyCode::ShiftToggle))
            });
            self.selected_candidate = 0;
            self.sync_candidate_popup_state();
            self.flush_commit_side_effects(res.committed.is_some());
            let ctx = self.context();
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                commit_caret_back: 0,
                preedit_text: ctx.preedit,
                caret_pos: ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }

        if is_toggle_punctuation_hotkey(vk, modifiers) {
            let res = self.with_local_engine_mut(|engine| {
                engine.process_key(KeyEvent::simple(KeyCode::TogglePunctuation))
            });
            let ctx = self.context();
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                commit_caret_back: 0,
                preedit_text: ctx.preedit,
                caret_pos: ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }

        if modifiers.ctrl || modifiers.alt {
            let ctx = self.context();
            return SessionAction::pass_through(
                ctx.preedit,
                ctx.caret_pos,
                self.current_ui_command(),
            );
        }

        if self.mode() == InputMode::English {
            return self.handle_english_key_down(vk, modifiers);
        }

        self.handle_chinese_key_down(vk, modifiers)
    }

    /// Side-effect-free prediction for TSF `ITfKeyEventSink::OnTestKeyUp`.
    pub fn would_eat_key_up(&self, vk: u16, _modifiers: KeyModifiers) -> bool {
        let toggle_mode = self.current_hints().shift_toggle_mode;
        is_shift_toggle_vk(vk, toggle_mode) && self.shift_tap_pending
    }

    /// Process a Win32 key-up event (`ITfKeyEventSink::OnKeyUp`) for standalone Shift EN/ZH toggle.
    pub fn handle_key_up(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        let toggle_mode = self.current_hints().shift_toggle_mode;
        if is_shift_toggle_vk(vk, toggle_mode) && self.shift_tap_pending {
            self.shift_tap_pending = false;
            if let EngineBackend::Remote(ref mut r) = self.backend {
                if !r.should_use_fallback() {
                    if let Ok(act) = r.client.key_up(vk, modifiers.into(), true) {
                        return self.finish_remote_action(act);
                    }
                    r.degraded_until = Some(Instant::now() + REMOTE_RETRY_COOLDOWN);
                }
            }
            let res = self.with_local_engine_mut(|engine| {
                engine.process_key(KeyEvent::simple(KeyCode::ShiftToggle))
            });
            self.selected_candidate = 0;
            self.sync_candidate_popup_state();
            self.flush_commit_side_effects(res.committed.is_some());
            let ctx = self.context();
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                commit_caret_back: 0,
                preedit_text: ctx.preedit,
                caret_pos: ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }
        let ctx = self.context();
        SessionAction::pass_through(ctx.preedit, ctx.caret_pos, self.current_ui_command())
    }

    /// Select and commit a candidate by 0-based page index (triggered by mouse click on popup).
    pub fn select_candidate_index(&mut self, index_on_page: usize) -> SessionAction {
        if let EngineBackend::Remote(ref mut r) = self.backend {
            if !r.should_use_fallback() {
                if let Ok(act) = r.client.select_candidate(index_on_page) {
                    return self.finish_remote_action(act);
                }
                r.degraded_until = Some(Instant::now() + REMOTE_RETRY_COOLDOWN);
            }
        }
        let committed = self.with_local_engine_mut(|engine| engine.commit_candidate(index_on_page));
        self.selected_candidate = 0;
        self.sync_candidate_popup_state();
        self.flush_commit_side_effects(committed.is_some());
        let ctx = self.context();
        SessionAction {
            eaten: committed.is_some(),
            commit_text: committed,
            commit_caret_back: 0,
            preedit_text: ctx.preedit,
            caret_pos: ctx.caret_pos,
            ui_command: self.current_ui_command(),
        }
    }

    /// Select and commit a clipboard history entry by 0-based index (triggered by mouse click or digit).
    pub fn select_clipboard_index(&mut self, index: usize) -> SessionAction {
        let commit_text = self
            .clipboard_snapshot
            .as_ref()
            .and_then(|snap| snap.entries.get(index))
            .map(|entry| entry.text.clone());

        if let Some(ref pasted) = commit_text {
            let last_char = pasted.chars().last();
            match &mut self.backend {
                EngineBackend::InProcess { engine, .. } => {
                    if let Some(ch) = last_char {
                        if ch.is_ascii_digit() {
                            engine.notify_host_passthrough_char(ch);
                        } else {
                            engine.notify_host_context_break();
                        }
                    }
                }
                EngineBackend::Remote(_) => {
                    self.pending_passthrough = Some(match last_char {
                        Some(ch) if ch.is_ascii_digit() => HostPassthroughEvent::Char(ch),
                        _ => HostPassthroughEvent::BreakContext,
                    });
                }
            }
        }

        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;

        SessionAction {
            eaten: true,
            commit_text,
            commit_caret_back: 0,
            preedit_text: String::new(),
            caret_pos: 0,
            ui_command: UiCommand::Hide,
        }
    }

    /// Handle a click hit on an item index inside whichever popup is currently displayed.
    pub fn handle_popup_item_click(&mut self, index: usize) -> SessionAction {
        match self.active_popup {
            ActivePopup::Candidates => self.select_candidate_index(index),
            ActivePopup::Clipboard => self.select_clipboard_index(index),
            ActivePopup::None => SessionAction::pass_through(String::new(), 0, UiCommand::Hide),
        }
    }

    fn handle_clipboard_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        if vk == VK_ESCAPE.0 {
            self.active_popup = ActivePopup::None;
            self.clipboard_snapshot = None;
            self.selected_clipboard = 0;
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: UiCommand::Hide,
            };
        }

        let item_count = self
            .clipboard_snapshot
            .as_ref()
            .map(|s| s.entries.len().min(MAX_CLIPBOARD_POPUP_ITEMS))
            .unwrap_or(0);

        if (0x31..=0x39).contains(&vk) && !modifiers.ctrl && !modifiers.alt {
            let idx = usize::from(vk - 0x31);
            if idx < item_count {
                return self.select_clipboard_index(idx);
            }
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: self.current_ui_command(),
            };
        }

        if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
            if item_count > 0 {
                return self.select_clipboard_index(self.selected_clipboard);
            }
            self.active_popup = ActivePopup::None;
            self.clipboard_snapshot = None;
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: UiCommand::Hide,
            };
        }

        if vk == VK_DOWN.0 || vk == VK_RIGHT.0 {
            if item_count > 0 {
                self.selected_clipboard = (self.selected_clipboard + 1) % item_count;
            }
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: self.current_ui_command(),
            };
        }

        if vk == VK_UP.0 || vk == VK_LEFT.0 {
            if item_count > 0 {
                self.selected_clipboard = (self.selected_clipboard + item_count - 1) % item_count;
            }
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: self.current_ui_command(),
            };
        }

        // Any other key dismisses the clipboard popup and falls through cleanly.
        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;
        SessionAction::pass_through(String::new(), 0, UiCommand::Hide)
    }

    fn with_local_engine_mut<R, F: FnOnce(&mut PinyinEngineV2) -> R>(&mut self, f: F) -> R {
        match &mut self.backend {
            EngineBackend::InProcess { engine, .. } => f(engine),
            EngineBackend::Remote(r) => f(r.ensure_fallback_engine()),
        }
    }

    fn finish_remote_action(&mut self, act: ImeEngineAction) -> SessionAction {
        let caret_pos = act.context.caret_pos;
        if let EngineBackend::Remote(ref mut r) = self.backend {
            r.hints = act.hints;
            r.context = act.context;
            r.degraded_until = None;
        }
        self.selected_candidate = act.selected_candidate;
        self.sync_candidate_popup_state();
        SessionAction {
            eaten: act.eaten,
            commit_text: act.commit_text,
            commit_caret_back: act.commit_caret_back,
            preedit_text: act.preedit_text,
            caret_pos,
            ui_command: self.current_ui_command(),
        }
    }

    fn handle_english_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        let key_event = if (0x41..=0x5A).contains(&vk) {
            let base = (b'a' + (vk - 0x41) as u8) as char;
            let ch = if modifiers.shift ^ modifiers.caps_lock {
                base.to_ascii_uppercase()
            } else {
                base
            };
            Some(KeyEvent::char_key(ch))
        } else if vk == VK_SPACE.0 {
            Some(KeyEvent::simple(KeyCode::Space))
        } else {
            None
        };

        if let Some(ev) = key_event {
            let res = self.with_local_engine_mut(|engine| engine.process_key(ev));
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                commit_caret_back: 0,
                preedit_text: String::new(),
                caret_pos: 0,
                ui_command: UiCommand::Hide,
            };
        }

        SessionAction::pass_through(String::new(), 0, UiCommand::Hide)
    }

    fn handle_chinese_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        let ctx = self.context();
        let hints = self.current_hints();
        let has_composition = hints.has_composition;

        // Candidate selection navigation via Up/Down arrows while composing.
        if has_composition && (vk == VK_DOWN.0 || vk == VK_UP.0) {
            let count = ctx.candidates.len();
            if count > 0 {
                if vk == VK_DOWN.0 {
                    self.selected_candidate = (self.selected_candidate + 1) % count;
                } else {
                    self.selected_candidate = (self.selected_candidate + count - 1) % count;
                }
            }
            return SessionAction {
                eaten: true,
                commit_text: None,
                commit_caret_back: 0,
                preedit_text: ctx.preedit,
                caret_pos: ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }

        // Space commits the currently highlighted candidate (default index 0).
        if has_composition && vk == VK_SPACE.0 {
            let selected = self.selected_candidate;
            let committed = self.with_local_engine_mut(|engine| {
                if selected > 0 {
                    match engine.commit_candidate_detailed(selected) {
                        CandidateCommitOutcome::Committed(text) => Some(text),
                        CandidateCommitOutcome::PartialLocked => None,
                        CandidateCommitOutcome::InvalidIndex => {
                            engine
                                .process_key(KeyEvent::simple(KeyCode::Space))
                                .committed
                        }
                    }
                } else {
                    engine
                        .process_key(KeyEvent::simple(KeyCode::Space))
                        .committed
                }
            });
            self.selected_candidate = 0;
            self.sync_candidate_popup_state();
            self.flush_commit_side_effects(committed.is_some());
            let next_ctx = self.context();
            return SessionAction {
                eaten: true,
                commit_text: committed,
                commit_caret_back: 0,
                preedit_text: next_ctx.preedit,
                caret_pos: next_ctx.caret_pos,
                ui_command: self.current_ui_command(),
            };
        }

        let Some(key_event) = translate_chinese_vk(
            vk,
            modifiers,
            has_composition,
            hints.is_inline_english,
            hints.inline_capital_english,
            hints.minus_equal_paging,
        ) else {
            if let Some(ev) = classify_host_passthrough_event(vk, modifiers, has_composition) {
                self.with_local_engine_mut(|engine| engine.apply_host_passthrough(ev));
            }
            return SessionAction::pass_through(
                ctx.preedit,
                ctx.caret_pos,
                self.current_ui_command(),
            );
        };

        let (res, caret_back) = self.with_local_engine_mut(|engine| {
            let res = engine.process_key(key_event);
            let caret_back = engine.take_last_commit_caret_back();
            (res, caret_back)
        });
        if res.context_changed {
            self.selected_candidate = 0;
        }
        self.sync_candidate_popup_state();
        self.flush_commit_side_effects(res.committed.is_some());

        let next_ctx = self.context();
        SessionAction {
            eaten: res.handled,
            commit_text: res.committed,
            commit_caret_back: caret_back,
            preedit_text: next_ctx.preedit,
            caret_pos: next_ctx.caret_pos,
            ui_command: self.current_ui_command(),
        }
    }

    fn sync_candidate_popup_state(&mut self) {
        let ctx = self.context();
        let has_comp = self.current_hints().has_composition;
        if !has_comp && ctx.preedit.is_empty() {
            self.active_popup = ActivePopup::None;
            self.selected_candidate = 0;
        } else {
            self.active_popup = ActivePopup::Candidates;
            if !ctx.candidates.is_empty() {
                self.selected_candidate = self.selected_candidate.min(ctx.candidates.len() - 1);
            } else {
                self.selected_candidate = 0;
            }
        }
    }
}

fn engine_hints(engine: &PinyinEngineV2) -> ImeClientHints {
    let cfg = engine.config();
    ImeClientHints {
        mode: engine.mode(),
        has_composition: engine.has_active_composition(),
        is_inline_english: engine.is_inline_english(),
        inline_capital_english: cfg.mixed_en.inline_capital_english,
        chinese_punctuation: cfg.punctuation.chinese_punctuation,
        shift_toggle_mode: cfg.shift_toggle_mode,
        minus_equal_paging: cfg.minus_equal_paging,
        bracket_char_select: cfg.bracket_char_select,
        candidate_ui: cfg.candidate_ui,
    }
}

fn is_shift_vk(vk: u16) -> bool {
    vk == VK_SHIFT.0 || vk == VK_LSHIFT.0 || vk == VK_RSHIFT.0
}

fn is_shift_toggle_vk(vk: u16, mode: ShiftToggleMode) -> bool {
    match mode {
        ShiftToggleMode::ShiftTap => is_shift_vk(vk),
        ShiftToggleMode::LeftShiftOnly => vk == VK_LSHIFT.0,
        ShiftToggleMode::RightShiftOnly => vk == VK_RSHIFT.0,
        ShiftToggleMode::CtrlSpaceOnly | ShiftToggleMode::Disabled => false,
    }
}

/// Returns `true` when the keystroke matches our `Ctrl+Shift+V` clipboard popup hotkey.
pub fn is_clipboard_hotkey(vk: u16, modifiers: KeyModifiers) -> bool {
    vk == VK_V.0 && modifiers.ctrl && modifiers.shift && !modifiers.alt
}

/// Returns `true` when the keystroke matches `Ctrl+.` (Chinese/halfwidth punctuation toggle).
pub fn is_toggle_punctuation_hotkey(vk: u16, modifiers: KeyModifiers) -> bool {
    vk == VK_OEM_PERIOD.0 && modifiers.ctrl && !modifiers.shift && !modifiers.alt
}

fn passthrough_digit_or_space(vk: u16) -> Option<char> {
    match vk {
        0x30..=0x39 => Some((b'0' + (vk - 0x30) as u8) as char),
        0x60..=0x69 => Some((b'0' + (vk - 0x60) as u8) as char),
        v if v == VK_SPACE.0 => Some(' '),
        _ => None,
    }
}

fn classify_host_passthrough_event(
    vk: u16,
    modifiers: KeyModifiers,
    has_composition: bool,
) -> Option<HostPassthroughEvent> {
    if has_composition {
        return None;
    }
    if modifiers.ctrl || modifiers.alt || modifiers.shift {
        return Some(HostPassthroughEvent::BreakContext);
    }
    if let Some(d) = passthrough_digit_or_space(vk) {
        return Some(HostPassthroughEvent::Char(d));
    }
    if modifiers.caps_lock && (0x41..=0x5A).contains(&vk) {
        let upper = (b'A' + (vk - 0x41) as u8) as char;
        return Some(HostPassthroughEvent::Char(upper));
    }
    if vk == VK_BACK.0
        || vk == VK_DELETE.0
        || vk == VK_RETURN.0
        || vk == VK_TAB.0
        || (VK_LEFT.0..=VK_DOWN.0).contains(&vk)
        || vk == VK_HOME.0
        || vk == VK_END.0
        || vk == VK_PRIOR.0
        || vk == VK_NEXT.0
        || matches!(
            vk,
            v if v == VK_OEM_1.0
                || v == VK_OEM_2.0
                || v == VK_OEM_3.0
                || v == VK_OEM_4.0
                || v == VK_OEM_5.0
                || v == VK_OEM_6.0
                || v == VK_OEM_7.0
                || v == VK_OEM_COMMA.0
                || v == VK_OEM_MINUS.0
                || v == VK_OEM_PERIOD.0
                || v == VK_OEM_PLUS.0
        )
    {
        return Some(HostPassthroughEvent::BreakContext);
    }
    None
}

fn translate_chinese_vk(
    vk: u16,
    modifiers: KeyModifiers,
    has_composition: bool,
    is_inline_english: bool,
    inline_capital_english: bool,
    minus_equal_paging: bool,
) -> Option<KeyEvent> {
    if (0x41..=0x5A).contains(&vk) {
        let base = (b'a' + (vk - 0x41) as u8) as char;
        if is_inline_english {
            let ch = if modifiers.shift ^ modifiers.caps_lock {
                base.to_ascii_uppercase()
            } else {
                base
            };
            return Some(KeyEvent::char_key(ch));
        }
        if modifiers.caps_lock {
            if has_composition {
                let ch = if modifiers.shift ^ modifiers.caps_lock {
                    base.to_ascii_uppercase()
                } else {
                    base
                };
                return Some(KeyEvent::char_key(ch));
            }
            return None;
        }
        if !modifiers.shift {
            return Some(KeyEvent::char_key(base));
        }
        if inline_capital_english || has_composition {
            return Some(KeyEvent::char_key(base.to_ascii_uppercase()));
        }
        return None;
    }

    if (0x30..=0x39).contains(&vk) && modifiers.shift {
        let ch = match vk {
            0x31 => '!',
            0x34 => '$',
            0x36 => '^',
            0x39 => '(',
            0x30 => ')',
            _ => return None,
        };
        return Some(KeyEvent::char_key(ch));
    }

    if has_composition && !modifiers.shift {
        if is_inline_english {
            if (0x30..=0x39).contains(&vk) {
                let d = (b'0' + (vk - 0x30) as u8) as char;
                return Some(KeyEvent::char_key(d));
            }
            if (0x60..=0x69).contains(&vk) {
                let d = (b'0' + (vk - 0x60) as u8) as char;
                return Some(KeyEvent::char_key(d));
            }
        } else if (0x30..=0x39).contains(&vk) {
            let d = (b'0' + (vk - 0x30) as u8) as char;
            return Some(KeyEvent::char_key(d));
        }
    }

    if has_composition {
        match vk {
            v if v == VK_RETURN.0 => return Some(KeyEvent::simple(KeyCode::Enter)),
            v if v == VK_BACK.0 => return Some(KeyEvent::simple(KeyCode::Backspace)),
            v if v == VK_ESCAPE.0 => return Some(KeyEvent::simple(KeyCode::Escape)),
            v if v == VK_PRIOR.0 => return Some(KeyEvent::simple(KeyCode::PageUp)),
            v if v == VK_NEXT.0 => return Some(KeyEvent::simple(KeyCode::PageDown)),
            v if v == VK_LEFT.0 => return Some(KeyEvent::simple(KeyCode::Left)),
            v if v == VK_RIGHT.0 => return Some(KeyEvent::simple(KeyCode::Right)),
            v if v == VK_HOME.0 => return Some(KeyEvent::simple(KeyCode::Home)),
            v if v == VK_END.0 => return Some(KeyEvent::simple(KeyCode::End)),
            v if v == VK_DELETE.0 => return Some(KeyEvent::simple(KeyCode::Delete)),
            v if v == VK_OEM_MINUS.0
                && !modifiers.shift
                && (is_inline_english || minus_equal_paging) =>
            {
                return Some(KeyEvent::char_key('-'))
            }
            v if v == VK_OEM_PLUS.0
                && !modifiers.shift
                && !is_inline_english
                && minus_equal_paging =>
            {
                return Some(KeyEvent::char_key('='))
            }
            _ => {}
        }
    }

    let punct_ch = match vk {
        v if v == VK_OEM_COMMA.0 => {
            if modifiers.shift {
                '<'
            } else {
                ','
            }
        }
        v if v == VK_OEM_PERIOD.0 => {
            if modifiers.shift {
                '>'
            } else {
                '.'
            }
        }
        v if v == VK_OEM_1.0 => {
            if modifiers.shift {
                ':'
            } else {
                ';'
            }
        }
        v if v == VK_OEM_2.0 && modifiers.shift => '?',
        v if v == VK_OEM_3.0 && modifiers.shift => '~',
        v if v == VK_OEM_4.0 && !modifiers.shift => '[',
        v if v == VK_OEM_5.0 && !modifiers.shift => '\\',
        v if v == VK_OEM_6.0 && !modifiers.shift => ']',
        v if v == VK_OEM_7.0 => {
            if modifiers.shift {
                '"'
            } else {
                '\''
            }
        }
        v if v == VK_OEM_MINUS.0 && modifiers.shift => '_',
        _ => return None,
    };

    if PunctuationMapper::is_mappable_punctuation(punct_ch) {
        Some(KeyEvent::char_key(punct_ch))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState};

    struct StaticClipboardSource(ClipboardSnapshot);

    impl ClipboardSource for StaticClipboardSource {
        fn fetch_snapshot(&self, _limit: usize) -> ClipboardSnapshot {
            self.0.clone()
        }
    }

    fn make_mock_clipboard_source() -> Arc<dyn ClipboardSource> {
        Arc::new(StaticClipboardSource(ClipboardSnapshot {
            daemon_online: true,
            sync_state: SyncConnectionState::LanDirect { peer_count: 1 },
            connected_peers: 1,
            total_history: 2,
            entries: vec![
                ClipboardHistoryEntry {
                    id: "c1".into(),
                    text: "第一条剪贴板文本".into(),
                    content_hash: "h1".into(),
                    source_device_id: "win-desktop".into(),
                    created_at_ms: 1_700_000_000_000,
                    is_local: true,
                },
                ClipboardHistoryEntry {
                    id: "c2".into(),
                    text: "Synced from iOS device".into(),
                    content_hash: "h2".into(),
                    source_device_id: "ios-phone".into(),
                    created_at_ms: 1_700_000_001_000,
                    is_local: false,
                },
            ],
            notice: None,
        }))
    }

    #[test]
    fn nihao_1_commits_chinese_greeting() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();

        for vk in *b"NIHAO" {
            assert!(session.would_eat_key_down(u16::from(vk), no_mod));
            let act = session.handle_key_down(u16::from(vk), no_mod);
            assert!(act.eaten);
            assert!(act.commit_text.is_none());
            assert!(matches!(act.ui_command, UiCommand::ShowCandidates(_)));
        }

        assert!(session.would_eat_key_down(u16::from(b'1'), no_mod));
        let commit = session.handle_key_down(u16::from(b'1'), no_mod);
        assert!(commit.eaten);
        assert_eq!(commit.commit_text.as_deref(), Some("你好"));
        assert!(commit.preedit_text.is_empty());
        assert_eq!(commit.ui_command, UiCommand::Hide);
    }

    #[test]
    fn shift_tap_toggles_english_and_back() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let shift_down = KeyModifiers {
            shift: true,
            ..Default::default()
        };
        let no_mod = KeyModifiers::default();

        assert_eq!(session.mode(), InputMode::Chinese);
        let d = session.handle_key_down(VK_SHIFT.0, shift_down);
        assert!(!d.eaten);
        assert!(session.would_eat_key_up(VK_SHIFT.0, no_mod));
        let u = session.handle_key_up(VK_SHIFT.0, no_mod);
        assert!(u.eaten);
        assert_eq!(session.mode(), InputMode::English);

        let mut typed = String::new();
        for vk in *b"HELLO" {
            let act = session.handle_key_down(u16::from(vk), no_mod);
            assert!(act.eaten);
            if let Some(c) = act.commit_text {
                typed.push_str(&c);
            }
        }
        assert_eq!(typed, "hello");
    }

    #[test]
    fn ctrl_shift_v_opens_clipboard_and_digit_commits() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let hotkey_mod = KeyModifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };

        assert!(session.would_eat_key_down(VK_V.0, hotkey_mod));
        let open = session.handle_key_down(VK_V.0, hotkey_mod);
        assert!(open.eaten);
        assert_eq!(session.active_popup(), ActivePopup::Clipboard);
        assert!(matches!(open.ui_command, UiCommand::ShowClipboard(_)));

        let pick = session.handle_key_down(u16::from(b'2'), KeyModifiers::default());
        assert!(pick.eaten);
        assert_eq!(pick.commit_text.as_deref(), Some("Synced from iOS device"));
        assert_eq!(session.active_popup(), ActivePopup::None);
        assert_eq!(pick.ui_command, UiCommand::Hide);
    }

    #[test]
    fn locked_segment_preedit_displays_pipe_separator() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();

        // Type `lianggewanshang` -> choose a non-full-span prefix candidate (if available) or select partial segment.
        for vk in *b"LIANGGEWANSHANG" {
            let act = session.handle_key_down(u16::from(vk), no_mod);
            assert!(act.eaten);
        }
        let ctx = session.context();
        if let Some((prefix_idx, _)) = ctx
            .candidates
            .iter()
            .enumerate()
            .find(|(_, c)| c.text == "两个")
        {
            let partial = session.select_candidate_index(prefix_idx);
            assert!(partial.eaten);
            assert!(partial.commit_text.is_none());
            assert!(partial.preedit_text.starts_with("两个|"));
            assert_eq!(session.active_popup(), ActivePopup::Candidates);
        }
    }

    #[test]
    fn inline_english_win10_zero_and_hyphen_do_not_leak_in_session() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let mut cfg = session.config().clone();
        cfg.minus_equal_paging = false;
        session.update_config(cfg);

        let shift_mod = KeyModifiers {
            shift: true,
            ..Default::default()
        };
        let no_mod = KeyModifiers::default();

        assert!(session.would_eat_key_down(u16::from(b'W'), shift_mod));
        assert!(session.handle_key_down(u16::from(b'W'), shift_mod).eaten);
        for vk in [
            u16::from(b'I'),
            u16::from(b'N'),
            u16::from(b'1'),
            u16::from(b'0'),
            VK_OEM_MINUS.0,
            u16::from(b'X'),
        ] {
            assert!(
                session.would_eat_key_down(vk, no_mod),
                "expected key {vk:#x} to be eaten in inline English"
            );
            let act = session.handle_key_down(vk, no_mod);
            assert!(act.eaten);
            assert!(act.commit_text.is_none());
        }
        assert_eq!(session.context().preedit, "Win10-x");
        let commit = session.handle_key_down(VK_SPACE.0, no_mod);
        assert_eq!(commit.commit_text.as_deref(), Some("Win10-x"));
    }

    #[test]
    fn down_plus_space_locks_partial_segment_without_double_commit() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();

        for vk in *b"LIANGGEWANSHANG" {
            assert!(session.handle_key_down(u16::from(vk), no_mod).eaten);
        }
        let ctx = session.context();
        if let Some(partial_idx) = ctx
            .candidates
            .iter()
            .position(|c| c.text == "两个")
            .filter(|&i| i > 0)
        {
            for _ in 0..partial_idx {
                let nav = session.handle_key_down(VK_DOWN.0, no_mod);
                assert!(nav.eaten);
                assert!(nav.commit_text.is_none());
            }
            let space_lock = session.handle_key_down(VK_SPACE.0, no_mod);
            assert!(space_lock.eaten);
            assert!(
                space_lock.commit_text.is_none(),
                "Down + Space on partial segment must lock instead of double-committing: {space_lock:?}"
            );
            assert!(space_lock.preedit_text.starts_with("两个|"));
        }
    }

    #[test]
    fn real_tsf_lifecycle_shift_tap_and_idle_decimal_punctuation() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();
        let shift_down = KeyModifiers {
            shift: true,
            ..Default::default()
        };

        // Helper mimicking real Windows TSF dispatch: OnKeyDown is only called when OnTestKeyDown returns true.
        let dispatch_key_down = |sess: &mut ImeSession, vk: u16, mods: KeyModifiers| {
            let eaten = sess.would_eat_key_down(vk, mods);
            if eaten {
                Some(sess.handle_key_down(vk, mods))
            } else {
                sess.observe_passthrough_key_down(vk, mods);
                None
            }
        };

        // 1. Standalone Shift tap toggle in real TSF dispatch (`would_eat_key_down` == false for Shift).
        assert_eq!(session.mode(), InputMode::Chinese);
        assert!(dispatch_key_down(&mut session, VK_SHIFT.0, shift_down).is_none());
        assert!(session.would_eat_key_up(VK_SHIFT.0, no_mod));
        let up1 = session.handle_key_up(VK_SHIFT.0, no_mod);
        assert!(up1.eaten);
        assert_eq!(session.mode(), InputMode::English);

        assert!(dispatch_key_down(&mut session, VK_SHIFT.0, shift_down).is_none());
        assert!(session.would_eat_key_up(VK_SHIFT.0, no_mod));
        let up2 = session.handle_key_up(VK_SHIFT.0, no_mod);
        assert!(up2.eaten);
        assert_eq!(session.mode(), InputMode::Chinese);

        // 2. Idle `3` passes straight to host without OnKeyDown, then `.` emits halfwidth `.`.
        assert!(dispatch_key_down(&mut session, u16::from(b'3'), no_mod).is_none());
        let dot1 = dispatch_key_down(&mut session, VK_OEM_PERIOD.0, no_mod)
            .expect("period must be eaten in Chinese punctuation mode");
        assert_eq!(dot1.commit_text.as_deref(), Some("."));

        // 3. Idle host Backspace clears preceding digit context so next `.` emits fullwidth `。`.
        assert!(dispatch_key_down(&mut session, u16::from(b'3'), no_mod).is_none());
        assert!(dispatch_key_down(&mut session, VK_BACK.0, no_mod).is_none());
        let dot2 = dispatch_key_down(&mut session, VK_OEM_PERIOD.0, no_mod)
            .expect("period must be eaten after host Backspace");
        assert_eq!(dot2.commit_text.as_deref(), Some("。"));
    }

    #[test]
    fn shift_tap_with_commit_raw_false_cancels_composition_cleanly() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let mut cfg = session.config().clone();
        cfg.shift_commit_raw_preedit = false;
        session.update_config(cfg);

        let no_mod = KeyModifiers::default();
        let shift_down = KeyModifiers {
            shift: true,
            ..Default::default()
        };

        for vk in *b"NIHAO" {
            assert!(session.handle_key_down(u16::from(vk), no_mod).eaten);
        }
        assert!(!session.would_eat_key_down(VK_SHIFT.0, shift_down));
        session.observe_passthrough_key_down(VK_SHIFT.0, shift_down);
        assert!(session.would_eat_key_up(VK_SHIFT.0, no_mod));

        let up = session.handle_key_up(VK_SHIFT.0, no_mod);
        assert!(up.eaten);
        assert!(up.commit_text.is_none());
        assert!(up.preedit_text.is_empty());
        assert_eq!(session.mode(), InputMode::English);
    }

    #[test]
    fn session_home_end_delete_are_eaten_and_caret_pos_tracks_composition() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();

        // Idle navigation/Delete pass through cleanly to the host.
        assert!(!session.would_eat_key_down(VK_HOME.0, no_mod));
        assert!(!session.would_eat_key_down(VK_END.0, no_mod));
        assert!(!session.would_eat_key_down(VK_DELETE.0, no_mod));

        for vk in *b"NIHAO" {
            assert!(session.handle_key_down(u16::from(vk), no_mod).eaten);
        }
        assert!(session.would_eat_key_down(VK_HOME.0, no_mod));
        assert!(session.would_eat_key_down(VK_END.0, no_mod));
        assert!(session.would_eat_key_down(VK_DELETE.0, no_mod));

        let home = session.handle_key_down(VK_HOME.0, no_mod);
        assert!(home.eaten);
        assert_eq!(home.caret_pos, 0);

        let del = session.handle_key_down(VK_DELETE.0, no_mod);
        assert!(del.eaten);
        assert_eq!(del.preedit_text, "ihao");
        assert_eq!(del.caret_pos, 0);

        let end = session.handle_key_down(VK_END.0, no_mod);
        assert!(end.eaten);
        assert_eq!(end.caret_pos, 4);
    }

    #[test]
    fn auto_pair_punctuation_emits_pair_with_caret_back_when_enabled() {
        let mut session = ImeSession::new(make_mock_clipboard_source());
        let no_mod = KeyModifiers::default();
        let shift_mod = KeyModifiers {
            shift: true,
            ..Default::default()
        };

        // Disabled by default: Shift+9 -> single "（" with caret_back = 0.
        assert!(session.would_eat_key_down(u16::from(b'9'), shift_mod));
        let single = session.handle_key_down(u16::from(b'9'), shift_mod);
        assert!(single.eaten);
        assert_eq!(single.commit_text.as_deref(), Some("（"));
        assert_eq!(single.commit_caret_back, 0);

        // Enable auto_pair_quotes_and_brackets: Shift+9 -> "（）" with caret_back = 1.
        let mut cfg = session.config().clone();
        cfg.punctuation.auto_pair_quotes_and_brackets = true;
        session.update_config(cfg);

        assert!(session.would_eat_key_down(u16::from(b'9'), shift_mod));
        let paired = session.handle_key_down(u16::from(b'9'), shift_mod);
        assert!(paired.eaten);
        assert_eq!(paired.commit_text.as_deref(), Some("（）"));
        assert_eq!(paired.commit_caret_back, 1);

        // Unpaired punctuation like '.' still has caret_back = 0.
        let dot = session.handle_key_down(VK_OEM_PERIOD.0, no_mod);
        assert!(dot.eaten);
        assert_eq!(dot.commit_text.as_deref(), Some("。"));
        assert_eq!(dot.commit_caret_back, 0);
    }
}
