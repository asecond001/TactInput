//! `tactinput-setup`: Native Win32 Self-Extracting Installer, Safe In-Place Updater,
//! Uninstaller, and SFX Packager for TactInput.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use windows_installer::engine::{
    self, default_install_dir, InstallOptions, UninstallOptions, UpdateOptions,
    DAEMON_SHUTDOWN_EVENT,
};
use windows_installer::payload::{
    has_embedded_payload, pack_installer, parse_file_spec, verify_embedded_payload, PackOptions,
};
use windows_installer::wizard::{
    hide_transient_console_if_owned, run_setup_wizard, run_uninstall_wizard, show_message_box,
    SetupWizardConfig, SetupWizardMode, UninstallWizardConfig,
};

/// Native Windows installer, updater, uninstaller, and SFX packager for TactInput.
#[derive(Debug, Parser)]
#[command(
    name = "tactinput-setup",
    about = "TactInput Native Windows Installer, Safe Updater, and SFX Packager",
    disable_version_flag = true
)]
struct Cli {
    /// Install TactInput from the embedded SFX payload.
    #[arg(long)]
    install: bool,

    /// Safely update an existing TactInput installation in-place (preserves data\).
    #[arg(long)]
    update: bool,

    /// Uninstall TactInput (preserves data\ unless --purge-data is passed).
    #[arg(long)]
    uninstall: bool,

    /// Verify the appended TACTSFX1 trailer, embedded manifest, and every file's SHA-256.
    #[arg(long)]
    verify: bool,

    /// Pack a standalone self-extracting installer EXE (+ optional manifest.json & SHA256SUMS.txt).
    #[arg(long)]
    pack: bool,

    /// Target installation directory (defaults to %LOCALAPPDATA%\TactInput).
    #[arg(long, value_name = "PATH")]
    dir: Option<PathBuf>,

    /// Run headless without displaying the Win32 Setup Wizard GUI.
    #[arg(long)]
    silent: bool,

    /// Skip Desktop and Start Menu shortcut creation/removal.
    #[arg(long)]
    no_shortcuts: bool,

    /// Skip TSF IME COM registration/unregistration (tactinput_tsf.dll).
    #[arg(long)]
    no_tsf_register: bool,

    /// Skip Windows sign-in autostart registration/removal.
    #[arg(long)]
    no_autostart: bool,

    /// Do not launch TactInput daemon/app after install or update.
    #[arg(long)]
    no_launch: bool,

    /// Skip Add/Remove Programs (ARP) registry registration/removal.
    #[arg(long)]
    no_arp: bool,

    /// Permanently delete <install_dir>\data\ during --uninstall (off by default).
    #[arg(long)]
    purge_data: bool,

    /// Release version string for --pack (e.g. 0.1.0).
    #[arg(long = "version", value_name = "VER")]
    pack_version: Option<String>,

    /// Output path for the packed SFX executable (--pack).
    #[arg(long, value_name = "EXE")]
    out: Option<PathBuf>,

    /// Optional output path for update manifest JSON (--pack).
    #[arg(long, value_name = "JSON")]
    manifest_out: Option<PathBuf>,

    /// Optional output path for SHA256SUMS.txt (--pack).
    #[arg(long, value_name = "TXT")]
    sums_out: Option<PathBuf>,

    /// Base download URL prefix used to build installer_url in manifest.json (--pack).
    #[arg(long, value_name = "URL")]
    download_base_url: Option<String>,

    /// Release notes text stored in manifest.json (--pack).
    #[arg(long, value_name = "TEXT")]
    notes: Option<String>,

    /// Repeatable input file mapping for --pack: <rel_name>=<src_path>.
    #[arg(long = "file", value_name = "REL=SRC")]
    files: Vec<String>,

    /// Optional override for the stub executable path used by --pack (defaults to current exe).
    #[arg(long, value_name = "STUB_EXE")]
    stub: Option<PathBuf>,

    /// Override Win32 named daemon shutdown event (defaults to Local\TactInputDaemonShutdown).
    #[arg(long, value_name = "EVENT")]
    shutdown_event: Option<String>,

