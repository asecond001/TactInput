//! Shared multi-session IME Engine hub (`EngineHub`) running inside `windows-ime-engine`.
//!
//! Shares a single memory-mapped [`LayeredDictionary`], [`ImeConfig`], [`UserDictStore`],
//! hot-reload watcher, and asynchronous [`DaemonBridge`] across all client applications.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tact_core::ime::{
    CandidateCommitOutcome, ImeConfig, InputContext, InputEngine, InputMode, KeyCode, KeyEvent,
    LayeredDictionary, PinyinEngineV2, PunctuationMapper, ShiftToggleMode, UserDictDelta,
    UserDictStore,
};
use tact_core::ipc::{
    HostPassthroughEvent, ImeClientHints, ImeEngineAction, ImeEngineRequest, ImeEngineResponse,
    ImeKeyModifiers,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LSHIFT, VK_NEXT, VK_OEM_1,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RSHIFT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};

use crate::daemon_bridge::DaemonBridge;
use crate::hot_reload::HotReloadWatcher;

struct ClientSession {
    engine: PinyinEngineV2,
    selected_candidate: usize,
    shift_tap_pending: bool,
}

impl ClientSession {
    fn new(
        dict: Arc<LayeredDictionary>,
        config: ImeConfig,
        user_dict_seed: Option<&UserDictDelta>,
    ) -> Self {
        let mut engine = PinyinEngineV2::with_layered_dict(dict, config);
        if let Some(delta) = user_dict_seed {
            if !delta.entries.is_empty() || !delta.bigrams.is_empty() {
                engine.merge_user_dict_delta(delta);
            }
        }
        Self {
            engine,
            selected_candidate: 0,
            shift_tap_pending: false,
        }
    }

    fn hints(&self) -> ImeClientHints {
        let cfg = self.engine.config();
        ImeClientHints {
            mode: self.engine.mode(),
            has_composition: self.engine.has_active_composition(),
            is_inline_english: self.engine.is_inline_english(),
            inline_capital_english: cfg.mixed_en.inline_capital_english,
            chinese_punctuation: cfg.punctuation.chinese_punctuation,
            shift_toggle_mode: cfg.shift_toggle_mode,
            minus_equal_paging: cfg.minus_equal_paging,
            bracket_char_select: cfg.bracket_char_select,
            candidate_ui: cfg.candidate_ui,
        }
    }

    fn clamp_selected(&mut self, ctx: &InputContext) {
        if ctx.candidates.is_empty() || !self.engine.has_active_composition() {
            self.selected_candidate = 0;
        } else {
            self.selected_candidate = self.selected_candidate.min(ctx.candidates.len() - 1);
        }
    }

    fn build_action(&mut self, eaten: bool, commit_text: Option<String>) -> ImeEngineAction {
        let commit_caret_back = self.engine.take_last_commit_caret_back();
        let ctx = self.engine.context();
        self.clamp_selected(&ctx);
        ImeEngineAction {
            eaten,
            commit_text,
            commit_caret_back,
            preedit_text: ctx.preedit.clone(),
            context: ctx,
            selected_candidate: self.selected_candidate,
            hints: self.hints(),
        }
    }
}

/// Multi-session out-of-process IME decoding coordinator.
pub struct EngineHub {
    dict: Arc<LayeredDictionary>,
    config: ImeConfig,
    user_dict: UserDictStore,
    watcher: Option<HotReloadWatcher>,
    bigrams_path: Option<PathBuf>,
    dirty_bigram_commits: usize,
    dict_generation: u64,
    daemon_bridge: Option<DaemonBridge>,
    sessions: HashMap<u64, ClientSession>,
}

impl EngineHub {
    /// Construct a production `EngineHub` loading disk `TACTDICT v2` layers and daemon bridge.
    pub fn with_watcher(mut watcher: HotReloadWatcher, daemon_pipe_name: Option<String>) -> Self {
        let (config, dict, generation) = watcher.load_initial();
        let bigrams_path = watcher.data_dir().join("user_context_bigrams.json");
        let mut user_dict = UserDictStore::new();
        user_dict.load_bigrams_from_file(&bigrams_path);
        let bridge = DaemonBridge::start(daemon_pipe_name);
        Self {
            dict,
            config,
            user_dict,
            watcher: Some(watcher),
            bigrams_path: Some(bigrams_path),
            dirty_bigram_commits: 0,
            dict_generation: generation,
            daemon_bridge: Some(bridge),
            sessions: HashMap::new(),
        }
    }

