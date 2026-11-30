//! Windows E2EE Clipboard Sync Daemon (`windows-daemon`).
//!
//! Orchestrates:
//! - [`clipboard::ClipboardWatcher`]: Hidden Win32 `HWND_MESSAGE` window listening
//!   for `WM_CLIPBOARDUPDATE` via `AddClipboardFormatListener`, enforcing
//!   Windows sensitive-format exclusion before text ever leaves the OS clipboard.
//! - [`tact_sync::SyncEngine`]: XChaCha20-Poly1305 / AES-256-GCM E2EE sync over
//!   LAN-first mDNS discovery + direct WebSocket + zero-knowledge WebSocket relay,
//!   backed by encrypted local SQLite/SQLCipher history and 2s SHA-256 anti-loopback.
//! - [`pipe_server::PipeServer`]: Multi-client Windows Named Pipe IPC server
//!   (`\\.\pipe\TactInputDaemon`) for the offline `windows-tsf` IME DLL.
//! - [`tray::TrayController`]: Native Win32 system tray icon & context menu.
//! - Named Win32 graceful shutdown event (`Local\TactInputDaemonShutdown`) for
//!   clean stop/restart coordination with `TactInput.exe` and `TactInputSetup.exe`.

pub mod clipboard;
pub mod config;
pub mod pipe_server;
pub mod tray;

use crate::clipboard::{to_wide_null, ClipboardError, ClipboardSnapshot, ClipboardWatcher};
use crate::pipe_server::{PipeError, PipeServer};
use std::ffi::c_void;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle as ThreadJoinHandle};
use std::time::Duration;
use tact_core::antiloop::DEFAULT_ANTILOOP_WINDOW_MS;
use tact_core::crypto::{CipherSuite, RoomKeys};
use tact_core::ipc::{SyncStatus, DEFAULT_WINDOWS_PIPE_NAME};
use tact_core::sensitive::ClipboardMetadata;
use tact_sync::{
    LanConfig, LocalClipboardOutcome, RelayClientConfig, RoutingPolicy, StorageError, SyncEngine,
    SyncEngineConfig, SyncError, SyncEvent,
};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, ResetEvent, SetEvent, WaitForMultipleObjects,
    EVENT_MODIFY_STATE, INFINITE,
};

/// Default Win32 named manual-reset Event signaled by `TactInput.exe` or
/// `TactInputSetup.exe --update/--uninstall` to request graceful daemon shutdown.
pub const DEFAULT_SHUTDOWN_EVENT_NAME: &str = r"Local\TactInputDaemonShutdown";

