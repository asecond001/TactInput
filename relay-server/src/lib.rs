//! Ultra-lightweight, zero-knowledge WebSocket relay server for TactInput E2EE clipboard sync.
//!
//! # Zero-Knowledge Invariants
//! - Payloads are treated as completely opaque byte/UTF-8 buffers: never inspected, parsed,
//!   decrypted, logged, or persisted to disk.
//! - Routing state is strictly ephemeral in-memory maps partitioned by opaque `room_id`.
//! - Broadcasts strictly exclude the sending connection (no echo back to sender).
//! - Empty rooms are pruned immediately upon the last peer disconnecting.

pub mod auth;
pub mod config;
pub mod hub;
pub mod rate_limit;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{close_code, CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, ToSocketAddrs};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, MissedTickBehavior};

pub use auth::{
    compute_room_hmac, is_valid_identifier, HEADER_RELAY_SIGNATURE, HEADER_RELAY_TIMESTAMP,
};
pub use config::{AuthMode, ConfigError, RelayConfig};

use crate::auth::verify_request_auth;
use crate::hub::{JoinError, JoinedPeer, OpaqueFrame, RoomHub};
use crate::rate_limit::TokenBucket;

/// Extra transport-level framing headroom above `max_payload_bytes` so moderately
/// oversized payloads receive an explicit WebSocket Close `1009` frame before disconnect,
/// while massive flood payloads are still rejected early by the framing layer.
const OVERSIZE_DETECTION_HEADROOM: usize = 64 * 1024;

#[derive(Clone)]
struct AppState {
    hub: Arc<RoomHub>,
    config: Arc<RelayConfig>,
    shutdown_tx: broadcast::Sender<()>,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Debug, Default, Deserialize)]
struct WsQuery {
    room: Option<String>,
    device: Option<String>,
    token: Option<String>,
    ts: Option<u64>,
    sig: Option<String>,
}

/// Running handle for an in-process or standalone zero-knowledge relay server.
pub struct RelayServer {
    addr: SocketAddr,
    hub: Arc<RoomHub>,
    shutdown_tx: broadcast::Sender<()>,
    listener_shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
}

impl RelayServer {
    /// Bound socket address (useful when started on ephemeral `127.0.0.1:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Canonical WebSocket URL for joining `room_id`.
    pub fn ws_url(&self, room_id: &str) -> String {
        format!("ws://{}/ws?room={room_id}", self.addr)
    }

    /// Canonical WebSocket URL for joining `room_id` with an optional `device_id`.
    pub fn ws_url_with_device(&self, room_id: &str, device_id: &str) -> String {
        format!("ws://{}/ws?room={room_id}&device={device_id}", self.addr)
    }

    /// HTTP `/health` endpoint URL.
    pub fn health_url(&self) -> String {
        format!("http://{}/health", self.addr)
    }

    /// Number of currently active non-empty rooms in memory.
    pub fn active_rooms(&self) -> usize {
        self.hub.active_rooms()
    }

    /// Number of currently active WebSocket connections across all rooms.
    pub fn active_connections(&self) -> usize {
        self.hub.active_connections()
    }

