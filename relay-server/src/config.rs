use std::fmt;
use std::time::Duration;

/// Default maximum WebSocket message payload size (1 MiB).
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 1_048_576;
/// Default per-connection sustained message rate limit (messages per second).
pub const DEFAULT_RATE_LIMIT_PER_SEC: u32 = 100;
/// Default per-connection message burst capacity.
pub const DEFAULT_RATE_LIMIT_BURST: u32 = 200;
/// Default server-initiated WebSocket ping keepalive interval.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(30);
/// Default timeout waiting for a Pong response after a server Ping.
pub const DEFAULT_PONG_TIMEOUT: Duration = Duration::from_secs(60);
/// Default timeout for writing a single WebSocket frame to a peer.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default maximum concurrent connections in a single room.
pub const DEFAULT_MAX_CONNECTIONS_PER_ROOM: usize = 64;
/// Default maximum total concurrent connections across all rooms.
pub const DEFAULT_MAX_TOTAL_CONNECTIONS: usize = 10_000;
/// Default per-connection bounded outbound frame queue capacity.
pub const DEFAULT_OUTBOUND_QUEUE_CAPACITY: usize = 128;
/// Default allowed timestamp skew (in seconds) for HMAC room authentication.
pub const DEFAULT_HMAC_MAX_SKEW_SECS: u64 = 300;

/// Optional connection authentication strategy for WebSocket upgrades.
#[derive(Clone, Default)]
pub enum AuthMode {
    /// Open relay: any valid room identifier is permitted without credentials.
    #[default]
    Disabled,
    /// Shared static token checked via `Authorization: Bearer <token>` or `?token=<token>`.
    StaticToken(String),
    /// Per-room HMAC-SHA256 checked via `X-Relay-Timestamp` + `X-Relay-Signature`
    /// headers or `?ts=<unix_secs>&sig=<hex>` query parameters.
    HmacSha256 { secret: Vec<u8>, max_skew_secs: u64 },
}

impl fmt::Debug for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("AuthMode::Disabled"),
            Self::StaticToken(_) => f.write_str("AuthMode::StaticToken([REDACTED])"),
            Self::HmacSha256 { max_skew_secs, .. } => f
                .debug_struct("AuthMode::HmacSha256")
                .field("secret", &"[REDACTED]")
                .field("max_skew_secs", max_skew_secs)
                .finish(),
        }
    }
}

/// Runtime configuration for the zero-knowledge WebSocket relay server.
#[derive(Clone, Debug)]
pub struct RelayConfig {
    /// Optional authentication mode for `/ws` upgrades.
    pub auth: AuthMode,
    /// Maximum allowed WebSocket message size in bytes (Binary or Text).
    pub max_payload_bytes: usize,
    /// Sustained per-connection message refill rate (messages per second).
    pub rate_limit_per_sec: u32,
    /// Per-connection burst capacity. Set to `0` to disable rate limiting.
    pub rate_limit_burst: u32,
    /// Interval between server-initiated WebSocket Ping keepalives.
    pub ping_interval: Duration,
    /// Maximum time to wait for a Pong reply before closing a dead connection.
    pub pong_timeout: Duration,
    /// Maximum time allowed for flushing a single outbound frame to a peer.
    pub write_timeout: Duration,
    /// Maximum concurrent connections allowed in any single room.
    pub max_connections_per_room: usize,
    /// Maximum total concurrent connections allowed across the server.
    pub max_total_connections: usize,
    /// Bounded outbound channel capacity per connected peer.
    pub outbound_queue_capacity: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            auth: AuthMode::Disabled,
            max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
            rate_limit_per_sec: DEFAULT_RATE_LIMIT_PER_SEC,
            rate_limit_burst: DEFAULT_RATE_LIMIT_BURST,
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_timeout: DEFAULT_PONG_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            max_connections_per_room: DEFAULT_MAX_CONNECTIONS_PER_ROOM,
            max_total_connections: DEFAULT_MAX_TOTAL_CONNECTIONS,
            outbound_queue_capacity: DEFAULT_OUTBOUND_QUEUE_CAPACITY,
        }
    }
}

