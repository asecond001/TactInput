//! End-to-end encrypted clipboard sync orchestrator (`SyncEngine`).
//!
//! Wires together the complete security pipeline:
//! `SensitiveFilter -> AntiLoopFilter -> XChaCha20-Poly1305/AES-256-GCM Encrypt ->
//!  LAN-first / WebSocket Relay Send -> Receive -> Deduplicate -> Decrypt ->
//!  AntiLoopFilter::record_remote_write -> EncryptedStore -> Event Broadcast & IPC`.

use crate::storage::{EncryptedStore, StorageError};
use crate::transport::{
    DeliveryRoute, LanConfig, RelayClientConfig, RoutingPolicy, TransportConfig, TransportError,
    TransportHandle,
};
use crate::user_dict_store::EncryptedUserDictStore;
use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tact_core::antiloop::{content_hash_hex, AntiLoopFilter, DEFAULT_ANTILOOP_WINDOW_MS};
use tact_core::crypto::{
    CipherSuite, ClipboardPayload, RoomKeys, SyncWirePayload, UserDictDeltaPayload, WireEnvelope,
};
use tact_core::ipc::{ClipboardHistoryEntry, IpcRequest, IpcResponse, SyncStatus};
use tact_core::sensitive::{
    ClipboardMetadata, SensitiveFilter, SensitiveReason, SensitivityVerdict,
};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc};
use tracing::debug;

const MESSAGE_DEDUP_CAPACITY: usize = 512;

/// Errors returned by [`SyncEngine`].
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    #[error("crypto error: {0}")]
    Crypto(#[from] tact_core::crypto::CryptoError),
}

/// Configuration for initializing a [`SyncEngine`] node.
#[derive(Debug, Clone)]
pub struct SyncEngineConfig {
    pub device_id: String,
    pub room_keys: RoomKeys,
    pub cipher: CipherSuite,
    /// Path to the encrypted SQLite/SQLCipher history database; `None` uses in-memory storage.
    pub db_path: Option<PathBuf>,
    /// Path to the encrypted SQLite/SQLCipher personal user-dictionary database; `None` uses in-memory storage.
    pub user_dict_db_path: Option<PathBuf>,
    /// Maximum history rows retained locally (`None` keeps all).
    pub max_history_entries: Option<usize>,
    /// Anti-loopback suppression window in milliseconds (default: 2,000 ms).
    pub antiloop_window_ms: u64,
    pub routing: RoutingPolicy,
    pub mirror_to_relay_when_connected: bool,
    pub lan: LanConfig,
    pub relay: Option<RelayClientConfig>,
}

impl SyncEngineConfig {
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
        }
    }
}

/// Outcome of processing a local OS clipboard change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalClipboardOutcome {
    /// Clipboard item was encrypted, stored locally, and transmitted to peers.
    Synced {
        entry: ClipboardHistoryEntry,
        route: DeliveryRoute,
    },
    /// Clipboard item was encrypted and stored locally, but no remote route was currently reachable.
    StoredOffline { entry: ClipboardHistoryEntry },
    /// Suppressed because content matched a recent remote write within the 2s anti-loopback window.
    IgnoredLoopback,
    /// Dropped immediately because sensitive OS / password-manager metadata was detected.
    RejectedSensitive(SensitiveReason),
    /// Empty clipboard text ignored.
    IgnoredEmpty,
}

/// Asynchronous events broadcast to daemon listeners and IPC subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncEvent {
    /// A remote encrypted clipboard update was verified, decrypted, recorded in the
    /// anti-loopback filter, and saved to encrypted storage. The OS adapter may now
    /// safely write `entry.text` to the system clipboard without triggering a loop.
    RemoteClipboardReceived(ClipboardHistoryEntry),
    /// A local clipboard change was encrypted, saved, and broadcast to peers.
    LocalClipboardSynced(ClipboardHistoryEntry),
    /// Encrypted remote personal user-dictionary updates were verified and merged locally.
    RemoteUserDictMerged { count: usize, version: u64 },
}

struct MessageDedup {
    order: VecDeque<[u8; 16]>,
    seen: HashSet<[u8; 16]>,
}

impl MessageDedup {
    fn new() -> Self {
        Self {
            order: VecDeque::with_capacity(MESSAGE_DEDUP_CAPACITY),
            seen: HashSet::with_capacity(MESSAGE_DEDUP_CAPACITY),
        }
    }

