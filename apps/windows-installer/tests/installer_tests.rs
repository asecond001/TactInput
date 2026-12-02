//! Automated headless integration tests for `windows-installer` (`tactinput-setup`).
//!
//! Verifies:
//! 1. Real SFX packing (`--pack`), `manifest.json` + `SHA256SUMS.txt` contract compliance,
//!    stub-stripping on re-pack, `--verify` PASS, and 1-byte tamper detection across payload,
//!    manifest, and trailer.
//! 2. Full silent install to a temporary directory, payload-stripped `Uninstall.exe` size,
//!    and `installed_version.json` accuracy.
//! 3. Locked-DLL safe in-place upgrade (`v0.1.0` -> `v0.2.0`) while holding an open Win32
//!    `FILE_SHARE_READ | FILE_SHARE_DELETE` (no `FILE_SHARE_WRITE`) handle on `tactinput_tsf.dll`,
//!    verifying `.old.*` rotation, stale `.old.*` cleanup, new v0.2.0 placement, and 100%
//!    preservation of `data\config.json` & `data\clipboard.db`.
//! 4. Full silent uninstall preserving `data\` by default and removing `data\` with `--purge-data`.
//! 5. Real Win32 COM `.lnk` shortcut creation and round-trip target verification via `IShellLinkW`.
//! 6. Win32 Named Event signaling (`Local\TactInputDaemonShutdown` contract) and headless Win32
//!    Setup Wizard window creation smoke test.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use windows_installer::engine::{
    self, create_shortcut, grant_app_container_rx_acl, read_installed_version,
    read_shortcut_target, register_tsf_dll_with_options, signal_shutdown_event, to_wide_null,
    InstallOptions, TsfRegistrationOutcome, UninstallOptions, UpdateOptions, APP_EXE_NAME,
    DAEMON_EXE_NAME, INSTALLED_VERSION_FILE, TSF_CLSID_BRACED, TSF_DLL_NAME,
    TSF_PROFILE_GUID_BRACED, TSF_TIP_STRING, UNINSTALL_EXE_NAME,
};
use windows_installer::payload::{
    find_stub_length, has_embedded_payload, read_embedded_payload, sha256_file_hex,
    ReleaseManifest, SFX_TRAILER_SIZE,
};
use windows_installer::wizard::{smoke_test_uninstall_window, smoke_test_wizard_window};

const SETUP_BIN: &str = env!("CARGO_BIN_EXE_tactinput-setup");

struct WinHandleGuard(HANDLE);

impl Drop for WinHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Closing a valid Win32 handle owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Simulate a loaded Windows DLL by opening `path` with `FILE_SHARE_READ | FILE_SHARE_DELETE`
/// and NO `FILE_SHARE_WRITE` (exact sharing mode used by the Windows PE image loader).
fn lock_file_like_loaded_dll(path: &Path) -> WinHandleGuard {
    let wide = to_wide_null(&path.to_string_lossy());
    // SAFETY: Opening an existing test file with read-only + share-read/delete rights.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .expect("CreateFileW should lock test DLL cleanly")
    };
    WinHandleGuard(handle)
}

fn write_fake_release_inputs(dir: &Path, tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let app = dir.join(format!("app_{tag}.bin"));
    let daemon = dir.join(format!("daemon_{tag}.bin"));
    let tsf = dir.join(format!("tsf_{tag}.bin"));

    // Make payloads substantial and distinct so compression shrinks them well below raw size.
    let app_bytes = format!("TactInput Desktop Client {tag}\n").repeat(2048);
    let daemon_bytes = format!("TactInput E2EE Sync Daemon {tag}\n").repeat(2048);
    let tsf_bytes = format!("TactInput Pure-Offline TSF DLL {tag}\n").repeat(4096);

    fs::write(&app, app_bytes.as_bytes()).unwrap();
    fs::write(&daemon, daemon_bytes.as_bytes()).unwrap();
    fs::write(&tsf, tsf_bytes.as_bytes()).unwrap();
    (app, daemon, tsf)
}