/// Errors encountered while parsing relay configuration from environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl RelayConfig {
    /// Load configuration from `RELAY_*` environment variables, falling back to defaults.
    pub fn from_env() -> Result<Self, ConfigError> {
        let mut cfg = Self::default();

        let auth_token = read_non_empty_env("RELAY_AUTH_TOKEN");
        let hmac_secret = read_non_empty_env("RELAY_HMAC_SECRET");
        match (auth_token, hmac_secret) {
            (Some(_), Some(_)) => {
                return Err(ConfigError {
                    message: "RELAY_AUTH_TOKEN and RELAY_HMAC_SECRET cannot both be set".to_owned(),
                });
            }
            (Some(token), None) => {
                cfg.auth = AuthMode::StaticToken(token);
            }
            (None, Some(secret)) => {
                let max_skew_secs = parse_env_u64("RELAY_HMAC_MAX_SKEW_SECS")?
                    .unwrap_or(DEFAULT_HMAC_MAX_SKEW_SECS);
                cfg.auth = AuthMode::HmacSha256 {
                    secret: secret.into_bytes(),
                    max_skew_secs,
                };
            }
            (None, None) => {
                cfg.auth = AuthMode::Disabled;
            }
        }

        if let Some(v) = parse_env_usize("RELAY_MAX_PAYLOAD_BYTES")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_MAX_PAYLOAD_BYTES must be > 0".to_owned(),
                });
            }
            cfg.max_payload_bytes = v;
        }
        if let Some(v) = parse_env_u32("RELAY_RATE_LIMIT_PER_SEC")? {
            cfg.rate_limit_per_sec = v;
        }
        if let Some(v) = parse_env_u32("RELAY_RATE_LIMIT_BURST")? {
            cfg.rate_limit_burst = v;
        }
        if let Some(v) = parse_env_u64("RELAY_PING_INTERVAL_SECS")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_PING_INTERVAL_SECS must be > 0".to_owned(),
                });
            }
            cfg.ping_interval = Duration::from_secs(v);
        }
        if let Some(v) = parse_env_u64("RELAY_PONG_TIMEOUT_SECS")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_PONG_TIMEOUT_SECS must be > 0".to_owned(),
                });
            }
            cfg.pong_timeout = Duration::from_secs(v);
        }
        if let Some(v) = parse_env_u64("RELAY_WRITE_TIMEOUT_SECS")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_WRITE_TIMEOUT_SECS must be > 0".to_owned(),
                });
            }
            cfg.write_timeout = Duration::from_secs(v);
        }
        if let Some(v) = parse_env_usize("RELAY_MAX_CONNECTIONS_PER_ROOM")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_MAX_CONNECTIONS_PER_ROOM must be > 0".to_owned(),
                });
            }
            cfg.max_connections_per_room = v;
        }
        if let Some(v) = parse_env_usize("RELAY_MAX_TOTAL_CONNECTIONS")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_MAX_TOTAL_CONNECTIONS must be > 0".to_owned(),
                });
            }
            cfg.max_total_connections = v;
        }
        if let Some(v) = parse_env_usize("RELAY_OUTBOUND_QUEUE_CAPACITY")? {
            if v == 0 {
                return Err(ConfigError {
                    message: "RELAY_OUTBOUND_QUEUE_CAPACITY must be > 0".to_owned(),
                });
            }
            cfg.outbound_queue_capacity = v;
        }

        Ok(cfg)
    }
}

fn read_non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn parse_env_usize(name: &str) -> Result<Option<usize>, ConfigError> {
    match read_non_empty_env(name) {
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|e| ConfigError {
                message: format!("invalid {name}: {e}"),
            }),
        None => Ok(None),
    }
}

fn parse_env_u64(name: &str) -> Result<Option<u64>, ConfigError> {
    match read_non_empty_env(name) {
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|e| ConfigError {
                message: format!("invalid {name}: {e}"),
            }),
        None => Ok(None),
    }
}

fn parse_env_u32(name: &str) -> Result<Option<u32>, ConfigError> {
    match read_non_empty_env(name) {
        Some(raw) => raw
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|e| ConfigError {
                message: format!("invalid {name}: {e}"),
            }),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_secrets() {
        let token_cfg = RelayConfig {
            auth: AuthMode::StaticToken("super-secret-token".to_owned()),
            ..RelayConfig::default()
        };
        let rendered = format!("{token_cfg:?}");
        assert!(!rendered.contains("super-secret-token"));
        assert!(rendered.contains("[REDACTED]"));

        let hmac_cfg = RelayConfig {
            auth: AuthMode::HmacSha256 {
                secret: b"hmac-secret-bytes".to_vec(),
                max_skew_secs: 300,
            },
            ..RelayConfig::default()
        };
        let rendered_hmac = format!("{hmac_cfg:?}");
        assert!(!rendered_hmac.contains("hmac-secret-bytes"));
        assert!(rendered_hmac.contains("[REDACTED]"));
    }
}
