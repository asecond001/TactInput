//! `TactInput.exe` — Standalone Native Windows Desktop Client & Software Updater.
//!
//! Pure native Rust + Win32 GUI (ZERO Electron / WebView2 / Flutter / React Native) with
//! Per-Monitor-V2 DPI awareness, Common Controls v6 visual styles, and CLI automation modes.

#![windows_subsystem = "windows"]

use clap::Parser;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows_app::config::{
    default_app_settings_path, default_daemon_config_path, default_data_dir, default_updates_dir,
    resolve_install_dicts_dir, AppSettings,
};
use windows_app::dict_manager::{
    resolve_dict_manifest_url, should_run_auto_dict_sync, sync_builtin_and_subscribed_packs,
};
use windows_app::ui::{run_gui, AppWindowConfig, TabPage};
use windows_app::updater::{
    check_for_update, download_and_verify, UpdateCheckResult, UpdateSource,
};

/// Command-line options for `TactInput.exe`.
#[derive(Debug, Parser)]
#[command(
    name = "TactInput",
    version,
    about = "TactInput Standalone Native Windows Desktop Client & Updater"
)]
struct Cli {
    /// Check for software updates (headless CLI unless combined with --tab to open GUI).
    #[arg(long)]
    check_update: bool,

    /// Download and SHA-256-verify the latest available update installer to --out.
    #[arg(long)]
    download_update: bool,

    /// Silently check and auto-update built-in & subscribed topic dictionaries in the background.
    #[arg(long)]
    sync_dicts: bool,

    /// Force dictionary sync immediately even if recently synced.
    #[arg(long)]
    force_sync_dicts: bool,

    /// Override remote dictionary subscription manifest URL for --sync-dicts.
    #[arg(long)]
    dict_manifest_url: Option<String>,

    /// Override update manifest or GitHub Releases API URL.
    #[arg(long)]
    update_url: Option<String>,

    /// Override current installed version when running --check-update / --download-update.
    #[arg(long, default_value = env!("CARGO_PKG_VERSION"))]
    current_version: String,

    /// Output directory for --download-update (defaults to %LOCALAPPDATA%\TactInput\data\updates).
    #[arg(long)]
    out: Option<PathBuf>,

    /// Start the desktop GUI minimized.
    #[arg(long)]
    minimized: bool,

    /// Initial desktop GUI tab (overview, ime, dicts, sync, history, update).
    #[arg(long)]
    tab: Option<String>,

