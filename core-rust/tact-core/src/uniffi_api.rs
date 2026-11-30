//! UniFFI-ready cross-language facade exposing `tact-core` to Swift (iOS/macOS)
//! and Kotlin (Android) with zero networking dependencies.
//!
//! When built with `--features uniffi`, UniFFI proc-macro scaffolding is generated
//! automatically alongside the reference interface contract in `src/tact_core.udl`.

use crate::antiloop::{content_hash_hex, AntiLoopFilter, DEFAULT_ANTILOOP_WINDOW_MS};
use crate::crypto::{
    derive_room_keys, CipherSuite, ClipboardPayload, DeviceKeypair, RoomKeys, WireEnvelope,
};
use crate::gesture::{
    CursorMoveScope, GestureConfig, GestureEngine, GestureEvent, KeyboardLayout, TouchPhase,
    TouchPoint,
};
use crate::ime::{
    load_layered_dict_or_builtin, ActiveDictManifest, FuzzyPinyinConfig, ImeCommitRecord,
    ImeConfig, InputContext, InputEngine, InputMode, KeyCode, KeyEvent, MixedEnConfig,
    PinyinEngine, PunctuationConfig, UserDictDelta, UserWordEntry,
};
use crate::sensitive::{
    ClipboardMetadata, SensitiveFilter, SensitivityVerdict, WindowsClipboardFormat,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use thiserror::Error;

/// Error exposed across FFI boundaries.
#[derive(Debug, Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum FfiError {
    #[error("crypto error: {msg}")]
    Crypto { msg: String },
    #[error("invalid argument: {msg}")]
    InvalidArgument { msg: String },
    #[error("internal lock poisoned")]
    LockPoisoned,
}

/// FFI-safe configuration record for the Swipe 3-in-1 gesture engine.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiGestureConfig {
    pub glide_typing_enabled: bool,
    pub cursor_move_enabled: bool,
    pub cursor_full_keyboard: bool,
    pub swipe_up_symbol_enabled: bool,
}

impl Default for FfiGestureConfig {
    fn default() -> Self {
        Self {
            glide_typing_enabled: true,
            cursor_move_enabled: true,
            cursor_full_keyboard: false,
            swipe_up_symbol_enabled: true,
        }
    }
}

impl From<FfiGestureConfig> for GestureConfig {
    fn from(value: FfiGestureConfig) -> Self {
        Self {
            glide_typing_enabled: value.glide_typing_enabled,
            cursor_move_enabled: value.cursor_move_enabled,
            cursor_move_scope: if value.cursor_full_keyboard {
                CursorMoveScope::FullKeyboard
            } else {
                CursorMoveScope::SpacebarOnly
            },
            swipe_up_symbol_enabled: value.swipe_up_symbol_enabled,
            ..GestureConfig::default()
        }
    }
}

/// FFI-safe touch phase enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiTouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

impl From<FfiTouchPhase> for TouchPhase {
    fn from(value: FfiTouchPhase) -> Self {
        match value {
            FfiTouchPhase::Down => TouchPhase::Down,
            FfiTouchPhase::Move => TouchPhase::Move,
            FfiTouchPhase::Up => TouchPhase::Up,
            FfiTouchPhase::Cancel => TouchPhase::Cancel,
        }
    }
}

/// FFI-safe gesture event enum.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiGestureEvent {
    Tap {
        key_id: String,
        label: String,
    },
    SwipeUpSymbol {
        key_id: String,
        symbol: String,
    },
    CursorMove {
        delta: i32,
    },
    CursorMoveEnd,
    GlideUpdate {
        keys_traversed: Vec<String>,
    },
    GlideCommit {
        best_word: String,
        candidates: Vec<String>,
    },
    Ignored {
        reason: String,
    },
}

impl From<GestureEvent> for FfiGestureEvent {
    fn from(ev: GestureEvent) -> Self {
        match ev {
            GestureEvent::Tap { key_id, label } => Self::Tap { key_id, label },
            GestureEvent::SwipeUpSymbol { key_id, symbol } => {
                Self::SwipeUpSymbol { key_id, symbol }
            }
            GestureEvent::CursorMove { delta } => Self::CursorMove { delta },
            GestureEvent::CursorMoveEnd => Self::CursorMoveEnd,
            GestureEvent::GlideUpdate { keys_traversed } => Self::GlideUpdate { keys_traversed },
            GestureEvent::GlideCommit {
                best_word,
                candidates,
                ..
            } => Self::GlideCommit {
                best_word,
                candidates,
            },
            GestureEvent::Ignored { reason } => Self::Ignored {
                reason: format!("{reason:?}"),
            },
        }
    }
}

