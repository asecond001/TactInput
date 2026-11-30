//! Pure Win32 (`kernel32.dll`) Named Pipe client for offline-IME <-> sync-daemon IPC.
//!
//! Strictly offline: uses ONLY `CreateFileW`, `ReadFile`, `WriteFile`, `WaitNamedPipeW`,
//! and overlapped I/O from `kernel32.dll` — ZERO socket or HTTP DLL imports.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tact_core::ime::{ImeCommitRecord, UserDictDelta};
use tact_core::ipc::{
    read_frame, write_frame, ClipboardHistoryEntry, IpcError, IpcRequest, IpcResponse,
    SyncConnectionState, SyncStatus, DEFAULT_WINDOWS_PIPE_NAME,
};
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// Default fast timeout (ms) so the IME never stalls host applications if the daemon is offline.
pub const DEFAULT_PIPE_TIMEOUT_MS: u32 = 150;

/// Errors returned by the pure-Win32 Named Pipe client.
#[derive(Debug, Error)]
pub enum PipeError {
    #[error("sync daemon pipe is unavailable: {0}")]
    DaemonUnavailable(String),
    #[error("named pipe operation timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u32 },
    #[error("Win32 named pipe error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("IPC framing error: {0}")]
    Ipc(#[from] IpcError),
    #[error("daemon returned error ({code}): {message}")]
    RemoteError { code: u32, message: String },
    #[error("unexpected IPC response variant from daemon")]
    UnexpectedResponse,
}

/// Snapshot of E2EE sync status and decrypted clipboard history for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub daemon_online: bool,
    pub sync_state: SyncConnectionState,
    pub connected_peers: usize,
    pub total_history: usize,
    pub entries: Vec<ClipboardHistoryEntry>,
    pub notice: Option<String>,
}

impl ClipboardSnapshot {
    /// Graceful offline fallback snapshot when `windows-daemon` is not running.
    pub fn offline(notice: impl Into<String>) -> Self {
        Self {
            daemon_online: false,
            sync_state: SyncConnectionState::Disconnected,
            connected_peers: 0,
            total_history: 0,
            entries: Vec::new(),
            notice: Some(notice.into()),
        }
    }
}

/// Abstraction over the local clipboard & user-dict IPC source (real Named Pipe or test double).
pub trait ClipboardSource: Send + Sync {
    fn fetch_snapshot(&self, limit: usize) -> ClipboardSnapshot;

    /// Best-effort notification of a committed word/phrase for encrypted sync (`50 ms` budget).
    fn record_ime_commit(&self, _record: &ImeCommitRecord) {}

    /// Best-effort incremental fetch of E2EE personal user-dictionary updates.
    fn query_user_dict_delta(&self, _since_version: u64, _limit: usize) -> Option<UserDictDelta> {
        None
    }
}

/// Pure-Win32 Named Pipe client speaking `tact_core::ipc` 4-byte BE framed JSON.
#[derive(Debug, Clone)]
pub struct PipeClient {
    pipe_name: String,
    timeout_ms: u32,
}

