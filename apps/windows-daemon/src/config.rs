//! CLI arguments and shared JSON configuration loader for `tactinput-daemon`.
//!
//! # Shared Data Directory Contract
//! `tactinput-daemon`, `TactInput.exe` (`apps/windows-app`), and `TactInputSetup.exe`
//! (`apps/windows-installer`) share the per-user data directory:
//! - Config JSON: `%LOCALAPPDATA%\TactInput\data\config.json`
//! - Encrypted clipboard history DB: `%LOCALAPPDATA%\TactInput\data\clipboard.db`
//!
//! When `--config` is omitted, `tactinput-daemon` automatically loads
//! `%LOCALAPPDATA%\TactInput\data\config.json` if present, while CLI flags always
//! override fields from the JSON file.

use crate::{DaemonConfig, DaemonError, DEFAULT_SHUTDOWN_EVENT_NAME};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use tact_core::crypto::{derive_room_keys, DeviceKeypair};
use tact_core::ipc::DEFAULT_WINDOWS_PIPE_NAME;
use tact_sync::{LanConfig, RelayAuth, RelayClientConfig, RoutingPolicy};

const DEFAULT_DEV_SECRET: &str = "tactinput-local-dev-secret";

/// Default shared per-user TactInput data directory: `%LOCALAPPDATA%\TactInput\data`.
pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("TactInput").join("data")
}

/// Default shared daemon configuration path: `%LOCALAPPDATA%\TactInput\data\config.json`.
pub fn default_config_path() -> PathBuf {
    default_data_dir().join("config.json")
}

/// Default encrypted clipboard history SQLite path: `%LOCALAPPDATA%\TactInput\data\clipboard.db`.
pub fn default_db_path() -> PathBuf {
    default_data_dir().join("clipboard.db")
}

/// Default encrypted personal user-dictionary SQLite path: `%LOCALAPPDATA%\TactInput\data\user_dict.db`.
pub fn default_user_dict_db_path() -> PathBuf {
    default_data_dir().join("user_dict.db")
}

/// Routing mode selectable via CLI or config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutingArg {
    LanFirst,
    LanOnly,
    RelayOnly,
}

impl From<RoutingArg> for RoutingPolicy {
    fn from(value: RoutingArg) -> Self {
        match value {
            RoutingArg::LanFirst => RoutingPolicy::LanFirstWithRelayFallback,
            RoutingArg::LanOnly => RoutingPolicy::LanOnly,
            RoutingArg::RelayOnly => RoutingPolicy::RelayOnly,
        }
    }
}

/// Command-line interface for `tactinput-daemon`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "tactinput-daemon",
    version,
    about = "TactInput Windows E2EE clipboard sync daemon"
)]
pub struct CliArgs {
    /// Optional JSON configuration file path (defaults to %LOCALAPPDATA%\TactInput\data\config.json
    /// if present; CLI flags always override file fields).
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Local device identifier (defaults to COMPUTERNAME or generated fingerprint).
    #[arg(long)]
    pub device_id: Option<String>,

    /// Windows Named Pipe path (default: \\.\pipe\TactInputDaemon).
    #[arg(long)]
    pub pipe: Option<String>,

    /// Optional WebSocket relay URL (e.g., ws://127.0.0.1:8080 or wss://relay.example.com).
    #[arg(long)]
    pub relay: Option<String>,

    /// Optional static Bearer token for relay authentication.
    #[arg(long, env = "TACTINPUT_RELAY_TOKEN")]
    pub relay_token: Option<String>,

    /// Optional HMAC-SHA256 secret for room-bound relay authentication.
    #[arg(long, env = "TACTINPUT_RELAY_HMAC_SECRET")]
    pub relay_hmac_secret: Option<String>,

    /// Optional room salt / namespace label mixed into HKDF room derivation.
    #[arg(long)]
    pub room: Option<String>,

    /// Shared E2EE pairing passphrase (may also be set via TACTINPUT_SECRET).
    #[arg(long, env = "TACTINPUT_SECRET")]
    pub secret: Option<String>,

    /// Local TCP port for direct LAN WebSocket sync (0 = ephemeral OS-assigned port).
    #[arg(long)]
    pub lan_port: Option<u16>,

    /// Optional static LAN peer socket address(es) (repeatable, e.g., 192.168.1.42:41778).
    #[arg(long = "lan-peer")]
    pub lan_peers: Vec<SocketAddr>,

    /// Disable UDP multicast LAN discovery beacons.
    #[arg(long, default_value_t = false)]
    pub no_lan_discovery: bool,

