//! Standalone Native Windows Desktop Client (`TactInput.exe`) library.
//!
//! Exposes modular components for configuration, Win32 Named Pipe daemon IPC,
//! daemon/TSF system management, native WinHTTP software updating with SHA-256
//! verification, and the pure-native High-DPI Win32 desktop UI.

pub mod config;
pub mod ipc_client;
pub mod system;
pub mod ui;
pub mod updater;
