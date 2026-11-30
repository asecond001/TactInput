//! Multi-client Windows Named Pipe IPC server and async test/utility client.
//!
//! Speaks the exact 4-byte big-endian length-prefixed JSON wire framing defined
//! in `tact_core::ipc`, serving `apps/windows-tsf` (`tactinput_tsf.dll`) over
//! `\\.\pipe\TactInputDaemon` (or a configurable test pipe path).

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tact_core::ipc::{
    decode_frame, encode_frame, IpcError, IpcRequest, IpcResponse, DEFAULT_WINDOWS_PIPE_NAME,
    MAX_IPC_FRAME_BYTES,
};
use tact_sync::{SyncEngine, SyncEvent};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{debug, warn};

const ERROR_PIPE_BUSY: i32 = 231;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const INITIAL_READ_BUF_CAPACITY: usize = 4096;
const MAX_RETAINED_BUF_CAPACITY: usize = 64 * 1024;

/// Errors produced by the Windows Named Pipe server or client.
#[derive(Debug, Error)]
pub enum PipeError {
    #[error("I/O error on Windows Named Pipe: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC framing error: {0}")]
    Ipc(#[from] IpcError),
    #[error("IPC frame size {0} exceeds maximum {MAX_IPC_FRAME_BYTES} bytes")]
    FrameTooLarge(usize),
    #[error("timed out connecting to Windows Named Pipe {0}")]
    ConnectTimeout(String),
    #[error("unexpected EOF while reading IPC frame")]
    UnexpectedEof,
}

/// Running multi-client Windows Named Pipe server.
pub struct PipeServer {
    pipe_name: String,
    shutdown_tx: broadcast::Sender<()>,
    accept_task: Option<JoinHandle<()>>,
}

impl PipeServer {
    /// Bind the first Named Pipe instance synchronously (ensuring immediate readiness
    /// and failing fast if the pipe name is already owned) and launch the concurrent
    /// multi-client accept loop.
    pub fn start(
        pipe_name: impl Into<String>,
        engine: Arc<SyncEngine>,
        paused: Arc<AtomicBool>,
        requests_handled: Arc<AtomicU64>,
    ) -> Result<Self, PipeError> {
        let pipe_name = pipe_name.into();
        let first_instance = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)?;

        let (shutdown_tx, _) = broadcast::channel::<()>(16);
        let mut shutdown_rx = shutdown_tx.subscribe();
        let client_shutdown_tx = shutdown_tx.clone();
        let pipe_name_clone = pipe_name.clone();

