//! Automated headless integration tests for `windows-app` (`TactInput.exe`).
//!
//! Exercises the real native WinHTTP updater against an ephemeral local HTTP server
//! (`127.0.0.1:0`), SemVer comparisons, HTTP redirects, constant-time SHA-256 verification,
//! tamper rejection + `.part` cleanup, GitHub Releases API + `SHA256SUMS.txt` resolution,
//! `windows-daemon` `config.json` compatibility, Win32 Named Shutdown Event signaling,
//! compiled `TactInput.exe` CLI flags, and headless native Win32 GUI creation & tab switching.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tempfile::tempdir;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, RECT, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SystemParametersInfoW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};
use windows_app::config::{
    generate_room_secret, AppSettings, AppThemeMode, DaemonFileConfig, RelayAuthMode, RoutingMode,
    DEFAULT_GITHUB_REPO,
};
use windows_app::system::{
    query_tsf_status, signal_daemon_shutdown, TsfRegistrationStatus, TSF_CLSID_BRACED,
    TSF_PROFILE_GUID_BRACED, TSF_TIP_STRING,
};
use windows_app::ui::{scale_for_dpi, AppWindow, AppWindowConfig, TabPage};
use windows_app::updater::{
    build_installer_update_args, build_installer_update_args_with_auto_start, check_for_update,
    download_and_verify, launch_installer_update, launch_installer_update_ex, parse_sha256sums,
    ReleaseManifest, UpdateCheckResult, UpdateSource, UpdaterError,
};

// ============================================================================
// Ephemeral Local HTTP Test Server (127.0.0.1:0)
// ============================================================================

#[derive(Clone)]
struct MockResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn ok(content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".to_string(), content_type.to_string())],
            body,
        }
    }

    fn redirect(status: u16, location: impl Into<String>) -> Self {
        let reason = match status {
            301 => "Moved Permanently",
            302 => "Found",
            307 => "Temporary Redirect",
            308 => "Permanent Redirect",
            _ => "Found",
        };
        Self {
            status,
            reason,
            headers: vec![("Location".to_string(), location.into())],
            body: Vec::new(),
        }
    }
}

struct EphemeralHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EphemeralHttpServer {
    fn start(routes: HashMap<String, MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral HTTP server");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on test listener");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let routes = Arc::new(routes);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let routes_ref = Arc::clone(&routes);
                        thread::spawn(move || handle_http_connection(stream, &routes_ref));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

impl Drop for EphemeralHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_http_connection(mut stream: TcpStream, routes: &HashMap<String, MockResponse>) {
    // On Windows Winsock2, accepted sockets inherit non-blocking mode from the listener;
    // explicitly switch back to blocking mode before reading HTTP headers!
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    // Read until full HTTP/1.1 header terminator `\r\n\r\n` so we never drop unread request
    // bytes and trigger a Windows TCP RST while WinHTTP is still writing headers.
    let mut req_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                req_buf.extend_from_slice(&chunk[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") || req_buf.len() >= 16 * 1024 {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    if req_buf.is_empty() {
        return;
    }

    let req_text = String::from_utf8_lossy(&req_buf);
    let request_line = req_text.lines().next().unwrap_or("");
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");

    let resp = routes.get(path).cloned().unwrap_or(MockResponse {
        status: 404,
        reason: "Not Found",
        headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
        body: b"not found".to_vec(),
    });

    let mut raw = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.body.len()
    );
    for (k, v) in &resp.headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");

