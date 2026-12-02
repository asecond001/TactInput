//! `tactinput-daemon`: Standalone Windows E2EE Clipboard Sync Daemon binary.

#![cfg_attr(not(test), windows_subsystem = "windows")]

use clap::Parser;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows_daemon::config::CliArgs;
use windows_daemon::tray::{
    launch_sibling_app, launch_sibling_app_hidden, TrayCommand, TrayController, TrayDisplayState,
};
use windows_daemon::DaemonRuntime;

#[tokio::main]
async fn main() {
    let wants_console = std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--help" | "-h" | "--version" | "-V" | "--headless"
        )
    });
    if wants_console {
        attach_parent_console_if_unredirected();
    }

    init_tracing();

    let args = CliArgs::parse();
    let settings = match args.resolve() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Configuration error: {err}");
            std::process::exit(2);
        }
    };

    if settings.used_default_dev_secret {
        warn!(
            "No --secret / TACTINPUT_SECRET provided; using local development default secret. \
             Pass --secret or TACTINPUT_SECRET to pair multiple devices."
        );
    }

    let room_id = settings.daemon.room_keys.room_id.clone();
    let device_id = settings.daemon.device_id.clone();
    let pipe_name = settings.daemon.pipe_name.clone();
    let shutdown_event = settings.daemon.shutdown_event_name.clone();
    let loaded_config = settings.loaded_config_path.clone();

    let runtime = match DaemonRuntime::start(settings.daemon).await {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Failed to start tactinput-daemon: {err}");
            std::process::exit(1);
        }
    };

    info!(
        device_id = %device_id,
        room_id = %room_id,
        pipe = %pipe_name,
        lan_addr = ?runtime.lan_listen_addr(),
        config = ?loaded_config,
        shutdown_event = ?shutdown_event,
        headless = settings.headless,
        "TactInput Windows Sync Daemon started"
    );

    if settings.headless {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Ctrl+C received; shutting down tactinput-daemon");
            }
            _ = runtime.wait_for_shutdown_signal() => {
                info!("Named shutdown event signaled; shutting down tactinput-daemon cleanly");
            }
        }
        runtime.shutdown().await;
        return;
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let initial_display =
        TrayDisplayState::from_sync_status(&runtime.status(), runtime.is_paused());
    let tray = match TrayController::start(initial_display, cmd_tx) {
        Ok(t) => Some(t),
        Err(err) => {
            warn!(
                "Unable to initialize Win32 system tray icon ({err}); continuing in headless mode"
            );
            None
        }
    };

    let mut refresh = tokio::time::interval(Duration::from_secs(2));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut dict_sync_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(120),
        Duration::from_secs(6 * 3600),
    );
    dict_sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Ctrl+C received; shutting down tactinput-daemon");
                break;
            }
            _ = runtime.wait_for_shutdown_signal() => {
                info!("Named shutdown event signaled; shutting down tactinput-daemon cleanly");
                break;
            }
            _ = refresh.tick() => {
                if let Some(tray_ctl) = tray.as_ref() {
                    let display = TrayDisplayState::from_sync_status(&runtime.status(), runtime.is_paused());
                    tray_ctl.update_state(display);
                }
            }
            _ = dict_sync_tick.tick() => {
                let _ = launch_sibling_app_hidden(&["--sync-dicts"]);
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(TrayCommand::OpenMainWindow) => {
                        if let Err(err) = launch_sibling_app(&[]) {
                            warn!("Failed launching sibling TactInput.exe: {err}");
                        }
                    }
                    Some(TrayCommand::CheckForUpdates) => {
                        if let Err(err) = launch_sibling_app(&["--tab", "update", "--check-update"]) {
                            warn!("Failed launching TactInput.exe updater tab: {err}");
                        }
                    }
                    Some(TrayCommand::TogglePause) => {
                        let next_paused = !runtime.is_paused();
                        runtime.set_paused(next_paused);
                        info!(paused = next_paused, "Toggled clipboard sync pause state from tray");
                        if let Some(tray_ctl) = tray.as_ref() {
                            tray_ctl.update_state(TrayDisplayState::from_sync_status(&runtime.status(), next_paused));
                        }
                    }
                    Some(TrayCommand::ClearLocalHistory) => {
                        match runtime.clear_history() {
                            Ok(removed) => {
                                info!(removed, "Cleared local encrypted clipboard history from tray");
                            }
                            Err(err) => {
                                warn!("Failed clearing local clipboard history: {err}");
                            }
                        }
                        if let Some(tray_ctl) = tray.as_ref() {
                            tray_ctl.update_state(TrayDisplayState::from_sync_status(&runtime.status(), runtime.is_paused()));
                        }
                    }
                    Some(TrayCommand::Exit) | None => {
                        info!("Exit requested from system tray; shutting down tactinput-daemon");
                        break;
                    }
                }
            }
        }
    }

    if let Some(mut tray_ctl) = tray {
        tray_ctl.shutdown();
    }
    runtime.shutdown().await;
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,windows_daemon=info,tact_sync=info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

/// Attach to parent console only when stdout is unredirected and CLI diagnostic flags were passed.
fn attach_parent_console_if_unredirected() {
    // SAFETY: Inspecting process stdout handle before optional `AttachConsole`.
    unsafe {
        let needs_console = match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(h) if !h.is_invalid() => GetFileType(h) == FILE_TYPE_UNKNOWN,
            _ => true,
        };
        if needs_console {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
