//! UniFFI-ready cross-language facade exposing `tact-core` to Swift (iOS/macOS)
//! and Kotlin (Android) with zero networking dependencies.
//!
//! When built with `--features uniffi`, UniFFI proc-macro scaffolding is generated
//! automatically alongside the reference interface contract in `src/tact_core.udl`.

use crate::antiloop::{content_hash_hex, AntiLoopFilter, DEFAULT_ANTILOOP_WINDOW_MS};
use crate::crypto::{
    build_storage_record_aad, compute_relay_hmac, decrypt_aead, derive_room_keys, encrypt_aead,
    generate_nonce, generate_room_secret_hex, CipherSuite, ClipboardPayload, DeviceKeypair,
    RoomKeys, WireEnvelope, OUTBOX_BLOB_AAD, STORAGE_KEY_CHECK_AAD, STORAGE_KEY_CHECK_PLAINTEXT,
};
use crate::gesture::{
    CursorMoveScope, GestureConfig, GestureEngine, GestureEvent, KeyboardLayout, TouchPhase,
    TouchPoint, TrajectoryFixture,
};
use crate::ime::{
    load_layered_dict_or_builtin, ActiveDictManifest, BinaryDict, ChineseScriptMode, Dictionary,
    FuzzyPinyinConfig, ImeCommitRecord, ImeConfig, InputContext, InputEngine, InputMode, KeyCode,
    KeyEvent, MixedEnConfig, MmapDict, PinyinEngine, PunctuationConfig, RimeSchema, UserDictDelta,
    UserWordEntry,
};
use crate::pairing::SyncPairingBundle;
use crate::sensitive::{
    ClipboardMetadata, SensitiveFilter, SensitivityVerdict, WindowsClipboardFormat,
};
use serde::Deserialize;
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
    pub caret_back: u32,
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
    pub auto_pair_quotes_and_brackets: bool,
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
            auto_pair_quotes_and_brackets: c.auto_pair_quotes_and_brackets,
        }
    }
}

impl From<FfiPunctuationConfig> for PunctuationConfig {
    fn from(c: FfiPunctuationConfig) -> Self {
        Self {
            chinese_punctuation: c.chinese_punctuation,
            smart_digit_halfwidth: c.smart_digit_halfwidth,
            comma_period_paging: c.comma_period_paging,
            auto_pair_quotes_and_brackets: c.auto_pair_quotes_and_brackets,
        }
    }
}

/// FFI-safe Simplified/Traditional Chinese script output mode (`ChineseScriptMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiChineseScriptMode {
    #[default]
    Simplified,
    Traditional,
}

impl From<ChineseScriptMode> for FfiChineseScriptMode {
    fn from(mode: ChineseScriptMode) -> Self {
        match mode {
            ChineseScriptMode::Simplified => Self::Simplified,
            ChineseScriptMode::Traditional => Self::Traditional,
        }
    }
}

impl From<FfiChineseScriptMode> for ChineseScriptMode {
    fn from(mode: FfiChineseScriptMode) -> Self {
        match mode {
            FfiChineseScriptMode::Simplified => Self::Simplified,
            FfiChineseScriptMode::Traditional => Self::Traditional,
        }
    }
}

/// FFI-safe V2 IME runtime configuration (`ImeConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiImeConfig {
    pub page_size: u32,
    pub chinese_script: FfiChineseScriptMode,
    pub fuzzy: FfiFuzzyPinyinConfig,
    pub mixed_en: FfiMixedEnConfig,
    pub punctuation: FfiPunctuationConfig,
    pub shift_commit_raw_preedit: bool,
    pub auto_word_formation: bool,
    pub contextual_prediction: bool,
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
            chinese_script: c.chinese_script.into(),
            fuzzy: c.fuzzy.into(),
            mixed_en: c.mixed_en.into(),
            punctuation: c.punctuation.into(),
            shift_commit_raw_preedit: c.shift_commit_raw_preedit,
            auto_word_formation: c.auto_word_formation,
            contextual_prediction: c.contextual_prediction,
        }
    }
}