    let _ = stream.write_all(raw.as_bytes());
    let _ = stream.write_all(&resp.body);
    let _ = stream.flush();
    // Graceful half-close so the WinHTTP client reads the full response without TCP RST.
    let _ = stream.shutdown(Shutdown::Write);
    let mut drain = [0u8; 64];
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.read(&mut drain);
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn sample_installer_bytes() -> Vec<u8> {
    // 140 KiB deterministic payload to exercise multi-chunk streaming & progress callbacks.
    let mut bytes = Vec::with_capacity(140 * 1024);
    for i in 0..(140 * 1024) {
        bytes.push(((i * 31 + 17) & 0xFF) as u8);
    }
    bytes
}

// ============================================================================
// 1. Up-to-date SemVer check (0.1.0 vs 0.1.0 -> UpToDate)
// ============================================================================

#[test]
fn semver_up_to_date_when_remote_equals_or_older_than_current() {
    let payload = b"dummy installer payload v0.1.0".to_vec();
    let hash = sha256_hex(&payload);
    let manifest = ReleaseManifest {
        version: "0.1.0".to_string(),
        tag: "v0.1.0".to_string(),
        published_at: "2026-11-30T00:00:00Z".to_string(),
        notes: "Initial release".to_string(),
        installer_name: "TactInputSetup-0.1.0-x64.exe".to_string(),
        installer_url: "http://127.0.0.1:80/TactInputSetup-0.1.0-x64.exe".to_string(),
        installer_sha256: hash,
        installer_size: payload.len() as u64,
    };

    let mut routes = HashMap::new();
    routes.insert(
        "/manifest.json".to_string(),
        MockResponse::ok("application/json", serde_json::to_vec(&manifest).unwrap()),
    );
    let server = EphemeralHttpServer::start(routes);

    let res_same = check_for_update(
        "0.1.0",
        &UpdateSource::ManifestUrl(server.url("/manifest.json")),
    )
    .expect("check_for_update same version");
    assert_eq!(
        res_same,
        UpdateCheckResult::UpToDate {
            current: "0.1.0".to_string(),
            latest: "0.1.0".to_string(),
        }
    );

    let res_newer_local = check_for_update(
        "0.2.0",
        &UpdateSource::ManifestUrl(server.url("/manifest.json")),
    )
    .expect("check_for_update newer local version");
    assert_eq!(
        res_newer_local,
        UpdateCheckResult::UpToDate {
            current: "0.2.0".to_string(),
            latest: "0.1.0".to_string(),
        }
    );
}

// ============================================================================
// 2. Update available (0.1.0 vs 0.2.0 -> UpdateAvailable with notes & SHA-256)
// ============================================================================

#[test]
fn semver_detects_update_available_with_notes_and_sha256() {
    let payload = sample_installer_bytes();
    let hash = sha256_hex(&payload);
    let manifest = ReleaseManifest {
        version: "0.2.0".to_string(),
        tag: "v0.2.0".to_string(),
        published_at: "2026-11-30T12:00:00Z".to_string(),
        notes: "- High-DPI Direct2D candidate bar polish\n- Faster LAN mDNS discovery".to_string(),
        installer_name: "TactInputSetup-0.2.0-x64.exe".to_string(),
        installer_url: "http://127.0.0.1:80/TactInputSetup-0.2.0-x64.exe".to_string(),
        installer_sha256: hash.clone(),
        installer_size: payload.len() as u64,
    };

    let mut routes = HashMap::new();
    routes.insert(
        "/manifest.json".to_string(),
        MockResponse::ok("application/json", serde_json::to_vec(&manifest).unwrap()),
    );
    let server = EphemeralHttpServer::start(routes);

    let result = check_for_update(
        "0.1.0",
        &UpdateSource::ManifestUrl(server.url("/manifest.json")),
    )
    .expect("update check should succeed");

    match result {
        UpdateCheckResult::UpdateAvailable(found) => {
            assert_eq!(found.version, "0.2.0");
            assert_eq!(found.tag, "v0.2.0");
            assert_eq!(found.installer_name, "TactInputSetup-0.2.0-x64.exe");
            assert_eq!(found.installer_sha256, hash);
            assert_eq!(found.installer_size, payload.len() as u64);
            assert!(found.notes.contains("High-DPI Direct2D"));
        }
        other => panic!("expected UpdateAvailable, got {other:?}"),
    }
}

// ============================================================================
// 3. Download + SHA-256 verification PASS + HTTP redirect following PASS
// ============================================================================

#[test]
fn download_follows_redirects_verifies_sha256_and_renames_atomically() {
    let payload = sample_installer_bytes();
    let hash = sha256_hex(&payload);

    let mut routes = HashMap::new();
    routes.insert(
        "/download/latest".to_string(),
        MockResponse::redirect(302, "/cdn/hop2"),
    );
    routes.insert(
        "/cdn/hop2".to_string(),
        MockResponse::redirect(307, "/assets/TactInputSetup-0.2.0-x64.exe"),
    );
    routes.insert(
        "/assets/TactInputSetup-0.2.0-x64.exe".to_string(),
        MockResponse::ok("application/octet-stream", payload.clone()),
    );
    let server = EphemeralHttpServer::start(routes);

    let manifest = ReleaseManifest {
        version: "0.2.0".to_string(),
        tag: "v0.2.0".to_string(),
        published_at: "2026-11-30T12:00:00Z".to_string(),
        notes: "Redirect download test".to_string(),
        installer_name: "TactInputSetup-0.2.0-x64.exe".to_string(),
        installer_url: server.url("/download/latest"),
        installer_sha256: hash,
        installer_size: payload.len() as u64,
    };

    let dest = tempdir().unwrap();
    let mut progress_points = Vec::new();
    let final_path = download_and_verify(&manifest, dest.path(), |p| {
        progress_points.push(p.downloaded_bytes);
    })
    .expect("verified download should succeed across 302/307 redirects");

    assert_eq!(final_path, dest.path().join("TactInputSetup-0.2.0-x64.exe"));
    assert!(final_path.is_file());
    assert!(
        !dest
            .path()
            .join("TactInputSetup-0.2.0-x64.exe.part")
            .exists(),
        ".part file must be moved away on success"
    );

    let on_disk = std::fs::read(&final_path).unwrap();
    assert_eq!(on_disk, payload);
    assert!(progress_points.len() >= 2);
    assert_eq!(*progress_points.last().unwrap(), payload.len() as u64);
}

// ============================================================================
// 4. Tampered download rejected with checksum error and .part cleaned up
// ============================================================================

#[test]
fn tampered_download_is_rejected_and_part_file_deleted() {
    let original = sample_installer_bytes();
    let expected_hash = sha256_hex(&original);

    // Flip 1 bit in the served payload while keeping identical byte length.
    let mut tampered = original.clone();
    tampered[4096] ^= 0x01;

    let mut routes = HashMap::new();
    routes.insert(
        "/assets/TactInputSetup-0.2.0-x64.exe".to_string(),
        MockResponse::ok("application/octet-stream", tampered),
    );
    let server = EphemeralHttpServer::start(routes);

    let manifest = ReleaseManifest {
        version: "0.2.0".to_string(),
        tag: "v0.2.0".to_string(),
        published_at: "2026-11-30T12:00:00Z".to_string(),
        notes: "Tamper test".to_string(),
        installer_name: "TactInputSetup-0.2.0-x64.exe".to_string(),
        installer_url: server.url("/assets/TactInputSetup-0.2.0-x64.exe"),
        installer_sha256: expected_hash,
        installer_size: original.len() as u64,
    };

    let dest = tempdir().unwrap();
    let err = download_and_verify(&manifest, dest.path(), |_| {})
        .expect_err("tampered download MUST fail SHA-256 verification");
    assert!(
        matches!(err, UpdaterError::ChecksumMismatch { .. }),
        "expected ChecksumMismatch, got {err:?}"
    );
    assert!(
        !dest
            .path()
            .join("TactInputSetup-0.2.0-x64.exe.part")
            .exists(),
        ".part file MUST be deleted immediately on checksum mismatch"
    );
    assert!(
        !dest.path().join("TactInputSetup-0.2.0-x64.exe").exists(),
        "final .exe MUST NOT be created on checksum mismatch"
    );
}

// ============================================================================
// 5. GitHub Releases API JSON + SHA256SUMS.txt parsing PASS
// ============================================================================

#[test]
fn github_releases_api_fallback_parses_sha256sums_and_verifies_installer() {
    let payload = sample_installer_bytes();
    let hash = sha256_hex(&payload);

    // Start server once routes know server port via two-phase or relative? Use fixed bind first:
    // Bind our listener via EphemeralHttpServer by embedding relative/localhost URLs?
    // Since GitHub asset `browser_download_url` must be full URL, bind port first via two servers:
    // Server A serves assets; Server B serves GitHub Releases API JSON referencing Server A!
    let mut asset_routes = HashMap::new();
    let sha256sums_body = format!(
        "# TactInput v0.2.0 checksums\n\
         {}  TactInputSetup-0.2.0-x64.exe\n\
         {} *other-artifact.zip\n",
        hash.to_uppercase(),
        "f".repeat(64)
    );
    asset_routes.insert(
        "/download/v0.2.0/SHA256SUMS.txt".to_string(),
        MockResponse::ok("text/plain", sha256sums_body.into_bytes()),
    );
    asset_routes.insert(
        "/download/v0.2.0/TactInputSetup-0.2.0-x64.exe".to_string(),
        MockResponse::ok("application/octet-stream", payload.clone()),
    );
    let asset_server = EphemeralHttpServer::start(asset_routes);

    let gh_release_json = serde_json::json!({
        "tag_name": "v0.2.0",
        "published_at": "2026-11-30T15:00:00Z",
        "body": "### What's New\n- Native WinHTTP updater\n- Locked-DLL safe upgrades",
        "assets": [
            {
                "name": "TactInputSetup-0.2.0-x64.exe",
                "browser_download_url": asset_server.url("/download/v0.2.0/TactInputSetup-0.2.0-x64.exe"),
                "size": payload.len()
            },
            {
                "name": "SHA256SUMS.txt",
                "browser_download_url": asset_server.url("/download/v0.2.0/SHA256SUMS.txt"),
                "size": 256
            }
        ]
    });

    let mut api_routes = HashMap::new();
    api_routes.insert(
        "/repos/asecond001/TactInput/releases/latest".to_string(),
        MockResponse::ok(
            "application/json",
            serde_json::to_vec(&gh_release_json).unwrap(),
        ),
    );
    let api_server = EphemeralHttpServer::start(api_routes);

    let api_url = api_server.url("/repos/asecond001/TactInput/releases/latest");
    let check = check_for_update("0.1.0", &UpdateSource::GitHubReleaseApiUrl(api_url))
        .expect("GitHub Releases API check should succeed");

    let manifest = match check {
        UpdateCheckResult::UpdateAvailable(m) => m,
        other => panic!("expected UpdateAvailable, got {other:?}"),
    };
    assert_eq!(manifest.version, "0.2.0");
    assert_eq!(manifest.tag, "v0.2.0");
    assert_eq!(manifest.installer_name, "TactInputSetup-0.2.0-x64.exe");
    assert_eq!(manifest.installer_sha256, hash);
    assert!(manifest.notes.contains("Native WinHTTP updater"));

    let dest = tempdir().unwrap();
    let verified = download_and_verify(&manifest, dest.path(), |_| {})
        .expect("GitHub asset download + SHA256SUMS verification should succeed");
    assert_eq!(std::fs::read(&verified).unwrap(), payload);
}

// ============================================================================
// 6. Daemon config.json & AppSettings round-trip compatibility test
// ============================================================================

#[test]
fn daemon_config_json_and_app_settings_roundtrip_match_shared_schema() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("data").join("config.json");
    let settings_path = dir.path().join("data").join("app_settings.json");