    /// Construct an isolated `EngineHub` around an explicit dictionary (used in unit/E2E tests).
    pub fn with_dict(dict: Arc<LayeredDictionary>, config: ImeConfig) -> Self {
        Self {
            dict,
            config: config.normalized(),
            user_dict: UserDictStore::new(),
            watcher: None,
            bigrams_path: None,
            dirty_bigram_commits: 0,
            dict_generation: 1,
            daemon_bridge: None,
            sessions: HashMap::new(),
        }
    }

    /// Set a synthetic dictionary generation counter (useful in restart verification tests).
    pub fn set_generation(&mut self, generation: u64) {
        self.dict_generation = generation;
    }

    /// Handle a single decoded IPC request from a thin TSF shell connection.
    pub fn handle_request(&mut self, req: ImeEngineRequest) -> ImeEngineResponse {
        match req {
            ImeEngineRequest::Ping => {
                self.poll_hot_reload_and_deltas(false);
                ImeEngineResponse::Pong {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    dict_generation: self.dict_generation,
                }
            }
            ImeEngineRequest::GetInfo => {
                self.poll_hot_reload_and_deltas(false);
                ImeEngineResponse::Info {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    active_sessions: self.sessions.len(),
                    base_zh_entries: self.dict.base_zh().map(|d| d.len()).unwrap_or(0),
                    base_en_entries: self.dict.base_en().map(|d| d.len()).unwrap_or(0),
                    topic_packs: self.dict.topic_packs().len(),
                    dict_generation: self.dict_generation,
                }
            }
            ImeEngineRequest::FocusGained {
                session_id,
                host_app,
            } => {
                self.poll_hot_reload_and_deltas(false);
                if let Some(ref bridge) = self.daemon_bridge {
                    bridge.request_sync();
                }
                let sess = self.get_or_create_session(session_id);
                sess.engine.notify_host_context_break();
                if host_app.is_some() {
                    sess.engine.set_host_app(host_app.as_deref());
                }
                let hints = sess.hints();
                ImeEngineResponse::Hints(hints)
            }
            ImeEngineRequest::KeyDown {
                session_id,
                vk,
                modifiers,
                pending_passthrough,
                preceding_text,
            } => {
                let has_comp = self
                    .sessions
                    .get(&session_id)
                    .is_some_and(|s| s.engine.has_active_composition());
                if !has_comp {
                    self.poll_hot_reload_and_deltas(false);
                }
                let act = self.handle_key_down(
                    session_id,
                    vk,
                    modifiers,
                    pending_passthrough,
                    preceding_text,
                );
                ImeEngineResponse::Action(act)
            }
            ImeEngineRequest::KeyUp {
                session_id,
                vk,
                modifiers,
                confirmed_shift_tap,
            } => {
                let act = self.handle_key_up(session_id, vk, modifiers, confirmed_shift_tap);
                ImeEngineResponse::Action(act)
            }
            ImeEngineRequest::SelectCandidate {
                session_id,
                index_on_page,
            } => {
                let act = self.handle_select_candidate(session_id, index_on_page);
                ImeEngineResponse::Action(act)
            }
            ImeEngineRequest::Reset { session_id } => {
                let sess = self.get_or_create_session(session_id);
                sess.engine.reset_focus_context();
                sess.selected_candidate = 0;
                sess.shift_tap_pending = false;
                ImeEngineResponse::Action(sess.build_action(false, None))
            }
            ImeEngineRequest::SetMode { session_id, mode } => {
                let sess = self.get_or_create_session(session_id);
                sess.engine.set_mode(mode);
                sess.selected_candidate = 0;
                sess.shift_tap_pending = false;
                ImeEngineResponse::Action(sess.build_action(false, None))
            }
            ImeEngineRequest::CloseSession { session_id } => {
                self.sessions.remove(&session_id);
                ImeEngineResponse::Ack
            }
        }
    }

    /// Remove all client sessions associated with a closed Named Pipe connection.
    pub fn close_sessions(&mut self, session_ids: &[u64]) {
        for id in session_ids {
            self.sessions.remove(id);
        }
    }

    fn get_or_create_session(&mut self, session_id: u64) -> &mut ClientSession {
        if !self.sessions.contains_key(&session_id) {
            let seed = if self.user_dict.is_empty() && self.user_dict.bigram_count() == 0 {
                None
            } else {
                Some(self.user_dict.export_full_seed())
            };
            let sess =
                ClientSession::new(Arc::clone(&self.dict), self.config.clone(), seed.as_ref());
            self.sessions.insert(session_id, sess);
        }
        self.sessions.get_mut(&session_id).expect("inserted above")
    }