impl From<FfiImeConfig> for ImeConfig {
    fn from(c: FfiImeConfig) -> Self {
        Self {
            schema_version: 1,
            page_size: (c.page_size as usize).clamp(1, 9),
            chinese_script: c.chinese_script.into(),
            fuzzy: c.fuzzy.into(),
            mixed_en: c.mixed_en.into(),
            punctuation: c.punctuation.into(),
            shift_commit_raw_preedit: c.shift_commit_raw_preedit,
            auto_word_formation: c.auto_word_formation,
            contextual_prediction: c.contextual_prediction,
            ..ImeConfig::default()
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
            unconfirmed: false,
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
            bigrams: Vec::new(),
            tombstones: Vec::new(),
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

/// FFI-safe clipboard history entry decrypted from local encrypted storage.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiClipboardHistoryEntry {
    pub id: String,
    pub text: String,
    pub content_hash: String,
    pub source_device_id: String,
    pub created_at_ms: u64,
    pub is_local: bool,
}

/// FFI-safe logical keyboard coordinate space dimensions (`360 x 216`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiLayoutSize {
    pub width: f32,
    pub height: f32,
}

/// FFI-safe E2EE clipboard-sync pairing configuration bundle (`tactinput://pair?...`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiSyncPairingBundle {
    pub version: u8,
    pub secret: String,
    pub room: Option<String>,
    pub relay_url: Option<String>,
    pub relay_token: Option<String>,
    pub routing: Option<String>,
}

impl From<SyncPairingBundle> for FfiSyncPairingBundle {
    fn from(b: SyncPairingBundle) -> Self {
        Self {
            version: b.version,
            secret: b.secret,
            room: b.room,
            relay_url: b.relay_url,
            relay_token: b.relay_token,
            routing: b.routing,
        }
    }
}

impl From<FfiSyncPairingBundle> for SyncPairingBundle {
    fn from(b: FfiSyncPairingBundle) -> Self {
        Self {
            version: b.version,
            secret: b.secret,
            room: b.room,
            relay_url: b.relay_url,
            relay_token: b.relay_token,
            routing: b.routing,
        }
    }
}

/// FFI-safe normalized touch coordinate (`360 x 216` space) for IME glide decoding.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiGlidePoint {
    pub x: f32,
    pub y: f32,
}

/// FFI-safe result from [`FfiImeEngine::decode_glide_points`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiGlideDecodeResult {
    pub best_code: String,
    pub alt_codes: Vec<String>,
    pub context: FfiImeContext,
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

    pub fn layout_size(&self) -> Result<FfiLayoutSize, FfiError> {
        let guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let layout = guard.layout();
        Ok(FfiLayoutSize {
            width: layout.width,
            height: layout.height,
        })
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

    pub fn replay_trajectory_json(
        &self,
        fixture_json: String,
    ) -> Result<Vec<FfiGestureEvent>, FfiError> {
        let fixture: TrajectoryFixture =
            serde_json::from_str(&fixture_json).map_err(|e| FfiError::InvalidArgument {
                msg: format!("invalid trajectory JSON: {e}"),
            })?;
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let prev_cfg = guard.config().clone();
        guard.set_config(fixture.config);
        let events = guard.replay_trajectory(&fixture.points);
        guard.set_config(prev_cfg);
        Ok(events.into_iter().map(FfiGestureEvent::from).collect())
    }

    pub fn reset(&self) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.reset();
        Ok(())
    }
}