        let accept_task = tokio::spawn(async move {
            let mut server = first_instance;
            loop {
                tokio::select! {
                    _ = shutdown_rx.recv() => {
                        debug!("Named Pipe accept loop shutting down for {}", pipe_name_clone);
                        break;
                    }
                    res = server.connect() => {
                        match res {
                            Ok(()) => {
                                let connected = server;
                                // Immediately create the next listening pipe instance so
                                // concurrent clients can connect without starving.
                                server = match create_next_pipe_instance(&pipe_name_clone, &mut shutdown_rx).await {
                                    Some(next) => next,
                                    None => break,
                                };

                                let eng = Arc::clone(&engine);
                                let pause_flag = Arc::clone(&paused);
                                let req_counter = Arc::clone(&requests_handled);
                                let conn_sd = client_shutdown_tx.subscribe();
                                tokio::spawn(async move {
                                    handle_pipe_client(connected, eng, pause_flag, req_counter, conn_sd).await;
                                });
                            }
                            Err(err) => {
                                warn!("Named Pipe connect() failed on {}: {err}", pipe_name_clone);
                                tokio::select! {
                                    _ = shutdown_rx.recv() => break,
                                    _ = sleep(Duration::from_millis(20)) => {}
                                }
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            pipe_name,
            shutdown_tx,
            accept_task: Some(accept_task),
        })
    }

    /// Return the configured Windows Named Pipe path (e.g., `\\.\pipe\TactInputDaemon`).
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Return the default Windows Named Pipe path constant.
    pub const fn default_pipe_name() -> &'static str {
        DEFAULT_WINDOWS_PIPE_NAME
    }

    /// Signal the accept loop and all active pipe handlers to terminate cleanly.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(());
        if let Some(handle) = self.accept_task.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(());
    }
}

async fn create_next_pipe_instance(
    pipe_name: &str,
    shutdown_rx: &mut broadcast::Receiver<()>,
) -> Option<NamedPipeServer> {
    loop {
        match ServerOptions::new().create(pipe_name) {
            Ok(next) => return Some(next),
            Err(err) => {
                warn!("Failed to create next Named Pipe instance for {pipe_name}: {err}");
                tokio::select! {
                    _ = shutdown_rx.recv() => return None,
                    _ = sleep(Duration::from_millis(25)) => {}
                }
            }
        }
    }
}

async fn handle_pipe_client(
    pipe: NamedPipeServer,
    engine: Arc<SyncEngine>,
    paused: Arc<AtomicBool>,
    requests_handled: Arc<AtomicU64>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    let mut frame_reader = AsyncFrameReader::new();
    let mut subscription: Option<broadcast::Receiver<SyncEvent>> = None;

    loop {
        if let Some(sub_rx) = subscription.as_mut() {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                event_res = sub_rx.recv() => {
                    match event_res {
                        Ok(SyncEvent::RemoteClipboardReceived(entry))
                        | Ok(SyncEvent::LocalClipboardSynced(entry)) => {
                            let push = IpcResponse::ClipboardUpdated(entry);
                            if let Err(err) = write_ipc_frame(&mut writer, &push).await {
                                debug!("Failed pushing ClipboardUpdated to pipe subscriber: {err}");
                                break;
                            }
                        }
                        Ok(SyncEvent::RemoteUserDictMerged { .. }) => {}
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            debug!("Named Pipe subscriber lagged by {skipped} events");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                req_res = frame_reader.read_frame::<_, IpcRequest>(&mut reader) => {
                    if !process_client_read(
                        req_res,
                        &mut writer,
                        &engine,
                        &paused,
                        &requests_handled,
                        &mut subscription,
                    )
                    .await
                    {
                        break;
                    }
                }
            }
        } else {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                req_res = frame_reader.read_frame::<_, IpcRequest>(&mut reader) => {
                    if !process_client_read(
                        req_res,
                        &mut writer,
                        &engine,
                        &paused,
                        &requests_handled,
                        &mut subscription,
                    )
                    .await
                    {
                        break;
                    }
                }
            }
        }
    }
}

async fn process_client_read<W: AsyncWrite + Unpin>(
    req_res: Result<Option<IpcRequest>, PipeError>,
    writer: &mut W,
    engine: &SyncEngine,
    paused: &AtomicBool,
    requests_handled: &AtomicU64,
    subscription: &mut Option<broadcast::Receiver<SyncEvent>>,
) -> bool {
    match req_res {
        Ok(Some(req)) => {
            requests_handled.fetch_add(1, Ordering::AcqRel);
            let response = match req {
                IpcRequest::SubscribeUpdates => {
                    if subscription.is_none() {
                        *subscription = Some(engine.subscribe());
                    }
                    IpcResponse::Ack {
                        ok: true,
                        message: Some("subscribed".to_string()),
                    }
                }
                IpcRequest::PushClipboard { .. } if paused.load(Ordering::Acquire) => {
                    IpcResponse::Ack {
                        ok: false,
                        message: Some("sync_paused".to_string()),
                    }
                }
                other => engine.handle_ipc_request(other).await,
            };

            if let Err(err) = write_ipc_frame(writer, &response).await {
                debug!("Failed writing IPC response to Named Pipe: {err}");
                return false;
            }
            true
        }
        Ok(None) => false,
        Err(PipeError::FrameTooLarge(size)) => {
            let err_resp = IpcResponse::Error {
                code: 413,
                message: format!("frame size {size} exceeds max {MAX_IPC_FRAME_BYTES}"),
            };
            let _ = write_ipc_frame(writer, &err_resp).await;
            false
        }
        Err(PipeError::Ipc(err)) => {
            let err_resp = IpcResponse::Error {
                code: 400,
                message: err.to_string(),
            };
            let _ = write_ipc_frame(writer, &err_resp).await;
            false
        }
        Err(PipeError::Io(err))
            if matches!(
                err.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof
            ) =>
        {
            false
        }
        Err(err) => {
            debug!("Named Pipe client read terminated with error: {err}");
            false
        }
    }
}

/// Cancel-safe async reader for 4-byte BE length-prefixed `tact_core::ipc` frames.
pub struct AsyncFrameReader {
    buf: Vec<u8>,
    scratch: [u8; 4096],
}

impl Default for AsyncFrameReader {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncFrameReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(INITIAL_READ_BUF_CAPACITY),
            scratch: [0u8; 4096],
        }
    }

