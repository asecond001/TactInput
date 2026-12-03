//! Pure-data Named Pipe / IPC message protocol shared between the offline IME
//! (`apps/windows-tsf`) and the local sync daemon (`apps/windows-daemon`).
//!
//! Contains ZERO OS socket or networking imports: framing operates strictly on
//! byte buffers and `std::io::{Read, Write}`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use thiserror::Error;

/// Default Windows Named Pipe path exposed by `windows-daemon`.
pub const DEFAULT_WINDOWS_PIPE_NAME: &str = r"\\.\pipe\TactInputDaemon";

/// Default Windows Named Pipe path exposed by the standalone pure-offline `windows-ime-engine`.
pub const DEFAULT_IME_ENGINE_PIPE_NAME: &str = r"\\.\pipe\TactInputImeEngine";

/// Win32 named manual-reset shutdown event watched by `windows-ime-engine` for graceful stop/upgrade.
pub const DEFAULT_IME_ENGINE_SHUTDOWN_EVENT: &str = r"Local\TactInputImeEngineShutdown";

/// Maximum permitted length of a single IPC JSON frame (4 MiB).
pub const MAX_IPC_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Errors arising during IPC message framing or deserialization.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("frame size {size} exceeds maximum {MAX_IPC_FRAME_BYTES} bytes")]
    FrameTooLarge { size: usize },
    #[error("incomplete frame: need more bytes")]
    Incomplete,
    #[error("JSON serialization/deserialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("I/O error while reading or writing IPC frame: {0}")]
    Io(#[from] std::io::Error),
}

/// Decrypted clipboard history entry served from daemon to offline IME UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardHistoryEntry {
    pub id: String,
    pub text: String,
    pub content_hash: String,
    pub source_device_id: String,
    pub created_at_ms: u64,
    pub is_local: bool,
}

/// Current network transport state reported by the sync daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SyncConnectionState {
    Disconnected,
    LanDirect { peer_count: usize },
    RelayConnected,
    LanAndRelay { peer_count: usize },
}

/// Runtime status snapshot reported by the sync daemon over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatus {
    pub device_id: String,
    pub room_id: String,
    pub state: SyncConnectionState,
    pub connected_peers: usize,
    pub history_count: usize,
    pub last_sync_at_ms: Option<u64>,
    /// Total encrypted packets emitted by this daemon (useful for anti-loopback audits).
    pub outbound_packets: u64,
    /// Total encrypted packets received and decrypted by this daemon.
    pub inbound_packets: u64,
}

/// Request sent from offline IME / client to the local sync daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetStatus,
    GetHistory {
        limit: usize,
        offset: usize,
    },
    GetEntry {
        id: String,
    },
    PushClipboard {
        text: String,
    },
    DeleteEntry {
        id: String,
    },
    ClearHistory,
    SubscribeUpdates,
    RecordImeCommit {
        text: String,
        syllables: String,
        pinyin_code: String,
        committed_at_ms: u64,
    },
    QueryUserDictDelta {
        since_version: u64,
        limit: usize,
    },
    GetUserDictSnapshot,
}

/// Response or push event sent from the local sync daemon to the offline IME.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong {
        timestamp_ms: u64,
    },
    Status(SyncStatus),
    History {
        entries: Vec<ClipboardHistoryEntry>,
        total: usize,
    },
    Entry {
        entry: Option<ClipboardHistoryEntry>,
    },
    Ack {
        ok: bool,
        message: Option<String>,
    },
    ClipboardUpdated(ClipboardHistoryEntry),
    UserDictDelta(crate::ime::UserDictDelta),
    UserDictSnapshot {
        entries: Vec<crate::ime::UserWordEntry>,
        version: u64,
    },
    Error {
        code: u32,
        message: String,
    },
}

/// Modifier key snapshot forwarded from the thin Windows TSF shell to `windows-ime-engine`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeKeyModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps_lock: bool,
}