fn parse_active_dict_manifest(manifest_json: &str) -> Result<ActiveDictManifest, FfiError> {
    if manifest_json.trim().is_empty() {
        return Ok(ActiveDictManifest::default());
    }
    serde_json::from_str(manifest_json).map_err(|e| FfiError::InvalidArgument {
        msg: format!("invalid active dict manifest JSON: {e}"),
    })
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
    pub fn new_with_mmap_dict(dict_path: String) -> Result<Self, FfiError> {
        let mmap = MmapDict::open(&dict_path).map_err(|e| FfiError::InvalidArgument {
            msg: format!("failed to open mmap dict '{dict_path}': {e}"),
        })?;
        let mut dict = Dictionary::builtin();
        dict.attach_mmap(mmap);
        Ok(Self {
            inner: Mutex::new(PinyinEngine::with_schema_and_dict(
                RimeSchema::default(),
                dict,
            )),
        })
    }

    /// Build the engine directly on its production dictionary layers.
    ///
    /// Keyboard extensions previously constructed a legacy engine, compiled its dictionary,
    /// and then discarded it in [`Self::load_dict_layers`]. This constructor performs the
    /// same layer resolution once, which keeps extension cold start on the critical path short.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new_with_dict_layers(
        data_dicts_dir: Option<String>,
        install_dicts_dir: Option<String>,
        manifest_json: String,
        config: FfiImeConfig,
    ) -> Self {
        // An unreadable manifest falls back to the default layer set rather than failing
        // the keyboard; `load_dict_layers` remains available for strict validation.
        let manifest = parse_active_dict_manifest(&manifest_json).unwrap_or_default();
        let d_path = data_dicts_dir.map(PathBuf::from);
        let i_path = install_dicts_dir.map(PathBuf::from);
        let layered = load_layered_dict_or_builtin(d_path.as_deref(), i_path.as_deref(), &manifest);
        Self {
            inner: Mutex::new(PinyinEngine::with_layered_dict(
                Arc::new(layered),
                config.into(),
            )),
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
        let manifest = parse_active_dict_manifest(&manifest_json)?;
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

    pub fn set_surrounding_context(&self, preceding_text: String) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_surrounding_context(&preceding_text);
        Ok(())
    }

    pub fn notify_host_context_break(&self) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.notify_host_context_break();
        Ok(())
    }

    pub fn reset_focus_context(&self) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.reset_focus_context();
        Ok(())
    }

    pub fn set_host_app(&self, app_name: Option<String>) -> Result<(), FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_host_app(app_name.as_deref());
        Ok(())
    }

    pub fn load_user_dict_file(&self, path: String) -> Result<u32, FfiError> {
        let p = PathBuf::from(&path);
        if !p.is_file() {
            return Ok(0);
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            return Ok(0);
        };
        let Ok(delta) = serde_json::from_str::<UserDictDelta>(&raw) else {
            return Ok(0);
        };
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.merge_user_dict_delta(&delta) as u32)
    }

    pub fn save_user_dict_file(&self, path: String) -> Result<(), FfiError> {
        let seed = {
            let guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
            guard.user_dict().export_full_seed()
        };
        let bytes = serde_json::to_vec(&seed).map_err(|e| FfiError::InvalidArgument {
            msg: format!("failed to serialize user dict: {e}"),
        })?;
        let target = PathBuf::from(&path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| FfiError::InvalidArgument {
                    msg: format!("failed to create user dict directory: {e}"),
                })?;
            }
        }
        let tmp = target.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, &bytes).map_err(|e| FfiError::InvalidArgument {
            msg: format!("failed to write user dict temp file: {e}"),
        })?;
        if let Err(err) = std::fs::rename(&tmp, &target) {
            if target.exists() {
                let _ = std::fs::remove_file(&target);
                std::fs::rename(&tmp, &target).map_err(|e| FfiError::InvalidArgument {
                    msg: format!("failed to replace user dict file: {e}"),
                })?;
            } else {
                let _ = std::fs::remove_file(&tmp);
                return Err(FfiError::InvalidArgument {
                    msg: format!("failed to persist user dict file: {err}"),
                });
            }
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
        let caret_back = guard.take_last_commit_caret_back() as u32;
        Ok(FfiKeyResult {
            handled: res.handled,
            committed: res.committed,
            caret_back,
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
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "delete" => KeyCode::Delete,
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
        let caret_back = guard.take_last_commit_caret_back() as u32;
        Ok(FfiKeyResult {
            handled: res.handled,
            committed: res.committed,
            caret_back,
            context: guard.context().into(),
        })
    }

    pub fn set_preedit(&self, pinyin: String) -> Result<FfiImeContext, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_preedit(&pinyin);
        Ok(guard.context().into())
    }

    pub fn set_chinese_mode(&self, is_chinese: bool) -> Result<FfiImeContext, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.set_mode(if is_chinese {
            InputMode::Chinese
        } else {
            InputMode::English
        });
        Ok(guard.context().into())
    }

    pub fn toggle_mode(&self) -> Result<FfiImeContext, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        guard.toggle_mode();
        Ok(guard.context().into())
    }

    pub fn next_page(&self) -> Result<FfiImeContext, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let _ = guard.next_page();
        Ok(guard.context().into())
    }

    pub fn prev_page(&self) -> Result<FfiImeContext, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let _ = guard.prev_page();
        Ok(guard.context().into())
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

    pub fn demote_user_word(&self, code: String, text: String) -> Result<bool, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.demote_user_word(&code, &text))
    }

    pub fn remove_user_word(&self, code: String, text: String) -> Result<bool, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        Ok(guard.remove_user_word(&code, &text))
    }

    pub fn all_candidates(&self, limit: u32) -> Result<Vec<String>, FfiError> {
        let guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let cap = (limit as usize).min(256);
        Ok(guard
            .all_candidates()
            .into_iter()
            .take(cap)
            .map(|c| c.text)
            .collect())
    }

    pub fn commit_candidate_global(&self, global_index: u32) -> Result<Option<String>, FfiError> {
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        match guard.commit_candidate_at_global_index(global_index as usize) {
            crate::ime::CandidateCommitOutcome::Committed(text) => Ok(Some(text)),
            crate::ime::CandidateCommitOutcome::PartialLocked
            | crate::ime::CandidateCommitOutcome::InvalidIndex => Ok(None),
        }
    }

    pub fn decode_glide_points(
        &self,
        points: Vec<FfiGlidePoint>,
    ) -> Result<FfiGlideDecodeResult, FfiError> {
        let raw_pts: Vec<(f32, f32)> = points.into_iter().map(|p| (p.x, p.y)).collect();
        let mut guard = self.inner.lock().map_err(|_| FfiError::LockPoisoned)?;
        let (best_code, alt_codes) = guard.decode_glide_points(&raw_pts);
        Ok(FfiGlideDecodeResult {
            best_code,
            alt_codes,
            context: guard.context().into(),
        })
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

/// Pure-offline storage cipher allowing the iOS Keyboard Extension (and other offline IMEs)
/// to verify `clipboard.db` keys, decrypt `clipboard_history` rows, and encrypt/decrypt
/// App Group outbox blobs without linking any networking crate.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiStorageCipher {
    keys: RoomKeys,
}

