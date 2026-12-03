//! Pure-Win32 (`kernel32.dll`) persistent Named Pipe client connecting the thin
//! `tactinput_tsf.dll` shell to the out-of-process `tactinput-ime-engine.exe` server.
//!
//! Strictly zero networking imports: only uses Win32 overlapped Named Pipe handles and
//! `CreateProcessW` (with `CREATE_NO_WINDOW`) to auto-start the sibling offline engine EXE.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tact_core::ipc::{
    read_frame, write_frame, HostPassthroughEvent, ImeClientHints, ImeEngineAction,
    ImeEngineRequest, ImeEngineResponse, IpcError, DEFAULT_IME_ENGINE_PIPE_NAME,
};
use thiserror::Error;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE,
    HMODULE, INVALID_HANDLE_VALUE, MAX_PATH, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION,
    STARTUPINFOW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::com::dll_instance;

const DEFAULT_REQUEST_TIMEOUT_MS: u32 = 120;
const AUTO_SPAWN_CONNECT_BUDGET_MS: u32 = 250;
const AUTO_SPAWN_COOLDOWN: Duration = Duration::from_secs(2);
const IME_ENGINE_EXE_NAME: &str = "tactinput-ime-engine.exe";

static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by [`RemoteImeClient`].
#[derive(Debug, Error)]
pub enum EngineClientError {
    #[error("out-of-process IME engine unavailable at '{0}'")]
    Unavailable(String),
    #[error("IME engine IPC timed out after {0} ms")]
    Timeout(u32),
    #[error("Win32 pipe error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("IPC framing error: {0}")]
    Ipc(#[from] IpcError),
    #[error("IME engine returned error ({code}): {message}")]
    RemoteError { code: u32, message: String },
    #[error("unexpected response variant from IME engine")]
    UnexpectedResponse,
}

/// Abstract out-of-process IME RPC backend consumed by [`crate::session::ImeSession`].
pub trait ImeBackend: Send + Sync {
    fn session_id(&self) -> u64;
    fn key_down(
        &self,
        vk: u16,
        modifiers: tact_core::ipc::ImeKeyModifiers,
        pending_passthrough: Option<HostPassthroughEvent>,
        preceding_text: Option<String>,
    ) -> Result<ImeEngineAction, EngineClientError>;
    fn key_up(
        &self,
        vk: u16,
        modifiers: tact_core::ipc::ImeKeyModifiers,
        confirmed_shift_tap: bool,
    ) -> Result<ImeEngineAction, EngineClientError>;
    fn select_candidate(&self, index_on_page: usize) -> Result<ImeEngineAction, EngineClientError>;
    fn focus_gained(&self, host_app: Option<String>) -> Result<ImeClientHints, EngineClientError>;
    fn set_mode(
        &self,
        mode: tact_core::ime::InputMode,
    ) -> Result<ImeEngineAction, EngineClientError>;
    fn reset(&self) -> Result<ImeEngineAction, EngineClientError>;
}

/// Persistent Win32 Named Pipe client talking to `windows-ime-engine` with transparent
/// one-shot reconnect + sibling auto-spawn on engine restart/upgrade.
pub struct RemoteImeClient {
    pipe_name: String,
    session_id: u64,
    request_timeout_ms: u32,
    auto_spawn: bool,
    conn: Mutex<Option<PersistentOverlappedPipe>>,
    last_spawn_attempt: Mutex<Option<Instant>>,
}

impl RemoteImeClient {
    /// Production client connecting to `\\.\pipe\TactInputImeEngine` and auto-spawning sibling
    /// `tactinput-ime-engine.exe` if not yet running.
    pub fn default_engine() -> Self {
        Self::new(DEFAULT_IME_ENGINE_PIPE_NAME, true)
    }

    /// Test client connecting to a custom pipe name without auto-spawning binaries.
    pub fn with_pipe_name(pipe_name: impl Into<String>) -> Self {
        Self::new(pipe_name, false)
    }