/// Lightweight client-side prediction hints so TSF `OnTestKeyDown`/`OnTestKeyUp` runs locally
/// with zero IPC round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImeClientHints {
    pub mode: crate::ime::InputMode,
    pub has_composition: bool,
    pub is_inline_english: bool,
    pub inline_capital_english: bool,
    pub chinese_punctuation: bool,
    pub shift_toggle_mode: crate::ime::ShiftToggleMode,
    pub minus_equal_paging: bool,
    pub bracket_char_select: bool,
    pub candidate_ui: crate::ime::CandidateUiConfig,
}

impl Default for ImeClientHints {
    fn default() -> Self {
        Self {
            mode: crate::ime::InputMode::Chinese,
            has_composition: false,
            is_inline_english: false,
            inline_capital_english: true,
            chinese_punctuation: true,
            shift_toggle_mode: crate::ime::ShiftToggleMode::ShiftTap,
            minus_equal_paging: true,
            bracket_char_select: true,
            candidate_ui: crate::ime::CandidateUiConfig::default(),
        }
    }
}

/// Structured action returned by `windows-ime-engine` for a keystroke, click, or reset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeEngineAction {
    pub eaten: bool,
    pub commit_text: Option<String>,
    #[serde(default)]
    pub commit_caret_back: u8,
    pub preedit_text: String,
    pub context: crate::ime::InputContext,
    pub selected_candidate: usize,
    pub hints: ImeClientHints,
}

/// Host keystroke context observed locally by TSF `OnTestKeyDown` when `!eaten`
/// so smart punctuation (`3.14`), auto-spacing, and host deletions stay synchronized
/// with zero extra IPC round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPassthroughEvent {
    Char(char),
    BreakContext,
}

/// Request sent from the thin pure-offline TSF shell (`apps/windows-tsf`) to `apps/windows-ime-engine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImeEngineRequest {
    Ping,
    GetInfo,
    KeyDown {
        session_id: u64,
        vk: u16,
        modifiers: ImeKeyModifiers,
        #[serde(default)]
        pending_passthrough: Option<HostPassthroughEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preceding_text: Option<String>,
    },
    KeyUp {
        session_id: u64,
        vk: u16,
        modifiers: ImeKeyModifiers,
        #[serde(default)]
        confirmed_shift_tap: bool,
    },
    SelectCandidate {
        session_id: u64,
        index_on_page: usize,
    },
    FocusGained {
        session_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_app: Option<String>,
    },
    Reset {
        session_id: u64,
    },
    SetMode {
        session_id: u64,
        mode: crate::ime::InputMode,
    },
    CloseSession {
        session_id: u64,
    },
}

/// Response sent from `apps/windows-ime-engine` back to `apps/windows-tsf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImeEngineResponse {
    Pong {
        version: String,
        dict_generation: u64,
    },
    Info {
        version: String,
        active_sessions: usize,
        base_zh_entries: usize,
        base_en_entries: usize,
        topic_packs: usize,
        dict_generation: u64,
    },
    Action(ImeEngineAction),
    Hints(ImeClientHints),
    Ack,
    Error {
        code: u32,
        message: String,
    },
}

/// Encode a serializable IPC message with a 4-byte big-endian length prefix.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, IpcError> {
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            size: payload.len(),
        });
    }
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.extend_from_slice(&payload);
    Ok(framed)
}

/// Decode one length-prefixed JSON frame from `buf`, returning `(message, bytes_consumed)`.
pub fn decode_frame<T: DeserializeOwned>(buf: &[u8]) -> Result<(T, usize), IpcError> {
    if buf.len() < 4 {
        return Err(IpcError::Incomplete);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge { size: len });
    }
    let total = 4usize
        .checked_add(len)
        .ok_or(IpcError::FrameTooLarge { size: len })?;
    if buf.len() < total {
        return Err(IpcError::Incomplete);
    }
    let msg = serde_json::from_slice(&buf[4..total])?;
    Ok((msg, total))
}