    fn insert_if_new(&mut self, id: [u8; 16]) -> bool {
        if !self.seen.insert(id) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > MESSAGE_DEDUP_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.seen.remove(&evicted);
            }
        }
        true
    }
}

/// Full end-to-end encrypted clipboard synchronization engine.
pub struct SyncEngine {
    device_id: String,
    room_keys: RoomKeys,
    cipher: CipherSuite,
    max_history_entries: Option<usize>,
    sensitive_filter: SensitiveFilter,
    antiloop: Arc<Mutex<AntiLoopFilter>>,
    store: Arc<EncryptedStore>,
    user_dict_store: Arc<EncryptedUserDictStore>,
    transport: TransportHandle,
    event_tx: broadcast::Sender<SyncEvent>,
    outbound_packets: Arc<AtomicU64>,
    inbound_packets: Arc<AtomicU64>,
    last_sync_at_ms: Arc<AtomicU64>,
}

impl SyncEngine {
    /// Initialize encrypted storage, start LAN/Relay transport, and launch the inbound decrypt loop.
    pub async fn start(config: SyncEngineConfig) -> Result<Self, SyncError> {
        let store = match &config.db_path {
            Some(path) => EncryptedStore::open(path, &config.room_keys.storage_key)?,
            None => EncryptedStore::open_in_memory(&config.room_keys.storage_key)?,
        };
        let store = Arc::new(store);
        let user_dict_store = match &config.user_dict_db_path {
            Some(path) => EncryptedUserDictStore::open(path, &config.room_keys.storage_key)?,
            None => EncryptedUserDictStore::open_in_memory(&config.room_keys.storage_key)?,
        };
        let user_dict_store = Arc::new(user_dict_store);
        let antiloop = Arc::new(Mutex::new(AntiLoopFilter::new(config.antiloop_window_ms)));
        let (event_tx, _) = broadcast::channel::<SyncEvent>(256);

        let transport_cfg = TransportConfig {
            room_id: config.room_keys.room_id.clone(),
            device_id: config.device_id.clone(),
            routing: config.routing,
            mirror_to_relay_when_connected: config.mirror_to_relay_when_connected,
            lan: config.lan,
            relay: config.relay,
        };
        let (transport, inbound_rx) = TransportHandle::start(transport_cfg).await?;

        let outbound_packets = Arc::new(AtomicU64::new(0));
        let inbound_packets = Arc::new(AtomicU64::new(0));
        let last_sync_at_ms = Arc::new(AtomicU64::new(0));

        spawn_inbound_processor(
            inbound_rx,
            config.device_id.clone(),
            config.room_keys.clone(),
            config.max_history_entries,
            Arc::clone(&antiloop),
            Arc::clone(&store),
            Arc::clone(&user_dict_store),
            event_tx.clone(),
            Arc::clone(&inbound_packets),
            Arc::clone(&last_sync_at_ms),
        );

        Ok(Self {
            device_id: config.device_id,
            room_keys: config.room_keys,
            cipher: config.cipher,
            max_history_entries: config.max_history_entries,
            sensitive_filter: SensitiveFilter::new(),
            antiloop,
            store,
            user_dict_store,
            transport,
            event_tx,
            outbound_packets,
            inbound_packets,
            last_sync_at_ms,
        })
    }

