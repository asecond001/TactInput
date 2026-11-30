//! LAN-first discovery & direct WebSocket sync transport with automatic fallback
//! to the zero-knowledge WebSocket relay (`relay-server`).
//!
//! # Relay Wire Protocol Compatibility
//! Matches the protocol agreed with `relay-server`:
//! - Endpoint: `GET /ws?room=<room_id>&device=<device_id>`
//! - Optional auth:
//!   - Static token: `Authorization: Bearer <token>`
//!   - Room-bound HMAC-SHA256: `X-Relay-Timestamp: <unix_secs>` +
//!     `X-Relay-Signature: <hex(HMAC-SHA256(secret, "{room_id}:{ts}"))>`
//! - Framing: Opaque `Binary` frames containing serialized `tact_core::crypto::WireEnvelope`
//!   bytes (never JSON-wrapped by the relay).

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tact_core::crypto::compute_relay_hmac;
use tact_core::ipc::SyncConnectionState;
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue, AUTHORIZATION};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async, connect_async};
use tracing::{debug, warn};

/// Default mDNS-style service name broadcast inside LAN UDP beacons.
pub const LAN_SERVICE_NAME: &str = "_tactinput._tcp.local.";
/// Default LAN multicast discovery group address and port.
pub const DEFAULT_LAN_MULTICAST_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 77, 77)), 41_777);

/// Errors produced by LAN discovery, direct sync, or relay transport.
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("no available route (no reachable LAN peers and relay not connected)")]
    NoAvailableRoute,
    #[error("invalid relay URL or header: {0}")]
    InvalidConfig(String),
    #[error("transport has been shut down")]
    ShutDown,
}

/// Strategy controlling how outgoing encrypted envelopes choose between LAN and Relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingPolicy {
    /// Prefer direct LAN peers; automatically fall back to WebSocket relay when no LAN
    /// peer is reachable or delivery over LAN fails.
    LanFirstWithRelayFallback,
    /// Deliver exclusively over direct LAN connections.
    LanOnly,
    /// Deliver exclusively through the zero-knowledge WebSocket relay.
    RelayOnly,
}

/// Delivery route taken for a sent envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryRoute {
    LanDirect { peer_count: usize },
    Relay,
    LanAndRelay { peer_count: usize },
}

/// Authentication mechanism for connecting to a self-hosted `relay-server`.
#[derive(Debug, Clone, Default)]
pub enum RelayAuth {
    #[default]
    None,
    /// Static bearer token (`Authorization: Bearer <token>`).
    StaticToken(String),
    /// Room-bound HMAC-SHA256 (`X-Relay-Timestamp` + `X-Relay-Signature`).
    HmacSha256 { secret: Vec<u8> },
}

/// Configuration for LAN peer discovery (mDNS-style UDP multicast beacon) and direct sync.
#[derive(Debug, Clone)]
pub struct LanConfig {
    /// Enable the local LAN TCP/WebSocket direct sync listener.
    pub enabled: bool,
    /// Local TCP bind address for direct LAN WebSocket sync (`0.0.0.0:0` or `127.0.0.1:0`).
    pub listen_addr: SocketAddr,
    /// Enable periodic UDP multicast LAN discovery beacons.
    pub discovery_enabled: bool,
    /// UDP multicast group address for peer beacons.
    pub multicast_addr: SocketAddr,
    /// Interval between outgoing LAN discovery announcements.
    pub announce_interval: Duration,
    /// TTL before an unheard discovered LAN peer expires.
    pub peer_ttl: Duration,
    /// Static peer direct sync TCP addresses (e.g. for loopback or routed VLANs).
    pub static_peers: Vec<SocketAddr>,
}

impl Default for LanConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            discovery_enabled: true,
            multicast_addr: DEFAULT_LAN_MULTICAST_ADDR,
            announce_interval: Duration::from_secs(2),
            peer_ttl: Duration::from_secs(10),
            static_peers: Vec::new(),
        }
    }
}

/// Configuration for the zero-knowledge WebSocket relay fallback client.
#[derive(Debug, Clone)]
pub struct RelayClientConfig {
    /// Base WebSocket URL (e.g. `"ws://127.0.0.1:8080"` or `"wss://relay.example.com"`).
    pub base_url: String,
    pub auth: RelayAuth,
    pub reconnect_initial: Duration,
    pub reconnect_max: Duration,
}