    /// Gracefully shut down the relay: notifies active WebSocket clients with
    /// Close `1001` (`Going Away`), stops accepting new connections, and awaits exit.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(());
        if let Some(tx) = self.listener_shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for RelayServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(());
        if let Some(tx) = self.listener_shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Start a zero-knowledge relay server with default [`RelayConfig`] bound to `bind_addr`.
///
/// Pass `"127.0.0.1:0"` in tests to bind an ephemeral local port.
pub async fn start_server(bind_addr: impl ToSocketAddrs) -> std::io::Result<RelayServer> {
    start_server_with_config(bind_addr, RelayConfig::default()).await
}

/// Start a zero-knowledge relay server with custom [`RelayConfig`] bound to `bind_addr`.
pub async fn start_server_with_config(
    bind_addr: impl ToSocketAddrs,
    config: RelayConfig,
) -> std::io::Result<RelayServer> {
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;

    let hub = Arc::new(RoomHub::new());
    let (shutdown_tx, _) = broadcast::channel::<()>(1);
    let (listener_shutdown_tx, listener_shutdown_rx) = oneshot::channel::<()>();

    let state = AppState {
        hub: Arc::clone(&hub),
        config: Arc::new(config),
        shutdown_tx: shutdown_tx.clone(),
    };

    let router = build_router(state);
    let server_task = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = listener_shutdown_rx.await;
            })
            .await
        {
            tracing::error!(error = %err, "relay HTTP server terminated with error");
        }
    });

    tracing::info!(bind = %addr, "TactInput zero-knowledge relay listening");

    Ok(RelayServer {
        addr,
        hub,
        shutdown_tx,
        listener_shutdown_tx: Some(listener_shutdown_tx),
        server_task: Some(server_task),
    })
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/ws", get(ws_query_handler))
        .route("/ws/{room_id}", get(ws_path_handler))
        .with_state(state)
}

async fn health_handler() -> impl IntoResponse {
    (StatusCode::OK, Json(HealthResponse { status: "ok" }))
}

async fn ws_query_handler(
    State(state): State<AppState>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(room_id) = query.room.clone() else {
        return (StatusCode::BAD_REQUEST, "missing room query parameter").into_response();
    };
    upgrade_ws(state, room_id, query, headers, ws)
}

async fn ws_path_handler(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    upgrade_ws(state, room_id, query, headers, ws)
}

