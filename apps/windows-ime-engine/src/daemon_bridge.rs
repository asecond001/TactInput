//! Pure Win32 (`kernel32.dll`) Named Pipe client bridging `windows-ime-engine` to
//! `windows-daemon` (`\\.\pipe\TactInputDaemon`) on a dedicated non-blocking background thread.
//!
//! Strictly zero networking imports: only uses overlapped Win32 file/pipe handles.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tact_core::ime::{ImeCommitRecord, UserDictDelta};
use tact_core::ipc::{read_frame, write_frame, IpcRequest, IpcResponse, DEFAULT_WINDOWS_PIPE_NAME};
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

const DAEMON_PIPE_TIMEOUT_MS: u32 = 50;

enum BridgeCommand {
    RecordCommit(ImeCommitRecord),
    RequestSync,
    Shutdown,
}

/// Non-blocking asynchronous bridge forwarding user commits to `windows-daemon` and pulling
/// synced personal dictionary deltas in the background.
pub struct DaemonBridge {
    tx: SyncSender<BridgeCommand>,
    incoming_deltas: Arc<Mutex<Vec<UserDictDelta>>>,
    worker: Option<JoinHandle<()>>,
}

impl DaemonBridge {
    /// Start background bridge thread targeting `daemon_pipe_name` (or no-op when `None`).
    pub fn start(daemon_pipe_name: Option<String>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<BridgeCommand>(128);
        let incoming_deltas = Arc::new(Mutex::new(Vec::new()));
        let deltas_bg = Arc::clone(&incoming_deltas);

        let worker = thread::spawn(move || {
            let Some(pipe_name) = daemon_pipe_name else {
                while let Ok(cmd) = rx.recv() {
                    if matches!(cmd, BridgeCommand::Shutdown) {
                        break;
                    }
                }
                return;
            };

            let mut last_version = 0u64;
            // Initial best-effort pull of synced user-dict entries on engine startup.
            pull_delta(&pipe_name, &mut last_version, 256, &deltas_bg);

            loop {
                match rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(BridgeCommand::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break;
                    }
                    Ok(BridgeCommand::RecordCommit(rec)) => {
                        push_commit(&pipe_name, &rec);
                        // Drain any queued bursts before returning to idle.
                        while let Ok(next) = rx.try_recv() {
                            match next {
                                BridgeCommand::Shutdown => return,
                                BridgeCommand::RecordCommit(r) => push_commit(&pipe_name, &r),
                                BridgeCommand::RequestSync => {
                                    pull_delta(&pipe_name, &mut last_version, 64, &deltas_bg);
                                }
                            }
                        }
                    }
                    Ok(BridgeCommand::RequestSync) | Err(mpsc::RecvTimeoutError::Timeout) => {
                        pull_delta(&pipe_name, &mut last_version, 64, &deltas_bg);
                    }
                }
                // Collapse duplicate queued RequestSync notifications.
                loop {
                    match rx.try_recv() {
                        Ok(BridgeCommand::Shutdown) => return,
                        Ok(BridgeCommand::RecordCommit(r)) => push_commit(&pipe_name, &r),
                        Ok(BridgeCommand::RequestSync) => continue,
                        Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                    }
                }
            }
        });

        Self {
            tx,
            incoming_deltas,
            worker: Some(worker),
        }
    }

    /// Start bridge targeting the default `\\.\pipe\TactInputDaemon`.
    pub fn default_daemon() -> Self {
        Self::start(Some(DEFAULT_WINDOWS_PIPE_NAME.to_string()))
    }

    /// Queue a committed word/phrase for daemon persistence & E2EE sync (non-blocking).
    pub fn record_commit(&self, rec: ImeCommitRecord) {
        let _ = self.tx.try_send(BridgeCommand::RecordCommit(rec));
    }

    /// Nudge background thread to refresh remote user-dictionary deltas (non-blocking).
    pub fn request_sync(&self) {
        let _ = self.tx.try_send(BridgeCommand::RequestSync);
    }

    /// Drain any remote user-dictionary deltas pulled by the background thread.
    pub fn drain_deltas(&self) -> Vec<UserDictDelta> {
        let Ok(mut guard) = self.incoming_deltas.lock() else {
            return Vec::new();
        };
        if guard.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut *guard)
        }
    }
}

