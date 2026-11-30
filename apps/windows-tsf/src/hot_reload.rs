//! Pure-offline configuration and dictionary hot-reload watcher for `tactinput_tsf.dll`.
//!
//! Polls file metadata (`modified`, `len`) of:
//! - `%LOCALAPPDATA%\TactInput\data\ime_config.json`
//! - `%LOCALAPPDATA%\TactInput\data\dicts_active.json`
//!
//! and atomically swaps `Arc<LayeredDictionary>` / [`ImeConfig`] inside [`ImeSession`] without
//! restarting any host process (`notepad.exe`, terminals, browsers). Malformed or mid-write JSON
//! files keep the previous known-good configuration and dictionary active.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tact_core::ime::{
    load_layered_dict_or_builtin, ActiveDictManifest, ImeConfig, LayeredDictionary,
};
use windows::Win32::Foundation::{HMODULE, MAX_PATH};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;

use crate::com::dll_instance;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn probe(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) => Self {
                exists: meta.is_file(),
                len: meta.len(),
                modified: meta.modified().ok(),
            },
            Err(_) => Self::default(),
        }
    }
}

/// Resolve the default per-user TactInput data directory (`%LOCALAPPDATA%\TactInput\data`).
pub fn default_user_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let trimmed = local.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("TactInput").join("data");
        }
    }
    std::env::temp_dir().join("TactInput").join("data")
}

/// Resolve `<dll_dir>\dicts` next to the loaded `tactinput_tsf.dll`, if available.
pub fn resolve_install_dicts_dir() -> Option<PathBuf> {
    let hinst = dll_instance();
    if hinst.is_invalid() {
        return None;
    }
    let mut buf = vec![0u16; MAX_PATH as usize * 2];
    // SAFETY: `hinst` is a valid HINSTANCE captured in `DllMain`; `buf` is non-empty writable UTF-16.
    let len = unsafe { GetModuleFileNameW(HMODULE(hinst.0), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let dll_path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    let dir = dll_path.parent()?.join("dicts");
    if dir.is_dir() {
        Some(dir)
    } else {
        None
    }
}

/// Snapshot returned when `ime_config.json` or `dicts_active.json` changes on disk.
#[derive(Debug, Clone)]
pub struct ReloadUpdate {
    pub new_config: Option<ImeConfig>,
    pub new_dict: Option<Arc<LayeredDictionary>>,
}

/// Debounced metadata watcher for IME settings and layered `.tactdict` packs.
#[derive(Debug)]
pub struct HotReloadWatcher {
    data_dir: PathBuf,
    install_dicts_dir: Option<PathBuf>,
    poll_interval: Duration,
    last_poll: Instant,
    config_stamp: FileStamp,
    dicts_stamp: FileStamp,
    last_generation: u64,
}

impl HotReloadWatcher {
    /// Construct a watcher pointing at the default user data dir and DLL sibling `dicts\` dir.
    pub fn default_paths() -> Self {
        Self::new(default_user_data_dir(), resolve_install_dicts_dir())
    }

    /// Construct a watcher with explicit directories (used by unit & E2E tests).
    pub fn new(data_dir: PathBuf, install_dicts_dir: Option<PathBuf>) -> Self {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap_or_else(Instant::now);
        Self {
            data_dir,
            install_dicts_dir,
            poll_interval: DEFAULT_POLL_INTERVAL,
            last_poll: past,
            config_stamp: FileStamp::default(),
            dicts_stamp: FileStamp::default(),
            last_generation: 0,
        }
    }

    pub fn ime_config_path(&self) -> PathBuf {
        self.data_dir.join("ime_config.json")
    }

    pub fn dicts_active_path(&self) -> PathBuf {
        self.data_dir.join("dicts_active.json")
    }

    pub fn data_dicts_dir(&self) -> PathBuf {
        self.data_dir.join("dicts")
    }

    /// Perform an initial synchronous load of config and dictionary layers from disk (with builtin fallback).
    pub fn load_initial(&mut self) -> (ImeConfig, Arc<LayeredDictionary>) {
        let cfg_path = self.ime_config_path();
        self.config_stamp = FileStamp::probe(&cfg_path);
        let config = ImeConfig::load_or_default(&cfg_path).unwrap_or_default();

        let active_path = self.dicts_active_path();
        self.dicts_stamp = FileStamp::probe(&active_path);
        let manifest = ActiveDictManifest::load_or_default(&active_path).unwrap_or_default();
        self.last_generation = manifest.generation;

        let data_dicts = self.data_dicts_dir();
        let layered = load_layered_dict_or_builtin(
            Some(data_dicts.as_path()),
            self.install_dicts_dir.as_deref(),
            &manifest,
        );
        self.last_poll = Instant::now();
        (config, Arc::new(layered))
    }

    /// Check for file changes if `poll_interval` has elapsed since the previous check.
    pub fn poll_if_due(&mut self) -> Option<ReloadUpdate> {
        if self.last_poll.elapsed() < self.poll_interval {
            return None;
        }
        self.force_check()
    }

    /// Immediately probe file metadata and reload only components that changed cleanly.
    pub fn force_check(&mut self) -> Option<ReloadUpdate> {
        self.last_poll = Instant::now();
        let mut new_config = None;
        let mut new_dict = None;

        let cfg_path = self.ime_config_path();
        let cfg_stamp = FileStamp::probe(&cfg_path);
        if cfg_stamp != self.config_stamp {
            if let Ok(parsed) = ImeConfig::load_or_default(&cfg_path) {
                self.config_stamp = cfg_stamp;
                new_config = Some(parsed);
            }
        }

        let active_path = self.dicts_active_path();
        let active_stamp = FileStamp::probe(&active_path);
        if active_stamp != self.dicts_stamp {
            if let Ok(manifest) = ActiveDictManifest::load_or_default(&active_path) {
                self.dicts_stamp = active_stamp;
                if manifest.generation != self.last_generation || !active_stamp.exists {
                    self.last_generation = manifest.generation;
                    let data_dicts = self.data_dicts_dir();
                    let layered = load_layered_dict_or_builtin(
                        Some(data_dicts.as_path()),
                        self.install_dicts_dir.as_deref(),
                        &manifest,
                    );
                    new_dict = Some(Arc::new(layered));
                }
            }
        }

        if new_config.is_some() || new_dict.is_some() {
            Some(ReloadUpdate {
                new_config,
                new_dict,
            })
        } else {
            None
        }
    }
}