/// Errors returned while starting or operating [`DaemonRuntime`].
#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("sync engine error: {0}")]
    Sync(#[from] SyncError),
    #[error("Win32 clipboard error: {0}")]
    Clipboard(#[from] ClipboardError),
    #[error("Windows Named Pipe error: {0}")]
    Pipe(#[from] PipeError),
    #[error("Win32 shutdown event error: {0}")]
    ShutdownEvent(String),
    #[error("configuration error: {0}")]
    Config(String),
}

/// Runtime configuration for a [`DaemonRuntime`] instance.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub device_id: String,
    pub room_keys: RoomKeys,
    pub cipher: CipherSuite,
    /// Encrypted local SQLite/SQLCipher path (`None` uses in-memory encrypted SQLite).
    pub db_path: Option<PathBuf>,
    /// Encrypted local personal user-dictionary SQLite path (`None` uses in-memory encrypted SQLite).
    pub user_dict_db_path: Option<PathBuf>,
    pub max_history_entries: Option<usize>,
    pub antiloop_window_ms: u64,
    pub routing: RoutingPolicy,
    pub mirror_to_relay_when_connected: bool,
    pub lan: LanConfig,
    pub relay: Option<RelayClientConfig>,
    /// Windows Named Pipe path (default: `\\.\pipe\TactInputDaemon`).
    pub pipe_name: String,
    /// Attach Win32 `AddClipboardFormatListener` to monitor OS clipboard changes.
    pub watch_os_clipboard: bool,
    /// Apply decrypted remote clipboard updates back into the Windows OS clipboard.
    pub write_remote_to_os_clipboard: bool,
    /// Optional Win32 named manual-reset Event watched for graceful external shutdown
    /// (`Some(DEFAULT_SHUTDOWN_EVENT_NAME)` in CLI binary; `None` by default in unit tests).
    pub shutdown_event_name: Option<String>,
}

impl DaemonConfig {
    /// Construct a default [`DaemonConfig`] for a given device and derived room keys.
    ///
    /// Note: `shutdown_event_name` defaults to `None` so isolated unit/integration tests
    /// do not contend on a shared system-wide named event unless explicitly enabled.
    pub fn new(device_id: impl Into<String>, room_keys: RoomKeys) -> Self {
        Self {
            device_id: device_id.into(),
            room_keys,
            cipher: CipherSuite::XChaCha20Poly1305,
            db_path: None,
            user_dict_db_path: None,
            max_history_entries: Some(500),
            antiloop_window_ms: DEFAULT_ANTILOOP_WINDOW_MS,
            routing: RoutingPolicy::LanFirstWithRelayFallback,
            mirror_to_relay_when_connected: false,
            lan: LanConfig::default(),
            relay: None,
            pipe_name: DEFAULT_WINDOWS_PIPE_NAME.to_string(),
            watch_os_clipboard: true,
            write_remote_to_os_clipboard: true,
            shutdown_event_name: None,
        }
    }
}

/// Atomic runtime counters exposed for diagnostics and automated verification.
#[derive(Debug)]
pub struct DaemonMetrics {
    pub local_clipboard_events: AtomicU64,
    pub sensitive_rejected: AtomicU64,
    pub antiloop_suppressed: AtomicU64,
    pub remote_clipboard_applied: AtomicU64,
    pub pipe_requests_handled: Arc<AtomicU64>,
}

impl Default for DaemonMetrics {
    fn default() -> Self {
        Self {
            local_clipboard_events: AtomicU64::new(0),
            sensitive_rejected: AtomicU64::new(0),
            antiloop_suppressed: AtomicU64::new(0),
            remote_clipboard_applied: AtomicU64::new(0),
            pipe_requests_handled: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// Point-in-time snapshot of [`DaemonMetrics`] plus engine packet counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonMetricsSnapshot {
    pub local_clipboard_events: u64,
    pub sensitive_rejected: u64,
    pub antiloop_suppressed: u64,
    pub remote_clipboard_applied: u64,
    pub pipe_requests_handled: u64,
    pub outbound_packets: u64,
    pub inbound_packets: u64,
}

/// Current Windows process memory usage reported via `K32GetProcessMemoryInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemoryStats {
    pub working_set_bytes: usize,
    pub peak_working_set_bytes: usize,
    pub private_usage_bytes: usize,
}

/// Query current process working-set and private commit memory via Win32 `K32GetProcessMemoryInfo`.
pub fn current_process_memory() -> Result<ProcessMemoryStats, std::io::Error> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };

    // SAFETY: `counters` is properly sized (`PROCESS_MEMORY_COUNTERS_EX` is a prefix-compatible
    // extension of `PROCESS_MEMORY_COUNTERS` as documented by Win32 `K32GetProcessMemoryInfo`).
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    if !ok.as_bool() {
        return Err(std::io::Error::last_os_error());
    }

    Ok(ProcessMemoryStats {
        working_set_bytes: counters.WorkingSetSize,
        peak_working_set_bytes: counters.PeakWorkingSetSize,
        private_usage_bytes: counters.PrivateUsage,
    })
}