impl PipeClient {
    /// Create a client targeting the given Windows Named Pipe with the default fast timeout.
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            timeout_ms: DEFAULT_PIPE_TIMEOUT_MS,
        }
    }

    /// Create a client targeting the given pipe with an explicit timeout in milliseconds.
    pub fn with_timeout(pipe_name: impl Into<String>, timeout_ms: u32) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            timeout_ms: timeout_ms.max(10),
        }
    }

    /// Create a client targeting the default TactInput sync daemon pipe (`\\.\pipe\TactInputDaemon`).
    pub fn default_daemon() -> Self {
        Self::new(DEFAULT_WINDOWS_PIPE_NAME)
    }

    /// Configured Windows Named Pipe path.
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Configured connect / I/O timeout in milliseconds.
    pub fn timeout_ms(&self) -> u32 {
        self.timeout_ms
    }

    /// Open a timeout-bounded overlapped connection, send one `IpcRequest`, and read one `IpcResponse`.
    pub fn send_request(&self, req: &IpcRequest) -> Result<IpcResponse, PipeError> {
        self.send_request_with_timeout(req, self.timeout_ms)
    }

    /// Open a bounded connection with an explicit timeout (`<= 50 ms` for non-blocking IME hooks).
    pub fn send_request_with_timeout(
        &self,
        req: &IpcRequest,
        timeout_ms: u32,
    ) -> Result<IpcResponse, PipeError> {
        let mut pipe = OverlappedPipe::connect(&self.pipe_name, timeout_ms)?;
        write_frame(&mut pipe, req).map_err(map_ipc_err(timeout_ms))?;
        let resp: IpcResponse = read_frame(&mut pipe).map_err(map_ipc_err(timeout_ms))?;
        Ok(resp)
    }

    /// Record a committed IME word/phrase over Named Pipe using a strict `50 ms` timeout budget
    /// so offline/busy daemon states can never block typing.
    pub fn record_ime_commit(
        &self,
        text: impl Into<String>,
        syllables: impl Into<String>,
        pinyin_code: impl Into<String>,
        committed_at_ms: u64,
    ) -> Result<(), PipeError> {
        let fast_ms = self.timeout_ms.min(50);
        match self.send_request_with_timeout(
            &IpcRequest::RecordImeCommit {
                text: text.into(),
                syllables: syllables.into(),
                pinyin_code: pinyin_code.into(),
                committed_at_ms,
            },
            fast_ms,
        )? {
            IpcResponse::Ack { ok: true, .. } => Ok(()),
            IpcResponse::Ack { ok: false, message } => Err(PipeError::RemoteError {
                code: 500,
                message: message.unwrap_or_else(|| "daemon rejected ime commit".to_string()),
            }),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Query decrypted E2EE user-dictionary updates since `since_version` (`<= 50 ms` timeout budget).
    pub fn query_user_dict_delta(
        &self,
        since_version: u64,
        limit: usize,
    ) -> Result<UserDictDelta, PipeError> {
        let fast_ms = self.timeout_ms.min(50);
        match self.send_request_with_timeout(
            &IpcRequest::QueryUserDictDelta {
                since_version,
                limit,
            },
            fast_ms,
        )? {
            IpcResponse::UserDictDelta(delta) => Ok(delta),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Send `IpcRequest::Ping` and return the daemon's Unix timestamp in milliseconds.
    pub fn ping(&self) -> Result<u64, PipeError> {
        match self.send_request(&IpcRequest::Ping)? {
            IpcResponse::Pong { timestamp_ms } => Ok(timestamp_ms),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Fetch the daemon's current E2EE sync status.
    pub fn get_status(&self) -> Result<SyncStatus, PipeError> {
        match self.send_request(&IpcRequest::GetStatus)? {
            IpcResponse::Status(status) => Ok(status),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Fetch decrypted clipboard history entries (`(entries, total)`).
    pub fn get_history(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<ClipboardHistoryEntry>, usize), PipeError> {
        match self.send_request(&IpcRequest::GetHistory { limit, offset })? {
            IpcResponse::History { entries, total } => Ok((entries, total)),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Fetch a single clipboard entry by ID.
    pub fn get_entry(
        &self,
        id: impl Into<String>,
    ) -> Result<Option<ClipboardHistoryEntry>, PipeError> {
        match self.send_request(&IpcRequest::GetEntry { id: id.into() })? {
            IpcResponse::Entry { entry } => Ok(entry),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Push local text to the daemon for E2EE sync.
    pub fn push_clipboard(&self, text: impl Into<String>) -> Result<(), PipeError> {
        match self.send_request(&IpcRequest::PushClipboard { text: text.into() })? {
            IpcResponse::Ack { ok: true, .. } => Ok(()),
            IpcResponse::Ack { ok: false, message } => Err(PipeError::RemoteError {
                code: 500,
                message: message.unwrap_or_else(|| "daemon rejected clipboard push".to_string()),
            }),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Fetch status + recent history for the floating clipboard popup, gracefully degrading
    /// to an offline state if the daemon is not running or times out.
    pub fn fetch_clipboard_snapshot(&self, limit: usize) -> ClipboardSnapshot {
        let status = match self.get_status() {
            Ok(s) => s,
            Err(PipeError::DaemonUnavailable(_)) => {
                return ClipboardSnapshot::offline("同步守护进程未运行（纯离线输入模式）");
            }
            Err(PipeError::Timeout { .. }) => {
                return ClipboardSnapshot::offline("同步守护进程响应超时");
            }
            Err(e) => {
                return ClipboardSnapshot::offline(format!("同步连接不可用：{e}"));
            }
        };

        match self.get_history(limit, 0) {
            Ok((entries, total)) => ClipboardSnapshot {
                daemon_online: true,
                sync_state: status.state,
                connected_peers: status.connected_peers,
                total_history: total,
                entries,
                notice: None,
            },
            Err(e) => ClipboardSnapshot {
                daemon_online: true,
                sync_state: status.state,
                connected_peers: status.connected_peers,
                total_history: status.history_count,
                entries: Vec::new(),
                notice: Some(format!("拉取历史记录失败：{e}")),
            },
        }
    }
}

impl ClipboardSource for PipeClient {
    fn fetch_snapshot(&self, limit: usize) -> ClipboardSnapshot {
        self.fetch_clipboard_snapshot(limit)
    }

    fn record_ime_commit(&self, record: &ImeCommitRecord) {
        let _ = PipeClient::record_ime_commit(
            self,
            record.text.as_str(),
            record.syllables.as_str(),
            record.code.as_str(),
            record.timestamp_ms,
        );
    }

    fn query_user_dict_delta(&self, since_version: u64, limit: usize) -> Option<UserDictDelta> {
        PipeClient::query_user_dict_delta(self, since_version, limit).ok()
    }
}

impl<T: ClipboardSource + ?Sized> ClipboardSource for Arc<T> {
    fn fetch_snapshot(&self, limit: usize) -> ClipboardSnapshot {
        (**self).fetch_snapshot(limit)
    }

    fn record_ime_commit(&self, record: &ImeCommitRecord) {
        (**self).record_ime_commit(record);
    }

    fn query_user_dict_delta(&self, since_version: u64, limit: usize) -> Option<UserDictDelta> {
        (**self).query_user_dict_delta(since_version, limit)
    }
}

fn map_ipc_err(timeout_ms: u32) -> impl FnOnce(IpcError) -> PipeError {
    move |err| match err {
        IpcError::Io(ref io_err) if io_err.kind() == io::ErrorKind::TimedOut => {
            PipeError::Timeout { timeout_ms }
        }
        other => PipeError::Ipc(other),
    }
}

/// RAII wrapper for a Win32 `HANDLE`.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid non-null Win32 handle exclusively owned by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Overlapped Win32 Named Pipe handle implementing `std::io::Read` and `std::io::Write`
/// with strict per-operation deadlines so a stalled daemon can never freeze a host app.
struct OverlappedPipe {
    handle: OwnedHandle,
    deadline: Instant,
}

impl OverlappedPipe {
    fn connect(pipe_name: &str, timeout_ms: u32) -> Result<Self, PipeError> {
        let wide_name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

        loop {
            // SAFETY: `wide_name` is null-terminated UTF-16 valid for the duration of the call.
            let opened = unsafe {
                CreateFileW(
                    PCWSTR(wide_name.as_ptr()),
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                    None,
                )
            };

            match opened {
                Ok(raw_handle) => {
                    let handle = OwnedHandle::new(raw_handle).ok_or_else(|| {
                        PipeError::DaemonUnavailable(format!(
                            "CreateFileW returned invalid handle for {pipe_name}"
                        ))
                    })?;
                    return Ok(Self { handle, deadline });
                }
                Err(err) => {
                    // SAFETY: `GetLastError` is thread-local and safe immediately after Win32 failure.
                    let last_err = unsafe { GetLastError() };
                    if last_err == ERROR_FILE_NOT_FOUND {
                        return Err(PipeError::DaemonUnavailable(pipe_name.to_string()));
                    }
                    if last_err == ERROR_PIPE_BUSY {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(PipeError::Timeout { timeout_ms });
                        }
                        let remaining_ms = deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, u128::from(u32::MAX))
                            as u32;
                        // SAFETY: `wide_name` is null-terminated UTF-16.
                        let waited =
                            unsafe { WaitNamedPipeW(PCWSTR(wide_name.as_ptr()), remaining_ms) };
                        if waited.as_bool() {
                            continue;
                        }
                        if Instant::now() >= deadline {
                            return Err(PipeError::Timeout { timeout_ms });
                        }
                        continue;
                    }
                    return Err(PipeError::Win32(err));
                }
            }
        }
    }

    fn remaining_timeout_ms(&self) -> Result<u32, io::Error> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "named pipe deadline exceeded",
            ));
        }
        let ms = self
            .deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u128::from(u32::MAX)) as u32;
        Ok(ms)
    }

    fn create_manual_event() -> io::Result<OwnedHandle> {
        // SAFETY: Creating an unnamed manual-reset Win32 event requires no external pointers.
        let evt = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        OwnedHandle::new(evt)
            .ok_or_else(|| io::Error::other("CreateEventW returned invalid handle"))
    }

    fn finish_overlapped(&self, ov: &mut OVERLAPPED, event: &OwnedHandle) -> io::Result<usize> {
        let timeout_ms = self.remaining_timeout_ms()?;
        // SAFETY: `event` is a valid event handle owned by this frame.
        let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            // SAFETY: The overlapped operation has signaled completion; `ov` is live on stack.
            unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut transferred, false) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            Ok(transferred as usize)
        } else if wait == WAIT_TIMEOUT {
            // Cancel the pending I/O and wait for kernel acknowledgement BEFORE `ov` goes out of scope.
            // SAFETY: `self.handle` and `ov` remain valid until `GetOverlappedResult(..., true)` returns.
            unsafe {
                let _ = CancelIoEx(self.handle.raw(), Some(ov));
                let mut discarded = 0u32;
                let _ = GetOverlappedResult(self.handle.raw(), ov, &mut discarded, true);
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "named pipe overlapped I/O timed out",
            ))
        } else {
            unsafe {
                let _ = CancelIoEx(self.handle.raw(), Some(ov));
                let mut discarded = 0u32;
                let _ = GetOverlappedResult(self.handle.raw(), ov, &mut discarded, true);
            }
            Err(io::Error::other("WaitForSingleObject failed on named pipe"))
        }
    }
}

impl Read for OverlappedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let event = Self::create_manual_event()?;
        let mut ov = OVERLAPPED {
            hEvent: event.raw(),
            ..Default::default()
        };
        let mut read_bytes = 0u32;

        // SAFETY: `buf` and `ov` stay pinned on stack until synchronous or overlapped completion.
        let res = unsafe {
            ReadFile(
                self.handle.raw(),
                Some(buf),
                Some(&mut read_bytes),
                Some(&mut ov),
            )
        };

        match res {
            Ok(()) => {
                if read_bytes > 0 {
                    Ok(read_bytes as usize)
                } else {
                    let mut transferred = 0u32;
                    // SAFETY: Synchronous completion; retrieve actual byte count.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading thread-local last error immediately after `ReadFile`.
                let last_err = unsafe { GetLastError() };
                if last_err == ERROR_IO_PENDING {
                    self.finish_overlapped(&mut ov, &event)
                } else {
                    Err(io::Error::from_raw_os_error(err.code().0))
                }
            }
        }
    }
}

impl Write for OverlappedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let event = Self::create_manual_event()?;
        let mut ov = OVERLAPPED {
            hEvent: event.raw(),
            ..Default::default()
        };
        let mut written_bytes = 0u32;

        // SAFETY: `buf` and `ov` stay valid until synchronous or overlapped completion.
        let res = unsafe {
            WriteFile(
                self.handle.raw(),
                Some(buf),
                Some(&mut written_bytes),
                Some(&mut ov),
            )
        };

        match res {
            Ok(()) => {
                if written_bytes > 0 {
                    Ok(written_bytes as usize)
                } else {
                    let mut transferred = 0u32;
                    // SAFETY: Synchronous completion; retrieve actual byte count.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading thread-local last error immediately after `WriteFile`.
                let last_err = unsafe { GetLastError() };
                if last_err == ERROR_IO_PENDING {
                    self.finish_overlapped(&mut ov, &event)
                } else {
                    Err(io::Error::from_raw_os_error(err.code().0))
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // `OverlappedPipe::write` submits directly to the kernel pipe buffer without userspace
        // buffering. Avoiding synchronous `FlushFileBuffers` guarantees strict deadline enforcement
        // even if a peer stalls before draining the pipe.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pipe_degrades_gracefully_without_blocking() {
        let client = PipeClient::with_timeout(r"\\.\pipe\TactInput_NonExistent_Test_999999", 100);
        let start = Instant::now();
        let snap = client.fetch_clipboard_snapshot(9);
        assert!(start.elapsed() < Duration::from_millis(80));
        assert!(!snap.daemon_online);
        assert_eq!(snap.sync_state, SyncConnectionState::Disconnected);
        assert!(snap.entries.is_empty());
        assert!(snap.notice.is_some());
    }
}
