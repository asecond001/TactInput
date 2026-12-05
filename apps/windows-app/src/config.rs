//! Shared configuration schemas and local data directory layout for `TactInput.exe`.
//!
//! `DaemonFileConfig` intentionally mirrors `apps/windows-daemon/src/config.rs::FileConfig`
//! 100% so settings saved by `TactInput.exe` are loaded identically by `tactinput-daemon.exe`.

use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tact_core::crypto::{derive_room_keys, DeviceKeypair};
use tact_core::ipc::DEFAULT_WINDOWS_PIPE_NAME;
use thiserror::Error;

/// Default GitHub repository (`owner/repo`) used for official TactInput release checks.
pub const DEFAULT_GITHUB_REPO: &str = "asecond001/TactInput";

/// Errors produced when reading or persisting configuration files.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read configuration file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write configuration file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSON in configuration file {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Network transport routing policy matching `windows-daemon`'s `RoutingArg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutingMode {
    #[default]
    LanFirst,
    LanOnly,
    RelayOnly,
}

impl RoutingMode {
    /// Human-readable display label for the Settings UI combo box.
    pub const fn label(self) -> &'static str {
        match self {
            Self::LanFirst => "局域网直连优先（中继回退）",
            Self::LanOnly => "仅局域网直连",
            Self::RelayOnly => "仅通过中继服务器",
        }
    }

    /// Convert combo box index (`0..=2`) to [`RoutingMode`].
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::LanOnly,
            2 => Self::RelayOnly,
            _ => Self::LanFirst,
        }
    }

    /// Convert [`RoutingMode`] to combo box index (`0..=2`).
    pub const fn to_index(self) -> usize {
        match self {
            Self::LanFirst => 0,
            Self::LanOnly => 1,
            Self::RelayOnly => 2,
        }
    }
}

/// Relay authentication mode presented in the Sync Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RelayAuthMode {
    #[default]
    None,
    BearerToken,
    HmacSha256,
}

impl RelayAuthMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "无认证",
            Self::BearerToken => "静态令牌 (Bearer Token)",
            Self::HmacSha256 => "HMAC-SHA256 签名密钥",
        }
    }

    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::BearerToken,
            2 => Self::HmacSha256,
            _ => Self::None,
        }
    }

    pub const fn to_index(self) -> usize {
        match self {
            Self::None => 0,
            Self::BearerToken => 1,
            Self::HmacSha256 => 2,
        }
    }
}

/// JSON schema for `%LOCALAPPDATA%\TactInput\data\config.json`.
///
/// Exact field-for-field contract with `apps/windows-daemon/src/config.rs::FileConfig`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonFileConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_hmac_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan_peers: Vec<SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_lan_discovery: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<RoutingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_history_entries: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_to_relay_when_connected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown_event: Option<String>,
}

impl DaemonFileConfig {
    /// Construct a fresh default configuration pointing to `%LOCALAPPDATA%\TactInput\data\clipboard.db`.
    pub fn with_recommended_defaults() -> Self {
        Self {
            device_id: Some(default_device_id()),
            pipe: Some(DEFAULT_WINDOWS_PIPE_NAME.to_string()),
            relay: None,
            relay_token: None,
            relay_hmac_secret: None,
            room: None,
            secret: None,
            lan_port: Some(0),
            lan_peers: Vec::new(),
            no_lan_discovery: Some(false),
            routing: Some(RoutingMode::LanFirst),
            db: Some(default_db_path().to_string_lossy().into_owned()),
            headless: None,
            max_history_entries: None,
            mirror_to_relay_when_connected: None,
            shutdown_event: None,
        }
    }