/// Signal a running daemon's Win32 named shutdown event (e.g. `Local\TactInputDaemonShutdown`).
///
/// Returns `Ok(true)` if the event existed and was signaled, `Ok(false)` if no daemon currently
/// owns the named event (`ERROR_FILE_NOT_FOUND`), or `Err` on unexpected OS failure.
pub fn signal_shutdown_event(name: &str) -> Result<bool, std::io::Error> {
    let wide = to_wide_null(name);
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string for `OpenEventW`.
    let handle = match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) } {
        Ok(h) => OwnedHandle(h),
        Err(err) => {
            if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                return Ok(false);
            }
            return Err(std::io::Error::from_raw_os_error(err.code().0));
        }
    };

    // SAFETY: `handle` is a valid Win32 Event handle opened with `EVENT_MODIFY_STATE`.
    unsafe { SetEvent(handle.0) }.map_err(|err| std::io::Error::from_raw_os_error(err.code().0))?;
    Ok(true)
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Handle is owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Background waiter listening on a Win32 named manual-reset Event without polling.
struct ShutdownEventListener {
    stop_event_raw: isize,
    thread: Option<ThreadJoinHandle<()>>,
}

impl ShutdownEventListener {
    fn start(
        event_name: &str,
        shutdown_requested: Arc<AtomicBool>,
        shutdown_notify: Arc<Notify>,
    ) -> Result<Self, DaemonError> {
        let wide = to_wide_null(event_name);
        // SAFETY: Valid NUL-terminated UTF-16 string; manual-reset event starts unsignaled.
        let named_event = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| {
                DaemonError::ShutdownEvent(format!("CreateEventW({event_name}) failed: {e}"))
            })?;

        // Reset any stale signaled state left over from a prior shutdown/upgrade sequence.
        // SAFETY: `named_event` was just created/opened by `CreateEventW`.
        if let Err(e) = unsafe { ResetEvent(named_event) } {
            unsafe {
                let _ = CloseHandle(named_event);
            }
            return Err(DaemonError::ShutdownEvent(format!(
                "ResetEvent({event_name}) failed: {e}"
            )));
        }

