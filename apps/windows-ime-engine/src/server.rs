//! Pure-Win32 (`kernel32.dll`) multi-client overlapped Named Pipe server for `windows-ime-engine`.
//!
//! Grants AppContainer (`AC` & `ALL APPLICATION PACKAGES` / `LPAC`) read/write permissions so
//! UWP/Edge/Modern Notepad processes hosting `tactinput_tsf.dll` can connect seamlessly while
//! maintaining strict zero-network physical isolation.

use std::collections::HashSet;
use std::ffi::c_void;
use std::io;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use tact_core::ipc::{
    decode_frame, encode_frame, ImeEngineRequest, ImeEngineResponse, MAX_IPC_FRAME_BYTES,
};
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING,
    ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_EVENT, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::hub::EngineHub;

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Errors returned by [`ImeEngineServer`].
#[derive(Debug, Error)]
pub enum EngineServerError {
    #[error("IME engine pipe '{0}' is already owned by another instance")]
    AlreadyRunning(String),
    #[error("Win32 API error during {op}: {message}")]
    Win32 { op: &'static str, message: String },
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

struct OwnedHandle(HANDLE);

// SAFETY: Win32 HANDLEs stored here are synchronization/pipe objects safely shared across worker threads.
unsafe impl Send for OwnedHandle {}
// SAFETY: Shared read-only HANDLE value used with thread-safe Win32 wait/signal APIs.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    fn new(h: HANDLE) -> Option<Self> {
        if h.is_invalid() || h == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(h))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: Valid Win32 handle exclusively owned by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Multi-client Named Pipe server hosting [`EngineHub`] and shutting down cleanly on a Win32 event.
pub struct ImeEngineServer {
    pipe_name: String,
    shutdown_event_name: String,
    shutdown_event: Arc<OwnedHandle>,
    accept_thread: Option<JoinHandle<()>>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl ImeEngineServer {
    /// Bind the first pipe instance, initialize the shutdown event, and start serving clients.
    pub fn start(
        pipe_name: impl Into<String>,
        shutdown_event_name: impl Into<String>,
        hub: Arc<Mutex<EngineHub>>,
    ) -> Result<Self, EngineServerError> {
        let pipe_name = pipe_name.into();
        let shutdown_event_name = shutdown_event_name.into();

        let ev_wide: Vec<u16> = shutdown_event_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Creating/opening named manual-reset shutdown event.
        let ev_handle = unsafe { CreateEventW(None, true, false, PCWSTR(ev_wide.as_ptr())) }
            .map_err(|e| EngineServerError::Win32 {
                op: "CreateEventW",
                message: e.to_string(),
            })?;
        // Ensure non-signaled before spawning accept loop.
        // SAFETY: Valid manual-reset event handle created above.
        unsafe {
            let _ = ResetEvent(ev_handle);
        }
        let shutdown_event =
            Arc::new(
                OwnedHandle::new(ev_handle).ok_or_else(|| EngineServerError::Win32 {
                    op: "CreateEventW",
                    message: "invalid event handle".to_string(),
                })?,
            );

        let first_pipe = match create_pipe_instance(&pipe_name, true) {
            Ok(p) => p,
            Err(EngineServerError::Win32 { .. }) => {
                // Distinguish another active instance holding FILE_FLAG_FIRST_PIPE_INSTANCE.
                // SAFETY: Reading last Win32 error or trying secondary open check cleanly.
                return Err(EngineServerError::AlreadyRunning(pipe_name));
            }
            Err(e) => return Err(e),
        };

        let workers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
        let workers_bg = Arc::clone(&workers);
        let pipe_bg = pipe_name.clone();
        let sd_bg = Arc::clone(&shutdown_event);

        let accept_thread = thread::spawn(move || {
            let mut current_pipe = Some(first_pipe);
            loop {
                let Some(pipe) = current_pipe.take() else {
                    break;
                };
                match accept_one(&pipe, sd_bg.raw()) {
                    Ok(true) => {
                        let hub_c = Arc::clone(&hub);
                        let sd_c = Arc::clone(&sd_bg);
                        let jh = thread::spawn(move || {
                            handle_client_connection(pipe, hub_c, sd_c.raw());
                        });
                        if let Ok(mut w) = workers_bg.lock() {
                            w.retain(|h| !h.is_finished());
                            w.push(jh);
                        }
                        match create_pipe_instance(&pipe_bg, false) {
                            Ok(next) => current_pipe = Some(next),
                            Err(_) => break,
                        }
                    }
                    Ok(false) | Err(_) => {
                        // Shutdown signaled or accept aborted cleanly.
                        break;
                    }
                }
            }
        });

        Ok(Self {
            pipe_name,
            shutdown_event_name,
            shutdown_event,
            accept_thread: Some(accept_thread),
            workers,
        })
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn shutdown_event_name(&self) -> &str {
        &self.shutdown_event_name
    }

    /// Block the calling thread until `shutdown_event_name` is signaled (e.g. by installer or tests).
    pub fn wait_until_shutdown(&self) {
        // SAFETY: Valid manual-reset event handle owned for server lifetime.
        unsafe {
            let _ = WaitForSingleObject(self.shutdown_event.raw(), INFINITE);
        }
    }

    /// Signal the shutdown event and join the accept loop plus all active connection threads.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        // SAFETY: Valid manual-reset event handle owned by `Self`.
        unsafe {
            let _ = SetEvent(self.shutdown_event.raw());
        }
        if let Some(jh) = self.accept_thread.take() {
            let _ = jh.join();
        }
        let handles = if let Ok(mut guard) = self.workers.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        };
        for jh in handles {
            let _ = jh.join();
        }
    }
}

impl Drop for ImeEngineServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn create_pipe_instance(pipe_name: &str, first: bool) -> Result<OwnedHandle, EngineServerError> {
    let wide_name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let open_mode = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(0)
        };