#[derive(Debug, Deserialize)]
struct StoredRowSecretPayload {
    text: String,
    source_device_id: String,
    is_local: bool,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiStorageCipher {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn from_passphrase(passphrase: String, room_salt: String) -> Result<Self, FfiError> {
        let keys = derive_room_keys(passphrase.trim().as_bytes(), room_salt.trim().as_bytes())
            .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        Ok(Self { keys })
    }

    pub fn room_id(&self) -> String {
        self.keys.room_id.clone()
    }

    pub fn verify_key_check(&self, nonce: Vec<u8>, ciphertext: Vec<u8>) -> bool {
        let Ok(plain) = decrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.keys.storage_key,
            &nonce,
            STORAGE_KEY_CHECK_AAD,
            &ciphertext,
        ) else {
            return false;
        };
        plain == STORAGE_KEY_CHECK_PLAINTEXT
    }

    pub fn decrypt_history_row(
        &self,
        id: String,
        created_at_ms: u64,
        content_hash: String,
        nonce: Vec<u8>,
        ciphertext: Vec<u8>,
    ) -> Result<FfiClipboardHistoryEntry, FfiError> {
        let aad = build_storage_record_aad(&id, created_at_ms, &content_hash);
        let plain = decrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.keys.storage_key,
            &nonce,
            &aad,
            &ciphertext,
        )
        .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let secret: StoredRowSecretPayload =
            serde_json::from_slice(&plain).map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        Ok(FfiClipboardHistoryEntry {
            id,
            text: secret.text,
            content_hash,
            source_device_id: secret.source_device_id,
            created_at_ms,
            is_local: secret.is_local,
        })
    }

    pub fn encrypt_outbox_blob(&self, plaintext: Vec<u8>) -> Result<Vec<u8>, FfiError> {
        let nonce = generate_nonce(CipherSuite::XChaCha20Poly1305);
        let ciphertext = encrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.keys.storage_key,
            &nonce,
            OUTBOX_BLOB_AAD,
            &plaintext,
        )
        .map_err(|e| FfiError::Crypto { msg: e.to_string() })?;
        let mut blob = Vec::with_capacity(nonce.len() + ciphertext.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ciphertext);
        Ok(blob)
    }

    pub fn decrypt_outbox_blob(&self, blob: Vec<u8>) -> Result<Vec<u8>, FfiError> {
        let nonce_len = CipherSuite::XChaCha20Poly1305.nonce_len();
        if blob.len() < nonce_len + 16 {
            return Err(FfiError::Crypto {
                msg: "outbox blob truncated".to_string(),
            });
        }
        let (nonce, ciphertext) = blob.split_at(nonce_len);
        decrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.keys.storage_key,
            nonce,
            OUTBOX_BLOB_AAD,
            ciphertext,
        )
        .map_err(|e| FfiError::Crypto { msg: e.to_string() })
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

