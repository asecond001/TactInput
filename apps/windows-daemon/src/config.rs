//! CLI arguments and optional JSON configuration loader for `tactinput-daemon`.

use crate::{DaemonConfig, DaemonError};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use tact_core::crypto::{derive_room_keys, DeviceKeypair};
use tact_core::ipc::DEFAULT_WINDOWS_PIPE_NAME;
use tact_sync::{LanConfig, RelayAuth, RelayClientConfig, RoutingPolicy};

const DEFAULT_DEV_SECRET: &str = "tactinput-local-dev-secret";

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
    /// Optional JSON configuration file path (CLI flags override file fields).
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

    /// Encrypted clipboard history SQLite path (use ":memory:" for ephemeral RAM store).
    #[arg(long)]
    pub db: Option<String>,

    /// Run in headless background/test mode without creating a system tray icon.
    #[arg(long, default_value_t = false)]
    pub headless: bool,
}

/// Optional JSON configuration file schema (`--config`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileConfig {
    pub device_id: Option<String>,
    pub pipe: Option<String>,
    pub relay: Option<String>,
    pub relay_token: Option<String>,
    pub relay_hmac_secret: Option<String>,
    pub room: Option<String>,
    pub secret: Option<String>,
    pub lan_port: Option<u16>,
    #[serde(default)]
    pub lan_peers: Vec<SocketAddr>,
    pub no_lan_discovery: Option<bool>,
    pub routing: Option<RoutingArg>,
    pub db: Option<String>,
    pub headless: Option<bool>,
    pub max_history_entries: Option<usize>,
    pub mirror_to_relay_when_connected: Option<bool>,
}

/// Resolved startup parameters combining JSON config file and CLI flags.
#[derive(Debug, Clone)]
pub struct ResolvedDaemonSettings {
    pub daemon: DaemonConfig,
    pub headless: bool,
    pub used_default_dev_secret: bool,
}

impl CliArgs {
    /// Load any optional `--config` JSON file and merge CLI overrides into a [`DaemonConfig`].
    pub fn resolve(&self) -> Result<ResolvedDaemonSettings, DaemonError> {
        let file_cfg = match &self.config {
            Some(path) => {
                let raw = std::fs::read_to_string(path).map_err(|e| {
                    DaemonError::Config(format!("failed to read config {}: {e}", path.display()))
                })?;
                serde_json::from_str::<FileConfig>(&raw).map_err(|e| {
                    DaemonError::Config(format!("invalid JSON config {}: {e}", path.display()))
                })?
            }
            None => FileConfig::default(),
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

        let db_path = resolve_db_path(self.db.as_deref().or(file_cfg.db.as_deref()))?;
        let headless = self.headless || file_cfg.headless.unwrap_or(false);

        let mut daemon = DaemonConfig::new(device_id, room_keys);
        daemon.pipe_name = pipe_name;
        daemon.routing = routing;
        daemon.lan = lan;
        daemon.relay = relay;
        daemon.db_path = db_path;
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

fn resolve_db_path(raw: Option<&str>) -> Result<Option<PathBuf>, DaemonError> {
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
            let base = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let dir = base.join("TactInput");
            std::fs::create_dir_all(&dir).map_err(|e| {
                DaemonError::Config(format!(
                    "failed to create TactInput data dir {}: {e}",
                    dir.display()
                ))
            })?;
            Ok(Some(dir.join("clipboard_history.db")))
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
        assert_eq!(resolved.daemon.device_id, "file-device");
        assert_eq!(resolved.daemon.pipe_name, r"\\.\pipe\FromCli");
        assert_eq!(resolved.daemon.lan.listen_addr.port(), 41999);
        assert!(resolved.daemon.db_path.is_none());
        assert_eq!(
            resolved.daemon.relay.as_ref().unwrap().base_url,
            "ws://127.0.0.1:9000"
        );
    }
}