        // Unnamed manual-reset stop event lets `shutdown()` wake the waiter thread immediately
        // without touching the shared named event.
        // SAFETY: Creating an unnamed local Win32 Event.
        let stop_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(named_event);
                }
                return Err(DaemonError::ShutdownEvent(format!(
                    "CreateEventW(stop) failed: {e}"
                )));
            }
        };

        let named_raw = named_event.0 as isize;
        let stop_raw = stop_event.0 as isize;
        let name_owned = event_name.to_string();

        let thread = thread::Builder::new()
            .name("tactinput-shutdown-event".to_string())
            .spawn(move || {
                let named = OwnedHandle(HANDLE(named_raw as *mut c_void));
                let stop = HANDLE(stop_raw as *mut c_void);
                let handles = [named.0, stop];

                // SAFETY: Both handles remain valid for the entire wait; `stop` is closed
                // by `ShutdownEventListener::stop()` AFTER this thread finishes joining.
                let wait_res = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if wait_res == WAIT_OBJECT_0 {
                    info!(event = %name_owned, "Win32 named shutdown event signaled");
                    shutdown_requested.store(true, Ordering::Release);
                    shutdown_notify.notify_waiters();
                }
            })
            .map_err(|e| {
                unsafe {
                    let _ = CloseHandle(named_event);
                    let _ = CloseHandle(stop_event);
                }
                DaemonError::ShutdownEvent(format!("spawn shutdown waiter thread failed: {e}"))
            })?;

        Ok(Self {
            stop_event_raw: stop_raw,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        if self.stop_event_raw != 0 {
            let stop_handle = HANDLE(self.stop_event_raw as *mut c_void);
            // SAFETY: `stop_handle` stays valid until after `thread.join()` completes below.
            unsafe {
                let _ = SetEvent(stop_handle);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            unsafe {
                let _ = CloseHandle(stop_handle);
            }
            self.stop_event_raw = 0;
        }
    }
}

impl Drop for ShutdownEventListener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Complete reusable Windows Clipboard Sync Daemon runtime.
///
/// Combines [`SyncEngine`], [`ClipboardWatcher`], [`PipeServer`], optional Win32 named
/// shutdown event listener, pause state, and live atomic counters so both the production
/// `tactinput-daemon` binary and automated dual-instance loopback tests exercise the exact
/// same code paths.
pub struct DaemonRuntime {
    engine: Arc<SyncEngine>,
    pipe_server: Option<PipeServer>,
    clipboard_watcher: Option<ClipboardWatcher>,
    shutdown_listener: Option<ShutdownEventListener>,
    pipe_name: String,
    paused: Arc<AtomicBool>,
    metrics: Arc<DaemonMetrics>,
    shutdown_requested: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
    shutdown_tx: broadcast::Sender<()>,
    tasks: Vec<JoinHandle<()>>,
}

impl DaemonRuntime {
    /// Start the encrypted storage/sync engine, Named Pipe server, optional Win32 OS
    /// clipboard listener, and optional Win32 named graceful shutdown event listener.
    pub async fn start(config: DaemonConfig) -> Result<Self, DaemonError> {
        let sync_cfg = SyncEngineConfig {
            device_id: config.device_id,
            room_keys: config.room_keys,
            cipher: config.cipher,
            db_path: config.db_path,
            user_dict_db_path: config.user_dict_db_path,
            max_history_entries: config.max_history_entries,
            antiloop_window_ms: config.antiloop_window_ms,
            routing: config.routing,
            mirror_to_relay_when_connected: config.mirror_to_relay_when_connected,
            lan: config.lan,
            relay: config.relay,
        };

        let engine = Arc::new(SyncEngine::start(sync_cfg).await?);
        let paused = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(DaemonMetrics::default());
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let shutdown_notify = Arc::new(Notify::new());
        let (shutdown_tx, _) = broadcast::channel::<()>(16);

        let shutdown_listener = match config.shutdown_event_name.as_deref() {
            Some(name) if !name.trim().is_empty() => {
                match ShutdownEventListener::start(
                    name,
                    Arc::clone(&shutdown_requested),
                    Arc::clone(&shutdown_notify),
                ) {
                    Ok(listener) => Some(listener),
                    Err(err) => {
                        engine.shutdown();
                        return Err(err);
                    }
                }
            }
            _ => None,
        };

        let pipe_name = config.pipe_name;
        let pipe_server = match PipeServer::start(
            pipe_name.clone(),
            Arc::clone(&engine),
            Arc::clone(&paused),
            Arc::clone(&metrics.pipe_requests_handled),
        ) {
            Ok(srv) => srv,
            Err(err) => {
                drop(shutdown_listener);
                engine.shutdown();
                return Err(DaemonError::Pipe(err));
            }
        };

        let mut tasks = Vec::new();

        // 1. Optional Win32 OS clipboard watcher -> SyncEngine bridge.
        let clipboard_watcher = if config.watch_os_clipboard {
            let (clip_tx, clip_rx) = mpsc::unbounded_channel::<ClipboardSnapshot>();
            let watcher = match ClipboardWatcher::start(clip_tx) {
                Ok(w) => w,
                Err(err) => {
                    pipe_server.shutdown().await;
                    drop(shutdown_listener);
                    engine.shutdown();
                    return Err(DaemonError::Clipboard(err));
                }
            };

            let eng = Arc::clone(&engine);
            let pause_flag = Arc::clone(&paused);
            let m = Arc::clone(&metrics);
            let sd = shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                run_local_clipboard_bridge(clip_rx, eng, pause_flag, m, sd).await;
            }));
            Some(watcher)
        } else {
            None
        };

        // 2. Remote SyncEvent -> Win32 OS clipboard writer bridge.
        if config.write_remote_to_os_clipboard {
            let eng = Arc::clone(&engine);
            let pause_flag = Arc::clone(&paused);
            let m = Arc::clone(&metrics);
            let event_rx = engine.subscribe();
            let sd = shutdown_tx.subscribe();
            tasks.push(tokio::spawn(async move {
                run_remote_clipboard_applier(event_rx, eng, pause_flag, m, sd).await;
            }));
        }

        Ok(Self {
            engine,
            pipe_server: Some(pipe_server),
            clipboard_watcher,
            shutdown_listener,
            pipe_name,
            paused,
            metrics,
            shutdown_requested,
            shutdown_notify,
            shutdown_tx,
            tasks,
        })
    }

    /// Access the underlying `tact_sync::SyncEngine`.
    pub fn engine(&self) -> &Arc<SyncEngine> {
        &self.engine
    }

    /// Return the bound Windows Named Pipe path.
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Return the bound direct LAN TCP listen address, if LAN transport is enabled.
    pub fn lan_listen_addr(&self) -> Option<SocketAddr> {
        self.engine.lan_listen_addr()
    }

    /// Register a static LAN peer TCP address (useful for loopback or routed VLANs).
    pub fn add_lan_peer(&self, addr: SocketAddr) {
        self.engine.add_lan_peer(addr);
    }

    /// Wait until the zero-knowledge WebSocket relay client is connected.
    pub async fn wait_for_relay_connected(&self, timeout: Duration) -> bool {
        self.engine.wait_for_relay_connected(timeout).await
    }

    /// Subscribe to real-time `SyncEvent` updates from the underlying engine.
    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.engine.subscribe()
    }

    /// Current `SyncStatus` snapshot for tray display and IPC callers.
    pub fn status(&self) -> SyncStatus {
        self.engine.status()
    }

    /// Whether clipboard sync is currently paused via tray or API.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Pause or resume local OS clipboard sync & remote clipboard application.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    /// Clear all rows in the encrypted local clipboard history store.
    pub fn clear_history(&self) -> Result<usize, StorageError> {
        self.engine.store().clear()
    }

    /// Programmatically feed a local clipboard update through the daemon's sync pipeline.
    pub async fn push_local_clipboard(
        &self,
        text: &str,
        metadata: &ClipboardMetadata,
    ) -> Result<LocalClipboardOutcome, SyncError> {
        self.engine.handle_local_clipboard(text, metadata).await
    }

    /// Total outbound encrypted packets transmitted since daemon start.
    pub fn outbound_packet_count(&self) -> u64 {
        self.engine.outbound_packet_count()
    }

    /// Total inbound encrypted packets decrypted and accepted since daemon start.
    pub fn inbound_packet_count(&self) -> u64 {
        self.engine.inbound_packet_count()
    }

    /// Whether an external graceful shutdown event has been signaled.
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    /// Resolve once the configured Win32 named shutdown event is signaled.
    pub async fn wait_for_shutdown_signal(&self) {
        loop {
            let notified = self.shutdown_notify.notified();
            if self.shutdown_requested.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    /// Run until the Win32 named shutdown event is signaled, then shut down cleanly.
    pub async fn run_until_shutdown(self) {
        self.wait_for_shutdown_signal().await;
        self.shutdown().await;
    }

    /// Return a consistent snapshot of all daemon runtime metrics.
    pub fn metrics(&self) -> DaemonMetricsSnapshot {
        DaemonMetricsSnapshot {
            local_clipboard_events: self.metrics.local_clipboard_events.load(Ordering::Acquire),
            sensitive_rejected: self.metrics.sensitive_rejected.load(Ordering::Acquire),
            antiloop_suppressed: self.metrics.antiloop_suppressed.load(Ordering::Acquire),
            remote_clipboard_applied: self
                .metrics
                .remote_clipboard_applied
                .load(Ordering::Acquire),
            pipe_requests_handled: self.metrics.pipe_requests_handled.load(Ordering::Acquire),
            outbound_packets: self.engine.outbound_packet_count(),
            inbound_packets: self.engine.inbound_packet_count(),
        }
    }

    /// Gracefully shut down shutdown-event waiter, clipboard watcher, Named Pipe server,
    /// background tasks, and underlying sync transport.
    pub async fn shutdown(mut self) {
        self.shutdown_requested.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        let _ = self.shutdown_tx.send(());

        if let Some(mut listener) = self.shutdown_listener.take() {
            let _ = tokio::task::spawn_blocking(move || listener.stop()).await;
        }
        if let Some(mut watcher) = self.clipboard_watcher.take() {
            let _ = tokio::task::spawn_blocking(move || watcher.shutdown()).await;
        }
        if let Some(pipe_server) = self.pipe_server.take() {
            pipe_server.shutdown().await;
        }
        for handle in self.tasks.drain(..) {
            let _ = handle.await;
        }
        self.engine.shutdown();
    }
}

impl Drop for DaemonRuntime {
    fn drop(&mut self) {
        self.shutdown_requested.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        let _ = self.shutdown_tx.send(());
        if let Some(mut listener) = self.shutdown_listener.take() {
            listener.stop();
        }
        if let Some(mut watcher) = self.clipboard_watcher.take() {
            watcher.shutdown();
        }
        self.engine.shutdown();
    }
}

async fn run_local_clipboard_bridge(
    mut clip_rx: mpsc::UnboundedReceiver<ClipboardSnapshot>,
    engine: Arc<SyncEngine>,
    paused: Arc<AtomicBool>,
    metrics: Arc<DaemonMetrics>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            maybe_snap = clip_rx.recv() => {
                let Some(snapshot) = maybe_snap else { break };
                metrics.local_clipboard_events.fetch_add(1, Ordering::AcqRel);

                if paused.load(Ordering::Acquire) {
                    debug!(seq = snapshot.sequence_number, "Sync paused; ignoring local clipboard update");
                    continue;
                }

                // Pass empty string when sensitive metadata caused us to skip reading CF_UNICODETEXT:
                // `SyncEngine::handle_local_clipboard` evaluates `SensitiveFilter` before checking emptiness.
                let text = snapshot.text.as_deref().unwrap_or("");
                match engine.handle_local_clipboard(text, &snapshot.metadata).await {
                    Ok(LocalClipboardOutcome::RejectedSensitive(reason)) => {
                        metrics.sensitive_rejected.fetch_add(1, Ordering::AcqRel);
                        debug!(?reason, "Dropped sensitive Windows clipboard payload");
                    }
                    Ok(LocalClipboardOutcome::IgnoredLoopback) => {
                        metrics.antiloop_suppressed.fetch_add(1, Ordering::AcqRel);
                        debug!("Suppressed remote clipboard echo via 2s SHA-256 anti-loopback");
                    }
                    Ok(LocalClipboardOutcome::Synced { route, .. }) => {
                        debug!(?route, "Encrypted and synced local Windows clipboard payload");
                    }
                    Ok(LocalClipboardOutcome::StoredOffline { .. }) => {
                        debug!("Encrypted and stored local clipboard payload offline (no active peer)");
                    }
                    Ok(LocalClipboardOutcome::IgnoredEmpty) => {}
                    Err(err) => {
                        warn!("SyncEngine failed processing local clipboard event: {err}");
                    }
                }
            }
        }
    }
}