fn pack_sfx_via_cli(
    work_dir: &Path,
    version: &str,
    out_exe: &Path,
    manifest_out: Option<&Path>,
    sums_out: Option<&Path>,
    stub_override: Option<&Path>,
) -> (PathBuf, PathBuf, PathBuf) {
    let src_dir = work_dir.join(format!("src_{version}"));
    fs::create_dir_all(&src_dir).unwrap();
    let (app, daemon, tsf) = write_fake_release_inputs(&src_dir, version);

    let mut cmd = Command::new(SETUP_BIN);
    cmd.args(["--pack", "--version", version, "--out"])
        .arg(out_exe)
        .args([
            "--download-base-url",
            &format!("https://github.com/asecond001/TactInput/releases/download/v{version}"),
            "--notes",
            &format!("Release notes for v{version}"),
            "--file",
            &format!("{APP_EXE_NAME}={}", app.display()),
            "--file",
            &format!("{DAEMON_EXE_NAME}={}", daemon.display()),
            "--file",
            &format!("{TSF_DLL_NAME}={}", tsf.display()),
        ]);

    if let Some(m) = manifest_out {
        cmd.arg("--manifest-out").arg(m);
    }
    if let Some(s) = sums_out {
        cmd.arg("--sums-out").arg(s);
    }
    if let Some(stub) = stub_override {
        cmd.arg("--stub").arg(stub);
    }

    let output = cmd
        .output()
        .expect("failed to execute tactinput-setup --pack");
    assert!(
        output.status.success(),
        "--pack failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (app, daemon, tsf)
}

#[test]
fn sfx_pack_verify_repack_and_tamper_detection() {
    let tmp = TempDir::new().unwrap();
    let sfx_path = tmp.path().join("TactInputSetup-0.1.0-x64.exe");
    let manifest_path = tmp.path().join("manifest.json");
    let sums_path = tmp.path().join("SHA256SUMS.txt");

    pack_sfx_via_cli(
        tmp.path(),
        "0.1.0",
        &sfx_path,
        Some(&manifest_path),
        Some(&sums_path),
        None,
    );

    assert!(has_embedded_payload(&sfx_path));

    // Validate Update Manifest JSON contract (shared with windows-app).
    let actual_sha = sha256_file_hex(&sfx_path).unwrap();
    let actual_size = fs::metadata(&sfx_path).unwrap().len();
    let manifest_raw = fs::read_to_string(&manifest_path).unwrap();
    let manifest: ReleaseManifest = serde_json::from_str(&manifest_raw).unwrap();
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.tag, "v0.1.0");
    assert!(manifest.published_at.ends_with('Z'));
    assert_eq!(manifest.notes, "Release notes for v0.1.0");
    assert_eq!(manifest.installer_name, "TactInputSetup-0.1.0-x64.exe");
    assert_eq!(
        manifest.installer_url,
        "https://github.com/asecond001/TactInput/releases/download/v0.1.0/TactInputSetup-0.1.0-x64.exe"
    );
    assert_eq!(manifest.installer_sha256, actual_sha);
    assert_eq!(manifest.installer_size, actual_size);

    // Validate SHA256SUMS.txt format.
    let sums_raw = fs::read_to_string(&sums_path).unwrap();
    assert_eq!(
        sums_raw,
        format!("{actual_sha}  TactInputSetup-0.1.0-x64.exe\n")
    );

    // Execute the packed SFX itself with `--verify` -> PASS.
    let verify_ok = Command::new(&sfx_path)
        .arg("--verify")
        .output()
        .expect("failed to execute packed SFX --verify");
    assert!(
        verify_ok.status.success(),
        "--verify should pass:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&verify_ok.stdout),
        String::from_utf8_lossy(&verify_ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&verify_ok.stdout);
    assert!(stdout.contains("PASS: Verified TactInput SFX v0.1.0"));
    assert!(stdout.contains(APP_EXE_NAME));
    assert!(stdout.contains(DAEMON_EXE_NAME));
    assert!(stdout.contains(TSF_DLL_NAME));

    // Re-packing using an already-packed SFX as `--stub` must strip the prior trailer cleanly.
    let repacked = tmp.path().join("TactInputSetup-0.1.0-repack.exe");
    pack_sfx_via_cli(tmp.path(), "0.1.0", &repacked, None, None, Some(&sfx_path));
    let (stub_len_orig, _) = find_stub_length(&sfx_path).unwrap();
    let (stub_len_repack, _) = find_stub_length(&repacked).unwrap();
    assert_eq!(stub_len_orig, stub_len_repack);
    assert_eq!(
        fs::metadata(&sfx_path).unwrap().len(),
        fs::metadata(&repacked).unwrap().len()
    );

    // Flip 1 byte in compressed payload -> `--verify` MUST FAIL with integrity error.
    let archive = read_embedded_payload(&sfx_path).unwrap();
    let tampered_payload = tmp.path().join("tampered_payload.exe");
    let mut bytes = fs::read(&sfx_path).unwrap();
    let flip_idx = (archive.payload_offset + archive.payload_len / 2) as usize;
    bytes[flip_idx] ^= 0x01;
    fs::write(&tampered_payload, &bytes).unwrap();

    let verify_tampered = Command::new(&tampered_payload)
        .arg("--verify")
        .output()
        .expect("failed to execute tampered SFX --verify");
    assert!(
        !verify_tampered.status.success(),
        "1-byte payload tamper MUST fail --verify"
    );
    let stderr = String::from_utf8_lossy(&verify_tampered.stderr);
    assert!(
        stderr.contains("integrity") || stderr.contains("mismatch") || stderr.contains("FAIL"),
        "expected integrity failure message, got: {stderr}"
    );

    // Flip 1 byte in embedded manifest JSON -> `--verify` MUST FAIL.
    let tampered_manifest = tmp.path().join("tampered_manifest.exe");
    let mut mbytes = fs::read(&sfx_path).unwrap();
    let mflip = (archive.manifest_offset + 5) as usize;
    mbytes[mflip] ^= 0x01;
    fs::write(&tampered_manifest, &mbytes).unwrap();
    let verify_m = Command::new(&tampered_manifest)
        .arg("--verify")
        .output()
        .unwrap();
    assert!(
        !verify_m.status.success(),
        "1-byte manifest tamper MUST fail --verify"
    );

    // Flip 1 byte in trailer magic -> `--verify` MUST FAIL.
    let tampered_magic = tmp.path().join("tampered_magic.exe");
    let mut tbytes = fs::read(&sfx_path).unwrap();
    let magic_idx = tbytes.len() - SFX_TRAILER_SIZE as usize;
    tbytes[magic_idx] ^= 0xFF;
    fs::write(&tampered_magic, &tbytes).unwrap();
    let verify_t = Command::new(&tampered_magic)
        .arg("--verify")
        .output()
        .unwrap();
    assert!(
        !verify_t.status.success(),
        "corrupted trailer magic MUST fail --verify"
    );
}

#[test]
fn full_silent_install_extracts_verified_files_and_stripped_uninstaller() {
    let tmp = TempDir::new().unwrap();
    let sfx_path = tmp.path().join("TactInputSetup-0.1.0-x64.exe");
    let (src_app, src_daemon, src_tsf) =
        pack_sfx_via_cli(tmp.path(), "0.1.0", &sfx_path, None, None, None);

    let install_dir = tmp.path().join("install_target");
    let out = Command::new(&sfx_path)
        .args([
            "--install",
            "--dir",
            &install_dir.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &format!("Local\\TactInputTestNoop_{}", std::process::id()),
        ])
        .output()
        .expect("failed to run --install");

    assert!(
        out.status.success(),
        "--install failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify all extracted payload files match source byte-for-byte.
    assert_eq!(
        fs::read(install_dir.join(APP_EXE_NAME)).unwrap(),
        fs::read(&src_app).unwrap()
    );
    assert_eq!(
        fs::read(install_dir.join(DAEMON_EXE_NAME)).unwrap(),
        fs::read(&src_daemon).unwrap()
    );
    assert_eq!(
        fs::read(install_dir.join(TSF_DLL_NAME)).unwrap(),
        fs::read(&src_tsf).unwrap()
    );

    // Verify payload-stripped Uninstall.exe is strictly smaller than packed SFX and has no payload.
    let uninstall_exe = install_dir.join(UNINSTALL_EXE_NAME);
    assert!(uninstall_exe.is_file());
    assert!(!has_embedded_payload(&uninstall_exe));
    let sfx_size = fs::metadata(&sfx_path).unwrap().len();
    let uninstall_size = fs::metadata(&uninstall_exe).unwrap().len();
    let (expected_stub_size, _) = find_stub_length(&sfx_path).unwrap();
    assert_eq!(uninstall_size, expected_stub_size);
    assert!(
        uninstall_size < sfx_size,
        "stripped Uninstall.exe ({uninstall_size}) must be smaller than packed SFX ({sfx_size})"
    );

    // Verify installed_version.json accuracy.
    let info = read_installed_version(&install_dir).expect("installed_version.json should exist");
    assert_eq!(info.version, "0.1.0");
    assert_eq!(info.install_dir, install_dir.to_string_lossy());
    assert!(info.installed_at_unix > 0);
    assert!(info.files.contains(&APP_EXE_NAME.to_string()));
    assert!(info.files.contains(&DAEMON_EXE_NAME.to_string()));
    assert!(info.files.contains(&TSF_DLL_NAME.to_string()));
    assert!(info.files.contains(&UNINSTALL_EXE_NAME.to_string()));
    assert!(install_dir.join("data").is_dir());
}

#[test]
fn locked_dll_safe_upgrade_rotates_old_dll_and_preserves_user_data() {
    let tmp = TempDir::new().unwrap();
    let sfx_v1 = tmp.path().join("TactInputSetup-0.1.0-x64.exe");
    let sfx_v2 = tmp.path().join("TactInputSetup-0.2.0-x64.exe");
    let (_app_v1, _daemon_v1, tsf_v1) =
        pack_sfx_via_cli(tmp.path(), "0.1.0", &sfx_v1, None, None, None);
    let (app_v2, daemon_v2, tsf_v2) =
        pack_sfx_via_cli(tmp.path(), "0.2.0", &sfx_v2, None, None, None);

    let install_dir = tmp.path().join("upgrade_target");
    let event_name = format!("Local\\TactInputTestUpgrade_{}", std::process::id());

    // Step 1: Silent install v0.1.0.
    let inst = Command::new(&sfx_v1)
        .args([
            "--install",
            "--dir",
            &install_dir.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(inst.status.success(), "v0.1.0 install failed");

    // Step 2: Populate persistent user data + stale `.old.` artifact from a simulated older upgrade.
    let data_dir = install_dir.join("data");
    let config_path = data_dir.join("config.json");
    let db_path = data_dir.join("clipboard.db");
    let config_sentinel = br#"{"device_id":"win-test","room_id":"room-42"}"#;
    let db_sentinel = b"SQLCipher-Encrypted-Clipboard-Sentinel-Bytes-0123456789";
    fs::write(&config_path, config_sentinel).unwrap();
    fs::write(&db_path, db_sentinel).unwrap();

    let stale_old = install_dir.join("tactinput_tsf.dll.old.1000");
    fs::write(&stale_old, b"stale leftover from earlier upgrade").unwrap();

    // Step 3: Hold an open Win32 handle (FILE_SHARE_READ | FILE_SHARE_DELETE, NO FILE_SHARE_WRITE)
    // on `<dir>\tactinput_tsf.dll` simulating Explorer/Notepad/VS Code mapping the DLL!
    let installed_tsf = install_dir.join(TSF_DLL_NAME);
    let _dll_lock = lock_file_like_loaded_dll(&installed_tsf);

    // Step 4: Run v0.2.0 in-place update while the DLL handle is actively held!
    let upd = Command::new(&sfx_v2)
        .args([
            "--update",
            "--dir",
            &install_dir.to_string_lossy(),
            "--silent",
            "--no-tsf-register",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(
        upd.status.success(),
        "locked-DLL v0.2.0 update MUST succeed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&upd.stdout),
        String::from_utf8_lossy(&upd.stderr)
    );

    // Assert stale `.old.1000` was cleaned up.
    assert!(
        !stale_old.exists(),
        "stale *.old.* artifact should be cleaned during upgrade"
    );

    // Assert old locked v0.1.0 DLL was rotated to `tactinput_tsf.dll.old.<timestamp>`.
    let rotated_entries: Vec<PathBuf> = fs::read_dir(&install_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("tactinput_tsf.dll.old."))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(
        rotated_entries.len(),
        1,
        "expected exactly one rotated tactinput_tsf.dll.old.* file, found: {rotated_entries:?}"
    );
    assert_eq!(
        fs::read(&rotated_entries[0]).unwrap(),
        fs::read(&tsf_v1).unwrap(),
        "rotated .old.* file should contain the locked v0.1.0 DLL bytes"
    );

    // Assert new v0.2.0 binaries are cleanly written at their canonical paths.
    assert_eq!(
        fs::read(&installed_tsf).unwrap(),
        fs::read(&tsf_v2).unwrap()
    );
    assert_eq!(
        fs::read(install_dir.join(APP_EXE_NAME)).unwrap(),
        fs::read(&app_v2).unwrap()
    );
    assert_eq!(
        fs::read(install_dir.join(DAEMON_EXE_NAME)).unwrap(),
        fs::read(&daemon_v2).unwrap()
    );

    // Assert user data is 100% preserved untouched.
    assert_eq!(fs::read(&config_path).unwrap(), config_sentinel);
    assert_eq!(fs::read(&db_path).unwrap(), db_sentinel);

    // Assert installed_version.json updated to 0.2.0.
    let info = read_installed_version(&install_dir).expect("installed_version.json must exist");
    assert_eq!(info.version, "0.2.0");

    // Release DLL lock before TempDir drops.
    drop(_dll_lock);
}

#[test]
fn silent_uninstall_preserves_data_by_default_and_purges_with_flag() {
    let tmp = TempDir::new().unwrap();
    let sfx_path = tmp.path().join("TactInputSetup-0.1.0-x64.exe");
    pack_sfx_via_cli(tmp.path(), "0.1.0", &sfx_path, None, None, None);
    let event_name = format!("Local\\TactInputTestUninst_{}", std::process::id());

    // --- Case A: Default uninstall preserves `data\` ---
    let dir_keep = tmp.path().join("uninstall_keep_data");
    let inst_a = Command::new(&sfx_path)
        .args([
            "--install",
            "--dir",
            &dir_keep.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(inst_a.status.success());

    let keep_cfg = dir_keep.join("data").join("config.json");
    let keep_db = dir_keep.join("data").join("clipboard.db");
    fs::write(&keep_cfg, b"{\"keep\":true}").unwrap();
    fs::write(&keep_db, b"encrypted-db-keep").unwrap();

    let uninst_a = Command::new(&sfx_path)
        .args([
            "--uninstall",
            "--dir",
            &dir_keep.to_string_lossy(),
            "--silent",
            "--no-tsf-register",
            "--no-arp",
            "--no-shortcuts",
            "--no-autostart",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(
        uninst_a.status.success(),
        "default --uninstall failed:\n{}",
        String::from_utf8_lossy(&uninst_a.stderr)
    );

    assert!(!dir_keep.join(APP_EXE_NAME).exists());
    assert!(!dir_keep.join(DAEMON_EXE_NAME).exists());
    assert!(!dir_keep.join(TSF_DLL_NAME).exists());
    assert!(!dir_keep.join(UNINSTALL_EXE_NAME).exists());
    assert!(!dir_keep.join(INSTALLED_VERSION_FILE).exists());
    assert_eq!(fs::read(&keep_cfg).unwrap(), b"{\"keep\":true}");
    assert_eq!(fs::read(&keep_db).unwrap(), b"encrypted-db-keep");

    // --- Case B: `--purge-data` deletes `data\` completely ---
    let dir_purge = tmp.path().join("uninstall_purge_data");
    let inst_b = Command::new(&sfx_path)
        .args([
            "--install",
            "--dir",
            &dir_purge.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(inst_b.status.success());

    fs::write(dir_purge.join("data").join("config.json"), b"{\"purge\":1}").unwrap();
    fs::write(dir_purge.join("data").join("clipboard.db"), b"purge-db").unwrap();

    let uninst_b = Command::new(&sfx_path)
        .args([
            "--uninstall",
            "--dir",
            &dir_purge.to_string_lossy(),
            "--silent",
            "--purge-data",
            "--no-tsf-register",
            "--no-arp",
            "--no-shortcuts",
            "--no-autostart",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(
        uninst_b.status.success(),
        "--uninstall --purge-data failed:\n{}",
        String::from_utf8_lossy(&uninst_b.stderr)
    );
    assert!(!dir_purge.join("data").exists());
    assert!(!dir_purge.exists());
}

#[test]
fn shortcut_creation_creates_valid_windows_lnk_via_ishelllinkw() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join(APP_EXE_NAME);
    fs::write(&target, b"dummy exe").unwrap();
    let lnk = tmp.path().join("shortcuts").join("TactInput.lnk");

    create_shortcut(
        &lnk,
        &target,
        Some("--tab overview"),
        Some(tmp.path()),
        "TactInput Test Shortcut",
        Some(&target),
    )
    .expect("IShellLinkW shortcut creation must succeed");

    assert!(lnk.is_file());
    let raw = fs::read(&lnk).unwrap();
    assert!(
        raw.len() > 76,
        "valid .lnk must exceed 76-byte ShellLinkHeader"
    );
    // ShellLinkHeader starts with HeaderSize = 0x0000004C (little-endian).
    assert_eq!(&raw[0..4], &[0x4C, 0x00, 0x00, 0x00]);

    let resolved = read_shortcut_target(&lnk).expect("read_shortcut_target should decode .lnk");
    // The .lnk may store an 8.3 short path (e.g. `RUNNER~1`) for the temp directory,
    // so compare the canonical long paths of the same file.
    assert_eq!(
        fs::canonicalize(&resolved).unwrap(),
        fs::canonicalize(&target).unwrap()
    );
}

#[test]
fn shutdown_event_signals_named_win32_event() {
    let name = format!("Local\\TactInputInstallerEventTest_{}", std::process::id());
    let wide = to_wide_null(&name);
    // SAFETY: Creating a test-scoped manual-reset Win32 event and closing via `WinHandleGuard`.
    let event = unsafe {
        CreateEventW(None, true, false, PCWSTR(wide.as_ptr()))
            .expect("CreateEventW should create manual-reset event")
    };
    let _guard = WinHandleGuard(event);

    // SAFETY: Non-blocking wait confirms event starts unsignaled.
    unsafe {
        assert_eq!(WaitForSingleObject(event, 0), WAIT_TIMEOUT);
    }

    let signaled = signal_shutdown_event(&name).expect("signal_shutdown_event must succeed");
    assert!(signaled);

    // SAFETY: Non-blocking wait confirms event is now signaled.
    unsafe {
        assert_eq!(WaitForSingleObject(event, 0), WAIT_OBJECT_0);
    }

    // Signaling a non-existent event cleanly returns Ok(false).
    let missing = signal_shutdown_event(&format!("{name}_missing")).unwrap();
    assert!(!missing);
}

#[test]
fn native_win32_wizard_window_smoke_test() {
    let tmp = TempDir::new().unwrap();
    let created = smoke_test_wizard_window(tmp.path().to_path_buf())
        .expect("headless Win32 wizard smoke test should succeed");
    assert_eq!(
        created, 15,
        "all 15 Win32 setup wizard controls must be created"
    );

    let uninst_created = smoke_test_uninstall_window(tmp.path().to_path_buf())
        .expect("headless Win32 uninstall dialog smoke test should succeed");
    assert_eq!(
        uninst_created, 9,
        "all 9 Win32 uninstall dialog controls must be created"
    );
}

#[test]
fn tsf_acl_and_uac_defaults_behave_safely_headlessly() {
    let tmp = TempDir::new().unwrap();
    let dir_with_spaces = tmp.path().join("TactInput AppContainer ACL");
    fs::create_dir_all(&dir_with_spaces).unwrap();
    fs::write(dir_with_spaces.join(TSF_DLL_NAME), b"placeholder").unwrap();

    // AppContainer RX ACL grant via icacls must succeed without UAC on user-owned directories.
    assert!(grant_app_container_rx_acl(&dir_with_spaces));

    // Canonical TSF TIP string contract check.
    assert_eq!(
        TSF_TIP_STRING,
        format!("0804:{TSF_CLSID_BRACED}{TSF_PROFILE_GUID_BRACED}")
    );

    // Defaults must keep `allow_uac_elevation == false` so headless/silent callers never block on UAC.
    let inst = InstallOptions::defaults(PathBuf::from("setup.exe"), dir_with_spaces.clone());
    assert!(!inst.allow_uac_elevation);
    let upd = UpdateOptions::defaults(PathBuf::from("setup.exe"), dir_with_spaces.clone());
    assert!(!upd.allow_uac_elevation);
    let uninst = UninstallOptions::defaults(dir_with_spaces.clone());
    assert!(!uninst.allow_uac_elevation);

    // Missing DLL must return MissingDll cleanly without triggering UAC.
    let missing = dir_with_spaces.join("does_not_exist.dll");
    assert_eq!(
        register_tsf_dll_with_options(&missing, &dir_with_spaces, true),
        TsfRegistrationOutcome::MissingDll
    );
}

#[test]
fn default_install_dir_ends_with_tactinput() {
    let dir = engine::default_install_dir();
    assert!(
        dir.file_name()
            .map(|n| n.to_string_lossy().eq_ignore_ascii_case("TactInput"))
            .unwrap_or(false),
        "default install dir must end with TactInput, got {}",
        dir.display()
    );
}

#[test]
fn uninstall_exe_self_deletes_cleanly_with_spaces_in_path() {
    let tmp = TempDir::new().unwrap();
    let sfx_path = tmp.path().join("TactInputSetup-0.1.0-x64.exe");
    pack_sfx_via_cli(tmp.path(), "0.1.0", &sfx_path, None, None, None);
    let event_name = format!("Local\\TactInputTestSelfDel_{}", std::process::id());

    // Case 1: Self-delete with `--purge-data` in a path containing spaces.
    let purge_dir = tmp.path().join("TactInput Self Delete Purge");
    let inst_1 = Command::new(&sfx_path)
        .args([
            "--install",
            "--dir",
            &purge_dir.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(inst_1.status.success());
    fs::write(purge_dir.join("data").join("config.json"), b"{\"p\":1}").unwrap();

    let uninstall_exe_1 = purge_dir.join(UNINSTALL_EXE_NAME);
    assert!(uninstall_exe_1.is_file());

    let started = Instant::now();
    let run_1 = Command::new(&uninstall_exe_1)
        .args([
            "--uninstall",
            "--dir",
            &purge_dir.to_string_lossy(),
            "--silent",
            "--purge-data",
            "--no-tsf-register",
            "--no-arp",
            "--no-shortcuts",
            "--no-autostart",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .expect("failed to execute installed Uninstall.exe");
    let elapsed = started.elapsed();
    assert!(
        run_1.status.success(),
        "Uninstall.exe self-delete failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_1.stdout),
        String::from_utf8_lossy(&run_1.stderr)
    );
    assert!(
        run_1.stderr.is_empty(),
        "expected empty stderr (detached cmd.exe), got: {}",
        String::from_utf8_lossy(&run_1.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "Uninstall.exe output capture must not hang on background cleanup (took {elapsed:?})"
    );

    // Wait up to 8s for detached cmd.exe cleanup to delete Uninstall.exe and empty install_dir.
    let deadline = Instant::now() + Duration::from_secs(8);
    while (uninstall_exe_1.exists() || purge_dir.exists()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !uninstall_exe_1.exists(),
        "Uninstall.exe should have been self-deleted: {}",
        uninstall_exe_1.display()
    );
    assert!(
        !purge_dir.exists(),
        "empty install_dir should have been removed after --purge-data: {}",
        purge_dir.display()
    );

    // Case 2: Self-delete WITHOUT `--purge-data` deletes Uninstall.exe while preserving `data\`.
    let keep_dir = tmp.path().join("TactInput Self Delete Keep");
    let inst_2 = Command::new(&sfx_path)
        .args([
            "--install",
            "--dir",
            &keep_dir.to_string_lossy(),
            "--silent",
            "--no-shortcuts",
            "--no-tsf-register",
            "--no-autostart",
            "--no-launch",
            "--no-arp",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .unwrap();
    assert!(inst_2.status.success());
    let keep_cfg = keep_dir.join("data").join("config.json");
    fs::write(&keep_cfg, b"{\"preserve\":true}").unwrap();

    let uninstall_exe_2 = keep_dir.join(UNINSTALL_EXE_NAME);
    let run_2 = Command::new(&uninstall_exe_2)
        .args([
            "--uninstall",
            "--dir",
            &keep_dir.to_string_lossy(),
            "--silent",
            "--no-tsf-register",
            "--no-arp",
            "--no-shortcuts",
            "--no-autostart",
            "--shutdown-event",
            &event_name,
        ])
        .output()
        .expect("failed to execute installed Uninstall.exe (preserve data)");
    assert!(run_2.status.success());

    let deadline_2 = Instant::now() + Duration::from_secs(8);
    while uninstall_exe_2.exists() && Instant::now() < deadline_2 {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !uninstall_exe_2.exists(),
        "Uninstall.exe should be self-deleted while preserving data"
    );
    assert_eq!(fs::read(&keep_cfg).unwrap(), b"{\"preserve\":true}");
}