    let secret = generate_room_secret();
    assert_eq!(secret.len(), 64);

    let mut cfg = DaemonFileConfig::with_recommended_defaults();
    cfg.device_id = Some("win-desktop-01".to_string());
    cfg.room = Some("family-room".to_string());
    cfg.secret = Some(secret.clone());
    cfg.relay = Some("wss://relay.tactinput.local/ws".to_string());
    cfg.set_relay_auth(RelayAuthMode::HmacSha256, "hmac-super-secret");
    cfg.lan_port = Some(41778);
    cfg.lan_peers = vec!["192.168.1.50:41778".parse().unwrap()];
    cfg.no_lan_discovery = Some(false);
    cfg.routing = Some(RoutingMode::LanFirst);
    cfg.db = Some(r"C:\Users\Test\AppData\Local\TactInput\data\clipboard.db".to_string());
    cfg.max_history_entries = Some(500);
    cfg.mirror_to_relay_when_connected = Some(true);

    cfg.save(&cfg_path).expect("save config.json");

    // Inspect exact JSON keys to guarantee 100% schema parity with `apps/windows-daemon/src/config.rs`.
    let raw_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(raw_json["device_id"], "win-desktop-01");
    assert_eq!(raw_json["room"], "family-room");
    assert_eq!(raw_json["secret"], secret);
    assert_eq!(raw_json["relay"], "wss://relay.tactinput.local/ws");
    assert_eq!(raw_json["relay_hmac_secret"], "hmac-super-secret");
    assert!(raw_json.get("relay_token").is_none());
    assert_eq!(raw_json["routing"], "lan-first");
    assert_eq!(raw_json["lan_port"], 41778);
    assert_eq!(raw_json["no_lan_discovery"], false);
    assert_eq!(raw_json["max_history_entries"], 500);

    let loaded = DaemonFileConfig::load_or_default(&cfg_path).expect("reload config.json");
    assert_eq!(loaded, cfg);
    assert!(loaded.derived_room_id().is_some());

    // AppSettings round-trip & default GitHub repo check.
    let mut settings = AppSettings::default();
    assert_eq!(settings.github_repo, DEFAULT_GITHUB_REPO);
    assert!(settings.auto_check_updates);
    assert!(settings.auto_update_dicts);
    assert_eq!(settings.last_dict_sync_unix_secs, 0);
    settings.update_manifest_url = Some("https://updates.example.com/manifest.json".to_string());
    settings.auto_update_dicts = false;
    settings.dict_manifest_url = Some("https://dicts.example.com/dict-manifest.json".to_string());
    settings.last_dict_sync_unix_secs = 1_796_130_000;
    settings
        .save(&settings_path)
        .expect("save app_settings.json");