    fn poll_hot_reload_and_deltas(&mut self, force: bool) {
        if let Some(ref mut watcher) = self.watcher {
            let upd = if force {
                watcher.force_check()
            } else {
                watcher.poll_if_due()
            };
            if let Some(u) = upd {
                self.dict_generation = u.generation;
                if let Some(cfg) = u.new_config {
                    self.config = cfg.normalized();
                    for sess in self.sessions.values_mut() {
                        sess.engine.update_config(self.config.clone());
                    }
                }
                if let Some(dict) = u.new_dict {
                    self.dict = dict;
                    for sess in self.sessions.values_mut() {
                        sess.engine.set_layered_dict(Arc::clone(&self.dict));
                    }
                }
            }
        }

        if let Some(ref bridge) = self.daemon_bridge {
            for delta in bridge.drain_deltas() {
                let applied = self.user_dict.merge_delta(&delta);
                if applied > 0 {
                    for sess in self.sessions.values_mut() {
                        sess.engine.merge_user_dict_delta(&delta);
                    }
                }
            }
        }
    }

    fn handle_key_down(
        &mut self,
        session_id: u64,
        vk: u16,
        modifiers: ImeKeyModifiers,
        pending_passthrough: Option<HostPassthroughEvent>,
        preceding_text: Option<String>,
    ) -> ImeEngineAction {
        let sess = self.get_or_create_session(session_id);

        if is_shift_vk(vk) {
            let toggle_mode = sess.engine.config().shift_toggle_mode;
            if !modifiers.ctrl && !modifiers.alt && is_shift_toggle_vk(vk, toggle_mode) {
                sess.shift_tap_pending = true;
            }
            return sess.build_action(false, None);
        }

        sess.shift_tap_pending = false;
        if let Some(ev) = pending_passthrough {
            sess.engine.apply_host_passthrough(ev);
        }
        if let Some(ref ctx_text) = preceding_text {
            sess.engine.set_surrounding_context(ctx_text);
        }

        if sess.engine.config().shift_toggle_mode == ShiftToggleMode::CtrlSpaceOnly
            && vk == VK_SPACE.0
            && modifiers.ctrl
            && !modifiers.shift
            && !modifiers.alt
        {
            let res = sess
                .engine
                .process_key(KeyEvent::simple(KeyCode::ShiftToggle));
            sess.selected_candidate = 0;
            let action = sess.build_action(res.handled, res.committed);
            self.propagate_commit(session_id);
            return action;
        }

        if is_toggle_punctuation_hotkey(vk, modifiers) {
            let res = sess
                .engine
                .process_key(KeyEvent::simple(KeyCode::TogglePunctuation));
            return sess.build_action(res.handled, res.committed);
        }

        if modifiers.ctrl || modifiers.alt {
            return sess.build_action(false, None);
        }

        if sess.engine.mode() == InputMode::English {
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
                let res = sess.engine.process_key(ev);
                return sess.build_action(res.handled, res.committed);
            }
            return sess.build_action(false, None);
        }

        // Chinese mode
        let ctx = sess.engine.context();
        let has_composition = sess.engine.has_active_composition();

        if has_composition && (vk == VK_DOWN.0 || vk == VK_UP.0) {
            let count = ctx.candidates.len();
            if count > 0 {
                if vk == VK_DOWN.0 {
                    sess.selected_candidate = (sess.selected_candidate + 1) % count;
                } else {
                    sess.selected_candidate = (sess.selected_candidate + count - 1) % count;
                }
            }
            return sess.build_action(true, None);
        }

        if has_composition && vk == VK_SPACE.0 {
            let committed = if sess.selected_candidate > 0 {
                match sess
                    .engine
                    .commit_candidate_detailed(sess.selected_candidate)
                {
                    CandidateCommitOutcome::Committed(text) => Some(text),
                    CandidateCommitOutcome::PartialLocked => None,
                    CandidateCommitOutcome::InvalidIndex => {
                        sess.engine
                            .process_key(KeyEvent::simple(KeyCode::Space))
                            .committed
                    }
                }
            } else {
                sess.engine
                    .process_key(KeyEvent::simple(KeyCode::Space))
                    .committed
            };
            sess.selected_candidate = 0;
            let action = sess.build_action(true, committed);
            self.propagate_commit(session_id);
            return action;
        }

        let Some(key_event) = translate_chinese_vk(
            vk,
            modifiers,
            has_composition,
            sess.engine.is_inline_english(),
            sess.engine.config(),
        ) else {
            if !has_composition && !modifiers.shift {
                if let Some(d) = passthrough_digit_or_space(vk) {
                    sess.engine.notify_host_passthrough_char(d);
                } else if modifiers.caps_lock && (0x41..=0x5A).contains(&vk) {
                    let upper = (b'A' + (vk - 0x41) as u8) as char;
                    sess.engine.notify_host_passthrough_char(upper);
                } else if vk == VK_BACK.0
                    || vk == VK_DELETE.0
                    || vk == VK_RETURN.0
                    || vk == VK_TAB.0
                    || (VK_LEFT.0..=VK_DOWN.0).contains(&vk)
                    || vk == VK_HOME.0
                    || vk == VK_END.0
                {
                    sess.engine.notify_host_context_break();
                }
            } else if !has_composition && modifiers.shift {
                sess.engine.notify_host_context_break();
            }
            return sess.build_action(false, None);
        };

