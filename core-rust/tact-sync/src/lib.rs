//! `tact-sync`: Networked synchronization engine and encrypted local clipboard
//! storage for TactInput companion daemons (`windows-daemon`, macOS LaunchAgent,
//! Android Sync App, iOS Host App).
//!
//! # Zero-Network Isolation Boundary
//! Pure-offline IME shells (such as `apps/windows-tsf`) MUST NEVER depend on
//! `tact-sync`; they depend exclusively on `tact-core` and talk to the local
//! sync daemon over IPC (`tact_core::ipc`).

pub mod engine;
pub mod storage;
pub mod transport;
pub mod uniffi_api;
pub mod user_dict_store;

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

pub use engine::{LocalClipboardOutcome, SyncEngine, SyncEngineConfig, SyncError, SyncEvent};
pub use storage::{EncryptedStore, StorageCipherBackend, StorageError};
pub use transport::{
    build_relay_ws_url, DeliveryRoute, LanConfig, RelayAuth, RelayClientConfig, RoutingPolicy,
    TransportConfig, TransportError, TransportHandle,
};