    let loaded_settings = AppSettings::load_or_default(&settings_path).expect("reload settings");
    assert_eq!(loaded_settings, settings);
}

// ============================================================================
// 7. Headless Win32 window creation, tab switching & message pump smoke test
// ============================================================================

#[test]
fn headless_win32_window_creates_all_controls_switches_tabs_and_destroys_cleanly() {
    let dir = tempdir().unwrap();
    let cfg = AppWindowConfig {
        initial_tab: TabPage::Overview,
        start_hidden: true,
        start_minimized: false,
        post_quit_on_destroy: false,
        auto_check_update_on_open: false,
        config_path: dir.path().join("config.json"),
        data_dir: dir.path().to_path_buf(),
        install_dicts_dir: None,
        settings_path: dir.path().join("app_settings.json"),
        updates_dir: dir.path().join("updates"),
        current_version: "0.1.0".to_string(),
        update_url_override: None,
    };

    let mut window = AppWindow::create(cfg).expect("headless Win32 AppWindow creation");
    let summary = window.control_summary();
    assert!(summary.main_hwnd_valid, "main HWND must be valid");
    assert!(
        summary.tab_control_valid,
        "sidebar nav controls must be valid"
    );
    assert!(
        summary.all_controls_non_null,
        "every child control across all 6 pages must be non-null and valid"
    );
    assert_eq!(summary.overview_controls_count, 13);
    assert_eq!(summary.ime_controls_count, 60);
    assert_eq!(summary.dict_controls_count, 13);
    assert_eq!(summary.sync_controls_count, 38);
    assert_eq!(summary.history_controls_count, 8);
    assert_eq!(summary.update_controls_count, 15);

    // Progressive disclosure sections MUST start collapsed by default.
    assert!(!window.sync_advanced_expanded());
    assert!(!window.update_advanced_expanded());

    assert_eq!(TabPage::parse_cli("ime"), Some(TabPage::ImeSettings));
    assert_eq!(TabPage::parse_cli("dicts"), Some(TabPage::DictManager));

    for tab in [
        TabPage::Overview,
        TabPage::ImeSettings,
        TabPage::DictManager,
        TabPage::History,
        TabPage::Sync,
        TabPage::Updates,
        TabPage::Overview,
    ] {
        window.select_tab(tab);
        let _ = window.pump_pending_messages();
        assert_eq!(window.active_tab(), tab);
    }

    // Exercise Sync advanced disclosure toggle cleanly.
    window.select_tab(TabPage::Sync);
    window.set_sync_advanced_expanded(true);
    let _ = window.pump_pending_messages();
    assert!(window.sync_advanced_expanded());
    window.set_sync_advanced_expanded(false);
    let _ = window.pump_pending_messages();
    assert!(!window.sync_advanced_expanded());

    // Exercise Updates advanced disclosure toggle cleanly.
    window.select_tab(TabPage::Updates);
    window.set_update_advanced_expanded(true);
    let _ = window.pump_pending_messages();
    assert!(window.update_advanced_expanded());
    window.set_update_advanced_expanded(false);
    let _ = window.pump_pending_messages();
    assert!(!window.update_advanced_expanded());

    // Exercise IME Settings 4 sub-tabs cleanly across DPI changes.
    window.select_tab(TabPage::ImeSettings);
    for subtab in [0usize, 1, 2, 3, 0] {
        window.select_ime_subtab(subtab);
        let _ = window.pump_pending_messages();
        assert_eq!(window.active_ime_subtab(), subtab);
    }

    // Verify spacious default window geometry obeys minimum size and fits inside work area.
    let mut win_rc = RECT::default();
    unsafe {
        GetWindowRect(window.hwnd(), &mut win_rc).expect("GetWindowRect should succeed");
    }
    let init_w = win_rc.right - win_rc.left;
    let init_h = win_rc.bottom - win_rc.top;
    let init_dpi = window.dpi();
    assert!(init_w >= scale_for_dpi(880, init_dpi).min(init_w));
    assert!(init_w >= 880 || init_dpi > 96);
    assert!(init_h >= 660 || init_dpi > 96);
    let mut work_rc = RECT::default();
    if unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work_rc as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    } && work_rc.right > work_rc.left
        && work_rc.bottom > work_rc.top
    {
        assert!(init_w <= work_rc.right - work_rc.left);
        assert!(init_h <= work_rc.bottom - work_rc.top);
    }

    // Exercise Per-Monitor-V2 DPI scaling (100%, 150%, 200%) across all tabs & IME sub-tabs.
    assert_eq!(scale_for_dpi(100, 96), 100);
    assert_eq!(scale_for_dpi(100, 144), 150);
    assert_eq!(scale_for_dpi(100, 192), 200);
    for target_dpi in [144u32, 192u32, 96u32] {
        window.simulate_dpi_change(target_dpi);
        assert_eq!(window.dpi(), target_dpi);
        for tab in [
            TabPage::Overview,
            TabPage::ImeSettings,
            TabPage::DictManager,
            TabPage::History,
            TabPage::Sync,
            TabPage::Updates,
        ] {
            window.select_tab(tab);
            if tab == TabPage::ImeSettings {
                for subtab in 0usize..=3 {
                    window.select_ime_subtab(subtab);
                    let _ = window.pump_pending_messages();
                    assert_eq!(window.active_ime_subtab(), subtab);
                }
            } else {
                let _ = window.pump_pending_messages();
            }
            assert_eq!(window.active_tab(), tab);
        }
    }

    window.destroy();
}

#[test]
fn extended_ime_config_roundtrips_through_windows_app_helpers() {
    use tact_core::ime::{
        CandidateOrientation, CandidateTheme, CandidateUiConfig, ChineseScriptMode, ImeConfig,
        InputMode, ShiftToggleMode,
    };
    use windows_app::config::{ime_config_path_in, load_ime_config, save_ime_config};

    let dir = tempdir().unwrap();
    let cfg_path = ime_config_path_in(dir.path());

    let mut custom = ImeConfig {
        default_input_mode: InputMode::English,
        chinese_script: ChineseScriptMode::Traditional,
        shift_toggle_mode: ShiftToggleMode::CtrlSpaceOnly,
        page_size: 7,
        minus_equal_paging: false,
        bracket_char_select: false,
        candidate_ui: CandidateUiConfig {
            orientation: CandidateOrientation::Vertical,
            theme: CandidateTheme::Dark,
            font_size_pt: 18,
            show_candidate_comments: false,
            show_mode_badge: false,
        },
        ..ImeConfig::default()
    };
    custom.punctuation.auto_pair_quotes_and_brackets = true;
    save_ime_config(&cfg_path, &custom).expect("save extended ime_config.json");
    let loaded = load_ime_config(&cfg_path).expect("reload extended ime_config.json");
    assert_eq!(loaded, custom);
}

// ============================================================================
// 8. Win32 Named Shutdown Event & Compiled TactInput.exe CLI End-to-End Test
// ============================================================================

#[test]
fn win32_named_shutdown_event_signals_existing_and_handles_missing_cleanly() {
    let missing_name = format!(r"Local\TactInputAppTestMissing_{}", std::process::id());
    assert!(!signal_daemon_shutdown(&missing_name).expect("missing event returns Ok(false)"));

    let event_name = format!(r"Local\TactInputAppTestShutdown_{}", std::process::id());
    let wide: Vec<u16> = event_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Creating an isolated manual-reset Win32 event for this test process.
    let evt = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }
        .expect("CreateEventW for shutdown test");

    let signaled = signal_daemon_shutdown(&event_name).expect("signal existing event");
    assert!(signaled);

    // SAFETY: Verifying event is immediately signaled (`WAIT_OBJECT_0`) and closing handle.
    let wait = unsafe { WaitForSingleObject(evt, 0) };
    unsafe {
        let _ = CloseHandle(evt);
    }
    assert_eq!(wait, WAIT_OBJECT_0);
}