    // Grant access to Authenticated Users (`AU`), AppContainer (`AC`), and Less Privileged AC (`S-1-15-2-2`).
    let sddl_candidates = [
        "D:(A;;GRGW;;;AU)(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)",
        "D:(A;;GRGW;;;AU)(A;;GRGW;;;AC)",
    ];
    for sddl in sddl_candidates {
        if let Some(mut sd) = SecurityDescGuard::from_sddl(sddl) {
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.as_mut_ptr(),
                bInheritHandle: false.into(),
            };
            // SAFETY: Valid UTF-16 name and live `SECURITY_ATTRIBUTES` pointing to `sd`.
            let h = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide_name.as_ptr()),
                    open_mode,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_BYTES,
                    PIPE_BUFFER_BYTES,
                    0,
                    Some(&sa),
                )
            };
            if let Some(owned) = OwnedHandle::new(h) {
                return Ok(owned);
            }
            // SAFETY: Thread-local Win32 error immediately after `CreateNamedPipeW`.
            let last = unsafe { GetLastError() };
            if last == ERROR_ACCESS_DENIED && first {
                return Err(EngineServerError::AlreadyRunning(pipe_name.to_string()));
            }
        }
    }

    // Fallback: default process security descriptor.
    // SAFETY: Valid UTF-16 pipe path with default security descriptor.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            None,
        )
    };
    OwnedHandle::new(h).ok_or_else(|| {
        // SAFETY: Thread-local Win32 error immediately after `CreateNamedPipeW`.
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED && first {
            EngineServerError::AlreadyRunning(pipe_name.to_string())
        } else {
            EngineServerError::Win32 {
                op: "CreateNamedPipeW",
                message: format!("error code {}", err.0),
            }
        }
    })
}

struct SecurityDescGuard(PSECURITY_DESCRIPTOR);

impl SecurityDescGuard {
    fn from_sddl(sddl: &str) -> Option<Self> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: Valid null-terminated SDDL string; allocated SD freed via `LocalFree` on `Drop`.
        let res = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        };
        if res.is_ok() && !sd.0.is_null() {
            Some(Self(sd))
        } else {
            None
        }
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0 .0
    }
}

impl Drop for SecurityDescGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: Frees security descriptor allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0 .0));
            }
        }
    }
}

fn create_manual_event() -> Result<OwnedHandle, EngineServerError> {
    // SAFETY: Unnamed manual-reset event.
    let h =
        unsafe { CreateEventW(None, true, false, None) }.map_err(|e| EngineServerError::Win32 {
            op: "CreateEventW",
            message: e.to_string(),
        })?;
    OwnedHandle::new(h).ok_or_else(|| EngineServerError::Win32 {
        op: "CreateEventW",
        message: "invalid event handle".to_string(),
    })
}