async fn run_remote_clipboard_applier(
    mut event_rx: broadcast::Receiver<SyncEvent>,
    engine: Arc<SyncEngine>,
    paused: Arc<AtomicBool>,
    metrics: Arc<DaemonMetrics>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => break,
            ev = event_rx.recv() => {
                match ev {
                    Ok(SyncEvent::RemoteClipboardReceived(entry)) => {
                        if paused.load(Ordering::Acquire) {
                            debug!("Sync paused; skipping OS clipboard write for remote entry");
                            continue;
                        }
                        // Refresh the 2-second SHA-256 anti-loopback window immediately before
                        // mutating the Windows OS clipboard so WM_CLIPBOARDUPDATE is guaranteed
                        // to be suppressed with 0 outbound packets.
                        engine.record_remote_write(&entry.text);
                        let text = entry.text;
                        match tokio::task::spawn_blocking(move || clipboard::write_clipboard_text(&text)).await {
                            Ok(Ok(())) => {
                                metrics.remote_clipboard_applied.fetch_add(1, Ordering::AcqRel);
                                debug!("Applied decrypted remote clipboard text to Windows clipboard");
                            }
                            Ok(Err(err)) => {
                                warn!("Failed writing remote decrypted clipboard text to OS clipboard: {err}");
                            }
                            Err(err) => {
                                warn!("OS clipboard write task panicked or cancelled: {err}");
                            }
                        }
                    }
                    Ok(SyncEvent::LocalClipboardSynced(_))
                    | Ok(SyncEvent::RemoteUserDictMerged { .. }) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!("Remote clipboard applier lagged by {skipped} events");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}