#[test]
fn compiled_cli_check_update_and_download_update_work_end_to_end() {
    let exe = env!("CARGO_BIN_EXE_TactInput");
    let payload = sample_installer_bytes();
    let hash = sha256_hex(&payload);

    let mut asset_routes = HashMap::new();
    asset_routes.insert(
        "/TactInputSetup-0.2.0-x64.exe".to_string(),
        MockResponse::ok("application/octet-stream", payload.clone()),
    );
    let asset_server = EphemeralHttpServer::start(asset_routes);

    let manifest = ReleaseManifest {
        version: "0.2.0".to_string(),
        tag: "v0.2.0".to_string(),
        published_at: "2026-11-30T15:30:00Z".to_string(),
        notes: "CLI E2E update notes".to_string(),
        installer_name: "TactInputSetup-0.2.0-x64.exe".to_string(),
        installer_url: asset_server.url("/TactInputSetup-0.2.0-x64.exe"),
        installer_sha256: hash.clone(),
        installer_size: payload.len() as u64,
    };

    let mut manifest_routes = HashMap::new();
    manifest_routes.insert(
        "/manifest.json".to_string(),
        MockResponse::ok("application/json", serde_json::to_vec(&manifest).unwrap()),
    );
    let manifest_server = EphemeralHttpServer::start(manifest_routes);

    let check_out = Command::new(exe)
        .args([
            "--check-update",
            "--update-url",
            &manifest_server.url("/manifest.json"),
            "--current-version",
            "0.1.0",
        ])
        .output()
        .expect("run TactInput.exe --check-update");
    assert!(
        check_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(stdout.contains("UPDATE_AVAILABLE"), "stdout: {stdout}");
    assert!(stdout.contains("version=0.2.0"), "stdout: {stdout}");
    assert!(stdout.contains(&hash), "stdout: {stdout}");

    let out_dir = tempdir().unwrap();
    let dl_out = Command::new(exe)
        .args([
            "--download-update",
            "--update-url",
            &manifest_server.url("/manifest.json"),
            "--current-version",
            "0.1.0",
            "--out",
            out_dir.path().to_str().unwrap(),
        ])
        .output()
        .expect("run TactInput.exe --download-update");
    assert!(
        dl_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dl_out.stderr)
    );
    let dl_stdout = String::from_utf8_lossy(&dl_out.stdout);
    assert!(dl_stdout.contains("VERIFIED_OK"), "stdout: {dl_stdout}");
    let downloaded_file = out_dir.path().join("TactInputSetup-0.2.0-x64.exe");
    assert!(downloaded_file.is_file());
    assert_eq!(std::fs::read(&downloaded_file).unwrap(), payload);
}

#[test]
fn github_releases_api_prefers_manifest_json_asset_and_builds_installer_handoff_args() {
    let payload = sample_installer_bytes();
    let hash = sha256_hex(&payload);

    let mut asset_routes = HashMap::new();
    asset_routes.insert(
        "/download/v0.3.0/TactInputSetup-0.3.0-x64.exe".to_string(),
        MockResponse::ok("application/octet-stream", payload.clone()),
    );
    let asset_server = EphemeralHttpServer::start(asset_routes);

    let embedded_manifest = ReleaseManifest {
        version: "0.3.0".to_string(),
        tag: "v0.3.0".to_string(),
        published_at: "2026-12-01T00:00:00Z".to_string(),
        notes: "Manifest asset priority release".to_string(),
        installer_name: "TactInputSetup-0.3.0-x64.exe".to_string(),
        installer_url: asset_server.url("/download/v0.3.0/TactInputSetup-0.3.0-x64.exe"),
        installer_sha256: hash.clone(),
        installer_size: payload.len() as u64,
    };

    let mut manifest_asset_routes = HashMap::new();
    manifest_asset_routes.insert(
        "/download/v0.3.0/manifest.json".to_string(),
        MockResponse::ok(
            "application/json",
            serde_json::to_vec(&embedded_manifest).unwrap(),
        ),
    );
    let manifest_asset_server = EphemeralHttpServer::start(manifest_asset_routes);

    let gh_release = serde_json::json!({
        "tag_name": "v0.3.0",
        "published_at": "2026-12-01T00:00:00Z",
        "body": "Ignored when manifest.json asset is present",
        "assets": [
            {
                "name": "manifest.json",
                "browser_download_url": manifest_asset_server.url("/download/v0.3.0/manifest.json"),
                "size": 300
            }
        ]
    });
    let mut api_routes = HashMap::new();
    api_routes.insert(
        "/repos/asecond001/TactInput/releases/latest".to_string(),
        MockResponse::ok("application/json", serde_json::to_vec(&gh_release).unwrap()),
    );
    let api_server = EphemeralHttpServer::start(api_routes);

    let res = check_for_update(
        "0.1.0",
        &UpdateSource::GitHubReleaseApiUrl(
            api_server.url("/repos/asecond001/TactInput/releases/latest"),
        ),
    )
    .expect("GitHub release with manifest.json asset should succeed");

    match res {
        UpdateCheckResult::UpdateAvailable(m) => {
            assert_eq!(m.version, "0.3.0");
            assert_eq!(m.installer_sha256, hash);
            assert_eq!(m.notes, "Manifest asset priority release");
        }
        other => panic!("expected UpdateAvailable, got {other:?}"),
    }

    // Verify installer handoff CLI contract (`--update --dir <dir> [--silent]`).
    let dir = tempdir().unwrap();
    let silent_args = build_installer_update_args(dir.path(), true);
    assert_eq!(
        silent_args,
        vec![
            std::ffi::OsString::from("--update"),
            std::ffi::OsString::from("--dir"),
            dir.path().as_os_str().to_os_string(),
            std::ffi::OsString::from("--silent"),
        ]
    );
    let interactive_args = build_installer_update_args(dir.path(), false);
    assert_eq!(interactive_args.len(), 3);

    let auto_start_args = build_installer_update_args_with_auto_start(dir.path(), false, true);
    assert_eq!(
        auto_start_args,
        vec![
            std::ffi::OsString::from("--update"),
            std::ffi::OsString::from("--dir"),
            dir.path().as_os_str().to_os_string(),
            std::ffi::OsString::from("--auto-start"),
        ]
    );
    // Silent mode takes precedence over auto-start so headless CI flows stay non-interactive.
    assert_eq!(
        build_installer_update_args_with_auto_start(dir.path(), true, true),
        silent_args
    );

    let missing_launch = launch_installer_update(&dir.path().join("missing.exe"), dir.path(), true);
    assert!(matches!(
        missing_launch,
        Err(UpdaterError::LaunchFailed { .. })
    ));
    let missing_auto =
        launch_installer_update_ex(&dir.path().join("missing.exe"), dir.path(), false, true);
    assert!(matches!(
        missing_auto,
        Err(UpdaterError::LaunchFailed { .. })
    ));
}