    /// Network transport routing policy (lan-first, lan-only, relay-only).
    #[arg(long, value_enum)]
    pub routing: Option<RoutingArg>,

    /// Encrypted clipboard history SQLite path (default: %LOCALAPPDATA%\TactInput\data\clipboard.db;
    /// use ":memory:" for ephemeral RAM store).
    #[arg(long)]
    pub db: Option<String>,

    /// Win32 named manual-reset Event listened to for graceful shutdown
    /// (default: Local\TactInputDaemonShutdown; pass "none" to disable).
    #[arg(long)]
    pub shutdown_event: Option<String>,

    /// Run in headless background/test mode without creating a system tray icon.
    #[arg(long, default_value_t = false)]
    pub headless: bool,
}

/// Shared JSON configuration file schema (`%LOCALAPPDATA%\TactInput\data\config.json`).
///
/// Read by `tactinput-daemon` and read/written by `TactInput.exe` (`apps/windows-app`).
/// All fields are optional so partial configs merge cleanly with defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileConfig {
    /// Local device display/network identifier.
    pub device_id: Option<String>,
    /// Windows Named Pipe path (default: `\\.\pipe\TactInputDaemon`).
    pub pipe: Option<String>,
    /// Self-hosted zero-knowledge WebSocket relay URL (e.g., `wss://relay.example.com`).
    pub relay: Option<String>,
    /// Optional static Bearer token for relay authentication.
    pub relay_token: Option<String>,
    /// Optional HMAC-SHA256 secret for room-bound relay authentication.
    pub relay_hmac_secret: Option<String>,
    /// Optional room salt / namespace label mixed into HKDF derivation.
    pub room: Option<String>,
    /// Shared E2EE pairing passphrase (HKDF input for room/storage keys).
    pub secret: Option<String>,
    /// Local TCP listen port for direct LAN WebSocket sync (`0` = ephemeral).
    pub lan_port: Option<u16>,
    /// Static LAN peer TCP addresses (`ip:port`).
    #[serde(default)]
    pub lan_peers: Vec<SocketAddr>,
    /// Disable UDP multicast LAN discovery beacons when `true`.
    pub no_lan_discovery: Option<bool>,
    /// Network routing policy (`"lan-first"`, `"lan-only"`, `"relay-only"`).
    pub routing: Option<RoutingArg>,
    /// Encrypted SQLite database path (or `":memory:"`).
    pub db: Option<String>,
    /// Run without creating a system tray icon when `true`.
    pub headless: Option<bool>,
    /// Maximum encrypted clipboard history entries retained locally.
    pub max_history_entries: Option<usize>,
    /// Also mirror envelopes to a connected relay while delivering to LAN peers.
    pub mirror_to_relay_when_connected: Option<bool>,
    /// Win32 named shutdown Event name override (default: `Local\TactInputDaemonShutdown`).
    pub shutdown_event: Option<String>,
}

impl FileConfig {
    /// Load and parse a [`FileConfig`] from disk.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, DaemonError> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path).map_err(|e| {
            DaemonError::Config(format!("failed to read config {}: {e}", path.display()))
        })?;
        serde_json::from_str::<Self>(&raw).map_err(|e| {
            DaemonError::Config(format!("invalid JSON config {}: {e}", path.display()))
        })
    }

    /// Serialize and persist a [`FileConfig`] to disk, creating parent directories if needed.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), DaemonError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    DaemonError::Config(format!(
                        "failed to create config directory {}: {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| DaemonError::Config(format!("failed to serialize config JSON: {e}")))?;
        std::fs::write(path, json).map_err(|e| {
            DaemonError::Config(format!("failed to write config {}: {e}", path.display()))
        })
    }
}

/// Resolved startup parameters combining JSON config file and CLI flags.
#[derive(Debug, Clone)]
pub struct ResolvedDaemonSettings {
    pub daemon: DaemonConfig,
    pub headless: bool,
    pub used_default_dev_secret: bool,
    pub loaded_config_path: Option<PathBuf>,
}

impl CliArgs {
    /// Load explicit `--config` or default `%LOCALAPPDATA%\TactInput\data\config.json` (if present)
    /// and merge CLI overrides into a [`DaemonConfig`].
    pub fn resolve(&self) -> Result<ResolvedDaemonSettings, DaemonError> {
        self.resolve_with_data_dir(&default_data_dir())
    }

