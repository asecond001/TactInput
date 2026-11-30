//! Cross-component end-to-end integration tests bridging:
//! `Win32 Clipboard -> windows-daemon (A) -> relay-server (E2EE) -> windows-daemon (B)
//!  -> Windows Named Pipe -> tactinput_tsf (offline PipeClient + ImeSession + Direct2D UI)`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tact_core::crypto::derive_room_keys;
use tact_core::ipc::SyncConnectionState;
use tact_sync::{RelayClientConfig, RoutingPolicy, SyncEvent};
use tactinput_tsf::pipe_client::PipeClient as TsfPipeClient;
use tactinput_tsf::session::{ActivePopup, ImeSession, KeyModifiers};
use tactinput_tsf::ui::model::UiCommand;
use tactinput_tsf::ui::renderer::D2DRenderer;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use windows_daemon::clipboard::{
    write_clipboard_text, write_clipboard_text_excluded_from_monitor,
    write_clipboard_text_with_history_flag,
};
use windows_daemon::{DaemonConfig, DaemonRuntime};

const VK_V: u16 = 0x56;
const VK_1: u16 = 0x31;

static INTEROP_CLIPBOARD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static INTEROP_PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

async fn acquire_clipboard_lock() -> tokio::sync::MutexGuard<'static, ()> {
    INTEROP_CLIPBOARD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .await
}

fn unique_pipe_name(tag: &str) -> String {
    let pid = std::process::id();
    let seq = INTEROP_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(r"\\.\pipe\TactInputInterop_{tag}_{pid}_{seq}")
}

async fn wait_until<F>(max_wait: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        sleep(Duration::from_millis(5)).await;
    }
    pred()
}

fn assert_no_plaintext_on_disk(dir: &std::path::Path, secret_text: &str) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let raw = std::fs::read(&path).unwrap();
            assert!(
                !raw.windows(secret_text.len())
                    .any(|w| w == secret_text.as_bytes()),
                "plaintext leaked into encrypted database file {}",
                path.display()
            );
        }
    }
}

#[tokio::test]
async fn full_stack_win32_clipboard_to_relay_to_daemon_to_tsf_ime_commit() {
    let _guard = acquire_clipboard_lock().await;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr());

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let keys = derive_room_keys(b"tactinput-full-e2ee-interop-secret", b"interop-v1").unwrap();

    // Daemon A: watches real Windows OS clipboard and transmits E2EE ciphertext to relay.
    let mut cfg_a = DaemonConfig::new("win-sender-a", keys.clone());
    cfg_a.db_path = Some(dir_a.path().join("sender_a.db"));
    cfg_a.pipe_name = unique_pipe_name("sender_a");
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_a.watch_os_clipboard = true;
    cfg_a.write_remote_to_os_clipboard = false;

    // Daemon B: receives E2EE ciphertext from relay, decrypts to encrypted SQLite, and serves Named Pipe to offline TSF IME.
    let mut cfg_b = DaemonConfig::new("win-receiver-b", keys);
    cfg_b.db_path = Some(dir_b.path().join("receiver_b.db"));
    cfg_b.pipe_name = unique_pipe_name("receiver_b");
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_b.watch_os_clipboard = false;
    cfg_b.write_remote_to_os_clipboard = false;

    let daemon_a = DaemonRuntime::start(cfg_a).await.unwrap();
    let daemon_b = DaemonRuntime::start(cfg_b).await.unwrap();

    assert!(
        daemon_a
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );
    assert!(
        daemon_b
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );

    let payload = "端到端加密剪贴板测试 TactInput 🔒";
    let mut rx_b = daemon_b.subscribe();

    let started = Instant::now();
    tokio::task::spawn_blocking(move || write_clipboard_text(payload))
        .await
        .unwrap()
        .unwrap();

    let synced_entry = timeout(Duration::from_secs(2), async {
        loop {
            if let SyncEvent::RemoteClipboardReceived(entry) = rx_b.recv().await.unwrap() {
                return entry;
            }
        }
    })
    .await
    .expect("Daemon B timed out waiting for E2EE clipboard payload via relay");
    let sync_elapsed = started.elapsed();

    assert_eq!(synced_entry.text, payload);
    assert_eq!(synced_entry.source_device_id, "win-sender-a");
    assert!(
        sync_elapsed < Duration::from_millis(100),
        "Cross-daemon E2EE sync exceeded 100ms redline: {sync_elapsed:?}"
    );
    eprintln!(
        "[Full-Stack Interop] Win32 Clipboard -> Daemon A -> Relay -> Daemon B decrypted in {:.2} ms",
        sync_elapsed.as_secs_f64() * 1000.0
    );

    // Run offline `tactinput_tsf` PipeClient + ImeSession + Direct2D renderer on a blocking thread
    // so Tokio workers continue serving Daemon B's Named Pipe concurrently.
    let pipe_b = daemon_b.pipe_name().to_string();
    let expected = payload.to_string();
    let render_ms = tokio::task::spawn_blocking(move || {
        let tsf_pipe = TsfPipeClient::with_timeout(&pipe_b, 1_000);
        assert!(tsf_pipe.ping().is_ok(), "TSF PipeClient Ping failed");

        let mut session = ImeSession::new(Arc::new(tsf_pipe));

        // 1. Trigger Ctrl+Shift+V to open the E2EE clipboard history floating popup over Named Pipe.
        let open_action = session.handle_key_down(
            VK_V,
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..KeyModifiers::default()
            },
        );
        assert!(open_action.eaten);
        assert_eq!(session.active_popup(), ActivePopup::Clipboard);

        let vm = match open_action.ui_command {
            UiCommand::ShowClipboard(vm) => vm,
            other => panic!("expected ShowClipboard UI command, got {other:?}"),
        };
        assert!(vm.daemon_online);
        assert_eq!(vm.sync_state, SyncConnectionState::RelayConnected);
        assert_eq!(vm.entries.len(), 1);
        assert_eq!(vm.entries[0].full_text, expected);

        // 2. Render the live E2EE clipboard popup via Direct2D at 150% DPI (144 DPI) and check zero clipping.
        let renderer = D2DRenderer::new().expect("Direct2D renderer init");
        let frame = renderer
            .render_clipboard_offscreen(&vm, 144.0)
            .expect("Direct2D offscreen clipboard popup render");
        assert!(frame.non_empty_pixel_count() > 0);
        assert!(frame.distinct_color_count() >= 4);
        frame
            .layout
            .assert_clean_layout()
            .expect("DirectWrite detected clipped or overlapping layout in E2EE clipboard popup");

        // 3. Press '1' to select and commit the synced remote clipboard item via TSF.
        let commit_action = session.handle_key_down(VK_1, KeyModifiers::default());
        assert!(commit_action.eaten);
        assert_eq!(
            commit_action.commit_text.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(commit_action.ui_command, UiCommand::Hide);
        assert_eq!(session.active_popup(), ActivePopup::None);

        frame.render_duration.as_secs_f64() * 1000.0
    })
    .await
    .unwrap();

    eprintln!(
        "[Full-Stack Interop] TSF Named Pipe Ctrl+Shift+V -> Direct2D 150% DPI ({render_ms:.2} ms) -> '1' commit verified exact plaintext!"
    );

    assert_eq!(daemon_a.outbound_packet_count(), 1);
    assert_eq!(daemon_b.inbound_packet_count(), 1);

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;

    // Confirm zero plaintext ever touched disk in either daemon's encrypted SQLite directory.
    assert_no_plaintext_on_disk(dir_a.path(), payload);
    assert_no_plaintext_on_disk(dir_b.path(), payload);
}