fn upgrade_ws(
    state: AppState,
    room_id: String,
    query: WsQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !is_valid_identifier(&room_id) {
        return (StatusCode::BAD_REQUEST, "invalid room identifier").into_response();
    }

    if let Some(ref device_id) = query.device {
        if !is_valid_identifier(device_id) {
            return (StatusCode::BAD_REQUEST, "invalid device identifier").into_response();
        }
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if verify_request_auth(
        &state.config.auth,
        &room_id,
        &headers,
        query.token.as_deref(),
        query.ts,
        query.sig.as_deref(),
        now_secs,
    )
    .is_err()
    {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let joined = match state.hub.try_join(
        &room_id,
        state.config.max_connections_per_room,
        state.config.max_total_connections,
        state.config.outbound_queue_capacity,
    ) {
        Ok(joined) => joined,
        Err(JoinError::RoomFull) => {
            return (StatusCode::SERVICE_UNAVAILABLE, "room capacity reached").into_response();
        }
        Err(JoinError::ServerFull) => {
            return (StatusCode::SERVICE_UNAVAILABLE, "relay capacity reached").into_response();
        }
    };

    let transport_cap = state
        .config
        .max_payload_bytes
        .saturating_add(OVERSIZE_DETECTION_HEADROOM);

    ws.max_message_size(transport_cap)
        .max_frame_size(transport_cap)
        .on_upgrade(move |socket| handle_socket(socket, joined, room_id, state))
}

async fn handle_socket(
    socket: WebSocket,
    mut joined: JoinedPeer,
    room_id: String,
    state: AppState,
) {
    let config = &state.config;
    let conn_id = joined.conn_id;
    let (mut ws_sink, mut ws_stream) = socket.split();

    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let mut rate_limiter = TokenBucket::new(config.rate_limit_per_sec, config.rate_limit_burst);

    let start_tick = tokio::time::Instant::now() + config.ping_interval;
    let mut ping_ticker = interval_at(start_tick, config.ping_interval);
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut awaiting_pong_since: Option<Instant> = None;

    tracing::debug!(conn_id, "client connected");

    loop {
        let pong_timeout_fut = async {
            if let Some(sent_at) = awaiting_pong_since {
                let deadline = tokio::time::Instant::from_std(sent_at) + config.pong_timeout;
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = shutdown_rx.recv() => {
                let _ = send_close(
                    &mut ws_sink,
                    close_code::AWAY,
                    "server shutting down",
                    config.write_timeout,
                ).await;
                break;
            }
            _ = joined.slow_close.notified() => {
                let _ = send_close(
                    &mut ws_sink,
                    close_code::POLICY,
                    "slow consumer",
                    config.write_timeout,
                ).await;
                break;
            }
            _ = pong_timeout_fut => {
                tracing::debug!(conn_id, "closing unresponsive client (pong timeout)");
                let _ = send_close(
                    &mut ws_sink,
                    close_code::POLICY,
                    "keepalive timeout",
                    config.write_timeout,
                ).await;
                break;
            }
            _ = ping_ticker.tick() => {
                if awaiting_pong_since.is_none() {
                    if send_frame(&mut ws_sink, Message::Ping(Bytes::new()), config.write_timeout)
                        .await
                        .is_err()
                    {
                        break;
                    }
                    awaiting_pong_since = Some(Instant::now());
                }
            }
            outbound = joined.rx.recv() => {
                let Some(frame) = outbound else {
                    break;
                };
                let msg = match frame {
                    OpaqueFrame::Binary(bytes) => Message::Binary(bytes),
                    OpaqueFrame::Text(text) => Message::Text(text),
                };
                if send_frame(&mut ws_sink, msg, config.write_timeout).await.is_err() {
                    break;
                }
            }
            incoming = ws_stream.next() => {
                match incoming {
                    None => break,
                    Some(Ok(Message::Binary(bytes))) => {
                        if bytes.len() > config.max_payload_bytes {
                            let _ = send_close(
                                &mut ws_sink,
                                close_code::SIZE,
                                "payload exceeds max size",
                                config.write_timeout,
                            ).await;
                            break;
                        }
                        if !rate_limiter.allow() {
                            let _ = send_close(
                                &mut ws_sink,
                                close_code::POLICY,
                                "rate limit exceeded",
                                config.write_timeout,
                            ).await;
                            break;
                        }
                        state.hub.broadcast(&room_id, conn_id, OpaqueFrame::Binary(bytes));
                    }
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > config.max_payload_bytes {
                            let _ = send_close(
                                &mut ws_sink,
                                close_code::SIZE,
                                "payload exceeds max size",
                                config.write_timeout,
                            ).await;
                            break;
                        }
                        if !rate_limiter.allow() {
                            let _ = send_close(
                                &mut ws_sink,
                                close_code::POLICY,
                                "rate limit exceeded",
                                config.write_timeout,
                            ).await;
                            break;
                        }
                        state.hub.broadcast(&room_id, conn_id, OpaqueFrame::Text(text));
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        awaiting_pong_since = None;
                        if send_frame(&mut ws_sink, Message::Pong(payload), config.write_timeout)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        awaiting_pong_since = None;
                    }
                    Some(Ok(Message::Close(_))) => {
                        let _ = send_frame(
                            &mut ws_sink,
                            Message::Close(Some(CloseFrame {
                                code: close_code::NORMAL,
                                reason: "".into(),
                            })),
                            config.write_timeout,
                        ).await;
                        break;
                    }
                    Some(Err(err)) => {
                        // Never log payload bytes; inspect only transport error category.
                        let err_msg = err.to_string();
                        if err_msg.contains("too long") || err_msg.contains("Message too long") {
                            let _ = send_close(
                                &mut ws_sink,
                                close_code::SIZE,
                                "payload exceeds max size",
                                config.write_timeout,
                            ).await;
                        }
                        break;
                    }
                }
            }
        }
    }

    // `joined._guard` drops here, guaranteeing immediate room cleanup.
    tracing::debug!(conn_id, "client disconnected");
}

async fn send_frame<S, E>(
    sink: &mut S,
    msg: Message,
    write_timeout: std::time::Duration,
) -> Result<(), ()>
where
    S: SinkExt<Message, Error = E> + Unpin,
{
    match tokio::time::timeout(write_timeout, sink.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

async fn send_close<S, E>(
    sink: &mut S,
    code: u16,
    reason: &'static str,
    write_timeout: std::time::Duration,
) -> Result<(), ()>
where
    S: SinkExt<Message, Error = E> + Unpin,
{
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    send_frame(sink, frame, write_timeout).await
}
