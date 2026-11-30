//! UniFFI facade exposing [`SyncEngine`] exclusively to companion sync host apps
//! (iOS Host App, macOS LaunchAgent, Android Companion App).
//!
//! Pure-offline IME extensions (Windows TSF, iOS Keyboard Extension, Android IME)
//! MUST NEVER link this crate.

use crate::engine::{LocalClipboardOutcome, SyncEngine, SyncEngineConfig, SyncEvent};
use crate::transport::{LanConfig, RelayAuth, RelayClientConfig, RoutingPolicy};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tact_core::crypto::{derive_room_keys, CipherSuite};
use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState, SyncStatus};
use tact_core::sensitive::ClipboardMetadata;
use thiserror::Error;
use tokio::runtime::{Builder as RuntimeBuilder, Runtime};
use tokio::sync::broadcast;

/// Error exposed across the `tact-sync` FFI boundary.
#[derive(Debug, Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum FfiSyncError {
    #[error("configuration error: {msg}")]
    Config { msg: String },
    #[error("storage error: {msg}")]
    Storage { msg: String },
    #[error("transport error: {msg}")]
    Transport { msg: String },
    #[error("crypto error: {msg}")]
    Crypto { msg: String },
    #[error("runtime error: {msg}")]
    Runtime { msg: String },
}

/// Network transport routing strategy matching PC `config.json` (`routing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiRoutingMode {
    LanFirst,
    LanOnly,
    RelayOnly,
}

impl From<FfiRoutingMode> for RoutingPolicy {
    fn from(value: FfiRoutingMode) -> Self {
        match value {
            FfiRoutingMode::LanFirst => Self::LanFirstWithRelayFallback,
            FfiRoutingMode::LanOnly => Self::LanOnly,
            FfiRoutingMode::RelayOnly => Self::RelayOnly,
        }
    }
}

/// Relay authentication mode matching PC `TactInput.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiRelayAuthMode {
    None,
    BearerToken,
    HmacSha256,
}

/// Current network transport state reported by the sync engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FfiSyncConnectionMode {
    Disconnected,
    LanDirect,
    RelayConnected,
    LanAndRelay,
}

/// Complete sync node configuration mirroring every field of PC `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiSyncConfig {
    pub device_id: String,
    pub secret: String,
    pub room: Option<String>,
    pub relay_url: Option<String>,
    pub relay_auth_mode: FfiRelayAuthMode,
    pub relay_auth_secret: Option<String>,
    pub routing: FfiRoutingMode,
    pub lan_discovery_enabled: bool,
    pub lan_port: u16,
    pub lan_peers: Vec<String>,
    pub db_path: Option<String>,
    pub max_history_entries: Option<u32>,
    pub mirror_to_relay_when_connected: bool,
}

/// Live sync node status snapshot matching PC `SyncStatus`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiSyncStatus {
    pub device_id: String,
    pub room_id: String,
    pub mode: FfiSyncConnectionMode,
    pub lan_peer_count: u32,
    pub connected_peers: u32,
    pub history_count: u32,
    pub last_sync_at_ms: Option<u64>,
    pub outbound_packets: u64,
    pub inbound_packets: u64,
    pub lan_listen_port: Option<u16>,
}

/// Decrypted clipboard history entry surfaced by the sync host node.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiSyncClipboardEntry {
    pub id: String,
    pub text: String,
    pub content_hash: String,
    pub source_device_id: String,
    pub created_at_ms: u64,
    pub is_local: bool,
}

impl From<ClipboardHistoryEntry> for FfiSyncClipboardEntry {
    fn from(e: ClipboardHistoryEntry) -> Self {
        Self {
            id: e.id,
            text: e.text,
            content_hash: e.content_hash,
            source_device_id: e.source_device_id,
            created_at_ms: e.created_at_ms,
            is_local: e.is_local,
        }
    }
}

