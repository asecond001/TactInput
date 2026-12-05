//! `tact-core`: 100% pure offline shared core for TactInput.
//!
//! # Zero-Network Physical Isolation Guarantee
//! This crate intentionally has **ZERO** networking dependencies (no `tokio`, `mio`,
//! `socket2`, `tungstenite`, `mdns`, standard library networking, or OS network libraries) so that
//! pure-offline IME shells such as `apps/windows-tsf` link ONLY against `tact-core`
//! and pass binary import audits (`dumpbin /imports`) with zero `WS2_32.dll`,
//! `WINHTTP.dll`, or `WININET.dll` imports.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod antiloop;
pub mod crypto;
pub mod gesture;
pub mod ime;
pub mod ipc;
pub mod motion;
pub mod pairing;
pub mod sensitive;
pub mod uniffi_api;

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();