/// FFI-safe IME context snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiImeContext {
    pub is_chinese: bool,
    pub preedit: String,
    pub segmented_preedit: String,
    pub candidates: Vec<String>,
    pub page_index: u32,
    pub has_next_page: bool,
    pub has_prev_page: bool,
}

impl From<InputContext> for FfiImeContext {
    fn from(ctx: InputContext) -> Self {
        Self {
            is_chinese: ctx.mode == InputMode::Chinese,
            preedit: ctx.preedit,
            segmented_preedit: ctx.segmented_preedit,
            candidates: ctx.candidates.into_iter().map(|c| c.text).collect(),
            page_index: ctx.page_index as u32,
            has_next_page: ctx.has_next_page,
            has_prev_page: ctx.has_prev_page,
        }
    }
}

/// FFI-safe key processing result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiKeyResult {
    pub handled: bool,
    pub committed: Option<String>,
    pub context: FfiImeContext,
}

/// FFI-safe fuzzy Pinyin configuration (`FuzzyPinyinConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiFuzzyPinyinConfig {
    pub enabled: bool,
    pub z_zh: bool,
    pub c_ch: bool,
    pub s_sh: bool,
    pub l_n: bool,
    pub f_h: bool,
    pub r_l: bool,
    pub k_g: bool,
    pub an_ang: bool,
    pub en_eng: bool,
    pub in_ing: bool,
    pub ian_iang: bool,
    pub uan_uang: bool,
    pub u_v: bool,
    pub penalty_q16: i32,
}

impl Default for FfiFuzzyPinyinConfig {
    fn default() -> Self {
        FuzzyPinyinConfig::default().into()
    }
}

impl From<FuzzyPinyinConfig> for FfiFuzzyPinyinConfig {
    fn from(c: FuzzyPinyinConfig) -> Self {
        Self {
            enabled: c.enabled,
            z_zh: c.z_zh,
            c_ch: c.c_ch,
            s_sh: c.s_sh,
            l_n: c.l_n,
            f_h: c.f_h,
            r_l: c.r_l,
            k_g: c.k_g,
            an_ang: c.an_ang,
            en_eng: c.en_eng,
            in_ing: c.in_ing,
            ian_iang: c.ian_iang,
            uan_uang: c.uan_uang,
            u_v: c.u_v,
            penalty_q16: c.penalty_q16,
        }
    }
}

impl From<FfiFuzzyPinyinConfig> for FuzzyPinyinConfig {
    fn from(c: FfiFuzzyPinyinConfig) -> Self {
        Self {
            enabled: c.enabled,
            z_zh: c.z_zh,
            c_ch: c.c_ch,
            s_sh: c.s_sh,
            l_n: c.l_n,
            f_h: c.f_h,
            r_l: c.r_l,
            k_g: c.k_g,
            an_ang: c.an_ang,
            en_eng: c.en_eng,
            in_ing: c.in_ing,
            ian_iang: c.ian_iang,
            uan_uang: c.uan_uang,
            u_v: c.u_v,
            penalty_q16: c.penalty_q16,
        }
    }
}

/// FFI-safe mixed Chinese-English configuration (`MixedEnConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiMixedEnConfig {
    pub enabled: bool,
    pub auto_promote_non_pinyin: bool,
    pub inline_capital_english: bool,
    pub auto_space_between_zh_en: bool,
    pub english_punct_after_inline_en: bool,
}

impl Default for FfiMixedEnConfig {
    fn default() -> Self {
        MixedEnConfig::default().into()
    }
}

impl From<MixedEnConfig> for FfiMixedEnConfig {
    fn from(c: MixedEnConfig) -> Self {
        Self {
            enabled: c.enabled,
            auto_promote_non_pinyin: c.auto_promote_non_pinyin,
            inline_capital_english: c.inline_capital_english,
            auto_space_between_zh_en: c.auto_space_between_zh_en,
            english_punct_after_inline_en: c.english_punct_after_inline_en,
        }
    }
}