    /// Read and decode one framed IPC message. Returns `Ok(None)` on clean EOF.
    ///
    /// Cancel-safe: uses `AsyncReadExt::read` into an internal buffer so partially
    /// received frames are preserved cleanly across `tokio::select!` cancellations.
    pub async fn read_frame<R, T>(&mut self, reader: &mut R) -> Result<Option<T>, PipeError>
    where
        R: AsyncRead + Unpin,
        T: DeserializeOwned,
    {
        loop {
            if !self.buf.is_empty() {
                match decode_frame::<T>(&self.buf) {
                    Ok((msg, consumed)) => {
                        self.buf.drain(..consumed);
                        if self.buf.is_empty() && self.buf.capacity() > MAX_RETAINED_BUF_CAPACITY {
                            self.buf.shrink_to(INITIAL_READ_BUF_CAPACITY);
                        }
                        return Ok(Some(msg));
                    }
                    Err(IpcError::Incomplete) => {}
                    Err(IpcError::FrameTooLarge { size }) => {
                        self.buf.clear();
                        return Err(PipeError::FrameTooLarge(size));
                    }
                    Err(other) => {
                        self.buf.clear();
                        return Err(PipeError::Ipc(other));
                    }
                }
            }

            let n = reader.read(&mut self.scratch).await?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Err(PipeError::UnexpectedEof);
            }
            self.buf.extend_from_slice(&self.scratch[..n]);
        }
    }
}

/// Encode and write one length-prefixed JSON frame to an async Named Pipe writer.
pub async fn write_ipc_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), PipeError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_frame(msg)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Reusable async Windows Named Pipe client speaking `tact_core::ipc`.
pub struct PipeClient {
    pipe: NamedPipeClient,
    reader: AsyncFrameReader,
}

impl PipeClient {
    /// Connect to a Windows Named Pipe with automatic retry on `ERROR_PIPE_BUSY`.
    pub async fn connect(pipe_name: &str) -> Result<Self, PipeError> {
        Self::connect_with_timeout(pipe_name, DEFAULT_CONNECT_TIMEOUT).await
    }

    /// Connect to a Windows Named Pipe with a custom retry timeout.
    pub async fn connect_with_timeout(
        pipe_name: &str,
        timeout: Duration,
    ) -> Result<Self, PipeError> {
        let deadline = Instant::now() + timeout;
        loop {
            match ClientOptions::new().open(pipe_name) {
                Ok(pipe) => {
                    return Ok(Self {
                        pipe,
                        reader: AsyncFrameReader::new(),
                    });
                }
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(ERROR_PIPE_BUSY) | Some(ERROR_FILE_NOT_FOUND)
                    ) && Instant::now() < deadline =>
                {
                    sleep(Duration::from_millis(5)).await;
                }
                Err(err) if Instant::now() >= deadline => {
                    debug!("Timed out connecting to {pipe_name}: {err}");
                    return Err(PipeError::ConnectTimeout(pipe_name.to_string()));
                }
                Err(err) => return Err(PipeError::Io(err)),
            }
        }
    }

    /// Send one `IpcRequest` frame without waiting for a response.
    pub async fn send(&mut self, req: &IpcRequest) -> Result<(), PipeError> {
        write_ipc_frame(&mut self.pipe, req).await
    }

    /// Receive the next `IpcResponse` frame (including streamed `ClipboardUpdated` events).
    pub async fn recv(&mut self) -> Result<IpcResponse, PipeError> {
        match self.reader.read_frame(&mut self.pipe).await? {
            Some(resp) => Ok(resp),
            None => Err(PipeError::UnexpectedEof),
        }
    }

    /// Send an `IpcRequest` and await its paired `IpcResponse`.
    pub async fn request(&mut self, req: &IpcRequest) -> Result<IpcResponse, PipeError> {
        self.send(req).await?;
        self.recv().await
    }
}