    /// Load `config.json` from `path`, or return [`Self::with_recommended_defaults`] if missing.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::with_recommended_defaults());
        }
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_str::<Self>(&raw).map_err(|source| ConfigError::Json {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Atomically persist `config.json` to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        write_json_atomic(path, self)
    }

    /// Resolve the active Windows Named Pipe path.
    pub fn effective_pipe_name(&self) -> &str {
        self.pipe
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_WINDOWS_PIPE_NAME)
    }

    /// Resolve the active relay auth mode and credential string.
    pub fn relay_auth_view(&self) -> (RelayAuthMode, &str) {
        if let Some(hmac) = self.relay_hmac_secret.as_deref().filter(|s| !s.is_empty()) {
            (RelayAuthMode::HmacSha256, hmac)
        } else if let Some(tok) = self.relay_token.as_deref().filter(|s| !s.is_empty()) {
            (RelayAuthMode::BearerToken, tok)
        } else {
            (RelayAuthMode::None, "")
        }
    }

    /// Apply a relay authentication mode and credential cleanly.
    pub fn set_relay_auth(&mut self, mode: RelayAuthMode, value: &str) {
        let trimmed = value.trim();
        match mode {
            RelayAuthMode::None => {
                self.relay_token = None;
                self.relay_hmac_secret = None;
            }
            RelayAuthMode::BearerToken => {
                self.relay_hmac_secret = None;
                self.relay_token = (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
            RelayAuthMode::HmacSha256 => {
                self.relay_token = None;
                self.relay_hmac_secret = (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
        }
    }

    /// Derive the deterministic E2EE Room ID fingerprint from `secret` + `room` via `tact-core`.
    pub fn derived_room_id(&self) -> Option<String> {
        let secret = self.secret.as_deref()?.trim();
        if secret.is_empty() {
            return None;
        }
        let salt = self.room.as_deref().unwrap_or("").trim();
        derive_room_keys(secret.as_bytes(), salt.as_bytes())
            .ok()
            .map(|keys| keys.room_id.clone())
    }
}

/// UI color theme preference for `TactInput.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl AppThemeMode {
    /// Cycle theme preference: `System -> Light -> Dark -> System`.
    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    /// Concise button label shown in the sidebar theme toggle.
    pub const fn button_label(self) -> &'static str {
        match self {
            Self::System => "主题：跟随系统",
            Self::Light => "主题：浅色",
            Self::Dark => "主题：深色",
        }
    }
}

/// JSON schema for `%LOCALAPPDATA%\TactInput\data\app_settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_manifest_url: Option<String>,
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
    #[serde(default = "default_true")]
    pub auto_update_dicts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dict_manifest_url: Option<String>,
    #[serde(default)]
    pub last_dict_sync_unix_secs: u64,
    #[serde(default)]
    pub app_theme: AppThemeMode,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            auto_check_updates: true,
            update_manifest_url: None,
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            auto_update_dicts: true,
            dict_manifest_url: None,
            last_dict_sync_unix_secs: 0,
            app_theme: AppThemeMode::System,
        }
    }
}

impl AppSettings {
    /// Load `app_settings.json` from `path`, or return [`Self::default`] if missing.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut parsed: Self = serde_json::from_str(&raw).map_err(|source| ConfigError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        if parsed.github_repo.trim().is_empty() {
            parsed.github_repo = DEFAULT_GITHUB_REPO.to_string();
        }
        Ok(parsed)
    }

    /// Atomically persist `app_settings.json` to `path`.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        write_json_atomic(path, self)
    }
}

/// Shared TactInput user data directory: `%LOCALAPPDATA%\TactInput\data`.
pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("TactInput").join("data")
}

/// Default daemon config path: `%LOCALAPPDATA%\TactInput\data\config.json`.
pub fn default_daemon_config_path() -> PathBuf {
    default_data_dir().join("config.json")
}

/// Default encrypted clipboard DB path: `%LOCALAPPDATA%\TactInput\data\clipboard.db`.
pub fn default_db_path() -> PathBuf {
    default_data_dir().join("clipboard.db")
}

/// Default desktop client settings path: `%LOCALAPPDATA%\TactInput\data\app_settings.json`.
pub fn default_app_settings_path() -> PathBuf {
    default_data_dir().join("app_settings.json")
}

/// Default staged update downloads directory: `%LOCALAPPDATA%\TactInput\data\updates`.
pub fn default_updates_dir() -> PathBuf {
    default_data_dir().join("updates")
}

/// Default IME configuration JSON path: `%LOCALAPPDATA%\TactInput\data\ime_config.json`.
pub fn default_ime_config_path() -> PathBuf {
    ime_config_path_in(&default_data_dir())
}

/// Default per-user dictionaries directory: `%LOCALAPPDATA%\TactInput\data\dicts`.
pub fn default_dicts_dir() -> PathBuf {
    dicts_dir_in(&default_data_dir())
}

/// Default installed topic packs directory: `%LOCALAPPDATA%\TactInput\data\dicts\packs`.
pub fn default_dict_packs_dir() -> PathBuf {
    dict_packs_dir_in(&default_data_dir())
}