impl From<FfiMixedEnConfig> for MixedEnConfig {
    fn from(c: FfiMixedEnConfig) -> Self {
        Self {
            enabled: c.enabled,
            auto_promote_non_pinyin: c.auto_promote_non_pinyin,
            inline_capital_english: c.inline_capital_english,
            auto_space_between_zh_en: c.auto_space_between_zh_en,
            english_punct_after_inline_en: c.english_punct_after_inline_en,
        }
    }
}

/// FFI-safe Chinese punctuation configuration (`PunctuationConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiPunctuationConfig {
    pub chinese_punctuation: bool,
    pub smart_digit_halfwidth: bool,
    pub comma_period_paging: bool,
}

impl Default for FfiPunctuationConfig {
    fn default() -> Self {
        PunctuationConfig::default().into()
    }
}

impl From<PunctuationConfig> for FfiPunctuationConfig {
    fn from(c: PunctuationConfig) -> Self {
        Self {
            chinese_punctuation: c.chinese_punctuation,
            smart_digit_halfwidth: c.smart_digit_halfwidth,
            comma_period_paging: c.comma_period_paging,
        }
    }
}

impl From<FfiPunctuationConfig> for PunctuationConfig {
    fn from(c: FfiPunctuationConfig) -> Self {
        Self {
            chinese_punctuation: c.chinese_punctuation,
            smart_digit_halfwidth: c.smart_digit_halfwidth,
            comma_period_paging: c.comma_period_paging,
        }
    }
}

/// FFI-safe V2 IME runtime configuration (`ImeConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiImeConfig {
    pub page_size: u32,
    pub fuzzy: FfiFuzzyPinyinConfig,
    pub mixed_en: FfiMixedEnConfig,
    pub punctuation: FfiPunctuationConfig,
    pub shift_commit_raw_preedit: bool,
    pub auto_word_formation: bool,
}

impl Default for FfiImeConfig {
    fn default() -> Self {
        ImeConfig::default().into()
    }
}

impl From<ImeConfig> for FfiImeConfig {
    fn from(c: ImeConfig) -> Self {
        Self {
            page_size: c.page_size as u32,
            fuzzy: c.fuzzy.into(),
            mixed_en: c.mixed_en.into(),
            punctuation: c.punctuation.into(),
            shift_commit_raw_preedit: c.shift_commit_raw_preedit,
            auto_word_formation: c.auto_word_formation,
        }
    }
}

impl From<FfiImeConfig> for ImeConfig {
    fn from(c: FfiImeConfig) -> Self {
        Self {
            schema_version: 1,
            page_size: (c.page_size as usize).clamp(1, 9),
            fuzzy: c.fuzzy.into(),
            mixed_en: c.mixed_en.into(),
            punctuation: c.punctuation.into(),
            shift_commit_raw_preedit: c.shift_commit_raw_preedit,
            auto_word_formation: c.auto_word_formation,
        }
    }
}

/// FFI-safe user dictionary entry for E2EE delta sync across mobile/desktop shells.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiUserWordEntry {
    pub code: String,
    pub syllables: String,
    pub text: String,
    pub hit_count: u32,
    pub last_used_ms: u64,
    pub updated_version: u64,
    pub source_device_id: String,
}

impl From<UserWordEntry> for FfiUserWordEntry {
    fn from(e: UserWordEntry) -> Self {
        Self {
            code: e.code,
            syllables: e.syllables,
            text: e.text,
            hit_count: e.hit_count,
            last_used_ms: e.last_used_ms,
            updated_version: e.updated_version,
            source_device_id: e.source_device_id,
        }
    }
}

impl From<FfiUserWordEntry> for UserWordEntry {
    fn from(e: FfiUserWordEntry) -> Self {
        Self {
            code: e.code,
            syllables: e.syllables,
            text: e.text,
            hit_count: e.hit_count,
            last_used_ms: e.last_used_ms,
            updated_version: e.updated_version,
            source_device_id: e.source_device_id,
        }
    }
}

/// FFI-safe user dictionary delta payload.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiUserDictDelta {
    pub since_version: u64,
    pub current_version: u64,
    pub entries: Vec<FfiUserWordEntry>,
}

