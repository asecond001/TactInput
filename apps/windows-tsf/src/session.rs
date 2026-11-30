//! Win32 virtual-key session controller bridging TSF key events, `tact_core::ime::PinyinEngine`,
//! the pure-Win32 Named Pipe clipboard client, and Direct2D popup view models.

use std::sync::Arc;

use tact_core::ime::{InputContext, InputEngine, InputMode, KeyCode, KeyEvent, PinyinEngine};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LSHIFT, VK_NEXT, VK_OEM_7, VK_OEM_MINUS, VK_OEM_PLUS,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RSHIFT, VK_SHIFT, VK_SPACE, VK_UP, VK_V,
};

use crate::pipe_client::{ClipboardSnapshot, ClipboardSource, PipeClient};
use crate::ui::model::{CandidateViewModel, ClipboardViewModel, UiCommand};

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
    /// Current preedit composition string (empty means no active composition).
    pub preedit_text: String,
    /// Direct2D popup UI update command.
    pub ui_command: UiCommand,
}

impl SessionAction {
    fn pass_through(preedit_text: String, ui_command: UiCommand) -> Self {
        Self {
            eaten: false,
            commit_text: None,
            preedit_text,
            ui_command,
        }
    }
}

/// Stateful per-processor session coordinating Pinyin composition and E2EE clipboard history popup.
pub struct ImeSession {
    engine: PinyinEngine,
    clipboard_source: Arc<dyn ClipboardSource>,
    active_popup: ActivePopup,
    selected_candidate: usize,
    clipboard_snapshot: Option<ClipboardSnapshot>,
    selected_clipboard: usize,
    shift_tap_pending: bool,
}

impl Default for ImeSession {
    fn default() -> Self {
        Self::new(Arc::new(PipeClient::default_daemon()))
    }
}

impl ImeSession {
    /// Construct a new session backed by the built-in `PinyinEngine` and the given clipboard source.
    pub fn new(clipboard_source: Arc<dyn ClipboardSource>) -> Self {
        Self {
            engine: PinyinEngine::new_builtin(),
            clipboard_source,
            active_popup: ActivePopup::None,
            selected_candidate: 0,
            clipboard_snapshot: None,
            selected_clipboard: 0,
            shift_tap_pending: false,
        }
    }

    /// Replace the clipboard source (e.g., to point at a test Named Pipe).
    pub fn set_clipboard_source(&mut self, source: Arc<dyn ClipboardSource>) {
        self.clipboard_source = source;
    }

    /// Current active input mode (`Chinese` or `English`).
    pub fn mode(&self) -> InputMode {
        self.engine.mode()
    }

    /// Explicitly switch input mode.
    pub fn set_mode(&mut self, mode: InputMode) {
        self.engine.set_mode(mode);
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
        self.engine.context()
    }

    /// Current UI command reflecting session state.
    pub fn current_ui_command(&self) -> UiCommand {
        match self.active_popup {
            ActivePopup::Clipboard => {
                if let Some(snap) = &self.clipboard_snapshot {
                    UiCommand::ShowClipboard(ClipboardViewModel::from_snapshot(
                        snap,
                        self.selected_clipboard,
                    ))
                } else {
                    UiCommand::Hide
                }
            }
            ActivePopup::Candidates => {
                let ctx = self.engine.context();
                if ctx.preedit.is_empty() {
                    UiCommand::Hide
                } else {
                    UiCommand::ShowCandidates(CandidateViewModel::from_context(
                        &ctx,
                        self.selected_candidate,
                    ))
                }
            }
            ActivePopup::None => UiCommand::Hide,
        }
    }

    /// Reset active composition and hide any popup (e.g., on focus loss or composition termination).
    pub fn reset(&mut self) -> SessionAction {
        self.engine.reset();
        self.selected_candidate = 0;
        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;
        self.shift_tap_pending = false;
        SessionAction {
            eaten: false,
            commit_text: None,
            preedit_text: String::new(),
            ui_command: UiCommand::Hide,
        }
    }

    /// Toggle the E2EE Clipboard History floating popup (`Ctrl+Shift+V`).
    pub fn toggle_clipboard_popup(&mut self) -> SessionAction {
        self.shift_tap_pending = false;
        if self.active_popup == ActivePopup::Clipboard {
            self.active_popup = if self.engine.context().preedit.is_empty() {
                ActivePopup::None
            } else {
                ActivePopup::Candidates
            };
            self.clipboard_snapshot = None;
            self.selected_clipboard = 0;
            return SessionAction {
                eaten: true,
                commit_text: None,
                preedit_text: self.engine.context().preedit,
                ui_command: self.current_ui_command(),
            };
        }

        // Clear any pending composition before opening clipboard history so committed
        // clipboard text inserts cleanly at the host caret.
        self.engine.reset();
        self.selected_candidate = 0;

        let snapshot = self
            .clipboard_source
            .fetch_snapshot(MAX_CLIPBOARD_POPUP_ITEMS);
        self.selected_clipboard = 0;
        self.active_popup = ActivePopup::Clipboard;
        let vm = ClipboardViewModel::from_snapshot(&snapshot, self.selected_clipboard);
        self.clipboard_snapshot = Some(snapshot);

        SessionAction {
            eaten: true,
            commit_text: None,
            preedit_text: String::new(),
            ui_command: UiCommand::ShowClipboard(vm),
        }
    }

