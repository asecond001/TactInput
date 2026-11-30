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
    BinaryDict, Dictionary, InputContext, InputEngine, InputMode, KeyCode, KeyEvent, MmapDict,
    PinyinEngine, RimeSchema,
};
use crate::sensitive::{
    ClipboardMetadata, SensitiveFilter, SensitivityVerdict, WindowsClipboardFormat,
};
use serde::Deserialize;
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
}
