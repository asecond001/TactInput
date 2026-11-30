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
    GetHistory { limit: usize, offset: usize },
    GetEntry { id: String },
    PushClipboard { text: String },
    DeleteEntry { id: String },
    ClearHistory,
    SubscribeUpdates,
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
}