        let res = sess.engine.process_key(key_event);
        if res.context_changed {
            sess.selected_candidate = 0;
        }
        let action = sess.build_action(res.handled, res.committed);
        self.propagate_commit(session_id);
        action
    }

    fn handle_key_up(
        &mut self,
        session_id: u64,
        vk: u16,
        _modifiers: ImeKeyModifiers,
        confirmed_shift_tap: bool,
    ) -> ImeEngineAction {
        let sess = self.get_or_create_session(session_id);
        let toggle_mode = sess.engine.config().shift_toggle_mode;
        if is_shift_toggle_vk(vk, toggle_mode) && (sess.shift_tap_pending || confirmed_shift_tap) {
            sess.shift_tap_pending = false;
            let res = sess
                .engine
                .process_key(KeyEvent::simple(KeyCode::ShiftToggle));
            sess.selected_candidate = 0;
            let action = sess.build_action(res.handled, res.committed);
            self.propagate_commit(session_id);
            return action;
        }
        sess.build_action(false, None)
    }

    fn handle_select_candidate(
        &mut self,
        session_id: u64,
        index_on_page: usize,
    ) -> ImeEngineAction {
        let sess = self.get_or_create_session(session_id);
        let committed = sess.engine.commit_candidate(index_on_page);
        sess.selected_candidate = 0;
        let action = sess.build_action(committed.is_some(), committed);
        self.propagate_commit(session_id);
        action
    }

    fn propagate_commit(&mut self, source_session_id: u64) {
        let (rec_opt, bigrams) = match self.sessions.get_mut(&source_session_id) {
            Some(s) => (
                s.engine.take_last_commit(),
                s.engine.take_last_commit_bigrams(),
            ),
            None => return,
        };
        if rec_opt.is_none() && bigrams.is_empty() {
            return;
        }

        let mut entries = Vec::new();
        let mut current_version = self.user_dict.version();
        if let Some(ref rec) = rec_opt {
            let entry = self.user_dict.record_commit(
                &rec.code,
                &rec.syllables,
                &rec.text,
                rec.is_auto_formed,
                rec.timestamp_ms,
                "local",
            );
            current_version = current_version.max(entry.updated_version);
            entries.push(entry);
        }
        let mut bigrams_changed = 0usize;
        for bg in &bigrams {
            if self.user_dict.merge_bigram(bg) {
                bigrams_changed += 1;
            }
        }
        if !entries.is_empty() || !bigrams.is_empty() {
            let delta = UserDictDelta {
                since_version: 0,
                current_version,
                entries,
                bigrams,
                tombstones: Vec::new(),
            };
            for (&sid, sess) in self.sessions.iter_mut() {
                if sid != source_session_id {
                    sess.engine.merge_user_dict_delta(&delta);
                }
            }
        }
        if bigrams_changed > 0 {
            self.dirty_bigram_commits += bigrams_changed;
            if self.dirty_bigram_commits >= 4 {
                if let Some(ref path) = self.bigrams_path {
                    if self.user_dict.save_bigrams_atomic(path).is_ok() {
                        self.dirty_bigram_commits = 0;
                    }
                }
            }
        }
        if let Some(rec) = rec_opt {
            if let Some(ref bridge) = self.daemon_bridge {
                bridge.record_commit(rec);
            }
        }
    }
}

impl Drop for EngineHub {
    fn drop(&mut self) {
        if self.dirty_bigram_commits > 0 {
            if let Some(ref path) = self.bigrams_path {
                let _ = self.user_dict.save_bigrams_atomic(path);
                self.dirty_bigram_commits = 0;
            }
        }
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

fn is_toggle_punctuation_hotkey(vk: u16, modifiers: ImeKeyModifiers) -> bool {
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

fn translate_chinese_vk(
    vk: u16,
    modifiers: ImeKeyModifiers,
    has_composition: bool,
    is_inline_english: bool,
    config: &ImeConfig,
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
        if config.mixed_en.inline_capital_english || has_composition {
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
                && (is_inline_english || config.minus_equal_paging) =>
            {
                return Some(KeyEvent::char_key('-'))
            }
            v if v == VK_OEM_PLUS.0
                && !modifiers.shift
                && !is_inline_english
                && config.minus_equal_paging =>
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