/// Top-level FFI helper deriving a deterministic E2EE room ID preview from secret & room salt.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn derive_room_id_preview(secret: String, room_salt: String) -> Option<String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return None;
    }
    derive_room_keys(trimmed.as_bytes(), room_salt.trim().as_bytes())
        .ok()
        .map(|k| k.room_id.clone())
}

/// Top-level FFI helper generating a cryptographically random 256-bit hex room secret.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn generate_room_secret() -> String {
    generate_room_secret_hex()
}

/// Top-level FFI helper computing the relay HMAC-SHA256 authentication signature.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn compute_relay_hmac_hex(secret: String, room_id: String, unix_secs: u64) -> String {
    compute_relay_hmac(secret.as_bytes(), &room_id, unix_secs)
}

/// Top-level FFI helper encoding a [`FfiSyncPairingBundle`] into `tactinput://pair?v=1&...`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn encode_pairing_uri(bundle: FfiSyncPairingBundle) -> Result<String, FfiError> {
    SyncPairingBundle::from(bundle)
        .encode_uri()
        .map_err(|e| FfiError::InvalidArgument { msg: e.to_string() })
}

/// Top-level FFI helper decoding a `tactinput://pair?...` URI, legacy JSON, or bare hex secret.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn decode_pairing_uri(raw: String) -> Result<FfiSyncPairingBundle, FfiError> {
    SyncPairingBundle::decode_input(&raw)
        .map(Into::into)
        .map_err(|e| FfiError::InvalidArgument { msg: e.to_string() })
}