    /// Automatically begin update/install execution when GUI opens (--update).
    #[arg(long)]
    auto_start: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let action_count = usize::from(cli.install)
        + usize::from(cli.update)
        + usize::from(cli.uninstall)
        + usize::from(cli.verify)
        + usize::from(cli.pack);
    if action_count > 1 {
        eprintln!("Error: specify at most one action flag (--install, --update, --uninstall, --verify, or --pack).");
        return ExitCode::from(2);
    }

    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Error: unable to determine current executable path: {e}");
            return ExitCode::from(1);
        }
    };

    if cli.pack {
        return handle_pack(&cli, &current_exe);
    }

    if cli.verify {
        return handle_verify(&current_exe);
    }

    let shutdown_event_name = cli
        .shutdown_event
        .clone()
        .unwrap_or_else(|| DAEMON_SHUTDOWN_EVENT.to_string());

    if cli.uninstall {
        let install_dir = resolve_uninstall_dir(&cli, &current_exe);
        return handle_uninstall(&cli, install_dir, shutdown_event_name);
    }

    if cli.install {
        let install_dir = cli.dir.clone().unwrap_or_else(default_install_dir);
        return handle_install(&cli, &current_exe, install_dir, shutdown_event_name);
    }

    if cli.update {
        let install_dir = cli.dir.clone().unwrap_or_else(default_install_dir);
        return handle_update(&cli, &current_exe, install_dir, shutdown_event_name);
    }

    // No explicit action flags (e.g. user double-clicked the EXE).
    hide_transient_console_if_owned();

    if is_invoked_as_uninstaller(&current_exe) {
        let install_dir = resolve_uninstall_dir(&cli, &current_exe);
        return handle_uninstall(&cli, install_dir, shutdown_event_name);
    }

    if !has_embedded_payload(&current_exe) {
        let msg = "当前程序为未打包的 TactInput 安装引导程序。\n\n\
                   请使用 `--pack` 生成自解压安装包 TactInputSetup-<版本>-x64.exe，\n\
                   或使用 `--uninstall --dir <目录>` 卸载已安装版本。";
        eprintln!("{msg}");
        show_message_box("TactInput 安装引导程序", msg, false);
        return ExitCode::from(0);
    }

    let install_dir = cli.dir.clone().unwrap_or_else(default_install_dir);
    let wizard_cfg = SetupWizardConfig {
        installer_exe: current_exe,
        initial_dir: install_dir,
        mode: SetupWizardMode::AutoDetect,
        create_desktop_shortcut: !cli.no_shortcuts,
        create_start_menu_shortcuts: !cli.no_shortcuts,
        enable_autostart: !cli.no_autostart,
        register_tsf: !cli.no_tsf_register,
        allow_uac_elevation: true,
        launch_after: !cli.no_launch,
        register_arp: !cli.no_arp,
        shutdown_event_name,
        auto_start: false,
    };

    match run_setup_wizard(wizard_cfg) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("Setup wizard error: {err}");
            show_message_box("TactInput 安装错误", &err, true);
            ExitCode::from(1)
        }
    }
}