/// Write a length-prefixed IPC message directly to any `std::io::Write` stream.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let frame = encode_frame(msg)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Read a single length-prefixed IPC message from any `std::io::Read` stream.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge { size: len });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    let msg = serde_json::from_slice(&payload)?;
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn length_prefixed_frame_roundtrip_stream_and_buffer() {
        let req = IpcRequest::GetHistory {
            limit: 20,
            offset: 0,
        };
        let bytes = encode_frame(&req).unwrap();
        let (decoded, consumed): (IpcRequest, usize) = decode_frame(&bytes).unwrap();
        assert_eq!(decoded, req);
        assert_eq!(consumed, bytes.len());

        // Partial buffer returns Incomplete.
        let partial: Result<(IpcRequest, usize), IpcError> =
            decode_frame(&bytes[..bytes.len() - 1]);
        assert!(matches!(partial, Err(IpcError::Incomplete)));

        // Stream read/write roundtrip for Status response.
        let resp = IpcResponse::Status(SyncStatus {
            device_id: "win-1".to_string(),
            room_id: "abcd".to_string(),
            state: SyncConnectionState::LanAndRelay { peer_count: 2 },
            connected_peers: 2,
            history_count: 15,
            last_sync_at_ms: Some(1_700_000_000_000),
            outbound_packets: 4,
            inbound_packets: 6,
        });
        let mut buf = Vec::new();
        write_frame(&mut buf, &resp).unwrap();
        let mut cursor = Cursor::new(buf);
        let read_back: IpcResponse = read_frame(&mut cursor).unwrap();
        assert_eq!(read_back, resp);
    }

    #[test]
    fn rejects_oversized_frame_header() {
        let bad_len = ((MAX_IPC_FRAME_BYTES as u32) + 1).to_be_bytes();
        let res: Result<(IpcRequest, usize), IpcError> = decode_frame(&bad_len);
        assert!(matches!(res, Err(IpcError::FrameTooLarge { .. })));
    }

    #[test]
    fn ime_engine_protocol_roundtrip() {
        let req = ImeEngineRequest::KeyDown {
            session_id: 42,
            vk: 0x4E,
            modifiers: ImeKeyModifiers {
                shift: false,
                ctrl: false,
                alt: false,
                caps_lock: false,
            },
            pending_passthrough: Some(HostPassthroughEvent::Char('3')),
            preceding_text: Some("正在".to_string()),
        };
        let req_bytes = encode_frame(&req).unwrap();
        let (decoded_req, consumed): (ImeEngineRequest, usize) = decode_frame(&req_bytes).unwrap();
        assert_eq!(decoded_req, req);
        assert_eq!(consumed, req_bytes.len());

        // Legacy frames without `preceding_text` / `host_app` still deserialize cleanly.
        let legacy_kd: ImeEngineRequest = serde_json::from_str(
            r#"{"type":"key_down","session_id":7,"vk":65,"modifiers":{"shift":false,"ctrl":false,"alt":false,"caps_lock":false}}"#,
        )
        .unwrap();
        assert!(matches!(
            legacy_kd,
            ImeEngineRequest::KeyDown {
                session_id: 7,
                preceding_text: None,
                ..
            }
        ));
        let legacy_fg: ImeEngineRequest =
            serde_json::from_str(r#"{"type":"focus_gained","session_id":7}"#).unwrap();
        assert_eq!(
            legacy_fg,
            ImeEngineRequest::FocusGained {
                session_id: 7,
                host_app: None
            }
        );

        let resp = ImeEngineResponse::Action(ImeEngineAction {
            eaten: true,
            commit_text: Some("你好".to_string()),
            commit_caret_back: 0,
            preedit_text: String::new(),
            context: crate::ime::InputContext {
                mode: crate::ime::InputMode::Chinese,
                preedit: String::new(),
                segmented_preedit: String::new(),
                caret_pos: 0,
                candidates: Vec::new(),
                page_index: 0,
                total_pages: 0,
                has_next_page: false,
                has_prev_page: false,
            },
            selected_candidate: 0,
            hints: ImeClientHints::default(),
        });
        let resp_bytes = encode_frame(&resp).unwrap();
        let (decoded_resp, r_consumed): (ImeEngineResponse, usize) =
            decode_frame(&resp_bytes).unwrap();
        assert_eq!(decoded_resp, resp);
        assert_eq!(r_consumed, resp_bytes.len());
    }
}