fn accept_one(pipe: &OwnedHandle, shutdown_ev: HANDLE) -> Result<bool, EngineServerError> {
    let ev = create_manual_event()?;
    let mut ov = OVERLAPPED {
        hEvent: ev.raw(),
        ..Default::default()
    };

    // SAFETY: `pipe` and `ov` stay valid until synchronous return or `CancelIoEx` completion.
    let res = unsafe { ConnectNamedPipe(pipe.raw(), Some(&mut ov)) };
    match res {
        Ok(()) => Ok(true),
        Err(err) => {
            // SAFETY: Thread-local Win32 error immediately after `ConnectNamedPipe`.
            let last = unsafe { GetLastError() };
            if last == ERROR_PIPE_CONNECTED {
                return Ok(true);
            }
            if last != ERROR_IO_PENDING {
                return Err(EngineServerError::Win32 {
                    op: "ConnectNamedPipe",
                    message: err.to_string(),
                });
            }
            let handles = [ev.raw(), shutdown_ev];
            // SAFETY: Both event handles are valid live handles.
            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if wait == WAIT_OBJECT_0 {
                let mut ignored = 0u32;
                // SAFETY: Event signaled overlapped `ConnectNamedPipe` completion.
                unsafe { GetOverlappedResult(pipe.raw(), &ov, &mut ignored, false) }.map_err(
                    |e| EngineServerError::Win32 {
                        op: "GetOverlappedResult(ConnectNamedPipe)",
                        message: e.to_string(),
                    },
                )?;
                Ok(true)
            } else {
                // SAFETY: Cancel pending `ConnectNamedPipe` and wait before `ov` leaves stack.
                unsafe {
                    let _ = CancelIoEx(pipe.raw(), Some(&ov));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(pipe.raw(), &ov, &mut ignored, true);
                }
                let _ = WAIT_EVENT(wait.0);
                Ok(false)
            }
        }
    }
}

fn handle_client_connection(pipe: OwnedHandle, hub: Arc<Mutex<EngineHub>>, shutdown_ev: HANDLE) {
    let mut owned_sessions: HashSet<u64> = HashSet::new();
    let mut rx_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];

    loop {
        match read_pipe_interruptible(pipe.raw(), &mut chunk, shutdown_ev) {
            Ok(0) => break,
            Ok(n) => {
                rx_buf.extend_from_slice(&chunk[..n]);
                while let Some(resp) =
                    try_consume_and_dispatch(&mut rx_buf, &hub, &mut owned_sessions)
                {
                    let Ok(bytes) = encode_frame(&resp) else {
                        break;
                    };
                    if write_pipe_all(pipe.raw(), &bytes, shutdown_ev).is_err() {
                        cleanup_sessions(&hub, &owned_sessions);
                        disconnect_pipe(pipe.raw());
                        return;
                    }
                }
            }
            Err(_) => break,
        }
    }

    cleanup_sessions(&hub, &owned_sessions);
    disconnect_pipe(pipe.raw());
}

fn try_consume_and_dispatch(
    rx_buf: &mut Vec<u8>,
    hub: &Arc<Mutex<EngineHub>>,
    owned_sessions: &mut HashSet<u64>,
) -> Option<ImeEngineResponse> {
    match decode_frame::<ImeEngineRequest>(rx_buf) {
        Ok((req, consumed)) => {
            rx_buf.drain(..consumed);
            if let Some(sid) = request_session_id(&req) {
                if matches!(req, ImeEngineRequest::CloseSession { .. }) {
                    owned_sessions.remove(&sid);
                } else {
                    owned_sessions.insert(sid);
                }
            }
            let resp = match hub.lock() {
                Ok(mut guard) => guard.handle_request(req),
                Err(_) => ImeEngineResponse::Error {
                    code: 500,
                    message: "engine hub mutex poisoned".to_string(),
                },
            };
            Some(resp)
        }
        Err(tact_core::ipc::IpcError::Incomplete) => None,
        Err(err) => {
            rx_buf.clear();
            Some(ImeEngineResponse::Error {
                code: 400,
                message: format!("invalid IPC frame (limit {MAX_IPC_FRAME_BYTES}): {err}"),
            })
        }
    }
}

fn request_session_id(req: &ImeEngineRequest) -> Option<u64> {
    match req {
        ImeEngineRequest::KeyDown { session_id, .. }
        | ImeEngineRequest::KeyUp { session_id, .. }
        | ImeEngineRequest::SelectCandidate { session_id, .. }
        | ImeEngineRequest::FocusGained { session_id, .. }
        | ImeEngineRequest::Reset { session_id }
        | ImeEngineRequest::SetMode { session_id, .. }
        | ImeEngineRequest::CloseSession { session_id } => Some(*session_id),
        ImeEngineRequest::Ping | ImeEngineRequest::GetInfo => None,
    }
}

fn cleanup_sessions(hub: &Arc<Mutex<EngineHub>>, owned_sessions: &HashSet<u64>) {
    if owned_sessions.is_empty() {
        return;
    }
    let ids: Vec<u64> = owned_sessions.iter().copied().collect();
    if let Ok(mut guard) = hub.lock() {
        guard.close_sessions(&ids);
    }
}