    /// Subscribe to real-time remote and local clipboard sync events.
    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.event_tx.subscribe()
    }

    /// Access the encrypted local clipboard history store directly.
    pub fn store(&self) -> &Arc<EncryptedStore> {
        &self.store
    }

    /// Access the encrypted local personal user-dictionary store directly.
    pub fn user_dict_store(&self) -> &Arc<EncryptedUserDictStore> {
        &self.user_dict_store
    }

    /// Access the underlying LAN/Relay transport handle.
    pub fn transport(&self) -> &TransportHandle {
        &self.transport
    }

    /// Bound TCP address for direct LAN sync, if LAN listening is enabled.
    pub fn lan_listen_addr(&self) -> Option<SocketAddr> {
        self.transport.lan_listen_addr()
    }

    /// Register a static LAN peer TCP address.
    pub fn add_lan_peer(&self, addr: SocketAddr) {
        self.transport.add_lan_peer(addr);
    }

    /// Wait until the relay connection becomes active (helper for startup/tests).
    pub async fn wait_for_relay_connected(&self, timeout: Duration) -> bool {
        self.transport.wait_for_relay_connected(timeout).await
    }

    /// Manually record a remote clipboard write in the 2-second anti-loopback filter.
    /// (Inbound remote messages already call this automatically prior to emitting events.)
    pub fn record_remote_write(&self, text: &str) {
        let mut guard = self.antiloop.lock().expect("antiloop lock");
        guard.record_remote_write(text.as_bytes());
    }

    /// Total outbound encrypted packets transmitted since startup.
    pub fn outbound_packet_count(&self) -> u64 {
        self.outbound_packets.load(Ordering::Acquire)
    }

    /// Total inbound encrypted packets decrypted and accepted since startup.
    pub fn inbound_packet_count(&self) -> u64 {
        self.inbound_packets.load(Ordering::Acquire)
    }

    /// Process a local OS clipboard update through the full TactInput security pipeline:
    /// `SensitiveFilter -> AntiLoopFilter -> EncryptedStore -> AEAD Seal -> LAN/Relay Send`.
    pub async fn handle_local_clipboard(
        &self,
        text: &str,
        metadata: &ClipboardMetadata,
    ) -> Result<LocalClipboardOutcome, SyncError> {
        // 1. Sensitive content redline: drop immediately before any storage or network touch!
        if let SensitivityVerdict::Rejected(reason) = self.sensitive_filter.evaluate(metadata) {
            return Ok(LocalClipboardOutcome::RejectedSensitive(reason));
        }

        if text.is_empty() {
            return Ok(LocalClipboardOutcome::IgnoredEmpty);
        }

        // 2. 2-second SHA-256 anti-loopback filter: drop echoes of remote writes (0 outbound packets).
        {
            let mut guard = self.antiloop.lock().expect("antiloop lock");
            if guard.should_ignore(text.as_bytes()) {
                return Ok(LocalClipboardOutcome::IgnoredLoopback);
            }
        }

        // 3. Build payload and persist to encrypted local store.
        let now_ms = current_unix_ms();
        let payload = ClipboardPayload::new_text(text, self.device_id.clone(), now_ms);
        let entry = ClipboardHistoryEntry {
            id: payload.id.clone(),
            text: payload.text.clone(),
            content_hash: payload.sha256_hex.clone(),
            source_device_id: self.device_id.clone(),
            created_at_ms: now_ms,
            is_local: true,
        };
        self.store.insert(&entry)?;
        if let Some(max_entries) = self.max_history_entries {
            let _ = self.store.prune_to_max_entries(max_entries);
        }

        // 4. Encrypt into an opaque WireEnvelope and send via LAN-first / Relay fallback.
        let plain = payload.to_json_bytes()?;
        let envelope = WireEnvelope::seal_room(
            self.cipher,
            &self.room_keys.encryption_key,
            &self.room_keys.room_id,
            self.device_id.clone(),
            now_ms,
            &plain,
        )?;
        let wire_bytes = envelope.to_bytes()?;

        match self.transport.send_envelope(wire_bytes).await {
            Ok(route) => {
                self.outbound_packets.fetch_add(1, Ordering::AcqRel);
                self.last_sync_at_ms.store(now_ms, Ordering::Release);
                let _ = self
                    .event_tx
                    .send(SyncEvent::LocalClipboardSynced(entry.clone()));
                Ok(LocalClipboardOutcome::Synced { entry, route })
            }
            Err(TransportError::NoAvailableRoute) => {
                Ok(LocalClipboardOutcome::StoredOffline { entry })
            }
            Err(err) => Err(SyncError::Transport(err)),
        }
    }

    /// Return a current [`SyncStatus`] snapshot for tray UI and Named Pipe IPC clients.
    pub fn status(&self) -> SyncStatus {
        let last = self.last_sync_at_ms.load(Ordering::Acquire);
        let state = self.transport.connection_state();
        let connected_peers =
            self.transport.lan_peer_count() + usize::from(self.transport.is_relay_connected());
        SyncStatus {
            device_id: self.device_id.clone(),
            room_id: self.room_keys.room_id.clone(),
            state,
            connected_peers,
            history_count: self.store.count().unwrap_or(0),
            last_sync_at_ms: if last == 0 { None } else { Some(last) },
            outbound_packets: self.outbound_packet_count(),
            inbound_packets: self.inbound_packet_count(),
        }
    }

    /// Directly handle a local Named Pipe / IPC request from the offline IME shell (`windows-tsf`).
    pub async fn handle_ipc_request(&self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::Ping => IpcResponse::Pong {
                timestamp_ms: current_unix_ms(),
            },
            IpcRequest::GetStatus => IpcResponse::Status(self.status()),
            IpcRequest::GetHistory { limit, offset } => {
                let capped_limit = limit.clamp(1, 200);
                match (self.store.list(capped_limit, offset), self.store.count()) {
                    (Ok(entries), Ok(total)) => IpcResponse::History { entries, total },
                    (Err(e), _) | (_, Err(e)) => IpcResponse::Error {
                        code: 500,
                        message: e.to_string(),
                    },
                }
            }
            IpcRequest::GetEntry { id } => match self.store.get(&id) {
                Ok(entry) => IpcResponse::Entry { entry },
                Err(e) => IpcResponse::Error {
                    code: 500,
                    message: e.to_string(),
                },
            },
            IpcRequest::PushClipboard { text } => {
                match self
                    .handle_local_clipboard(&text, &ClipboardMetadata::default())
                    .await
                {
                    Ok(LocalClipboardOutcome::Synced { .. }) => IpcResponse::Ack {
                        ok: true,
                        message: Some("synced".to_string()),
                    },
                    Ok(LocalClipboardOutcome::StoredOffline { .. }) => IpcResponse::Ack {
                        ok: true,
                        message: Some("stored_offline".to_string()),
                    },
                    Ok(LocalClipboardOutcome::IgnoredLoopback) => IpcResponse::Ack {
                        ok: true,
                        message: Some("ignored_loopback".to_string()),
                    },
                    Ok(LocalClipboardOutcome::IgnoredEmpty) => IpcResponse::Ack {
                        ok: false,
                        message: Some("empty_text".to_string()),
                    },
                    Ok(LocalClipboardOutcome::RejectedSensitive(reason)) => IpcResponse::Ack {
                        ok: false,
                        message: Some(format!("rejected_sensitive:{reason:?}")),
                    },
                    Err(e) => IpcResponse::Error {
                        code: 500,
                        message: e.to_string(),
                    },
                }
            }
            IpcRequest::DeleteEntry { id } => match self.store.delete(&id) {
                Ok(deleted) => IpcResponse::Ack {
                    ok: deleted,
                    message: None,
                },
                Err(e) => IpcResponse::Error {
                    code: 500,
                    message: e.to_string(),
                },
            },
            IpcRequest::ClearHistory => match self.store.clear() {
                Ok(removed) => IpcResponse::Ack {
                    ok: true,
                    message: Some(format!("cleared:{removed}")),
                },
                Err(e) => IpcResponse::Error {
                    code: 500,
                    message: e.to_string(),
                },
            },
            IpcRequest::SubscribeUpdates => IpcResponse::Ack {
                ok: true,
                message: Some("subscribed".to_string()),
            },
            IpcRequest::RecordImeCommit {
                text,
                syllables,
                pinyin_code,
                committed_at_ms,
            } => {
                if text.trim().is_empty() || pinyin_code.trim().is_empty() {
                    return IpcResponse::Ack {
                        ok: false,
                        message: Some("empty_ime_commit".to_string()),
                    };
                }
                match self.user_dict_store.record_commit(
                    &text,
                    &syllables,
                    &pinyin_code,
                    committed_at_ms,
                ) {
                    Ok((entry, version)) => {
                        let now_ms = current_unix_ms();
                        let delta_payload = SyncWirePayload::UserDictDelta(UserDictDeltaPayload {
                            origin_device_id: self.device_id.clone(),
                            version,
                            entries: vec![entry],
                            timestamp_ms: now_ms,
                        });
                        if let Ok(plain) = delta_payload.to_json_bytes() {
                            if let Ok(env) = WireEnvelope::seal_room(
                                self.cipher,
                                &self.room_keys.encryption_key,
                                &self.room_keys.room_id,
                                self.device_id.clone(),
                                now_ms,
                                &plain,
                            ) {
                                if let Ok(wire_bytes) = env.to_bytes() {
                                    if self.transport.send_envelope(wire_bytes).await.is_ok() {
                                        self.outbound_packets.fetch_add(1, Ordering::AcqRel);
                                        self.last_sync_at_ms.store(now_ms, Ordering::Release);
                                    }
                                }
                            }
                        }
                        IpcResponse::Ack {
                            ok: true,
                            message: Some(format!("recorded_v{version}")),
                        }
                    }
                    Err(e) => IpcResponse::Error {
                        code: 500,
                        message: e.to_string(),
                    },
                }
            }
            IpcRequest::QueryUserDictDelta {
                since_version,
                limit,
            } => match self.user_dict_store.query_delta(since_version, limit) {
                Ok(delta) => IpcResponse::UserDictDelta(delta),
                Err(e) => IpcResponse::Error {
                    code: 500,
                    message: e.to_string(),
                },
            },
            IpcRequest::GetUserDictSnapshot => match self.user_dict_store.snapshot() {
                Ok((entries, version)) => IpcResponse::UserDictSnapshot { entries, version },
                Err(e) => IpcResponse::Error {
                    code: 500,
                    message: e.to_string(),
                },
            },
        }
    }

    /// Gracefully shut down background network tasks.
    pub fn shutdown(&self) {
        self.transport.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_inbound_processor(
    mut inbound_rx: mpsc::Receiver<Vec<u8>>,
    local_device_id: String,
    room_keys: RoomKeys,
    max_history_entries: Option<usize>,
    antiloop: Arc<Mutex<AntiLoopFilter>>,
    store: Arc<EncryptedStore>,
    user_dict_store: Arc<EncryptedUserDictStore>,
    event_tx: broadcast::Sender<SyncEvent>,
    inbound_packets: Arc<AtomicU64>,
    last_sync_at_ms: Arc<AtomicU64>,
) {
    tokio::spawn(async move {
        let mut dedup = MessageDedup::new();

        while let Some(raw) = inbound_rx.recv().await {
            let Ok(envelope) = WireEnvelope::from_bytes(&raw) else {
                debug!("Ignoring malformed wire envelope");
                continue;
            };

            // Never process echoes of our own device ID.
            if envelope.sender_id == local_device_id {
                continue;
            }

            // Deduplicate envelopes received over both LAN and Relay.
            if !dedup.insert_if_new(envelope.message_id) {
                continue;
            }

            let Ok(plaintext) = envelope.open_room(&room_keys.encryption_key, &room_keys.room_id)
            else {
                debug!("Dropping envelope that failed AEAD authentication");
                continue;
            };

            let Ok(sync_payload) = SyncWirePayload::from_json_bytes(&plaintext) else {
                debug!("Dropping envelope with invalid sync payload");
                continue;
            };

            match sync_payload {
                SyncWirePayload::Clipboard(payload) => {
                    // Record hash in 2-second anti-loopback filter BEFORE emitting the event
                    // so the OS clipboard write triggered by the listener cannot echo back!
                    {
                        let mut guard = antiloop.lock().expect("antiloop lock");
                        guard.record_remote_write(payload.text.as_bytes());
                    }

                    let entry = ClipboardHistoryEntry {
                        id: payload.id,
                        content_hash: content_hash_hex(payload.text.as_bytes()),
                        text: payload.text,
                        source_device_id: payload.source_device_id,
                        created_at_ms: payload.created_at_ms,
                        is_local: false,
                    };

                    if store.insert(&entry).is_ok() {
                        if let Some(max_entries) = max_history_entries {
                            let _ = store.prune_to_max_entries(max_entries);
                        }
                    }

                    inbound_packets.fetch_add(1, Ordering::AcqRel);
                    last_sync_at_ms.store(current_unix_ms(), Ordering::Release);
                    let _ = event_tx.send(SyncEvent::RemoteClipboardReceived(entry));
                }
                SyncWirePayload::UserDictDelta(delta) => {
                    if delta.origin_device_id == local_device_id {
                        continue;
                    }
                    if let Ok((count, version)) =
                        user_dict_store.merge_remote_entries(&delta.entries)
                    {
                        inbound_packets.fetch_add(1, Ordering::AcqRel);
                        last_sync_at_ms.store(current_unix_ms(), Ordering::Release);
                        let _ = event_tx.send(SyncEvent::RemoteUserDictMerged { count, version });
                    }
                }
            }
        }
    });
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