impl From<UserDictDelta> for FfiUserDictDelta {
    fn from(d: UserDictDelta) -> Self {
        Self {
            since_version: d.since_version,
            current_version: d.current_version,
            entries: d.entries.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<FfiUserDictDelta> for UserDictDelta {
    fn from(d: FfiUserDictDelta) -> Self {
        Self {
            since_version: d.since_version,
            current_version: d.current_version,
            entries: d.entries.into_iter().map(Into::into).collect(),
        }
    }
}

/// FFI-safe IME commit metadata emitted after a selection/auto-word commit.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiImeCommitRecord {
    pub code: String,
    pub syllables: String,
    pub text: String,
    pub is_auto_formed: bool,
    pub timestamp_ms: u64,
}

impl From<ImeCommitRecord> for FfiImeCommitRecord {
    fn from(r: ImeCommitRecord) -> Self {
        Self {
            code: r.code,
            syllables: r.syllables,
            text: r.text,
            is_auto_formed: r.is_auto_formed,
            timestamp_ms: r.timestamp_ms,
        }
    }
}

/// FFI-safe clipboard sensitivity inspection input.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiClipboardMetadata {
    pub windows_format_names: Vec<String>,
    pub android_is_sensitive: bool,
    pub macos_pasteboard_types: Vec<String>,
    pub markers: Vec<String>,
}

/// FFI-safe sensitivity verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiSensitivityResult {
    pub is_sensitive: bool,
    pub reason: Option<String>,
}

/// Thread-safe handle wrapping [`GestureEngine`] for Swift/Kotlin callers.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiGestureEngine {
    inner: Mutex<GestureEngine>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiGestureEngine {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(config: FfiGestureConfig) -> Self {
        Self {
            inner: Mutex::new(GestureEngine::new(
                KeyboardLayout::default_qwerty(),
                config.into(),
            )),
        }
    }

    pub fn update_config(&self, config: FfiGestureConfig) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_config(config.into());
        Ok(())
    }

    pub fn process_touch(
        &self,
        x: f32,
        y: f32,
        timestamp_ms: u64,
        phase: FfiTouchPhase,
    ) -> Result<Vec<FfiGestureEvent>, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let events = guard.process_touch(TouchPoint {
            x,
            y,
            timestamp_ms,
            phase: phase.into(),
        });
        Ok(events.into_iter().map(FfiGestureEvent::from).collect())
    }

    pub fn reset(&self) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.reset();
        Ok(())
    }
}

/// Thread-safe handle wrapping [`PinyinEngine`] for Swift/Kotlin callers.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiImeEngine {
    inner: Mutex<PinyinEngine>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiImeEngine {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new_builtin() -> Self {
        Self {
            inner: Mutex::new(PinyinEngine::new_builtin()),
        }
    }

    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new_with_config(config: FfiImeConfig) -> Self {
        let mut eng = PinyinEngine::new_builtin();
        eng.update_config(config.into());
        Self {
            inner: Mutex::new(eng),
        }
    }

    pub fn update_config(&self, config: FfiImeConfig) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.update_config(config.into());
        Ok(())
    }

    pub fn load_dict_layers(
        &self,
        data_dicts_dir: Option<String>,
        install_dicts_dir: Option<String>,
        manifest_json: String,
    ) -> Result<(), FfiError> {
        let manifest: ActiveDictManifest = if manifest_json.trim().is_empty() {
            ActiveDictManifest::default()
        } else {
            serde_json::from_str(&manifest_json).map_err(|e| FfiError::InvalidArgument {
                msg: format!("invalid active dict manifest JSON: {e}"),
            })?
        };
        let d_path = data_dicts_dir.map(PathBuf::from);
        let i_path = install_dicts_dir.map(PathBuf::from);
        let layered = load_layered_dict_or_builtin(d_path.as_deref(), i_path.as_deref(), &manifest);
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_layered_dict(Arc::new(layered));
        Ok(())
    }

    pub fn merge_user_dict_delta(&self, delta: FfiUserDictDelta) -> Result<u32, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.merge_user_dict_delta(&delta.into()) as u32)
    }

    pub fn take_last_commit(&self) -> Result<Option<FfiImeCommitRecord>, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.take_last_commit().map(Into::into))
    }

    pub fn notify_host_passthrough_char(&self, ch: String) -> Result<(), FfiError> {
        if let Some(c) = ch.chars().next() {
            let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
            guard.notify_host_passthrough_char(c);
        }
        Ok(())
    }

    pub fn process_char(&self, ch: String) -> Result<FfiKeyResult, FfiError> {
        let mut chars = ch.chars();
        let c = chars.next().ok_or_else(|| FfiError::InvalidArgument {
            msg: "empty character string".to_string(),
        })?;
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let res = guard.process_key(KeyEvent::char_key(c));
        Ok(FfiKeyResult {
            handled: res.handled,
            committed: res.committed,
            context: guard.context().into(),
        })
    }

    pub fn process_special_key(&self, key_name: String) -> Result<FfiKeyResult, FfiError> {
        let code = match key_name.to_ascii_lowercase().as_str() {
            "backspace" => KeyCode::Backspace,
            "space" => KeyCode::Space,
            "enter" => KeyCode::Enter,
            "escape" => KeyCode::Escape,
            "page_up" => KeyCode::PageUp,
            "page_down" => KeyCode::PageDown,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "shift_toggle" => KeyCode::ShiftToggle,
            "toggle_punctuation" => KeyCode::TogglePunctuation,
            other => {
                return Err(FfiError::InvalidArgument {
                    msg: format!("unknown special key: {other}"),
                })
            }
        };
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let res = guard.process_key(KeyEvent::simple(code));
        Ok(FfiKeyResult {
            handled: res.handled,
            committed: res.committed,
            context: guard.context().into(),
        })
    }

    pub fn commit_candidate(&self, index_on_page: u32) -> Result<Option<String>, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.commit_candidate(index_on_page as usize))
    }

    pub fn context(&self) -> Result<FfiImeContext, FfiError> {
        let guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.context().into())
    }

    pub fn reset(&self) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.reset();
        Ok(())
    }
}