    fn new(pipe_name: impl Into<String>, auto_spawn: bool) -> Self {
        let seq = NEXT_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid_hi = u64::from(std::process::id()) << 32;
        Self {
            pipe_name: pipe_name.into(),
            session_id: pid_hi | seq,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            auto_spawn,
            conn: Mutex::new(None),
            last_spawn_attempt: Mutex::new(None),
        }
    }

    /// Send a request, transparently dropping a broken handle and reconnecting ONCE so
    /// live `tactinput-ime-engine.exe` upgrades never interrupt open applications.
    pub fn send_request(
        &self,
        req: &ImeEngineRequest,
    ) -> Result<ImeEngineResponse, EngineClientError> {
        let Ok(mut guard) = self.conn.lock() else {
            return Err(EngineClientError::Unavailable(self.pipe_name.clone()));
        };

        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(self.connect_with_optional_spawn()?);
            }
            let pipe = guard.as_mut().expect("connected above");
            pipe.set_timeout(self.request_timeout_ms);

            match write_frame(pipe, req).and_then(|()| read_frame::<_, ImeEngineResponse>(pipe)) {
                Ok(resp) => return Ok(resp),
                Err(err) => {
                    // Server closed/restarted or timed out: drop handle and retry once.
                    *guard = None;
                    if attempt == 1 {
                        return Err(map_ipc_err(self.request_timeout_ms)(err));
                    }
                }
            }
        }

        Err(EngineClientError::Unavailable(self.pipe_name.clone()))
    }

    fn connect_with_optional_spawn(&self) -> Result<PersistentOverlappedPipe, EngineClientError> {
        match PersistentOverlappedPipe::connect(&self.pipe_name, self.request_timeout_ms) {
            Ok(p) => Ok(p),
            Err(EngineClientError::Unavailable(_)) if self.auto_spawn => {
                if self.try_spawn_sibling_engine() {
                    let deadline = Instant::now()
                        + Duration::from_millis(u64::from(AUTO_SPAWN_CONNECT_BUDGET_MS));
                    while Instant::now() < deadline {
                        if let Ok(p) = PersistentOverlappedPipe::connect(
                            &self.pipe_name,
                            self.request_timeout_ms,
                        ) {
                            return Ok(p);
                        }
                        std::thread::sleep(Duration::from_millis(12));
                    }
                }
                Err(EngineClientError::Unavailable(self.pipe_name.clone()))
            }
            Err(e) => Err(e),
        }
    }

    fn try_spawn_sibling_engine(&self) -> bool {
        let Ok(mut last_guard) = self.last_spawn_attempt.lock() else {
            return false;
        };
        let now = Instant::now();
        if let Some(prev) = *last_guard {
            if now.duration_since(prev) < AUTO_SPAWN_COOLDOWN {
                return false;
            }
        }
        *last_guard = Some(now);
        drop(last_guard);

        let Some(exe_path) = resolve_sibling_engine_exe() else {
            return false;
        };
        let Some(work_dir) = exe_path.parent() else {
            return false;
        };

        let exe_w: Vec<u16> = exe_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let dir_w: Vec<u16> = work_dir
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: Spawning sibling pure-offline engine EXE silently (`CREATE_NO_WINDOW`) with valid UTF-16 paths.
        let ok = unsafe {
            CreateProcessW(
                PCWSTR(exe_w.as_ptr()),
                PWSTR::null(),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR(dir_w.as_ptr()),
                &si,
                &mut pi,
            )
            .is_ok()
        };
        if ok {
            // SAFETY: Close returned process/thread handles immediately after spawn.
            unsafe {
                if !pi.hThread.is_invalid() {
                    let _ = CloseHandle(pi.hThread);
                }
                if !pi.hProcess.is_invalid() {
                    let _ = CloseHandle(pi.hProcess);
                }
            }
        }
        ok
    }
}

impl ImeBackend for RemoteImeClient {
    fn session_id(&self) -> u64 {
        self.session_id
    }

