//! `tactinput-ime-engine.exe`: Pure-offline standalone Windows IME Engine process.
//!
//! Decodes Pinyin & hot-reloads `TACTDICT v2` dictionaries out-of-process so upgrades apply
//! immediately across all running apps without restarting them.

#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use tact_core::ipc::{
    DEFAULT_IME_ENGINE_PIPE_NAME, DEFAULT_IME_ENGINE_SHUTDOWN_EVENT, DEFAULT_WINDOWS_PIPE_NAME,
};
use windows_ime_engine::hot_reload::{
    default_user_data_dir, resolve_exe_dicts_dir, HotReloadWatcher,
};
use windows_ime_engine::hub::EngineHub;
use windows_ime_engine::server::{EngineServerError, ImeEngineServer};

struct CliArgs {
    pipe: String,
    shutdown_event: String,
    data_dir: PathBuf,
    dicts_dir: Option<PathBuf>,
    daemon_pipe: String,
}

impl CliArgs {
    fn parse() -> Self {
        let mut pipe = DEFAULT_IME_ENGINE_PIPE_NAME.to_string();
        let mut shutdown_event = DEFAULT_IME_ENGINE_SHUTDOWN_EVENT.to_string();
        let mut data_dir = default_user_data_dir();
        let mut dicts_dir = resolve_exe_dicts_dir();
        let mut daemon_pipe = DEFAULT_WINDOWS_PIPE_NAME.to_string();

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--pipe" => {
                    if let Some(v) = args.next() {
                        pipe = v;
                    }
                }
                "--shutdown-event" => {
                    if let Some(v) = args.next() {
                        shutdown_event = v;
                    }
                }
                "--data-dir" => {
                    if let Some(v) = args.next() {
                        data_dir = PathBuf::from(v);
                    }
                }
                "--dicts-dir" => {
                    if let Some(v) = args.next() {
                        dicts_dir = Some(PathBuf::from(v));
                    }
                }
                "--daemon-pipe" => {
                    if let Some(v) = args.next() {
                        daemon_pipe = v;
                    }
                }
                _ => {}
            }
        }

        Self {
            pipe,
            shutdown_event,
            data_dir,
            dicts_dir,
            daemon_pipe,
        }
    }
}

fn main() -> ExitCode {
    let args = CliArgs::parse();
    let watcher = HotReloadWatcher::new(args.data_dir, args.dicts_dir);
    let hub = Arc::new(Mutex::new(EngineHub::with_watcher(
        watcher,
        Some(args.daemon_pipe),
    )));

    let server = match ImeEngineServer::start(args.pipe, args.shutdown_event, hub) {
        Ok(srv) => srv,
        Err(EngineServerError::AlreadyRunning(_)) => return ExitCode::SUCCESS,
        Err(_) => return ExitCode::FAILURE,
    };

    server.wait_until_shutdown();
    server.shutdown();
    ExitCode::SUCCESS
}