/// Thread-safe handle wrapping [`AntiLoopFilter`] for Swift/Kotlin callers.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiAntiLoopFilter {
    inner: Mutex<AntiLoopFilter>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiAntiLoopFilter {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(window_ms: u64) -> Self {
        let w = if window_ms == 0 {
            DEFAULT_ANTILOOP_WINDOW_MS
        } else {
            window_ms
        };
        Self {
            inner: Mutex::new(AntiLoopFilter::new(w)),
        }
    }

    pub fn record_remote_write(&self, text: String) -> Result<String, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let hash = guard.record_remote_write(text.as_bytes());
        Ok(hex::encode(hash))
    }

    pub fn should_ignore(&self, text: String) -> Result<bool, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.should_ignore(text.as_bytes()))
    }
}

/// Thread-safe E2EE session handle wrapping room keys & device identity for FFI callers.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiCryptoSession {
    device_id: String,
    keys: RoomKeys,
    use_aes_gcm: bool,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiCryptoSession {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn from_passphrase(
        passphrase: String,
        salt: Vec<u8>,
        device_id: Option<String>,
        use_aes_gcm: bool,
    ) -> Result<Self, FfiError> {
        let keys = derive_room_keys(passphrase.as_bytes(), &salt)
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let dev = device_id.unwrap_or_else(|| DeviceKeypair::generate().device_fingerprint());
        Ok(Self {
            device_id: dev,
            keys,
            use_aes_gcm,
        })
    }

    pub fn room_id(&self) -> String {
        self.keys.room_id.clone()
    }

    pub fn device_id(&self) -> String {
        self.device_id.clone()
    }

    pub fn encrypt_clipboard_text(
        &self,
        text: String,
        timestamp_ms: u64,
    ) -> Result<Vec<u8>, FfiError> {
        let cipher = if self.use_aes_gcm {
            CipherSuite::Aes256Gcm
        } else {
            CipherSuite::XChaCha20Poly1305
        };
        let payload = ClipboardPayload::new_text(text, self.device_id.clone(), timestamp_ms);
        let plain = payload
            .to_json_bytes()
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let env = WireEnvelope::seal_room(
            cipher,
            &self.keys.encryption_key,
            &self.keys.room_id,
            self.device_id.clone(),
            timestamp_ms,
            &plain,
        )
        .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        env.to_bytes()
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })
    }

    pub fn decrypt_clipboard_text(&self, wire_bytes: Vec<u8>) -> Result<String, FfiError> {
        let env = WireEnvelope::from_bytes(&wire_bytes)
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let plain = env
            .open_room(&self.keys.encryption_key, &self.keys.room_id)
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let payload = ClipboardPayload::from_json_bytes(&plain)
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        Ok(payload.text)
    }
}