    fn key_down(
        &self,
        vk: u16,
        modifiers: tact_core::ipc::ImeKeyModifiers,
        pending_passthrough: Option<HostPassthroughEvent>,
        preceding_text: Option<String>,
    ) -> Result<ImeEngineAction, EngineClientError> {
        match self.send_request(&ImeEngineRequest::KeyDown {
            session_id: self.session_id,
            vk,
            modifiers,
            pending_passthrough,
            preceding_text,
        })? {
            ImeEngineResponse::Action(a) => Ok(a),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }

    fn key_up(
        &self,
        vk: u16,
        modifiers: tact_core::ipc::ImeKeyModifiers,
        confirmed_shift_tap: bool,
    ) -> Result<ImeEngineAction, EngineClientError> {
        match self.send_request(&ImeEngineRequest::KeyUp {
            session_id: self.session_id,
            vk,
            modifiers,
            confirmed_shift_tap,
        })? {
            ImeEngineResponse::Action(a) => Ok(a),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }

    fn select_candidate(&self, index_on_page: usize) -> Result<ImeEngineAction, EngineClientError> {
        match self.send_request(&ImeEngineRequest::SelectCandidate {
            session_id: self.session_id,
            index_on_page,
        })? {
            ImeEngineResponse::Action(a) => Ok(a),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }

    fn focus_gained(&self, host_app: Option<String>) -> Result<ImeClientHints, EngineClientError> {
        match self.send_request(&ImeEngineRequest::FocusGained {
            session_id: self.session_id,
            host_app,
        })? {
            ImeEngineResponse::Hints(h) => Ok(h),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }

    fn set_mode(
        &self,
        mode: tact_core::ime::InputMode,
    ) -> Result<ImeEngineAction, EngineClientError> {
        match self.send_request(&ImeEngineRequest::SetMode {
            session_id: self.session_id,
            mode,
        })? {
            ImeEngineResponse::Action(a) => Ok(a),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }

    fn reset(&self) -> Result<ImeEngineAction, EngineClientError> {
        match self.send_request(&ImeEngineRequest::Reset {
            session_id: self.session_id,
        })? {
            ImeEngineResponse::Action(a) => Ok(a),
            ImeEngineResponse::Error { code, message } => {
                Err(EngineClientError::RemoteError { code, message })
            }
            _ => Err(EngineClientError::UnexpectedResponse),
        }
    }
}

impl Drop for RemoteImeClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.conn.lock() {
            if let Some(mut pipe) = guard.take() {
                pipe.set_timeout(20);
                let _ = write_frame(
                    &mut pipe,
                    &ImeEngineRequest::CloseSession {
                        session_id: self.session_id,
                    },
                );
            }
        }
    }
}

/// Query the current host executable basename in lowercase (e.g., `"notepad.exe"`, `"code.exe"`).
///
/// Pure offline (`GetModuleFileNameW(None, ...)` on `kernel32.dll`).
pub fn current_host_process_basename() -> Option<String> {
    let mut buf = vec![0u16; MAX_PATH as usize * 2];
    // SAFETY: `GetModuleFileNameW(None, ...)` queries the current executable path safely.
    let len = unsafe { GetModuleFileNameW(HMODULE::default(), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len]);
    let base = full.rsplit(['\\', '/']).next()?.trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_ascii_lowercase())
    }
}

fn resolve_sibling_engine_exe() -> Option<PathBuf> {
    let hinst = dll_instance();
    if !hinst.is_invalid() {
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        // SAFETY: Valid HINSTANCE from `DllMain`.
        let len = unsafe { GetModuleFileNameW(HMODULE(hinst.0), &mut buf) } as usize;
        if len > 0 && len < buf.len() {
            let dll_path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            if let Some(parent) = dll_path.parent() {
                let candidate = parent.join(IME_ENGINE_EXE_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn map_ipc_err(timeout_ms: u32) -> impl FnOnce(IpcError) -> EngineClientError {
    move |err| match err {
        IpcError::Io(ref io_err) if io_err.kind() == io::ErrorKind::TimedOut => {
            EngineClientError::Timeout(timeout_ms)
        }
        other => EngineClientError::Ipc(other),
    }
}

struct OwnedHandle(HANDLE);

// SAFETY: Win32 Named Pipe HANDLE is owned exclusively under `Mutex` synchronization and safe to send.
unsafe impl Send for OwnedHandle {}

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
        // SAFETY: Valid exclusively owned Win32 HANDLE.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct PersistentOverlappedPipe {
    handle: OwnedHandle,
    deadline: Instant,
}

impl PersistentOverlappedPipe {
    fn connect(pipe_name: &str, timeout_ms: u32) -> Result<Self, EngineClientError> {
        let wide_name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));

        loop {
            // SAFETY: Valid null-terminated UTF-16 pipe name.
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
                    let handle = OwnedHandle::new(raw_handle)
                        .ok_or_else(|| EngineClientError::Unavailable(pipe_name.to_string()))?;
                    return Ok(Self { handle, deadline });
                }
                Err(err) => {
                    // SAFETY: Thread-local Win32 error immediately after `CreateFileW`.
                    let last_err = unsafe { GetLastError() };
                    if last_err == ERROR_FILE_NOT_FOUND {
                        return Err(EngineClientError::Unavailable(pipe_name.to_string()));
                    }
                    if last_err == ERROR_PIPE_BUSY {
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(EngineClientError::Timeout(timeout_ms));
                        }
                        let rem = deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, u128::from(u32::MAX))
                            as u32;
                        // SAFETY: Valid null-terminated UTF-16 pipe name.
                        let waited = unsafe { WaitNamedPipeW(PCWSTR(wide_name.as_ptr()), rem) };
                        if Instant::now() >= deadline {
                            return Err(EngineClientError::Timeout(timeout_ms));
                        }
                        if !waited.as_bool() {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        continue;
                    }
                    return Err(EngineClientError::Win32(err));
                }
            }
        }
    }