    /// Resolve configuration using a custom default data directory (enables isolated testing
    /// without touching the user's real `%LOCALAPPDATA%\TactInput\data\`).
    pub fn resolve_with_data_dir(
        &self,
        data_dir: &Path,
    ) -> Result<ResolvedDaemonSettings, DaemonError> {
        let (file_cfg, loaded_config_path) = match &self.config {
            Some(path) => (FileConfig::load(path)?, Some(path.clone())),
            None => {
                let default_cfg = data_dir.join("config.json");
                if default_cfg.is_file() {
                    (FileConfig::load(&default_cfg)?, Some(default_cfg))
                } else {
                    (FileConfig::default(), None)
                }
            }
        };

        let (secret, used_default_dev_secret) =
            match self.secret.as_ref().or(file_cfg.secret.as_ref()) {
                Some(s) if !s.is_empty() => (s.clone(), false),
                _ => (DEFAULT_DEV_SECRET.to_string(), true),
            };
        let room_salt = self
            .room
            .as_deref()
            .or(file_cfg.room.as_deref())
            .unwrap_or("");

        let room_keys = derive_room_keys(secret.as_bytes(), room_salt.as_bytes())
            .map_err(|e| DaemonError::Config(format!("room key derivation failed: {e}")))?;

        let device_id = self
            .device_id
            .clone()
            .or(file_cfg.device_id)
            .unwrap_or_else(default_device_id);

        let pipe_name = self
            .pipe
            .clone()
            .or(file_cfg.pipe)
            .unwrap_or_else(|| DEFAULT_WINDOWS_PIPE_NAME.to_string());

        let routing_arg = self
            .routing
            .or(file_cfg.routing)
            .unwrap_or(RoutingArg::LanFirst);
        let routing: RoutingPolicy = routing_arg.into();

        let lan_port = self.lan_port.or(file_cfg.lan_port).unwrap_or(0);
        let mut static_peers = file_cfg.lan_peers;
        static_peers.extend(self.lan_peers.iter().copied());

        let discovery_enabled =
            !(self.no_lan_discovery || file_cfg.no_lan_discovery.unwrap_or(false));
        let lan = LanConfig {
            enabled: routing != RoutingPolicy::RelayOnly,
            listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), lan_port),
            discovery_enabled,
            static_peers,
            ..LanConfig::default()
        };

        let relay_url = self.relay.clone().or(file_cfg.relay);
        let relay = relay_url.map(|url| {
            let mut cfg = RelayClientConfig::new(url);
            if let Some(hmac) = self
                .relay_hmac_secret
                .as_ref()
                .or(file_cfg.relay_hmac_secret.as_ref())
            {
                cfg = cfg.with_auth(RelayAuth::HmacSha256 {
                    secret: hmac.as_bytes().to_vec(),
                });
            } else if let Some(tok) = self.relay_token.as_ref().or(file_cfg.relay_token.as_ref()) {
                cfg = cfg.with_auth(RelayAuth::StaticToken(tok.clone()));
            }
            cfg
        });

        let db_path = resolve_db_path(self.db.as_deref().or(file_cfg.db.as_deref()), data_dir)?;
        let headless = self.headless || file_cfg.headless.unwrap_or(false);

        let raw_shutdown_event = self
            .shutdown_event
            .as_deref()
            .or(file_cfg.shutdown_event.as_deref())
            .unwrap_or(DEFAULT_SHUTDOWN_EVENT_NAME);
        let trimmed_event = raw_shutdown_event.trim();
        let shutdown_event_name =
            if trimmed_event.is_empty() || trimmed_event.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(trimmed_event.to_string())
            };

        let user_dict_db_path = db_path
            .as_ref()
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("user_dict.db"))
            .or_else(|| db_path.as_ref().map(|_| data_dir.join("user_dict.db")));

        let mut daemon = DaemonConfig::new(device_id, room_keys);
        daemon.pipe_name = pipe_name;
        daemon.routing = routing;
        daemon.lan = lan;
        daemon.relay = relay;
        daemon.db_path = db_path;
        daemon.user_dict_db_path = user_dict_db_path;
        daemon.shutdown_event_name = shutdown_event_name;
        if let Some(max_entries) = file_cfg.max_history_entries {
            daemon.max_history_entries = Some(max_entries);
        }
        if let Some(mirror) = file_cfg.mirror_to_relay_when_connected {
            daemon.mirror_to_relay_when_connected = mirror;
        }

        Ok(ResolvedDaemonSettings {
            daemon,
            headless,
            used_default_dev_secret,
            loaded_config_path,
        })
    }
}

