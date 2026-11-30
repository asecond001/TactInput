//! TactInput Pure-Offline Standalone Windows IME Engine (`tactinput-ime-engine.exe`).
//!
//! Runs out-of-process from host GUI applications so engine upgrades & dictionary hot-swaps take
//! effect immediately across all open applications without restarting them.
//!
//! Strictly zero-network by construction:
//! - Depends ONLY on `tact-core` (offline) + offline Win32 Named Pipe / kernel32 APIs.
//! - Contains ZERO `WS2_32.dll`, `WINHTTP.dll`, or `WININET.dll` imports.

#![cfg(windows)]

pub mod daemon_bridge;
pub mod hot_reload;
pub mod hub;
pub mod server;