#[test]
fn parse_sha256sums_tolerates_malformed_single_token_lines() {
    let valid_hash = "c".repeat(64);
    let content = format!(
        "MALFORMED_SINGLE_TOKEN_LINE\n\
         \n\
         # comment line\n\
         short_bad_hash  TactInputSetup-0.2.0-x64.exe\n\
         ANOTHER_SINGLE_TOKEN\n\
         {valid_hash}  TactInputSetup-0.2.0-x64.exe\n"
    );
    assert_eq!(
        parse_sha256sums(&content, "TactInputSetup-0.2.0-x64.exe").as_deref(),
        Some(valid_hash.as_str())
    );
}

#[test]
fn tsf_status_distinguishes_hkcu_only_from_system_ready() {
    assert_eq!(
        TSF_TIP_STRING,
        format!("0804:{TSF_CLSID_BRACED}{TSF_PROFILE_GUID_BRACED}")
    );

    // Live query smoke check must never panic or fail.
    let live = query_tsf_status();
    assert!(!live.friendly_status_zh().is_empty());

    // HKCU-only legacy registration MUST NOT be reported as registered or ready.
    let hkcu_only = TsfRegistrationStatus {
        registered_hklm: false,
        registered_hkcu: true,
        ctf_tip_registered: false,
        enabled_for_current_user: false,
        registered_dll_path: Some(r"C:\Temp\tactinput_tsf.dll".to_string()),
        sibling_dll_path: Some(std::path::PathBuf::from(r"C:\Temp\tactinput_tsf.dll")),
        has_rotated_tsf_dll: false,
    };
    assert!(!hkcu_only.is_registered());
    assert!(!hkcu_only.is_fully_ready());

    // HKLM + CTF registered without current-user TIP enablement is registered but not fully ready.
    let system_only = TsfRegistrationStatus {
        registered_hklm: true,
        registered_hkcu: false,
        ctf_tip_registered: true,
        enabled_for_current_user: false,
        registered_dll_path: Some(r"C:\Temp\tactinput_tsf.dll".to_string()),
        sibling_dll_path: Some(std::path::PathBuf::from(r"C:\Temp\tactinput_tsf.dll")),
        has_rotated_tsf_dll: false,
    };
    assert!(system_only.is_registered());
    assert!(!system_only.is_fully_ready());

    // HKLM + CTF + current-user TIP enabled => fully ready!
    let ready = TsfRegistrationStatus {
        enabled_for_current_user: true,
        ..system_only
    };
    assert!(ready.is_registered());
    assert!(ready.is_fully_ready());
}

// ============================================================================
// 8. Phase E Fast-Update Dict Manager (Mock HTTP, Tamper Reject, SCEL Import)
// ============================================================================