    /// Side-effect-free prediction for TSF `ITfKeyEventSink::OnTestKeyDown`.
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

        if modifiers.ctrl || modifiers.alt {
            return false;
        }

        if self.engine.mode() == InputMode::English {
            return matches!(vk, 0x41..=0x5A) || vk == VK_SPACE.0;
        }

        let has_preedit = !self.engine.context().preedit.is_empty();
        match vk {
            0x41..=0x5A if !modifiers.shift && !modifiers.caps_lock => true,
            0x31..=0x39 if has_preedit => true,
            v if has_preedit
                && (v == VK_SPACE.0
                    || v == VK_RETURN.0
                    || v == VK_BACK.0
                    || v == VK_ESCAPE.0
                    || v == VK_PRIOR.0
                    || v == VK_NEXT.0
                    || v == VK_OEM_MINUS.0
                    || v == VK_OEM_PLUS.0
                    || v == VK_OEM_7.0
                    || v == VK_LEFT.0
                    || v == VK_RIGHT.0
                    || v == VK_UP.0
                    || v == VK_DOWN.0) =>
            {
                true
            }
            _ => false,
        }
    }

    /// Process a Win32 key-down event (`ITfKeyEventSink::OnKeyDown`).
    pub fn handle_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        if is_clipboard_hotkey(vk, modifiers) {
            return self.toggle_clipboard_popup();
        }

        if is_shift_vk(vk) {
            if !modifiers.ctrl && !modifiers.alt {
                self.shift_tap_pending = true;
            }
            return SessionAction::pass_through(
                self.engine.context().preedit,
                self.current_ui_command(),
            );
        }

        // Any other key cancels a standalone Shift tap.
        self.shift_tap_pending = false;

        if self.active_popup == ActivePopup::Clipboard {
            return self.handle_clipboard_key_down(vk, modifiers);
        }

        if modifiers.ctrl || modifiers.alt {
            return SessionAction::pass_through(
                self.engine.context().preedit,
                self.current_ui_command(),
            );
        }

        if self.engine.mode() == InputMode::English {
            return self.handle_english_key_down(vk, modifiers);
        }

        self.handle_chinese_key_down(vk, modifiers)
    }

    /// Side-effect-free prediction for TSF `ITfKeyEventSink::OnTestKeyUp`.
    pub fn would_eat_key_up(&self, vk: u16, _modifiers: KeyModifiers) -> bool {
        is_shift_vk(vk) && self.shift_tap_pending
    }

    /// Process a Win32 key-up event (`ITfKeyEventSink::OnKeyUp`) for standalone Shift EN/ZH toggle.
    pub fn handle_key_up(&mut self, vk: u16, _modifiers: KeyModifiers) -> SessionAction {
        if is_shift_vk(vk) && self.shift_tap_pending {
            self.shift_tap_pending = false;
            let res = self
                .engine
                .process_key(KeyEvent::simple(KeyCode::ShiftToggle));
            self.selected_candidate = 0;
            self.sync_candidate_popup_state();
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                preedit_text: self.engine.context().preedit,
                ui_command: self.current_ui_command(),
            };
        }
        SessionAction::pass_through(self.engine.context().preedit, self.current_ui_command())
    }

    /// Select and commit a candidate by 0-based page index (triggered by mouse click on popup).
    pub fn select_candidate_index(&mut self, index_on_page: usize) -> SessionAction {
        let committed = self.engine.commit_candidate(index_on_page);
        self.selected_candidate = 0;
        self.sync_candidate_popup_state();
        SessionAction {
            eaten: committed.is_some(),
            commit_text: committed,
            preedit_text: self.engine.context().preedit,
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

        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;

        SessionAction {
            eaten: true,
            commit_text,
            preedit_text: String::new(),
            ui_command: UiCommand::Hide,
        }
    }

    /// Handle a click hit on an item index inside whichever popup is currently displayed.
    pub fn handle_popup_item_click(&mut self, index: usize) -> SessionAction {
        match self.active_popup {
            ActivePopup::Candidates => self.select_candidate_index(index),
            ActivePopup::Clipboard => self.select_clipboard_index(index),
            ActivePopup::None => SessionAction::pass_through(String::new(), UiCommand::Hide),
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
                preedit_text: String::new(),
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
                preedit_text: String::new(),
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
                preedit_text: String::new(),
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
                preedit_text: String::new(),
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
                preedit_text: String::new(),
                ui_command: self.current_ui_command(),
            };
        }

        // Any other key dismisses the clipboard popup and falls through cleanly.
        self.active_popup = ActivePopup::None;
        self.clipboard_snapshot = None;
        self.selected_clipboard = 0;
        SessionAction::pass_through(String::new(), UiCommand::Hide)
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
            let res = self.engine.process_key(ev);
            return SessionAction {
                eaten: res.handled,
                commit_text: res.committed,
                preedit_text: String::new(),
                ui_command: UiCommand::Hide,
            };
        }

        SessionAction::pass_through(String::new(), UiCommand::Hide)
    }

    fn handle_chinese_key_down(&mut self, vk: u16, modifiers: KeyModifiers) -> SessionAction {
        let ctx = self.engine.context();
        let has_preedit = !ctx.preedit.is_empty();

        // Candidate selection navigation via Up/Down arrows while composing.
        if has_preedit && (vk == VK_DOWN.0 || vk == VK_UP.0) {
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
                preedit_text: ctx.preedit,
                ui_command: self.current_ui_command(),
            };
        }

        // Space commits the currently highlighted candidate (default index 0).
        if has_preedit && vk == VK_SPACE.0 {
            let committed = if self.selected_candidate > 0 {
                self.engine
                    .commit_candidate(self.selected_candidate)
                    .or_else(|| {
                        self.engine
                            .process_key(KeyEvent::simple(KeyCode::Space))
                            .committed
                    })
            } else {
                self.engine
                    .process_key(KeyEvent::simple(KeyCode::Space))
                    .committed
            };
            self.selected_candidate = 0;
            self.sync_candidate_popup_state();
            return SessionAction {
                eaten: true,
                commit_text: committed,
                preedit_text: self.engine.context().preedit,
                ui_command: self.current_ui_command(),
            };
        }

        let Some(key_event) = translate_chinese_vk(vk, modifiers, has_preedit) else {
            return SessionAction::pass_through(ctx.preedit, self.current_ui_command());
        };

        let res = self.engine.process_key(key_event);
        if res.context_changed {
            self.selected_candidate = 0;
        }
        self.sync_candidate_popup_state();

        SessionAction {
            eaten: res.handled,
            commit_text: res.committed,
            preedit_text: self.engine.context().preedit,
            ui_command: self.current_ui_command(),
        }
    }

    fn sync_candidate_popup_state(&mut self) {
        let ctx = self.engine.context();
        if ctx.preedit.is_empty() {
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

fn is_shift_vk(vk: u16) -> bool {
    vk == VK_SHIFT.0 || vk == VK_LSHIFT.0 || vk == VK_RSHIFT.0
}

/// Returns `true` when the keystroke matches our `Ctrl+Shift+V` clipboard popup hotkey.
pub fn is_clipboard_hotkey(vk: u16, modifiers: KeyModifiers) -> bool {
    vk == VK_V.0 && modifiers.ctrl && modifiers.shift && !modifiers.alt
}

fn translate_chinese_vk(vk: u16, modifiers: KeyModifiers, has_preedit: bool) -> Option<KeyEvent> {
    if (0x41..=0x5A).contains(&vk) && !modifiers.shift && !modifiers.caps_lock {
        let ch = (b'a' + (vk - 0x41) as u8) as char;
        return Some(KeyEvent::char_key(ch));
    }

    if !has_preedit {
        return None;
    }

    match vk {
        0x31..=0x39 => {
            let d = (b'1' + (vk - 0x31) as u8) as char;
            Some(KeyEvent::char_key(d))
        }
        v if v == VK_RETURN.0 => Some(KeyEvent::simple(KeyCode::Enter)),
        v if v == VK_BACK.0 => Some(KeyEvent::simple(KeyCode::Backspace)),
        v if v == VK_ESCAPE.0 => Some(KeyEvent::simple(KeyCode::Escape)),
        v if v == VK_PRIOR.0 => Some(KeyEvent::simple(KeyCode::PageUp)),
        v if v == VK_NEXT.0 => Some(KeyEvent::simple(KeyCode::PageDown)),
        v if v == VK_OEM_MINUS.0 => Some(KeyEvent::char_key('-')),
        v if v == VK_OEM_PLUS.0 => Some(KeyEvent::char_key('=')),
        v if v == VK_OEM_7.0 => Some(KeyEvent::char_key('\'')),
        v if v == VK_LEFT.0 => Some(KeyEvent::simple(KeyCode::Left)),
        v if v == VK_RIGHT.0 => Some(KeyEvent::simple(KeyCode::Right)),
        _ => None,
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
}