#[tokio::test]
async fn sensitive_clipboard_never_reaches_offline_tsf_clipboard_popup() {
    let _guard = acquire_clipboard_lock().await;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"tactinput-sensitive-interop-secret", b"sens-v1").unwrap();

    let mut cfg_a = DaemonConfig::new("win-sens-sender", keys.clone());
    cfg_a.pipe_name = unique_pipe_name("sens_sender");
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_a.watch_os_clipboard = true;
    cfg_a.write_remote_to_os_clipboard = false;

    let mut cfg_b = DaemonConfig::new("win-sens-receiver", keys);
    cfg_b.pipe_name = unique_pipe_name("sens_receiver");
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_b.watch_os_clipboard = false;
    cfg_b.write_remote_to_os_clipboard = false;

    let daemon_a = DaemonRuntime::start(cfg_a).await.unwrap();
    let daemon_b = DaemonRuntime::start(cfg_b).await.unwrap();
    assert!(
        daemon_a
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );
    assert!(
        daemon_b
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );

    tokio::task::spawn_blocking(|| {
        write_clipboard_text_excluded_from_monitor("SecretVaultPassword-Exclude-1")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 1
        })
        .await
    );

    tokio::task::spawn_blocking(|| {
        write_clipboard_text_with_history_flag("SecretVaultPassword-NoHist-2", false)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 2
        })
        .await
    );

    sleep(Duration::from_millis(100)).await;
    assert_eq!(daemon_a.outbound_packet_count(), 0);
    assert_eq!(daemon_b.inbound_packet_count(), 0);

    // Offline TSF popup on Daemon B must show daemon online with ZERO entries.
    let pipe_b = daemon_b.pipe_name().to_string();
    tokio::task::spawn_blocking(move || {
        let mut session = ImeSession::new(Arc::new(TsfPipeClient::with_timeout(&pipe_b, 1_000)));
        let open = session.handle_key_down(
            VK_V,
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..KeyModifiers::default()
            },
        );
        match open.ui_command {
            UiCommand::ShowClipboard(vm) => {
                assert!(vm.daemon_online);
                assert!(
                    vm.entries.is_empty(),
                    "Sensitive clipboard content must NEVER appear in TSF clipboard popup!"
                );
            }
            other => panic!("expected ShowClipboard UI command, got {other:?}"),
        }
    })
    .await
    .unwrap();

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;
}