    /// Custom daemon config.json path (defaults to %LOCALAPPDATA%\TactInput\data\config.json).
    #[arg(long)]
    config: Option<PathBuf>,
}

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    let wants_console = raw_args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--check-update" | "--download-update" | "--version" | "-V" | "--help" | "-h"
        )
    });
    if wants_console {
        attach_parent_console_if_unredirected();
    }

    let cli = Cli::parse();
    let settings_path = default_app_settings_path();
    let mut saved_settings = AppSettings::load_or_default(&settings_path).unwrap_or_default();

    // Headless silent dictionary auto-sync mode (`--sync-dicts`).
    if cli.sync_dicts {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if !should_run_auto_dict_sync(&saved_settings, now_secs, cli.force_sync_dicts) {
            println!("DICT_SYNC_SKIPPED");
            std::process::exit(0);
        }
        let manifest_url =
            resolve_dict_manifest_url(cli.dict_manifest_url.as_deref(), &saved_settings);
        let install_dicts = resolve_install_dicts_dir();
        match sync_builtin_and_subscribed_packs(
            &default_data_dir(),
            install_dicts.as_deref(),
            &manifest_url,
        ) {
            Ok(report) => {
                saved_settings.last_dict_sync_unix_secs = now_secs;
                let _ = saved_settings.save(&settings_path);
                println!(
                    "DICT_SYNC_OK checked={} updated={} latest={} skipped_disabled={}",
                    report.checked_packs,
                    report.updated_packs.len(),
                    report.already_latest,
                    report.skipped_disabled
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("DICT_SYNC_FAILED {err}");
                std::process::exit(1);
            }
        }
    }

    // Headless CLI download mode (`--download-update`).
    if cli.download_update {
        let source = resolve_update_source(&cli, &saved_settings);
        let dest_dir = cli.out.unwrap_or_else(default_updates_dir);
        match check_for_update(&cli.current_version, &source) {
            Ok(UpdateCheckResult::UpToDate { current, latest }) => {
                println!("UP_TO_DATE current={current} latest={latest}");
                std::process::exit(0);
            }
            Ok(UpdateCheckResult::UpdateAvailable(manifest)) => {
                println!(
                    "DOWNLOADING version={} name={} expected_sha256={}",
                    manifest.version, manifest.installer_name, manifest.installer_sha256
                );
                match download_and_verify(&manifest, &dest_dir, |_| {}) {
                    Ok(path) => {
                        println!(
                            "VERIFIED_OK version={} sha256={} path={}",
                            manifest.version,
                            manifest.installer_sha256,
                            path.display()
                        );
                        std::process::exit(0);
                    }
                    Err(err) => {
                        eprintln!("DOWNLOAD_FAILED {err}");
                        std::process::exit(1);
                    }
                }
            }
            Err(err) => {
                eprintln!("CHECK_FAILED {err}");
                std::process::exit(1);
            }
        }
    }

    // Headless CLI check mode (`--check-update` without `--tab`).
    // When `--tab update --check-update` is passed (e.g. from daemon system tray),
    // launch the GUI on the Updates tab and trigger an automatic check!
    if cli.check_update && cli.tab.is_none() {
        let source = resolve_update_source(&cli, &saved_settings);
        match check_for_update(&cli.current_version, &source) {
            Ok(UpdateCheckResult::UpToDate { current, latest }) => {
                println!("UP_TO_DATE current={current} latest={latest}");
                std::process::exit(0);
            }
            Ok(UpdateCheckResult::UpdateAvailable(manifest)) => {
                println!(
                    "UPDATE_AVAILABLE version={} tag={} installer={} sha256={} url={}",
                    manifest.version,
                    manifest.tag,
                    manifest.installer_name,
                    manifest.installer_sha256,
                    manifest.installer_url
                );
                if !manifest.notes.trim().is_empty() {
                    println!("NOTES: {}", manifest.notes.trim());
                }
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("CHECK_FAILED {err}");
                std::process::exit(1);
            }
        }
    }

    // Interactive Native Win32 Desktop GUI mode.
    let initial_tab = cli
        .tab
        .as_deref()
        .and_then(TabPage::parse_cli)
        .unwrap_or(TabPage::Overview);

    let win_cfg = AppWindowConfig {
        initial_tab,
        start_hidden: false,
        start_minimized: cli.minimized,
        post_quit_on_destroy: true,
        auto_check_update_on_open: cli.check_update,
        config_path: cli.config.unwrap_or_else(default_daemon_config_path),
        data_dir: default_data_dir(),
        install_dicts_dir: resolve_install_dicts_dir(),
        settings_path,
        updates_dir: cli.out.unwrap_or_else(default_updates_dir),
        current_version: cli.current_version,
        update_url_override: cli.update_url,
    };

    if let Err(err) = run_gui(win_cfg) {
        attach_parent_console_if_unredirected();
        eprintln!("TactInput GUI failed to start: {err}");
        std::process::exit(1);
    }
}

fn resolve_update_source(cli: &Cli, settings: &AppSettings) -> UpdateSource {
    let url = cli
        .update_url
        .as_deref()
        .or(settings.update_manifest_url.as_deref());
    UpdateSource::from_settings(url, &settings.github_repo)
}

/// Attach to the parent console only when stdout is NOT already redirected (e.g., interactive PowerShell).
/// Preserves redirected pipes cleanly for automated CLI callers (`Command::output()`, CI scripts).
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