    fn set_timeout(&mut self, timeout_ms: u32) {
        self.deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    }

    fn remaining_timeout_ms(&self) -> io::Result<u32> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "IME engine pipe deadline exceeded",
            ));
        }
        Ok(self
            .deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u128::from(u32::MAX)) as u32)
    }

    fn create_manual_event() -> io::Result<OwnedHandle> {
        // SAFETY: Creating unnamed manual-reset event.
        let evt = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        OwnedHandle::new(evt).ok_or_else(|| io::Error::other("CreateEventW failed"))
    }

    fn finish_overlapped(&self, ov: &mut OVERLAPPED, event: &OwnedHandle) -> io::Result<usize> {
        let timeout_ms = self.remaining_timeout_ms()?;
        // SAFETY: Valid owned manual-reset event.
        let wait = unsafe { WaitForSingleObject(event.raw(), timeout_ms) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            // SAFETY: Overlapped operation completed.
            unsafe { GetOverlappedResult(self.handle.raw(), ov, &mut transferred, false) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            Ok(transferred as usize)
        } else {
            // SAFETY: Cancel pending I/O and drain completion before `ov` leaves stack.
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
                "IME engine pipe overlapped wait aborted",
            ))
        }
    }
}

impl Read for PersistentOverlappedPipe {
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
        // SAFETY: `buf` and `ov` stay valid on stack until completion/cancellation.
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
                // SAFETY: Inspect thread-local Win32 error immediately after `ReadFile`.
                if unsafe { GetLastError() } == ERROR_IO_PENDING {
                    self.finish_overlapped(&mut ov, &event)
                } else {
                    Err(io::Error::from_raw_os_error(err.code().0))
                }
            }
        }
    }
}

impl Write for PersistentOverlappedPipe {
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
        // SAFETY: `buf` and `ov` stay valid on stack until completion/cancellation.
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
                // SAFETY: Inspect thread-local Win32 error immediately after `WriteFile`.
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