/// Compile the built-in Pinyin dictionary into a read-only `mmap`-friendly `TACTDICT` binary file.
/// Returns the number of entries written.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn compile_builtin_binary_dict(output_path: String) -> Result<u32, FfiError> {
    let entries = Dictionary::builtin().all_entries();
    let count = entries.len() as u32;
    BinaryDict::write_to_file(&output_path, &entries)
        .map_err(|e| FfiError::InvalidArgument { msg: e.to_string() })?;
    Ok(count)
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
        let size = g.layout_size().unwrap();
        assert_eq!(size.width, 360.0);
        assert_eq!(size.height, 216.0);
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

    #[test]
    fn ffi_dict_layers_constructor_matches_legacy_two_step_setup() {
        let config = FfiImeConfig {
            page_size: 7,
            ..FfiImeConfig::default()
        };
        let legacy = FfiImeEngine::new_builtin();
        legacy.update_config(config.clone()).unwrap();
        legacy
            .load_dict_layers(None, None, "{}".to_string())
            .unwrap();
        let direct = FfiImeEngine::new_with_dict_layers(None, None, "{}".to_string(), config);

        assert_eq!(direct.context().unwrap(), legacy.context().unwrap());
        for ch in ["s", "h", "i"] {
            assert_eq!(
                direct.process_char(ch.to_string()).unwrap(),
                legacy.process_char(ch.to_string()).unwrap()
            );
        }
        assert!(direct.context().unwrap().candidates.len() <= 7);
        assert_eq!(
            direct.process_special_key("space".to_string()).unwrap(),
            legacy.process_special_key("space".to_string()).unwrap()
        );

        // A corrupt manifest must not take the keyboard down; it falls back to defaults.
        let tolerant = FfiImeEngine::new_with_dict_layers(
            None,
            None,
            "{".to_string(),
            FfiImeConfig::default(),
        );
        let ctx = tolerant.set_preedit("nihao".to_string()).unwrap();
        assert_eq!(ctx.candidates.first().map(String::as_str), Some("你好"));
    }

    #[test]
    fn ffi_extended_ime_storage_and_helpers_work() {
        // Helpers
        let secret = generate_room_secret();
        assert_eq!(secret.len(), 64);
        assert!(derive_room_id_preview("  ".to_string(), "".to_string()).is_none());
        let rid1 = derive_room_id_preview(secret.clone(), "home".to_string()).unwrap();
        let rid2 = derive_room_id_preview(secret.clone(), "home".to_string()).unwrap();
        assert_eq!(rid1, rid2);
        assert_eq!(
            compute_relay_hmac_hex("k".into(), rid1.clone(), 1_700_000_000).len(),
            64
        );
        let pairing_uri = encode_pairing_uri(FfiSyncPairingBundle {
            version: 1,
            secret: secret.clone(),
            room: Some("home".to_string()),
            relay_url: Some("wss://relay.example.com/ws".to_string()),
            relay_token: Some("tok-123".to_string()),
            routing: Some("lan-first".to_string()),
        })
        .unwrap();
        let parsed_bundle = decode_pairing_uri(pairing_uri).unwrap();
        assert_eq!(parsed_bundle.secret, secret);
        assert_eq!(parsed_bundle.room.as_deref(), Some("home"));

        // Compile binary dict + mmap IME engine
        let dir = tempfile::tempdir().unwrap();
        let dict_path = dir.path().join("tact_pinyin.tactdict");
        let count = compile_builtin_binary_dict(dict_path.to_string_lossy().into_owned()).unwrap();
        assert!(count > 50);

        let ime =
            FfiImeEngine::new_with_mmap_dict(dict_path.to_string_lossy().into_owned()).unwrap();
        let ctx = ime.set_preedit("shi".to_string()).unwrap();
        assert!(ctx.is_chinese);
        assert!(!ctx.candidates.is_empty());
        assert!(ctx.has_next_page);
        let p1 = ime.next_page().unwrap();
        assert_eq!(p1.page_index, 1);
        let p0 = ime.prev_page().unwrap();
        assert_eq!(p0.page_index, 0);
        let en = ime.toggle_mode().unwrap();
        assert!(!en.is_chinese);
        let zh = ime.set_chinese_mode(true).unwrap();
        assert!(zh.is_chinese);

        // Storage cipher outbox + key check
        let cipher = FfiStorageCipher::from_passphrase(secret.clone(), "home".to_string()).unwrap();
        assert_eq!(cipher.room_id(), rid1);
        let blob = cipher
            .encrypt_outbox_blob(b"{\"text\":\"from keyboard\"}".to_vec())
            .unwrap();
        assert_eq!(
            cipher.decrypt_outbox_blob(blob.clone()).unwrap(),
            b"{\"text\":\"from keyboard\"}"
        );
        let wrong =
            FfiStorageCipher::from_passphrase("wrong-secret".to_string(), "home".to_string())
                .unwrap();
        assert!(wrong.decrypt_outbox_blob(blob).is_err());

        // Trajectory JSON replay via FfiGestureEngine
        let g = FfiGestureEngine::new(FfiGestureConfig::default());
        let json = r#"{
          "name": "tap_a",
          "description": "tap a",
          "points": [
            {"x": 36.0, "y": 81.0, "timestamp_ms": 0, "phase": "down"},
            {"x": 36.0, "y": 81.0, "timestamp_ms": 40, "phase": "up"}
          ],
          "expected_events": []
        }"#;
        let evs = g.replay_trajectory_json(json.to_string()).unwrap();
        assert_eq!(
            evs,
            vec![FfiGestureEvent::Tap {
                key_id: "a".to_string(),
                label: "a".to_string(),
            }]
        );
    }

    #[test]
    fn ffi_autopair_contextual_prediction_and_user_dict_file_roundtrip() {
        let cfg = FfiImeConfig {
            punctuation: FfiPunctuationConfig {
                auto_pair_quotes_and_brackets: true,
                ..FfiPunctuationConfig::default()
            },
            contextual_prediction: true,
            ..FfiImeConfig::default()
        };
        let ime = FfiImeEngine::new_with_config(cfg);
        let pair_res = ime.process_char("(".to_string()).unwrap();
        assert!(pair_res.handled);
        assert_eq!(pair_res.committed.as_deref(), Some("（）"));
        assert_eq!(pair_res.caret_back, 1);

        // Surrounding context & context break
        ime.set_surrounding_context("我".to_string()).unwrap();
        ime.notify_host_context_break().unwrap();
        ime.set_host_app(Some("Notes".to_string())).unwrap();
        ime.reset_focus_context().unwrap();

        // Save & reload learned user word + personal bigram
        let dir = tempfile::tempdir().unwrap();
        let user_dict_path = dir.path().join("nested").join("user_dict.json");
        let path_str = user_dict_path.to_string_lossy().into_owned();

        // Missing file returns 0 gracefully
        assert_eq!(ime.load_user_dict_file(path_str.clone()).unwrap(), 0);

        ime.merge_user_dict_delta(FfiUserDictDelta {
            since_version: 0,
            current_version: 1,
            entries: vec![FfiUserWordEntry {
                code: "funingna".to_string(),
                syllables: "fu ning na".to_string(),
                text: "芙宁娜".to_string(),
                hit_count: 4,
                last_used_ms: 9_000_000_000_000,
                updated_version: 1,
                source_device_id: "ios-test".to_string(),
            }],
        })
        .unwrap();
        for ch in ["n", "i", "h", "a", "o"] {
            ime.process_char(ch.to_string()).unwrap();
        }
        assert!(ime.commit_candidate(0).unwrap().is_some());
        ime.save_user_dict_file(path_str.clone()).unwrap();
        assert!(user_dict_path.is_file());

        let reloaded = FfiImeEngine::new_with_config(FfiImeConfig::default());
        let loaded_count = reloaded.load_user_dict_file(path_str).unwrap();
        assert!(loaded_count >= 1);
        let ctx = reloaded.set_preedit("funingna".to_string()).unwrap();
        assert_eq!(ctx.candidates.first().map(String::as_str), Some("芙宁娜"));
    }

    #[test]
    fn ffi_demote_and_remove_user_word() {
        let ime = FfiImeEngine::new_with_config(FfiImeConfig::default());
        ime.merge_user_dict_delta(FfiUserDictDelta {
            since_version: 0,
            current_version: 1,
            entries: vec![FfiUserWordEntry {
                code: "ceshici".to_string(),
                syllables: "ce shi ci".to_string(),
                text: "测试自定义词".to_string(),
                hit_count: 5,
                last_used_ms: 9_000_000_000_000,
                updated_version: 1,
                source_device_id: "ios-test".to_string(),
            }],
        })
        .unwrap();

        // Non-user / missing entries return false safely.
        assert!(!ime
            .demote_user_word("nihao".to_string(), "你好".to_string())
            .unwrap());
        assert!(!ime
            .remove_user_word("nihao".to_string(), "你好".to_string())
            .unwrap());

        assert!(ime
            .demote_user_word("ceshici".to_string(), "测试自定义词".to_string())
            .unwrap());
        assert!(ime
            .remove_user_word("ceshici".to_string(), "测试自定义词".to_string())
            .unwrap());
        // Already removed -> returns false.
        assert!(!ime
            .remove_user_word("ceshici".to_string(), "测试自定义词".to_string())
            .unwrap());
    }

    #[test]
    fn ffi_all_candidates_global_commit_and_glide_decode() {
        let ime = FfiImeEngine::new_with_config(FfiImeConfig {
            page_size: 4,
            ..FfiImeConfig::default()
        });
        for ch in ["s", "h", "i"] {
            ime.process_char(ch.to_string()).unwrap();
        }
        let all = ime.all_candidates(60).unwrap();
        assert!(all.len() > 4);
        let picked = ime.commit_candidate_global(4).unwrap();
        assert_eq!(picked.as_deref(), all.get(4).map(String::as_str));
        assert!(ime.context().unwrap().preedit.is_empty());

        let layout = KeyboardLayout::default_qwerty();
        let pts: Vec<FfiGlidePoint> = ["n", "i", "h", "a", "o"]
            .into_iter()
            .map(|id| {
                let (x, y) = layout.key_center(id).unwrap();
                FfiGlidePoint { x, y }
            })
            .collect();
        let decoded = ime.decode_glide_points(pts).unwrap();
        assert_eq!(decoded.best_code, "nihao");
        assert_eq!(
            decoded.context.candidates.first().map(String::as_str),
            Some("你好")
        );
    }

    #[test]
    fn ffi_simplified_traditional_script_mode_isolation() {
        let simp = FfiImeEngine::new_with_config(FfiImeConfig {
            chinese_script: FfiChineseScriptMode::Simplified,
            ..FfiImeConfig::default()
        });
        let simp_ctx = simp.set_preedit("zhongguo".to_string()).unwrap();
        assert_eq!(
            simp_ctx.candidates.first().map(String::as_str),
            Some("中国")
        );

        simp.update_config(FfiImeConfig {
            chinese_script: FfiChineseScriptMode::Traditional,
            ..FfiImeConfig::default()
        })
        .unwrap();
        let trad_ctx = simp.set_preedit("zhongguo".to_string()).unwrap();
        assert_eq!(
            trad_ctx.candidates.first().map(String::as_str),
            Some("中國")
        );
        let trad_pc = simp.set_preedit("diannao".to_string()).unwrap();
        assert_eq!(trad_pc.candidates.first().map(String::as_str), Some("電腦"));
    }
}
