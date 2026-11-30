//! Pure Win32 (`kernel32.dll`) Named Pipe client speaking `tact_core::ipc`.
//!
//! Connects to `\\.\pipe\TactInputDaemon` (or a custom pipe path) using overlapped I/O
//! with strict per-operation deadlines so the desktop UI never hangs if the daemon is down.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use tact_core::ipc::{
    read_frame, write_frame, ClipboardHistoryEntry, IpcError, IpcRequest, IpcResponse, SyncStatus,
    DEFAULT_WINDOWS_PIPE_NAME,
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

/// Default timeout (ms) for desktop client Named Pipe IPC calls.
pub const DEFAULT_IPC_TIMEOUT_MS: u32 = 800;

/// Errors returned by the Win32 Named Pipe IPC client.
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

/// Pure-Win32 Named Pipe client speaking `tact_core::ipc` 4-byte BE framed JSON.
#[derive(Debug, Clone)]
pub struct PipeClient {
    pipe_name: String,
    timeout_ms: u32,
}

impl PipeClient {
    /// Create a client targeting the given Windows Named Pipe with the default timeout.
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            timeout_ms: DEFAULT_IPC_TIMEOUT_MS,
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

    /// Send one [`IpcRequest`] frame and read its paired [`IpcResponse`].
    pub fn send_request(&self, req: &IpcRequest) -> Result<IpcResponse, PipeError> {
        let mut pipe = OverlappedPipe::connect(&self.pipe_name, self.timeout_ms)?;
        write_frame(&mut pipe, req).map_err(map_ipc_err(self.timeout_ms))?;
        let resp: IpcResponse = read_frame(&mut pipe).map_err(map_ipc_err(self.timeout_ms))?;
        Ok(resp)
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

    /// Delete a specific clipboard history entry by ID.
    pub fn delete_entry(&self, id: impl Into<String>) -> Result<(), PipeError> {
        match self.send_request(&IpcRequest::DeleteEntry { id: id.into() })? {
            IpcResponse::Ack { ok: true, .. } => Ok(()),
            IpcResponse::Ack { ok: false, message } => Err(PipeError::RemoteError {
                code: 500,
                message: message.unwrap_or_else(|| "daemon failed to delete entry".to_string()),
            }),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
    }

    /// Clear all encrypted clipboard history stored by the daemon.
    pub fn clear_history(&self) -> Result<(), PipeError> {
        match self.send_request(&IpcRequest::ClearHistory)? {
            IpcResponse::Ack { ok: true, .. } => Ok(()),
            IpcResponse::Ack { ok: false, message } => Err(PipeError::RemoteError {
                code: 500,
                message: message.unwrap_or_else(|| "daemon failed to clear history".to_string()),
            }),
            IpcResponse::Error { code, message } => Err(PipeError::RemoteError { code, message }),
            _ => Err(PipeError::UnexpectedResponse),
        }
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
        // SAFETY: `self.0` is an exclusively owned valid Win32 handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct OverlappedPipe {
    handle: OwnedHandle,
    deadline: Instant,
}

impl OverlappedPipe {
    fn connect(pipe_name: &str, timeout_ms: u32) -> Result<Self, PipeError> {
        let wide_name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

        loop {
            // SAFETY: `wide_name` is null-terminated UTF-16 valid for the call duration.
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
                    // SAFETY: Thread-local Win32 last error immediately following failure.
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
        // SAFETY: `event` is a valid Win32 event handle owned by this frame.
        let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            // SAFETY: Overlapped operation completed; `ov` is live on stack.
            unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut transferred, false) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            Ok(transferred as usize)
        } else if wait == WAIT_TIMEOUT {
            // SAFETY: Cancel pending I/O and await completion before dropping stack `ov`.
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
            // SAFETY: Cancel pending I/O and await completion before dropping stack `ov`.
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

        // SAFETY: `buf` and `ov` stay valid until synchronous or overlapped completion.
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
                    // SAFETY: Synchronous completion; retrieve exact byte count.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading thread-local Win32 error immediately after `ReadFile`.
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
                    // SAFETY: Synchronous completion; retrieve exact byte count.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading thread-local Win32 error immediately after `WriteFile`.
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pipe_returns_daemon_unavailable_fast() {
        let client = PipeClient::with_timeout(r"\\.\pipe\TactInput_App_Missing_999991", 100);
        let start = Instant::now();
        let res = client.ping();
        assert!(start.elapsed() < Duration::from_millis(80));
        assert!(matches!(res, Err(PipeError::DaemonUnavailable(_))));
    }
}