impl RelayClientConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            auth: RelayAuth::None,
            reconnect_initial: Duration::from_millis(100),
            reconnect_max: Duration::from_secs(5),
        }
    }

    pub fn with_auth(mut self, auth: RelayAuth) -> Self {
        self.auth = auth;
        self
    }
}

/// Top-level transport configuration.
#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub room_id: String,
    pub device_id: String,
    pub routing: RoutingPolicy,
    /// When `true` and using `LanFirstWithRelayFallback`, also mirror envelopes to a
    /// connected relay so off-LAN devices stay in sync alongside LAN peers.
    pub mirror_to_relay_when_connected: bool,
    pub lan: LanConfig,
    pub relay: Option<RelayClientConfig>,
}

/// Zero-knowledge LAN UDP discovery beacon (contains ONLY opaque room_id, device_id, port).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LanBeacon {
    service: String,
    room_id: String,
    device_id: String,
    tcp_port: u16,
}

struct PeerOutboundMsg {
    payload: Vec<u8>,
    ack: oneshot::Sender<bool>,
}

/// Running handle for LAN direct + WebSocket relay transport.
#[derive(Clone)]
pub struct TransportHandle {
    room_id: String,
    device_id: String,
    routing: RoutingPolicy,
    mirror_to_relay_when_connected: bool,
    lan_listen_addr: Option<SocketAddr>,
    /// Discovered LAN peers (`addr -> last_seen`), plus static peers (`Option<Instant>::None` = never expires).
    lan_peers: Arc<RwLock<HashMap<SocketAddr, Option<Instant>>>>,
    peer_ttl: Duration,
    /// Persistent cached outgoing WebSocket senders to LAN peers.
    lan_senders: Arc<Mutex<HashMap<SocketAddr, mpsc::Sender<PeerOutboundMsg>>>>,
    relay_connected: Arc<AtomicBool>,
    relay_tx: Option<mpsc::Sender<PeerOutboundMsg>>,
    shutdown_tx: broadcast::Sender<()>,
    is_shutdown: Arc<AtomicBool>,
}