fn default_device_id() -> String {
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        let trimmed = host.trim();
        if !trimmed.is_empty() {
            return format!("win-{}", trimmed.to_ascii_lowercase());
        }
    }
    let kp = DeviceKeypair::generate();
    format!("win-{}", kp.device_fingerprint())
}

fn resolve_db_path(raw: Option<&str>, data_dir: &Path) -> Result<Option<PathBuf>, DaemonError> {
    match raw {
        Some(":memory:") => Ok(None),
        Some(path_str) => {
            let path = PathBuf::from(path_str);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        DaemonError::Config(format!(
                            "failed to create DB directory {}: {e}",
                            parent.display()
                        ))
                    })?;
                }
            }
            Ok(Some(path))
        }
        None => {
            std::fs::create_dir_all(data_dir).map_err(|e| {
                DaemonError::Config(format!(
                    "failed to create TactInput data dir {}: {e}",
                    data_dir.display()
                ))
            })?;
            Ok(Some(data_dir.join("clipboard.db")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_override_json_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("daemon.json");
        let json = serde_json::json!({
            "device_id": "file-device",
            "pipe": r"\\.\pipe\FromFile",
            "relay": "ws://127.0.0.1:9000",
            "room": "file-room",
            "secret": "file-secret",
            "lan_port": 41778,
            "db": ":memory:",
            "headless": false
        });
        std::fs::write(&cfg_path, serde_json::to_vec_pretty(&json).unwrap()).unwrap();

        let args = CliArgs::try_parse_from([
            "tactinput-daemon",
            "--config",
            cfg_path.to_str().unwrap(),
            "--pipe",
            r"\\.\pipe\FromCli",
            "--lan-port",
            "41999",
            "--headless",
        ])
        .unwrap();

        let resolved = args.resolve().unwrap();
        assert!(resolved.headless);
        assert!(!resolved.used_default_dev_secret);
        assert_eq!(
            resolved.loaded_config_path.as_deref(),
            Some(cfg_path.as_path())
        );
        assert_eq!(resolved.daemon.device_id, "file-device");
        assert_eq!(resolved.daemon.pipe_name, r"\\.\pipe\FromCli");
        assert_eq!(resolved.daemon.lan.listen_addr.port(), 41999);
        assert!(resolved.daemon.db_path.is_none());
        assert_eq!(
            resolved.daemon.shutdown_event_name.as_deref(),
            Some(DEFAULT_SHUTDOWN_EVENT_NAME)
        );
        assert_eq!(
            resolved.daemon.relay.as_ref().unwrap().base_url,
            "ws://127.0.0.1:9000"
        );
    }

    #[test]
    fn auto_loads_default_data_dir_config_json_and_clipboard_db() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("TactInput").join("data");
        let cfg_path = data_dir.join("config.json");

        let saved = FileConfig {
            device_id: Some("desktop-main".to_string()),
            relay: Some("wss://relay.tactinput.test".to_string()),
            room: Some("personal-room".to_string()),
            secret: Some("shared-passphrase-123".to_string()),
            lan_port: Some(42001),
            routing: Some(RoutingArg::LanFirst),
            ..FileConfig::default()
        };
        saved.save(&cfg_path).unwrap();

        // No --config and no --db -> must auto-load <data_dir>/config.json and default DB to <data_dir>/clipboard.db.
        let args = CliArgs::try_parse_from(["tactinput-daemon"]).unwrap();
        let resolved = args.resolve_with_data_dir(&data_dir).unwrap();

        assert_eq!(
            resolved.loaded_config_path.as_deref(),
            Some(cfg_path.as_path())
        );
        assert!(!resolved.used_default_dev_secret);
        assert_eq!(resolved.daemon.device_id, "desktop-main");
        assert_eq!(resolved.daemon.lan.listen_addr.port(), 42001);
        assert_eq!(
            resolved.daemon.db_path.as_deref(),
            Some(data_dir.join("clipboard.db").as_path())
        );
        assert_eq!(
            resolved.daemon.shutdown_event_name.as_deref(),
            Some(DEFAULT_SHUTDOWN_EVENT_NAME)
        );
        assert_eq!(
            resolved.daemon.relay.as_ref().unwrap().base_url,
            "wss://relay.tactinput.test"
        );
    }

    #[test]
    fn default_paths_match_shared_localappdata_contract() {
        let data_dir = default_data_dir();
        assert!(data_dir.ends_with(Path::new("TactInput").join("data")));
        assert_eq!(default_config_path(), data_dir.join("config.json"));
        assert_eq!(default_db_path(), data_dir.join("clipboard.db"));
    }
}