impl Drop for DaemonBridge {
    fn drop(&mut self) {
        let _ = self.tx.try_send(BridgeCommand::Shutdown);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn push_commit(pipe_name: &str, rec: &ImeCommitRecord) {
    let Ok(mut pipe) = OverlappedClientPipe::connect(pipe_name, DAEMON_PIPE_TIMEOUT_MS) else {
        return;
    };
    let req = IpcRequest::RecordImeCommit {
        text: rec.text.clone(),
        syllables: rec.syllables.clone(),
        pinyin_code: rec.code.clone(),
        committed_at_ms: rec.timestamp_ms,
    };
    if write_frame(&mut pipe, &req).is_ok() {
        let _: Result<IpcResponse, _> = read_frame(&mut pipe);
    }
}

fn pull_delta(
    pipe_name: &str,
    last_version: &mut u64,
    limit: usize,
    deltas_out: &Arc<Mutex<Vec<UserDictDelta>>>,
) {
    let Ok(mut pipe) = OverlappedClientPipe::connect(pipe_name, DAEMON_PIPE_TIMEOUT_MS) else {
        return;
    };
    let req = IpcRequest::QueryUserDictDelta {
        since_version: *last_version,
        limit,
    };
    if write_frame(&mut pipe, &req).is_err() {
        return;
    }
    if let Ok(IpcResponse::UserDictDelta(delta)) = read_frame::<_, IpcResponse>(&mut pipe) {
        if delta.current_version > *last_version {
            *last_version = delta.current_version;
        }
        if !delta.entries.is_empty() {
            if let Ok(mut guard) = deltas_out.lock() {
                guard.push(delta);
            }
        }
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
        // SAFETY: Exclusively owned Win32 HANDLE.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct OverlappedClientPipe {
    handle: OwnedHandle,
    deadline: Instant,
}

impl OverlappedClientPipe {
    fn connect(pipe_name: &str, timeout_ms: u32) -> io::Result<Self> {
        let wide_name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

        loop {
            // SAFETY: Valid null-terminated UTF-16 pipe path.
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
                Ok(raw) => {
                    let handle = OwnedHandle::new(raw)
                        .ok_or_else(|| io::Error::other("invalid pipe handle"))?;
                    return Ok(Self { handle, deadline });
                }
                Err(err) => {
                    // SAFETY: Thread-local Win32 last error after `CreateFileW`.
                    let last = unsafe { GetLastError() };
                    if last == ERROR_FILE_NOT_FOUND {
                        return Err(io::Error::new(io::ErrorKind::NotFound, "pipe unavailable"));
                    }
                    if last == ERROR_PIPE_BUSY {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "pipe busy timeout",
                            ));
                        }
                        let rem = deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, u128::from(u32::MAX))
                            as u32;
                        // SAFETY: Valid null-terminated UTF-16 pipe path.
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(wide_name.as_ptr()), rem);
                        }
                        if Instant::now() >= deadline {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "pipe busy timeout",
                            ));
                        }
                        continue;
                    }
                    return Err(io::Error::from_raw_os_error(err.code().0));
                }
            }
        }
    }

    fn remaining_timeout_ms(&self) -> io::Result<u32> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "pipe deadline exceeded",
            ));
        }
        Ok(self
            .deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u128::from(u32::MAX)) as u32)
    }

    fn create_manual_event() -> io::Result<OwnedHandle> {
        // SAFETY: Unnamed manual-reset event.
        let evt = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        OwnedHandle::new(evt).ok_or_else(|| io::Error::other("CreateEventW failed"))
    }

    fn finish_overlapped(&self, ov: &mut OVERLAPPED, event: &OwnedHandle) -> io::Result<usize> {
        let timeout_ms = self.remaining_timeout_ms()?;
        // SAFETY: `event` is a valid event handle owned by this stack frame.
        let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            // SAFETY: Overlapped operation completed.
            unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut transferred, false) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            Ok(transferred as usize)
        } else {
            // SAFETY: Cancel pending overlapped I/O before stack frame unwinds `ov`.
            unsafe {
                let _ = CancelIoEx(self.handle.raw(), Some(ov));
                let mut discarded = 0u32;
                let _ = GetOverlappedResult(self.handle.raw(), ov, &mut discarded, true);
            }
            Err(io::Error::new(
                if wait == WAIT_TIMEOUT {
                    io::ErrorKind::TimedOut
                } else {
                    io::ErrorKind::Other
                },
                "named pipe overlapped wait aborted",
            ))
        }
    }
}

impl Read for OverlappedClientPipe {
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
        // SAFETY: `buf` and `ov` stay pinned until completion or cancellation.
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
                    // SAFETY: Synchronous completion.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading last Win32 error immediately after `ReadFile`.
                if unsafe { GetLastError() } == ERROR_IO_PENDING {
                    self.finish_overlapped(&mut ov, &event)
                } else {
                    Err(io::Error::from_raw_os_error(err.code().0))
                }
            }
        }
    }
}

impl Write for OverlappedClientPipe {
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
        // SAFETY: `buf` and `ov` stay pinned until completion or cancellation.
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
                    // SAFETY: Synchronous completion.
                    unsafe { GetOverlappedResult(self.handle.raw(), &ov, &mut transferred, false) }
                        .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                    Ok(transferred as usize)
                }
            }
            Err(err) => {
                // SAFETY: Reading last Win32 error immediately after `WriteFile`.
                if unsafe { GetLastError() } == ERROR_IO_PENDING {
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