/// Outcome of pushing local clipboard text into the E2EE sync pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FfiPushOutcome {
    /// One of `"synced"`, `"stored_offline"`, `"ignored_loopback"`, `"rejected_sensitive"`, `"ignored_empty"`.
    pub status: String,
    pub entry: Option<FfiSyncClipboardEntry>,
}

/// Callback invoked from the sync engine background thread on remote updates or state changes.
#[cfg_attr(feature = "uniffi", uniffi::export(callback_interface))]
pub trait FfiSyncEventCallback: Send + Sync {
    fn on_remote_clipboard(&self, entry: FfiSyncClipboardEntry);
    fn on_status_changed(&self, status: FfiSyncStatus);
}

fn to_ffi_status(st: &SyncStatus, lan_listen_port: Option<u16>) -> FfiSyncStatus {
    let (mode, lan_peer_count) = match st.state {
        SyncConnectionState::Disconnected => (FfiSyncConnectionMode::Disconnected, 0),
        SyncConnectionState::LanDirect { peer_count } => {
            (FfiSyncConnectionMode::LanDirect, peer_count as u32)
        }
        SyncConnectionState::RelayConnected => (FfiSyncConnectionMode::RelayConnected, 0),
        SyncConnectionState::LanAndRelay { peer_count } => {
            (FfiSyncConnectionMode::LanAndRelay, peer_count as u32)
        }
    };
    FfiSyncStatus {
        device_id: st.device_id.clone(),
        room_id: st.room_id.clone(),
        mode,
        lan_peer_count,
        connected_peers: st.connected_peers as u32,
        history_count: st.history_count as u32,
        last_sync_at_ms: st.last_sync_at_ms,
        outbound_packets: st.outbound_packets,
        inbound_packets: st.inbound_packets,
        lan_listen_port,
    }
}

fn build_engine_config(cfg: &FfiSyncConfig) -> Result<SyncEngineConfig, FfiSyncError> {
    let device_id = cfg.device_id.trim();
    if device_id.is_empty() {
        return Err(FfiSyncError::Config {
            msg: "device_id must not be empty".to_string(),
        });
    }
    let secret = cfg.secret.trim();
    if secret.is_empty() {
        return Err(FfiSyncError::Config {
            msg: "secret must not be empty".to_string(),
        });
    }
    let room_salt = cfg.room.as_deref().unwrap_or("").trim();
    let room_keys = derive_room_keys(secret.as_bytes(), room_salt.as_bytes())
        .map_err(|e| FfiSyncError::Crypto { msg: e.to_string() })?;

    let mut static_peers = Vec::with_capacity(cfg.lan_peers.len());
    for raw_peer in &cfg.lan_peers {
        let trimmed = raw_peer.trim();
        if trimmed.is_empty() {
            continue;
        }
        let addr: SocketAddr = trimmed.parse().map_err(|e| FfiSyncError::Config {
            msg: format!("invalid lan peer address '{trimmed}': {e}"),
        })?;
        static_peers.push(addr);
    }

    let routing: RoutingPolicy = cfg.routing.into();
    let lan = LanConfig {
        enabled: routing != RoutingPolicy::RelayOnly,
        listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), cfg.lan_port),
        discovery_enabled: cfg.lan_discovery_enabled,
        static_peers,
        ..LanConfig::default()
    };

    let relay = cfg
        .relay_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|url| {
            let mut relay_cfg = RelayClientConfig::new(url);
            let auth_secret = cfg
                .relay_auth_secret
                .as_deref()
                .map(str::trim)
                .unwrap_or("");
            match cfg.relay_auth_mode {
                FfiRelayAuthMode::None => {}
                FfiRelayAuthMode::BearerToken => {
                    if !auth_secret.is_empty() {
                        relay_cfg =
                            relay_cfg.with_auth(RelayAuth::StaticToken(auth_secret.to_string()));
                    }
                }
                FfiRelayAuthMode::HmacSha256 => {
                    if !auth_secret.is_empty() {
                        relay_cfg = relay_cfg.with_auth(RelayAuth::HmacSha256 {
                            secret: auth_secret.as_bytes().to_vec(),
                        });
                    }
                }
            }
            relay_cfg
        });

    let db_path = cfg
        .db_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ":memory:")
        .map(PathBuf::from);

    if let Some(ref p) = db_path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| FfiSyncError::Storage {
                    msg: format!("failed to create db directory: {e}"),
                })?;
            }
        }
    }

    let mut engine_cfg = SyncEngineConfig::new(device_id, room_keys);
    engine_cfg.cipher = CipherSuite::XChaCha20Poly1305;
    engine_cfg.db_path = db_path;
    engine_cfg.max_history_entries = cfg.max_history_entries.map(|n| n as usize);
    engine_cfg.routing = routing;
    engine_cfg.mirror_to_relay_when_connected = cfg.mirror_to_relay_when_connected;
    engine_cfg.lan = lan;
    engine_cfg.relay = relay;
    Ok(engine_cfg)
}

