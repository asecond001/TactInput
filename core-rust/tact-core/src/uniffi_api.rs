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
use crate::ime::{InputContext, InputEngine, InputMode, KeyCode, KeyEvent, PinyinEngine};
use crate::sensitive::{
    ClipboardMetadata, SensitiveFilter, SensitivityVerdict, WindowsClipboardFormat,
};
use std::sync::Mutex;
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