fn disconnect_pipe(handle: HANDLE) {
    // SAFETY: Valid server pipe handle owned by `handle_client_connection`.
    unsafe {
        let _ = FlushFileBuffers(handle);
        let _ = DisconnectNamedPipe(handle);
    }
}

fn read_pipe_interruptible(
    handle: HANDLE,
    buf: &mut [u8],
    shutdown_ev: HANDLE,
) -> io::Result<usize> {
    let ev = create_manual_event().map_err(|e| io::Error::other(e.to_string()))?;
    let mut ov = OVERLAPPED {
        hEvent: ev.raw(),
        ..Default::default()
    };
    let mut read_bytes = 0u32;
    // SAFETY: `buf` and `ov` stay valid until synchronous return or cancellation.
    let res = unsafe { ReadFile(handle, Some(buf), Some(&mut read_bytes), Some(&mut ov)) };
    match res {
        Ok(()) => {
            if read_bytes > 0 {
                Ok(read_bytes as usize)
            } else {
                let mut transferred = 0u32;
                // SAFETY: Synchronous completion.
                unsafe { GetOverlappedResult(handle, &ov, &mut transferred, false) }
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                Ok(transferred as usize)
            }
        }
        Err(err) => {
            // SAFETY: Thread-local Win32 error immediately after `ReadFile`.
            let last = unsafe { GetLastError() };
            if last == ERROR_BROKEN_PIPE {
                return Ok(0);
            }
            if last != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err.code().0));
            }
            let handles = [ev.raw(), shutdown_ev];
            // SAFETY: Both event handles are valid live handles.
            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if wait == WAIT_OBJECT_0 {
                let mut transferred = 0u32;
                // SAFETY: Event signaled `ReadFile` completion.
                match unsafe { GetOverlappedResult(handle, &ov, &mut transferred, false) } {
                    Ok(()) => Ok(transferred as usize),
                    Err(e) => {
                        // SAFETY: Inspect error on broken pipe.
                        if unsafe { GetLastError() } == ERROR_BROKEN_PIPE {
                            Ok(0)
                        } else {
                            Err(io::Error::from_raw_os_error(e.code().0))
                        }
                    }
                }
            } else {
                // SAFETY: Cancel pending `ReadFile` before `ov`/`buf` leave scope.
                unsafe {
                    let _ = CancelIoEx(handle, Some(&ov));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(handle, &ov, &mut ignored, true);
                }
                Ok(0)
            }
        }
    }
}

fn write_pipe_all(handle: HANDLE, mut data: &[u8], shutdown_ev: HANDLE) -> io::Result<()> {
    while !data.is_empty() {
        let written = write_pipe_once(handle, data, shutdown_ev)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "pipe write zero"));
        }
        data = &data[written..];
    }
    Ok(())
}

fn write_pipe_once(handle: HANDLE, buf: &[u8], shutdown_ev: HANDLE) -> io::Result<usize> {
    let ev = create_manual_event().map_err(|e| io::Error::other(e.to_string()))?;
    let mut ov = OVERLAPPED {
        hEvent: ev.raw(),
        ..Default::default()
    };
    let mut written_bytes = 0u32;
    // SAFETY: `buf` and `ov` stay valid until completion or cancellation.
    let res = unsafe { WriteFile(handle, Some(buf), Some(&mut written_bytes), Some(&mut ov)) };
    match res {
        Ok(()) => {
            if written_bytes > 0 {
                Ok(written_bytes as usize)
            } else {
                let mut transferred = 0u32;
                // SAFETY: Synchronous completion.
                unsafe { GetOverlappedResult(handle, &ov, &mut transferred, false) }
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                Ok(transferred as usize)
            }
        }
        Err(err) => {
            // SAFETY: Thread-local Win32 error.
            if unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err.code().0));
            }
            let handles = [ev.raw(), shutdown_ev];
            // SAFETY: Valid live handles.
            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if wait == WAIT_OBJECT_0 {
                let mut transferred = 0u32;
                // SAFETY: Event signaled `WriteFile` completion.
                unsafe { GetOverlappedResult(handle, &ov, &mut transferred, false) }
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                Ok(transferred as usize)
            } else {
                // SAFETY: Cancel pending `WriteFile` before `ov` leaves stack.
                unsafe {
                    let _ = CancelIoEx(handle, Some(&ov));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(handle, &ov, &mut ignored, true);
                }
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "server shutting down",
                ))
            }
        }
    }
}