/// Default active dictionaries manifest path: `%LOCALAPPDATA%\TactInput\data\dicts_active.json`.
pub fn default_dicts_active_path() -> PathBuf {
    dicts_active_path_in(&default_data_dir())
}

/// Resolve `<exe_dir>\dicts` beside the running `TactInput.exe`, if present.
pub fn resolve_install_dicts_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("dicts");
    if dir.is_dir() {
        Some(dir)
    } else {
        None
    }
}

pub fn ime_config_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("ime_config.json")
}

pub fn dicts_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("dicts")
}

pub fn dict_packs_dir_in(data_dir: &Path) -> PathBuf {
    dicts_dir_in(data_dir).join("packs")
}

pub fn dicts_active_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("dicts_active.json")
}

/// Load `ime_config.json` from `path` (or return defaults if absent).
pub fn load_ime_config(path: &Path) -> Result<tact_core::ime::ImeConfig, ConfigError> {
    tact_core::ime::ImeConfig::load_or_default(path).map_err(|e| ConfigError::Write {
        path: path.to_path_buf(),
        source: std::io::Error::other(e.to_string()),
    })
}

/// Atomically save `ime_config.json` to `path`.
pub fn save_ime_config(path: &Path, cfg: &tact_core::ime::ImeConfig) -> Result<(), ConfigError> {
    write_json_atomic(path, &cfg.clone().normalized())
}

/// Load `dicts_active.json` from `path` (or return defaults if absent).
pub fn load_active_dict_manifest(
    path: &Path,
) -> Result<tact_core::ime::ActiveDictManifest, ConfigError> {
    tact_core::ime::ActiveDictManifest::load_or_default(path).map_err(|e| ConfigError::Write {
        path: path.to_path_buf(),
        source: std::io::Error::other(e.to_string()),
    })
}

/// Atomically save `dicts_active.json` to `path`.
pub fn save_active_dict_manifest(
    path: &Path,
    manifest: &tact_core::ime::ActiveDictManifest,
) -> Result<(), ConfigError> {
    write_json_atomic(path, manifest)
}

/// Generate a cryptographically random 256-bit (64 lowercase hex characters) E2EE room secret.
pub fn generate_room_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Compute a deterministic room ID preview from arbitrary secret and room salt text.
pub fn derive_room_id_preview(secret: &str, room_salt: &str) -> Option<String> {
    let secret_trimmed = secret.trim();
    if secret_trimmed.is_empty() {
        return None;
    }
    derive_room_keys(secret_trimmed.as_bytes(), room_salt.trim().as_bytes())
        .ok()
        .map(|k| k.room_id.clone())
}

/// Derive a default local Windows device ID matching `windows-daemon`'s convention.
pub fn default_device_id() -> String {
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        let trimmed = host.trim();
        if !trimmed.is_empty() {
            return format!("win-{}", trimmed.to_ascii_lowercase());
        }
    }
    let kp = DeviceKeypair::generate();
    format!("win-{}", kp.device_fingerprint())
}

fn default_true() -> bool {
    true
}

fn default_github_repo() -> String {
    DEFAULT_GITHUB_REPO.to_string()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        }
    }

    let bytes = serde_json::to_vec_pretty(value).map_err(|source| ConfigError::Json {
        path: path.to_path_buf(),
        source,
    })?;

    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, &bytes).map_err(|source| ConfigError::Write {
        path: tmp_path.clone(),
        source,
    })?;

    // On Windows, `fs::rename` fails if destination exists; remove destination or use atomic replace.
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp_path, path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        ConfigError::Write {
            path: path.to_path_buf(),
            source,
        }
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_room_secret_is_256_bit_hex() {
        let s1 = generate_room_secret();
        let s2 = generate_room_secret();
        assert_eq!(s1.len(), 64);
        assert_eq!(s2.len(), 64);
        assert_ne!(s1, s2);
        assert!(hex::decode(&s1).is_ok());
    }

    #[test]
    fn derived_room_id_is_deterministic() {
        let id1 = derive_room_id_preview("my-secret", "home").unwrap();
        let id2 = derive_room_id_preview("my-secret", "home").unwrap();
        let id3 = derive_room_id_preview("my-secret", "work").unwrap();
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
        assert!(derive_room_id_preview("", "home").is_none());
    }
}