/// Companion host E2EE sync runtime exposed via UniFFI.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct FfiSyncNode {
    runtime: Runtime,
    engine: Arc<SyncEngine>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_tx: broadcast::Sender<()>,
    listener_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl FfiSyncNode {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn start(
        config: FfiSyncConfig,
        callback: Box<dyn FfiSyncEventCallback>,
    ) -> Result<Self, FfiSyncError> {
        let engine_cfg = build_engine_config(&config)?;
        let runtime = RuntimeBuilder::new_multi_thread()
            .worker_threads(2)
            .thread_name("tact-sync-ffi")
            .enable_all()
            .build()
            .map_err(|e| FfiSyncError::Runtime {
                msg: format!("failed to build tokio runtime: {e}"),
            })?;

        let engine = runtime
            .block_on(SyncEngine::start(engine_cfg))
            .map_err(|e| FfiSyncError::Transport { msg: e.to_string() })?;
        let engine = Arc::new(engine);

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, mut shutdown_rx) = broadcast::channel::<()>(4);

        let callback: Arc<dyn FfiSyncEventCallback> = Arc::from(callback);
        let engine_bg = Arc::clone(&engine);
        let flag_bg = Arc::clone(&shutdown_flag);
        let rt_handle = runtime.handle().clone();

        let join_handle = std::thread::Builder::new()
            .name("tact-sync-ffi-events".to_string())
            .spawn(move || {
                let mut rx = engine_bg.subscribe();
                let mut prev_status = to_ffi_status(
                    &engine_bg.status(),
                    engine_bg.lan_listen_addr().map(|a| a.port()),
                );
                callback.on_status_changed(prev_status.clone());

                rt_handle.block_on(async move {
                    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(750));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        if flag_bg.load(Ordering::Acquire) {
                            break;
                        }
                        tokio::select! {
                            _ = shutdown_rx.recv() => break,
                            ev = rx.recv() => {
                                match ev {
                                    Ok(SyncEvent::RemoteClipboardReceived(entry)) => {
                                        callback.on_remote_clipboard(entry.into());
                                        let st = to_ffi_status(
                                            &engine_bg.status(),
                                            engine_bg.lan_listen_addr().map(|a| a.port()),
                                        );
                                        prev_status = st.clone();
                                        callback.on_status_changed(st);
                                    }
                                    Ok(SyncEvent::LocalClipboardSynced(_))
                                    | Ok(SyncEvent::RemoteUserDictMerged { .. }) => {
                                        let st = to_ffi_status(
                                            &engine_bg.status(),
                                            engine_bg.lan_listen_addr().map(|a| a.port()),
                                        );
                                        prev_status = st.clone();
                                        callback.on_status_changed(st);
                                    }
                                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                    Err(broadcast::error::RecvError::Closed) => break,
                                }
                            }
                            _ = ticker.tick() => {
                                let st = to_ffi_status(
                                    &engine_bg.status(),
                                    engine_bg.lan_listen_addr().map(|a| a.port()),
                                );
                                if st != prev_status {
                                    prev_status = st.clone();
                                    callback.on_status_changed(st);
                                }
                            }
                        }
                    }
                });
            })
            .map_err(|e| FfiSyncError::Runtime {
                msg: format!("failed to spawn event thread: {e}"),
            })?;

        Ok(Self {
            runtime,
            engine,
            shutdown_flag,
            shutdown_tx,
            listener_handle: Mutex::new(Some(join_handle)),
        })
    }

    pub fn status(&self) -> FfiSyncStatus {
        to_ffi_status(
            &self.engine.status(),
            self.engine.lan_listen_addr().map(|a| a.port()),
        )
    }

    pub fn push_clipboard_text(
        &self,
        text: String,
        pasteboard_types: Vec<String>,
        markers: Vec<String>,
    ) -> Result<FfiPushOutcome, FfiSyncError> {
        let mut meta = ClipboardMetadata::new();
        for ty in pasteboard_types {
            meta = meta.with_macos_type(ty);
        }
        for marker in markers {
            meta = meta.with_marker(marker);
        }

        let outcome = self
            .runtime
            .block_on(self.engine.handle_local_clipboard(&text, &meta))
            .map_err(|e| FfiSyncError::Transport { msg: e.to_string() })?;

        Ok(match outcome {
            LocalClipboardOutcome::Synced { entry, .. } => FfiPushOutcome {
                status: "synced".to_string(),
                entry: Some(entry.into()),
            },
            LocalClipboardOutcome::StoredOffline { entry } => FfiPushOutcome {
                status: "stored_offline".to_string(),
                entry: Some(entry.into()),
            },
            LocalClipboardOutcome::IgnoredLoopback => FfiPushOutcome {
                status: "ignored_loopback".to_string(),
                entry: None,
            },
            LocalClipboardOutcome::RejectedSensitive(_) => FfiPushOutcome {
                status: "rejected_sensitive".to_string(),
                entry: None,
            },
            LocalClipboardOutcome::IgnoredEmpty => FfiPushOutcome {
                status: "ignored_empty".to_string(),
                entry: None,
            },
        })
    }

    pub fn get_history(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<FfiSyncClipboardEntry>, FfiSyncError> {
        let entries = self
            .engine
            .store()
            .list((limit as usize).clamp(1, 500), offset as usize)
            .map_err(|e| FfiSyncError::Storage { msg: e.to_string() })?;
        Ok(entries.into_iter().map(Into::into).collect())
    }

    pub fn get_entry(&self, id: String) -> Result<Option<FfiSyncClipboardEntry>, FfiSyncError> {
        let entry = self
            .engine
            .store()
            .get(&id)
            .map_err(|e| FfiSyncError::Storage { msg: e.to_string() })?;
        Ok(entry.map(Into::into))
    }

    pub fn delete_entry(&self, id: String) -> Result<bool, FfiSyncError> {
        self.engine
            .store()
            .delete(&id)
            .map_err(|e| FfiSyncError::Storage { msg: e.to_string() })
    }

    pub fn clear_history(&self) -> Result<u32, FfiSyncError> {
        let removed = self
            .engine
            .store()
            .clear()
            .map_err(|e| FfiSyncError::Storage { msg: e.to_string() })?;
        Ok(removed as u32)
    }

    pub fn add_lan_peer(&self, addr: String) -> Result<(), FfiSyncError> {
        let parsed: SocketAddr = addr.trim().parse().map_err(|e| FfiSyncError::Config {
            msg: format!("invalid socket addr '{addr}': {e}"),
        })?;
        self.engine.add_lan_peer(parsed);
        Ok(())
    }

    pub fn record_remote_write(&self, text: String) {
        self.engine.record_remote_write(&text);
    }

    pub fn shutdown(&self) {
        if !self.shutdown_flag.swap(true, Ordering::AcqRel) {
            let _ = self.shutdown_tx.send(());
            self.engine.shutdown();
        }
        if let Ok(mut guard) = self.listener_handle.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for FfiSyncNode {
    fn drop(&mut self) {
        self.shutdown();
    }
}