/// Top-level FFI function checking cross-platform clipboard sensitivity metadata.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn check_clipboard_sensitivity(meta: FfiClipboardMetadata) -> FfiSensitivityResult {
    let internal = ClipboardMetadata {
        windows_formats: meta
            .windows_format_names
            .into_iter()
            .map(|name| WindowsClipboardFormat::new(name, None))
            .collect(),
        android_is_sensitive: meta.android_is_sensitive,
        macos_pasteboard_types: meta.macos_pasteboard_types,
        markers: meta.markers,
    };
    match SensitiveFilter::new().evaluate(&internal) {
        SensitivityVerdict::Allowed => FfiSensitivityResult {
            is_sensitive: false,
            reason: None,
        },
        SensitivityVerdict::Rejected(reason) => FfiSensitivityResult {
            is_sensitive: true,
            reason: Some(format!("{reason:?}")),
        },
    }
}

/// Top-level FFI helper computing the SHA-256 hex digest of UTF-8 clipboard text.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn clipboard_sha256_hex(text: String) -> String {
    content_hash_hex(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_facade_end_to_end_smoke() {
        // IME via FFI handle
        let ime = FfiImeEngine::new_builtin();
        for ch in ["n", "i", "h", "a", "o"] {
            let r = ime.process_char(ch.to_string()).unwrap();
            assert!(r.handled);
        }
        let committed = ime.process_char("1".to_string()).unwrap().committed;
        assert_eq!(committed.as_deref(), Some("你好"));

        // IME V2 via FFI handle (config, delta merge, commit metadata, passthrough digit)
        let cfg = FfiImeConfig {
            page_size: 7,
            fuzzy: FfiFuzzyPinyinConfig {
                enabled: true,
                l_n: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let ime_v2 = FfiImeEngine::new_with_config(cfg);
        let merged = ime_v2
            .merge_user_dict_delta(FfiUserDictDelta {
                since_version: 0,
                current_version: 1,
                entries: vec![FfiUserWordEntry {
                    code: "funingna".to_string(),
                    syllables: "fu ning na".to_string(),
                    text: "芙宁娜".to_string(),
                    hit_count: 5,
                    last_used_ms: 9_000_000_000_000,
                    updated_version: 1,
                    source_device_id: "ios-test".to_string(),
                }],
            })
            .unwrap();
        assert_eq!(merged, 1);
        for ch in ["f", "u", "n", "i", "n", "g", "n", "a"] {
            ime_v2.process_char(ch.to_string()).unwrap();
        }
        assert_eq!(
            ime_v2
                .context()
                .unwrap()
                .candidates
                .first()
                .map(|s| s.as_str()),
            Some("芙宁娜")
        );
        let picked = ime_v2.commit_candidate(0).unwrap();
        assert_eq!(picked.as_deref(), Some("芙宁娜"));
        assert!(ime_v2.take_last_commit().unwrap().is_some());

        // Crypto via FFI handle
        let s1 = FfiCryptoSession::from_passphrase("demo-secret".to_string(), vec![], None, false)
            .unwrap();
        let s2 = FfiCryptoSession::from_passphrase("demo-secret".to_string(), vec![], None, false)
            .unwrap();
        assert_eq!(s1.room_id(), s2.room_id());
        let wire = s1
            .encrypt_clipboard_text("hello from iOS".to_string(), 1000)
            .unwrap();
        assert_eq!(s2.decrypt_clipboard_text(wire).unwrap(), "hello from iOS");

        // Anti-loopback via FFI handle
        let al = FfiAntiLoopFilter::new(2000);
        al.record_remote_write("hello from iOS".to_string())
            .unwrap();
        assert!(al.should_ignore("hello from iOS".to_string()).unwrap());
        assert!(!al.should_ignore("fresh copy".to_string()).unwrap());

        // Sensitivity via FFI function
        let res = check_clipboard_sensitivity(FfiClipboardMetadata {
            macos_pasteboard_types: vec!["org.nspasteboard.ConcealedType".to_string()],
            ..Default::default()
        });
        assert!(res.is_sensitive);

        // Gesture via FFI handle
        let g = FfiGestureEngine::new(FfiGestureConfig::default());
        g.process_touch(36.0, 81.0, 0, FfiTouchPhase::Down).unwrap();
        let evs = g.process_touch(36.0, 81.0, 40, FfiTouchPhase::Up).unwrap();
        assert_eq!(
            evs,
            vec![FfiGestureEvent::Tap {
                key_id: "a".to_string(),
                label: "a".to_string(),
            }]
        );
    }
}