fn handle_pack(cli: &Cli, current_exe: &Path) -> ExitCode {
    let Some(version) = cli.pack_version.clone() else {
        eprintln!("Error: --pack requires --version <ver>.");
        return ExitCode::from(2);
    };
    let Some(out_exe) = cli.out.clone() else {
        eprintln!("Error: --pack requires --out <TactInputSetup.exe>.");
        return ExitCode::from(2);
    };
    if cli.files.is_empty() {
        eprintln!("Error: --pack requires at least one --file <rel_name>=<src_path>.");
        return ExitCode::from(2);
    }

    let mut specs = Vec::with_capacity(cli.files.len());
    for raw in &cli.files {
        match parse_file_spec(raw) {
            Ok(spec) => specs.push(spec),
            Err(err) => {
                eprintln!("Error parsing --file '{raw}': {err}");
                return ExitCode::from(2);
            }
        }
    }

    let opts = PackOptions {
        stub_exe: cli
            .stub
            .clone()
            .unwrap_or_else(|| current_exe.to_path_buf()),
        version,
        out_exe,
        manifest_out: cli.manifest_out.clone(),
        sums_out: cli.sums_out.clone(),
        download_base_url: cli.download_base_url.clone(),
        notes: cli.notes.clone(),
        files: specs,
    };

    match pack_installer(&opts) {
        Ok(report) => {
            println!(
                "PASS: Packed TactInput v{} -> {}",
                report.version,
                report.out_exe.display()
            );
            println!(
                "  Stub: {} bytes | Payload: {} bytes | Manifest: {} bytes | Total: {} bytes",
                report.stub_size, report.payload_size, report.manifest_size, report.total_size
            );
            println!("  SHA-256: {}", report.installer_sha256);
            if let Some(m) = &cli.manifest_out {
                println!("  Manifest JSON: {}", m.display());
            }
            if let Some(s) = &cli.sums_out {
                println!("  SHA256SUMS:    {}", s.display());
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Error packing SFX installer: {err}");
            ExitCode::from(1)
        }
    }
}

fn handle_verify(current_exe: &Path) -> ExitCode {
    match verify_embedded_payload(current_exe) {
        Ok(report) => {
            println!(
                "PASS: Verified TactInput SFX v{} ({})",
                report.version,
                current_exe.display()
            );
            println!(
                "  Stub: {} bytes | Payload: {} bytes | Total: {} bytes",
                report.stub_size, report.payload_size, report.total_size
            );
            println!("  Installer SHA-256: {}", report.installer_sha256);
            for f in &report.files {
                println!(
                    "  [OK] {} ({} bytes -> {} compressed, sha256={})",
                    f.name, f.uncompressed_size, f.compressed_size, f.sha256
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("FAIL: SFX integrity verification failed: {err}");
            ExitCode::from(1)
        }
    }
}

fn handle_install(
    cli: &Cli,
    current_exe: &Path,
    install_dir: PathBuf,
    shutdown_event_name: String,
) -> ExitCode {
    if !cli.silent {
        hide_transient_console_if_owned();
        let cfg = SetupWizardConfig {
            installer_exe: current_exe.to_path_buf(),
            initial_dir: install_dir,
            mode: SetupWizardMode::ForceInstall,
            create_desktop_shortcut: !cli.no_shortcuts,
            create_start_menu_shortcuts: !cli.no_shortcuts,
            enable_autostart: !cli.no_autostart,
            register_tsf: !cli.no_tsf_register,
            allow_uac_elevation: true,
            launch_after: !cli.no_launch,
            register_arp: !cli.no_arp,
            shutdown_event_name,
            auto_start: false,
        };
        return match run_setup_wizard(cfg) {
            Ok(0) => ExitCode::SUCCESS,
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("Install wizard error: {err}");
                ExitCode::from(1)
            }
        };
    }

    let opts = InstallOptions {
        installer_exe: current_exe.to_path_buf(),
        install_dir,
        create_desktop_shortcut: !cli.no_shortcuts,
        create_start_menu_shortcuts: !cli.no_shortcuts,
        register_tsf: !cli.no_tsf_register,
        allow_uac_elevation: false,
        enable_autostart: !cli.no_autostart,
        register_arp: !cli.no_arp,
        launch_after: !cli.no_launch,
        shutdown_event_name,
    };

    let mut progress = |pct: u32, msg: &str| {
        println!("[{pct:3}%] {msg}");
    };
    match engine::install(&opts, Some(&mut progress)) {
        Ok(rep) => {
            println!(
                "PASS: Installed TactInput v{} into {} ({} files, Uninstall.exe {} bytes)",
                rep.version,
                rep.install_dir.display(),
                rep.installed_files.len(),
                rep.uninstall_exe_size
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("FAIL: Installation failed: {err}");
            ExitCode::from(1)
        }
    }
}

fn handle_update(
    cli: &Cli,
    current_exe: &Path,
    install_dir: PathBuf,
    shutdown_event_name: String,
) -> ExitCode {
    if !cli.silent {
        hide_transient_console_if_owned();
        let cfg = SetupWizardConfig {
            installer_exe: current_exe.to_path_buf(),
            initial_dir: install_dir,
            mode: SetupWizardMode::ForceUpdate,
            create_desktop_shortcut: false,
            create_start_menu_shortcuts: false,
            enable_autostart: false,
            register_tsf: !cli.no_tsf_register,
            allow_uac_elevation: true,
            launch_after: !cli.no_launch,
            register_arp: !cli.no_arp,
            shutdown_event_name,
            auto_start: cli.auto_start,
        };
        return match run_setup_wizard(cfg) {
            Ok(0) => ExitCode::SUCCESS,
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("Update wizard error: {err}");
                ExitCode::from(1)
            }
        };
    }

    let opts = UpdateOptions {
        installer_exe: current_exe.to_path_buf(),
        install_dir,
        register_tsf: !cli.no_tsf_register,
        allow_uac_elevation: false,
        update_arp: !cli.no_arp,
        launch_after: !cli.no_launch,
        shutdown_event_name,
    };

    let mut progress = |pct: u32, msg: &str| {
        println!("[{pct:3}%] {msg}");
    };
    match engine::update(&opts, Some(&mut progress)) {
        Ok(rep) => {
            println!(
                "PASS: Updated TactInput ({} -> {}) in {} (rotated locked files: {})",
                rep.previous_version.as_deref().unwrap_or("none"),
                rep.new_version,
                rep.install_dir.display(),
                rep.rotated_files.len()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("FAIL: Update failed: {err}");
            ExitCode::from(1)
        }
    }
}

fn handle_uninstall(cli: &Cli, install_dir: PathBuf, shutdown_event_name: String) -> ExitCode {
    if !cli.silent {
        hide_transient_console_if_owned();
        let cfg = UninstallWizardConfig {
            install_dir,
            purge_data: cli.purge_data,
            unregister_tsf: !cli.no_tsf_register,
            allow_uac_elevation: true,
            remove_arp: !cli.no_arp,
            remove_shortcuts: !cli.no_shortcuts,
            remove_autostart: !cli.no_autostart,
            shutdown_event_name,
        };
        return match run_uninstall_wizard(cfg) {
            Ok(0) => ExitCode::SUCCESS,
            Ok(code) => ExitCode::from(code as u8),
            Err(err) => {
                eprintln!("Uninstall wizard error: {err}");
                ExitCode::from(1)
            }
        };
    }

    let opts = UninstallOptions {
        install_dir,
        purge_data: cli.purge_data,
        unregister_tsf: !cli.no_tsf_register,
        allow_uac_elevation: false,
        remove_arp: !cli.no_arp,
        remove_shortcuts: !cli.no_shortcuts,
        remove_autostart: !cli.no_autostart,
        shutdown_event_name,
        current_exe_override: None,
    };

    let mut progress = |pct: u32, msg: &str| {
        println!("[{pct:3}%] {msg}");
    };
    match engine::uninstall(&opts, Some(&mut progress)) {
        Ok(rep) => {
            println!(
                "PASS: Uninstalled TactInput from {} (removed: {}, rotated: {}, data_preserved: {})",
                rep.install_dir.display(),
                rep.removed_files.len(),
                rep.rotated_files.len(),
                rep.data_preserved
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("FAIL: Uninstall failed: {err}");
            ExitCode::from(1)
        }
    }
}

fn is_invoked_as_uninstaller(exe_path: &Path) -> bool {
    exe_path
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("uninstall.exe"))
        .unwrap_or(false)
}

fn resolve_uninstall_dir(cli: &Cli, current_exe: &Path) -> PathBuf {
    if let Some(dir) = &cli.dir {
        return dir.clone();
    }
    if is_invoked_as_uninstaller(current_exe) {
        if let Some(parent) = current_exe.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    default_install_dir()
}