impl TransportHandle {
    /// Start LAN direct listener, optional UDP multicast discovery, and optional WebSocket relay client.
    /// Returns `(TransportHandle, inbound_envelope_rx)`.
    pub async fn start(
        config: TransportConfig,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), TransportError> {
        let (inbound_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(256);
        let (shutdown_tx, _) = broadcast::channel::<()>(16);

        let lan_peers: Arc<RwLock<HashMap<SocketAddr, Option<Instant>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        {
            let mut guard = lan_peers.write().expect("lan_peers lock");
            for &peer in &config.lan.static_peers {
                guard.insert(peer, None);
            }
        }

        // 1. Start LAN direct WebSocket TCP listener if enabled.
        let lan_listen_addr = if config.lan.enabled {
            let listener = TcpListener::bind(config.lan.listen_addr).await?;
            let bound = listener.local_addr()?;
            let room_id = config.room_id.clone();
            let inbound_clone = inbound_tx.clone();
            let mut sd = shutdown_tx.subscribe();

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = sd.recv() => break,
                        accept_res = listener.accept() => {
                            match accept_res {
                                Ok((stream, _peer_addr)) => {
                                    let expected_room = room_id.clone();
                                    let tx = inbound_clone.clone();
                                    let peer_sd = sd.resubscribe();
                                    tokio::spawn(async move {
                                        handle_lan_inbound_connection(stream, expected_room, tx, peer_sd).await;
                                    });
                                }
                                Err(err) => {
                                    debug!("LAN accept error: {err}");
                                    sleep(Duration::from_millis(50)).await;
                                }
                            }
                        }
                    }
                }
            });

            // 2. Start optional UDP multicast LAN peer discovery (mDNS-style beacon).
            if config.lan.discovery_enabled {
                spawn_lan_discovery(
                    config.room_id.clone(),
                    config.device_id.clone(),
                    bound.port(),
                    config.lan.multicast_addr,
                    config.lan.announce_interval,
                    Arc::clone(&lan_peers),
                    shutdown_tx.subscribe(),
                );
            }

            Some(bound)
        } else {
            None
        };

        // 3. Start optional WebSocket relay client.
        let relay_connected = Arc::new(AtomicBool::new(false));
        let relay_tx = if let Some(relay_cfg) = config.relay {
            let (tx, rx) = mpsc::channel::<PeerOutboundMsg>(256);
            spawn_relay_client(
                relay_cfg,
                config.room_id.clone(),
                config.device_id.clone(),
                rx,
                inbound_tx,
                Arc::clone(&relay_connected),
                shutdown_tx.subscribe(),
            );
            Some(tx)
        } else {
            None
        };

        Ok((
            Self {
                room_id: config.room_id,
                device_id: config.device_id,
                routing: config.routing,
                mirror_to_relay_when_connected: config.mirror_to_relay_when_connected,
                lan_listen_addr,
                lan_peers,
                peer_ttl: config.lan.peer_ttl,
                lan_senders: Arc::new(Mutex::new(HashMap::new())),
                relay_connected,
                relay_tx,
                shutdown_tx,
                is_shutdown: Arc::new(AtomicBool::new(false)),
            },
            inbound_rx,
        ))
    }

    /// Return the bound TCP socket address for direct LAN sync, if enabled.
    pub fn lan_listen_addr(&self) -> Option<SocketAddr> {
        self.lan_listen_addr
    }

    /// Manually register a static LAN peer TCP address.
    pub fn add_lan_peer(&self, addr: SocketAddr) {
        if Some(addr) == self.lan_listen_addr {
            return;
        }
        let mut guard = self.lan_peers.write().expect("lan_peers lock");
        guard.insert(addr, None);
    }

    /// Remove a LAN peer TCP address.
    pub fn remove_lan_peer(&self, addr: SocketAddr) {
        let mut guard = self.lan_peers.write().expect("lan_peers lock");
        guard.remove(&addr);
    }

    /// Return all currently active (non-expired) LAN peer addresses.
    pub fn active_lan_peers(&self) -> Vec<SocketAddr> {
        let now = Instant::now();
        let mut guard = self.lan_peers.write().expect("lan_peers lock");
        guard.retain(|_, seen| match seen {
            None => true,
            Some(ts) => now.saturating_duration_since(*ts) <= self.peer_ttl,
        });
        guard.keys().copied().collect()
    }

    /// Count active LAN peers.
    pub fn lan_peer_count(&self) -> usize {
        self.active_lan_peers().len()
    }

    /// Whether the WebSocket relay connection is currently established.
    pub fn is_relay_connected(&self) -> bool {
        self.relay_connected.load(Ordering::Acquire)
    }

    /// Wait until the relay client connects (useful in integration tests and daemon startup).
    pub async fn wait_for_relay_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.is_relay_connected() {
                return true;
            }
            sleep(Duration::from_millis(15)).await;
        }
        self.is_relay_connected()
    }

    /// Current transport connection state snapshot.
    pub fn connection_state(&self) -> SyncConnectionState {
        let lan_count = self.lan_peer_count();
        let relay = self.is_relay_connected();
        match (lan_count > 0, relay) {
            (true, true) => SyncConnectionState::LanAndRelay {
                peer_count: lan_count,
            },
            (true, false) => SyncConnectionState::LanDirect {
                peer_count: lan_count,
            },
            (false, true) => SyncConnectionState::RelayConnected,
            (false, false) => SyncConnectionState::Disconnected,
        }
    }

    /// Transmit an opaque encrypted envelope according to the active [`RoutingPolicy`].
    pub async fn send_envelope(&self, raw_bytes: Vec<u8>) -> Result<DeliveryRoute, TransportError> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(TransportError::ShutDown);
        }

        match self.routing {
            RoutingPolicy::RelayOnly => {
                if self.send_via_relay(raw_bytes).await {
                    Ok(DeliveryRoute::Relay)
                } else {
                    Err(TransportError::NoAvailableRoute)
                }
            }
            RoutingPolicy::LanOnly => {
                let delivered = self.send_to_lan_peers(&raw_bytes).await;
                if delivered > 0 {
                    Ok(DeliveryRoute::LanDirect {
                        peer_count: delivered,
                    })
                } else {
                    Err(TransportError::NoAvailableRoute)
                }
            }
            RoutingPolicy::LanFirstWithRelayFallback => {
                let delivered = self.send_to_lan_peers(&raw_bytes).await;
                if delivered > 0 {
                    if self.mirror_to_relay_when_connected
                        && self.is_relay_connected()
                        && self.send_via_relay(raw_bytes).await
                    {
                        return Ok(DeliveryRoute::LanAndRelay {
                            peer_count: delivered,
                        });
                    }
                    return Ok(DeliveryRoute::LanDirect {
                        peer_count: delivered,
                    });
                }

                // Automatic fallback to zero-knowledge WebSocket relay!
                if self.send_via_relay(raw_bytes).await {
                    Ok(DeliveryRoute::Relay)
                } else {
                    Err(TransportError::NoAvailableRoute)
                }
            }
        }
    }

    /// Signal all background listener, discovery, and relay tasks to exit cleanly.
    pub fn shutdown(&self) {
        self.is_shutdown.store(true, Ordering::Release);
        let _ = self.shutdown_tx.send(());
    }

    async fn send_via_relay(&self, raw_bytes: Vec<u8>) -> bool {
        let Some(tx) = &self.relay_tx else {
            return false;
        };
        if !self.is_relay_connected() {
            return false;
        }
        let (ack_tx, ack_rx) = oneshot::channel();
        if tx
            .send(PeerOutboundMsg {
                payload: raw_bytes,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        matches!(
            tokio::time::timeout(Duration::from_secs(3), ack_rx).await,
            Ok(Ok(true))
        )
    }

    async fn send_to_lan_peers(&self, raw_bytes: &[u8]) -> usize {
        let peers = self.active_lan_peers();
        let mut delivered = 0usize;
        for peer in peers {
            if self.send_to_single_lan_peer(peer, raw_bytes.to_vec()).await {
                delivered += 1;
            }
        }
        delivered
    }

    async fn send_to_single_lan_peer(&self, peer: SocketAddr, payload: Vec<u8>) -> bool {
        // Attempt cached persistent LAN WebSocket sender first.
        let cached = {
            let guard = self.lan_senders.lock().await;
            guard.get(&peer).cloned()
        };
        if let Some(tx) = cached {
            let (ack_tx, ack_rx) = oneshot::channel();
            if tx
                .send(PeerOutboundMsg {
                    payload: payload.clone(),
                    ack: ack_tx,
                })
                .await
                .is_ok()
                && matches!(
                    tokio::time::timeout(Duration::from_secs(2), ack_rx).await,
                    Ok(Ok(true))
                )
            {
                return true;
            }
            // Connection dropped; evict stale cached sender and reconnect once.
            self.lan_senders.lock().await.remove(&peer);
        }

        // Open a fresh direct LAN WebSocket connection to `peer`.
        let url = format!(
            "ws://{peer}/ws?room={}&device={}",
            self.room_id, self.device_id
        );
        let Ok(Ok((ws_stream, _))) =
            tokio::time::timeout(Duration::from_millis(800), connect_async(&url)).await
        else {
            return false;
        };

        let (mut sink, mut stream) = ws_stream.split();
        let (tx, mut rx) = mpsc::channel::<PeerOutboundMsg>(64);
        let senders_map = Arc::clone(&self.lan_senders);
        let mut sd = self.shutdown_tx.subscribe();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = sd.recv() => break,
                    maybe_msg = rx.recv() => {
                        let Some(msg) = maybe_msg else { break };
                        let ok = sink.send(Message::Binary(Bytes::from(msg.payload))).await.is_ok();
                        let _ = msg.ack.send(ok);
                        if !ok {
                            break;
                        }
                    }
                    incoming = stream.next() => {
                        match incoming {
                            Some(Ok(Message::Ping(p))) => {
                                let _ = sink.send(Message::Pong(p)).await;
                            }
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            let _ = sink.close().await;
            senders_map.lock().await.remove(&peer);
        });

        self.lan_senders.lock().await.insert(peer, tx.clone());
        let (ack_tx, ack_rx) = oneshot::channel();
        if tx
            .send(PeerOutboundMsg {
                payload,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        matches!(
            tokio::time::timeout(Duration::from_secs(2), ack_rx).await,
            Ok(Ok(true))
        )
    }
}

/// Build the canonical relay WebSocket URL matching `relay-server`'s wire protocol:
/// `ws://<host>:<port>/ws?room=<room_id>&device=<device_id>`.
pub fn build_relay_ws_url(base_url: &str, room_id: &str, device_id: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.contains("?room=") {
        return trimmed.to_string();
    }
    if trimmed.ends_with("/ws") {
        format!("{trimmed}?room={room_id}&device={device_id}")
    } else {
        format!("{trimmed}/ws?room={room_id}&device={device_id}")
    }
}

fn spawn_relay_client(
    cfg: RelayClientConfig,
    room_id: String,
    device_id: String,
    mut outbound_rx: mpsc::Receiver<PeerOutboundMsg>,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    connected_flag: Arc<AtomicBool>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    tokio::spawn(async move {
        let mut backoff = cfg.reconnect_initial;
        let url = build_relay_ws_url(&cfg.base_url, &room_id, &device_id);

        loop {
            if shutdown_rx.try_recv().is_ok() {
                break;
            }

            let request = match build_relay_request(&url, &room_id, &cfg.auth) {
                Ok(req) => req,
                Err(err) => {
                    warn!("Invalid relay request config: {err}");
                    break;
                }
            };

            let connect_res = tokio::select! {
                _ = shutdown_rx.recv() => break,
                res = connect_async(request) => res,
            };

            match connect_res {
                Ok((ws_stream, _resp)) => {
                    backoff = cfg.reconnect_initial;
                    connected_flag.store(true, Ordering::Release);
                    let (mut sink, mut stream) = ws_stream.split();

                    let mut should_exit = false;
                    loop {
                        tokio::select! {
                            _ = shutdown_rx.recv() => {
                                let _ = sink.close().await;
                                should_exit = true;
                                break;
                            }
                            maybe_out = outbound_rx.recv() => {
                                let Some(msg) = maybe_out else {
                                    should_exit = true;
                                    break;
                                };
                                let ok = sink
                                    .send(Message::Binary(Bytes::from(msg.payload)))
                                    .await
                                    .is_ok();
                                let _ = msg.ack.send(ok);
                                if !ok {
                                    break;
                                }
                            }
                            maybe_in = stream.next() => {
                                match maybe_in {
                                    Some(Ok(Message::Binary(data))) => {
                                        if inbound_tx.send(data.to_vec()).await.is_err() {
                                            should_exit = true;
                                            break;
                                        }
                                    }
                                    Some(Ok(Message::Ping(payload))) => {
                                        if sink.send(Message::Pong(payload)).await.is_err() {
                                            break;
                                        }
                                    }
                                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Text(_))) | Some(Ok(Message::Frame(_))) => {}
                                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    connected_flag.store(false, Ordering::Release);
                    if should_exit {
                        break;
                    }
                }
                Err(err) => {
                    connected_flag.store(false, Ordering::Release);
                    debug!("Relay connection failed, retrying in {:?}: {err}", backoff);
                }
            }

            tokio::select! {
                _ = shutdown_rx.recv() => break,
                _ = sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(cfg.reconnect_max);
        }

        connected_flag.store(false, Ordering::Release);
    });
}

fn build_relay_request(
    url: &str,
    room_id: &str,
    auth: &RelayAuth,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, TransportError> {
    let mut req = url
        .into_client_request()
        .map_err(|e| TransportError::InvalidConfig(e.to_string()))?;

    match auth {
        RelayAuth::None => {}
        RelayAuth::StaticToken(token) => {
            let val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| TransportError::InvalidConfig(e.to_string()))?;
            req.headers_mut().insert(AUTHORIZATION, val);
        }
        RelayAuth::HmacSha256 { secret } => {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let sig = compute_relay_hmac(secret, room_id, ts);
            let ts_name = HeaderName::from_static("x-relay-timestamp");
            let sig_name = HeaderName::from_static("x-relay-signature");
            let ts_val = HeaderValue::from_str(&ts.to_string())
                .map_err(|e| TransportError::InvalidConfig(e.to_string()))?;
            let sig_val = HeaderValue::from_str(&sig)
                .map_err(|e| TransportError::InvalidConfig(e.to_string()))?;
            req.headers_mut().insert(ts_name, ts_val);
            req.headers_mut().insert(sig_name, sig_val);
        }
    }

    Ok(req)
}

async fn handle_lan_inbound_connection(
    stream: TcpStream,
    expected_room: String,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    // `ErrorResponse` size is fixed by `tokio_tungstenite::accept_hdr_async`'s `Callback` trait.
    #[allow(clippy::result_large_err)]
    let callback = |req: &Request, response: Response| -> Result<Response, ErrorResponse> {
        let query = req.uri().query().unwrap_or("");
        let room = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("room="))
            .unwrap_or("");
        if room == expected_room {
            Ok(response)
        } else {
            let mut resp = ErrorResponse::new(Some("room mismatch".to_string()));
            *resp.status_mut() = StatusCode::FORBIDDEN;
            Err(resp)
        }
    };

    let Ok(ws) = accept_hdr_async(stream, callback).await else {
        return;
    };

    let (mut sink, mut rx) = ws.split();
    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => {
                let _ = sink.close().await;
                break;
            }
            msg = rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        if inbound_tx.send(data.to_vec()).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if sink.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
}

fn spawn_lan_discovery(
    room_id: String,
    device_id: String,
    tcp_port: u16,
    multicast_addr: SocketAddr,
    announce_interval: Duration,
    lan_peers: Arc<RwLock<HashMap<SocketAddr, Option<Instant>>>>,
    mut shutdown_rx: broadcast::Receiver<()>,
) {
    tokio::spawn(async move {
        let Ok(udp) = bind_multicast_udp(multicast_addr) else {
            debug!("LAN UDP multicast discovery unavailable on this host; continuing with static/relay routes");
            return;
        };

        let beacon = LanBeacon {
            service: LAN_SERVICE_NAME.to_string(),
            room_id: room_id.clone(),
            device_id: device_id.clone(),
            tcp_port,
        };
        let Ok(beacon_bytes) = serde_json::to_vec(&beacon) else {
            return;
        };

        let mut buf = [0u8; 1024];
        let mut ticker = tokio::time::interval(announce_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                _ = ticker.tick() => {
                    let _ = udp.send_to(&beacon_bytes, multicast_addr).await;
                }
                recv_res = udp.recv_from(&mut buf) => {
                    if let Ok((len, src)) = recv_res {
                        if let Ok(peer_beacon) = serde_json::from_slice::<LanBeacon>(&buf[..len]) {
                            if peer_beacon.service == LAN_SERVICE_NAME
                                && peer_beacon.room_id == room_id
                                && peer_beacon.device_id != device_id
                                && peer_beacon.tcp_port != 0
                            {
                                let peer_tcp = SocketAddr::new(src.ip(), peer_beacon.tcp_port);
                                let mut guard = lan_peers.write().expect("lan_peers lock");
                                guard.entry(peer_tcp)
                                    .and_modify(|ts| {
                                        if ts.is_some() {
                                            *ts = Some(Instant::now());
                                        }
                                    })
                                    .or_insert(Some(Instant::now()));
                            }
                        }
                    }
                }
            }
        }
    });
}

fn bind_multicast_udp(multicast_addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let IpAddr::V4(group_v4) = multicast_addr.ip() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "only IPv4 multicast discovery is supported",
        ));
    };

    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    let bind_addr = SocketAddr::from(([0, 0, 0, 0], multicast_addr.port()));
    socket.bind(&bind_addr.into())?;
    socket.set_multicast_loop_v4(true)?;
    socket.join_multicast_v4(&group_v4, &Ipv4Addr::UNSPECIFIED)?;
    socket.set_nonblocking(true)?;

    let std_udp: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_udp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_ws_url_builder_matches_relay_server_protocol() {
        assert_eq!(
            build_relay_ws_url("ws://127.0.0.1:8080", "room_abc", "dev_1"),
            "ws://127.0.0.1:8080/ws?room=room_abc&device=dev_1"
        );
        assert_eq!(
            build_relay_ws_url("wss://relay.example.com/ws/", "room_abc", "dev_1"),
            "wss://relay.example.com/ws?room=room_abc&device=dev_1"
        );
    }

    #[test]
    fn relay_request_attaches_bearer_and_hmac_headers() {
        let req_tok = build_relay_request(
            "ws://127.0.0.1:8080/ws?room=r1&device=d1",
            "r1",
            &RelayAuth::StaticToken("tok123".to_string()),
        )
        .unwrap();
        assert_eq!(
            req_tok.headers().get(AUTHORIZATION).unwrap(),
            "Bearer tok123"
        );

        let req_hmac = build_relay_request(
            "ws://127.0.0.1:8080/ws?room=r1&device=d1",
            "r1",
            &RelayAuth::HmacSha256 {
                secret: b"s3cr3t".to_vec(),
            },
        )
        .unwrap();
        assert!(req_hmac.headers().get("x-relay-timestamp").is_some());
        let sig = req_hmac
            .headers()
            .get("x-relay-signature")
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(sig.len(), 64);
    }
}