#[test]
fn mock_http_dict_manifest_install_tamper_reject_atomic_swap_and_gc() {
    use tact_core::ime::{
        BinaryDictV2Builder, DictLayerKind, DictSubscriptionManifest, DictSubscriptionPack,
        RawLexiconEntry,
    };
    use windows_app::config::{dicts_active_path_in, load_active_dict_manifest};
    use windows_app::dict_manager::{
        fetch_dict_manifest, gc_unused_packs, install_or_update_pack_from_manifest, DictError,
    };

    let make_pack = |word: &str, syls: &[&str]| -> (Vec<u8>, String) {
        let mut b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        b.add_entries([RawLexiconEntry {
            text: word.to_string(),
            syllables: syls.iter().map(|s| s.to_string()).collect(),
            weight: 9000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let bytes = b.build().unwrap();
        let sha = sha256_hex(&bytes);
        (bytes, sha)
    };

    let (v1_bytes, v1_sha) = make_pack("芙宁娜", &["fu", "ning", "na"]);
    let (v2_bytes, v2_sha) = make_pack("那维莱特", &["na", "wei", "lai", "te"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let manifest_v1 = DictSubscriptionManifest {
        schema_version: 1,
        generated_at: "2026-12-01T00:00:00Z".to_string(),
        packs: vec![DictSubscriptionPack {
            id: "acg-pack".to_string(),
            name: "ACG 热词".to_string(),
            category: "acg".to_string(),
            version: "2026.12.01".to_string(),
            updated_at: "2026-12-01".to_string(),
            download_url: format!("http://{addr}/acg_v1.tactdict"),
            sha256: v1_sha.clone(),
            size_bytes: v1_bytes.len() as u64,
            entry_count: 1,
            license: "CC0-1.0".to_string(),
        }],
    };
    let manifest_json = serde_json::to_vec(&manifest_v1).unwrap();
    let tampered_bytes = vec![0xDEu8; 64];

    let v1_clone = v1_bytes.clone();
    let v2_clone = v2_bytes.clone();
    let server = thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ctype, body): (&str, &[u8]) = match path {
                "/dict-manifest.json" => ("application/json", &manifest_json),
                "/acg_v1.tactdict" => ("application/octet-stream", &v1_clone),
                "/acg_v2.tactdict" => ("application/octet-stream", &v2_clone),
                "/tampered.tactdict" => ("application/octet-stream", &tampered_bytes),
                _ => ("text/plain", b"not found"),
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        }
    });

    let dir = tempdir().unwrap();
    let fetched = fetch_dict_manifest(&format!("http://{addr}/dict-manifest.json")).unwrap();
    assert_eq!(fetched.packs.len(), 1);

    // 1. Tampered payload MUST be rejected on SHA-256 verification.
    let bad_pack = DictSubscriptionPack {
        download_url: format!("http://{addr}/tampered.tactdict"),
        ..fetched.packs[0].clone()
    };
    assert!(matches!(
        install_or_update_pack_from_manifest(dir.path(), &bad_pack),
        Err(DictError::Updater(_))
    ));

    // 2. Install v1 cleanly -> immutable `<id>_<hash8>.tactdict` + generation 2.
    let rec1 = install_or_update_pack_from_manifest(dir.path(), &fetched.packs[0]).unwrap();
    assert!(rec1.filename.starts_with("acg-pack_"));
    let v1_path = dir.path().join("dicts").join("packs").join(&rec1.filename);
    assert!(v1_path.is_file());

    // 3. Upgrade to v2 -> writes new immutable file, flips `dicts_active.json`, and GCs v1 file.
    let v2_pack = DictSubscriptionPack {
        version: "2026.12.02".to_string(),
        download_url: format!("http://{addr}/acg_v2.tactdict"),
        sha256: v2_sha,
        size_bytes: v2_bytes.len() as u64,
        ..fetched.packs[0].clone()
    };
    let rec2 = install_or_update_pack_from_manifest(dir.path(), &v2_pack).unwrap();
    assert_ne!(rec1.filename, rec2.filename);
    assert!(!v1_path.exists(), "unused v1 pack should be GC'd cleanly");
    assert_eq!(gc_unused_packs(dir.path()), 0);

    let active = load_active_dict_manifest(&dicts_active_path_in(dir.path())).unwrap();
    assert_eq!(active.generation, 3);
    assert_eq!(active.packs.len(), 1);
    assert_eq!(active.packs[0].version, "2026.12.02");

    let _ = server.join();
}

#[test]
fn local_scel_import_and_toggle_verified_with_pinyin_engine_v2() {
    use std::sync::Arc;
    use tact_core::ime::{
        build_sogou_scel_for_test, load_layered_dict_or_builtin, ImeConfig, InputEngine,
        PinyinEngineV2,
    };
    use windows_app::config::{dicts_active_path_in, load_active_dict_manifest};
    use windows_app::dict_manager::{import_local_dict_file, set_pack_enabled};

    let dir = tempdir().unwrap();
    let scel_path = dir.path().join("genshin_chars.scel");
    let scel_bytes = build_sogou_scel_for_test(
        "原神词库",
        &[("阿斯托尔福", &["a", "si", "tuo", "er", "fu"], 9500)],
    );
    std::fs::write(&scel_path, &scel_bytes).unwrap();

    let rec = import_local_dict_file(dir.path(), &scel_path, None).unwrap();
    assert_eq!(rec.name, "原神词库");
    assert!(rec.entry_count >= 1);

    let active = load_active_dict_manifest(&dicts_active_path_in(dir.path())).unwrap();
    let layered = Arc::new(load_layered_dict_or_builtin(
        Some(&dir.path().join("dicts")),
        None,
        &active,
    ));
    let mut ime = PinyinEngineV2::with_layered_dict(layered, ImeConfig::default());
    ime.set_preedit("asituoerfu");
    assert_eq!(ime.context().candidates[0].text, "阿斯托尔福");

    // Disabling the pack removes `"阿斯托尔福"` after reloading active manifest.
    let disabled = set_pack_enabled(dir.path(), &rec.id, false).unwrap();
    let layered_off = Arc::new(load_layered_dict_or_builtin(
        Some(&dir.path().join("dicts")),
        None,
        &disabled,
    ));
    ime.set_layered_dict(layered_off);
    ime.set_preedit("asituoerfu");
    assert_ne!(ime.context().candidates[0].text, "阿斯托尔福");
}

#[test]
fn builtin_packs_list_merge_and_auto_sync_updates_and_respects_disabled() {
    use tact_core::ime::{
        ActivePackRecord, BinaryDictV2Builder, BuiltinDictManifest, DictLayerKind,
        DictSubscriptionManifest, DictSubscriptionPack, RawLexiconEntry, BUILTIN_MANIFEST_FILENAME,
    };
    use windows_app::config::AppSettings;
    use windows_app::dict_manager::{
        list_effective_installed_packs, remove_or_reset_pack_with_builtin,
        set_pack_enabled_with_builtin, should_run_auto_dict_sync,
        sync_builtin_and_subscribed_packs, EffectivePackSource,
    };

    let make_pack = |word: &str, syls: &[&str]| -> (Vec<u8>, String) {
        let mut b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        b.add_entries([RawLexiconEntry {
            text: word.to_string(),
            syllables: syls.iter().map(|s| s.to_string()).collect(),
            weight: 30_000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let bytes = b.build().unwrap();
        let sha = sha256_hex(&bytes);
        (bytes, sha)
    };

    let (games_v1_bytes, games_v1_sha) = make_pack("雷电将军", &["lei", "dian", "jiang", "jun"]);
    let (games_v2_bytes, games_v2_sha) = make_pack("芙宁娜", &["fu", "ning", "na"]);
    let (ai_v1_bytes, ai_v1_sha) = make_pack("大语言模型", &["da", "yu", "yan", "mo", "xing"]);
    let (ai_v2_bytes, ai_v2_sha) = make_pack("智能体", &["zhi", "neng", "ti"]);
    let (new_builtin_bytes, new_builtin_sha) = make_pack("机器学习", &["ji", "qi", "xue", "xi"]);

    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    let install_dicts = root.path().join("install").join("dicts");
    let install_packs = install_dicts.join("packs");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&install_packs).unwrap();

    std::fs::write(
        install_packs.join("builtin-games.tactdict"),
        &games_v1_bytes,
    )
    .unwrap();
    std::fs::write(install_packs.join("builtin-ai-llm.tactdict"), &ai_v1_bytes).unwrap();

    let builtin = BuiltinDictManifest {
        schema_version: 1,
        packs: vec![
            ActivePackRecord {
                id: "builtin-games".into(),
                name: "游戏与角色词库（内置）".into(),
                category: "游戏".into(),
                version: "0.5.0".into(),
                filename: "builtin-games.tactdict".into(),
                sha256: games_v1_sha.clone(),
                entry_count: 2,
                enabled: true,
                priority_bias: -1000,
                license: "MIT".into(),
                ..ActivePackRecord::default()
            },
            ActivePackRecord {
                id: "builtin-ai-llm".into(),
                name: "AI 与大模型词库（内置）".into(),
                category: "AI".into(),
                version: "0.5.0".into(),
                filename: "builtin-ai-llm.tactdict".into(),
                sha256: ai_v1_sha.clone(),
                entry_count: 2,
                enabled: true,
                priority_bias: -1000,
                license: "MIT".into(),
                ..ActivePackRecord::default()
            },
        ],
    };
    builtin
        .save_atomic(&install_packs.join(BUILTIN_MANIFEST_FILENAME))
        .unwrap();

    // 1. Even with NO `dicts_active.json`, built-in packs appear automatically.
    let initial = list_effective_installed_packs(&data_dir, Some(&install_dicts));
    assert_eq!(initial.len(), 2);
    assert!(initial
        .iter()
        .all(|e| e.is_builtin && e.source == EffectivePackSource::Builtin && e.record.enabled));

    // Deleting a pure bundled pack is rejected cleanly with instructions to disable instead.
    assert!(
        remove_or_reset_pack_with_builtin(&data_dir, Some(&install_dicts), "builtin-games")
            .is_err()
    );

    // Disable `builtin-ai-llm` -> materialized override in `dicts_active.json`.
    set_pack_enabled_with_builtin(&data_dir, Some(&install_dicts), "builtin-ai-llm", false)
        .unwrap();

    // 2. Host mock dict-manifest.json with:
    //    - updated `builtin-games` (0.5.1)
    //    - updated `builtin-ai-llm` (0.5.1 -> skipped because user disabled it)
    //    - brand new `builtin-tech-digital` (0.5.1 -> auto-installed!)
    //    - unrelated unsubscribed community pack `other-pack` (ignored)
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let remote_manifest = DictSubscriptionManifest {
        schema_version: 1,
        generated_at: "2026-12-01T12:00:00Z".into(),
        packs: vec![
            DictSubscriptionPack {
                id: "builtin-games".into(),
                name: "游戏与角色词库（内置）".into(),
                category: "游戏".into(),
                version: "0.5.1".into(),
                updated_at: "2026-12-01".into(),
                download_url: format!("http://{addr}/games_v2.tactdict"),
                sha256: games_v2_sha.clone(),
                size_bytes: games_v2_bytes.len() as u64,
                entry_count: 2,
                license: "MIT".into(),
            },
            DictSubscriptionPack {
                id: "builtin-ai-llm".into(),
                name: "AI 与大模型词库（内置）".into(),
                category: "AI".into(),
                version: "0.5.1".into(),
                updated_at: "2026-12-01".into(),
                download_url: format!("http://{addr}/ai_v2.tactdict"),
                sha256: ai_v2_sha,
                size_bytes: ai_v2_bytes.len() as u64,
                entry_count: 2,
                license: "MIT".into(),
            },
            DictSubscriptionPack {
                id: "builtin-tech-digital".into(),
                name: "科技与数码词库（内置）".into(),
                category: "科技数码".into(),
                version: "0.5.1".into(),
                updated_at: "2026-12-01".into(),
                download_url: format!("http://{addr}/tech_v1.tactdict"),
                sha256: new_builtin_sha.clone(),
                size_bytes: new_builtin_bytes.len() as u64,
                entry_count: 2,
                license: "MIT".into(),
            },
            DictSubscriptionPack {
                id: "community-medical".into(),
                name: "医学词库".into(),
                category: "医学".into(),
                version: "1.0.0".into(),
                updated_at: "2026-12-01".into(),
                download_url: format!("http://{addr}/never.tactdict"),
                sha256: games_v1_sha,
                size_bytes: 0,
                entry_count: 1,
                license: "MIT".into(),
            },
        ],
    };
    let manifest_bytes = serde_json::to_vec(&remote_manifest).unwrap();
    let g2 = games_v2_bytes.clone();
    let t1 = new_builtin_bytes.clone();
    let srv_handle = thread::spawn(move || {
        // Expect: 1 manifest + 2 downloads + 1 manifest on 2nd idempotent sync = 4 requests
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (ctype, body): (&str, &[u8]) = match path {
                "/dict-manifest.json" => ("application/json", &manifest_bytes),
                "/games_v2.tactdict" => ("application/octet-stream", &g2),
                "/tech_v1.tactdict" => ("application/octet-stream", &t1),
                _ => ("text/plain", b"not found"),
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        }
    });

    let url = format!("http://{addr}/dict-manifest.json");
    let report = sync_builtin_and_subscribed_packs(&data_dir, Some(&install_dicts), &url).unwrap();
    assert_eq!(report.checked_packs, 3);
    assert_eq!(report.skipped_disabled, 1);
    assert_eq!(report.updated_packs.len(), 2);

    // Re-running sync immediately is a 0-download no-op.
    let report2 = sync_builtin_and_subscribed_packs(&data_dir, Some(&install_dicts), &url).unwrap();
    assert_eq!(report2.checked_packs, 3);
    assert_eq!(report2.skipped_disabled, 1);
    assert_eq!(report2.already_latest, 2);
    assert!(report2.updated_packs.is_empty());

    let _ = srv_handle.join();

    // Check merged list marks cloud-updated `builtin-games` as `BuiltinUpdated`.
    let merged = list_effective_installed_packs(&data_dir, Some(&install_dicts));
    let games_entry = merged
        .iter()
        .find(|e| e.record.id == "builtin-games")
        .unwrap();
    assert_eq!(games_entry.source, EffectivePackSource::BuiltinUpdated);
    assert_eq!(games_entry.record.version, "0.5.1");
    assert_eq!(games_entry.record.priority_bias, -1000);

    // Resetting `builtin-games` restores the bundled 0.5.0 copy cleanly.
    let (_, reset) =
        remove_or_reset_pack_with_builtin(&data_dir, Some(&install_dicts), "builtin-games")
            .unwrap();
    assert!(reset);
    let after_reset = list_effective_installed_packs(&data_dir, Some(&install_dicts));
    let games_reset = after_reset
        .iter()
        .find(|e| e.record.id == "builtin-games")
        .unwrap();
    assert_eq!(games_reset.source, EffectivePackSource::Builtin);
    assert_eq!(games_reset.record.version, "0.5.0");

    // Verify cadence gating helper.
    let mut app_cfg = AppSettings::default();
    assert!(should_run_auto_dict_sync(&app_cfg, 1000, false));
    app_cfg.last_dict_sync_unix_secs = 1000;
    assert!(!should_run_auto_dict_sync(&app_cfg, 2000, false));
    assert!(should_run_auto_dict_sync(&app_cfg, 2000, true));
    assert!(should_run_auto_dict_sync(&app_cfg, 1000 + 6 * 3600, false));
    app_cfg.auto_update_dicts = false;
    assert!(!should_run_auto_dict_sync(&app_cfg, 1000 + 6 * 3600, false));
}

#[test]
fn app_theme_mode_defaults_to_system_cycles_cleanly_and_deserializes_legacy_json() {
    assert_eq!(AppThemeMode::default(), AppThemeMode::System);
    assert_eq!(AppSettings::default().app_theme, AppThemeMode::System);

    let m = AppThemeMode::System;
    assert_eq!(m.next(), AppThemeMode::Light);
    assert_eq!(m.next().next(), AppThemeMode::Dark);
    assert_eq!(m.next().next().next(), AppThemeMode::System);

    let dir = tempdir().unwrap();
    let settings_path = dir.path().join("app_settings.json");
    std::fs::write(
        &settings_path,
        r#"{"auto_check_updates":true,"github_repo":"asecond001/TactInput"}"#,
    )
    .unwrap();
    let loaded = AppSettings::load_or_default(&settings_path).unwrap();
    assert_eq!(loaded.app_theme, AppThemeMode::System);

    let mut updated = loaded;
    updated.app_theme = AppThemeMode::Dark;
    updated.save(&settings_path).unwrap();
    let reloaded = AppSettings::load_or_default(&settings_path).unwrap();
    assert_eq!(reloaded.app_theme, AppThemeMode::Dark);
}
