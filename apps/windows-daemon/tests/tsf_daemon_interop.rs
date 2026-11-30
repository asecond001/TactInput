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

#[tokio::test]
async fn dual_daemon_e2ee_personal_user_dict_sync_and_rank_one() {
    use tact_core::ime::{InputEngine, PinyinEngineV2};
    use tact_core::ipc::{IpcRequest, IpcResponse};
    use windows_daemon::pipe_server::PipeClient as DaemonPipeClient;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"interop-user-dict-e2ee-room", b"").unwrap();

    let mut cfg_a = DaemonConfig::new("win-ime-a", keys.clone());
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&base));
    cfg_a.pipe_name = unique_pipe_name("userdict-a");
    cfg_a.watch_os_clipboard = false;
    cfg_a.write_remote_to_os_clipboard = false;

    let mut cfg_b = DaemonConfig::new("win-ime-b", keys);
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&base));
    cfg_b.pipe_name = unique_pipe_name("userdict-b");
    cfg_b.watch_os_clipboard = false;
    cfg_b.write_remote_to_os_clipboard = false;

    let daemon_a = DaemonRuntime::start(cfg_a).await.unwrap();
    let daemon_b = DaemonRuntime::start(cfg_b).await.unwrap();
    assert!(
        wait_until(Duration::from_secs(3), || {
            daemon_a.status().state == SyncConnectionState::RelayConnected
                && daemon_b.status().state == SyncConnectionState::RelayConnected
        })
        .await
    );

    let mut rx_b = daemon_b.subscribe();
    let mut client_a = DaemonPipeClient::connect(daemon_a.pipe_name())
        .await
        .unwrap();
    let ack = client_a
        .request(&IpcRequest::RecordImeCommit {
            text: "芙宁娜".to_string(),
            syllables: "fu ning na".to_string(),
            pinyin_code: "funingna".to_string(),
            committed_at_ms: 1_700_000_000_000,
        })
        .await
        .unwrap();
    assert!(matches!(ack, IpcResponse::Ack { ok: true, .. }));

    let merged = timeout(Duration::from_secs(3), async {
        loop {
            if let SyncEvent::RemoteUserDictMerged { count, version } = rx_b.recv().await.unwrap() {
                return (count, version);
            }
        }
    })
    .await
    .expect("Daemon B timed out waiting for E2EE RemoteUserDictMerged");
    assert_eq!(merged, (1, 1));

    let mut client_b = DaemonPipeClient::connect(daemon_b.pipe_name())
        .await
        .unwrap();
    let resp = client_b
        .request(&IpcRequest::QueryUserDictDelta {
            since_version: 0,
            limit: 64,
        })
        .await
        .unwrap();
    let delta = match resp {
        IpcResponse::UserDictDelta(d) => d,
        other => panic!("unexpected response from Daemon B: {other:?}"),
    };
    assert_eq!(delta.entries.len(), 1);
    assert_eq!(delta.entries[0].text, "芙宁娜");

    let mut peer_engine = PinyinEngineV2::new_builtin();
    assert_eq!(peer_engine.merge_user_dict_delta(&delta), 1);
    peer_engine.set_preedit("funingna");
    assert_eq!(peer_engine.context().candidates[0].text, "芙宁娜");

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;
}

#[tokio::test]
async fn named_pipe_1000_ime_commit_and_delta_stress_test() {
    use tact_core::ipc::{IpcRequest, IpcResponse};
    use windows_daemon::current_process_memory;
    use windows_daemon::pipe_server::PipeClient as DaemonPipeClient;

    let keys = derive_room_keys(b"pipe-userdict-stress-room", b"").unwrap();
    let mut cfg = DaemonConfig::new("win-ime-stress", keys);
    cfg.routing = RoutingPolicy::LanOnly;
    cfg.lan.enabled = false;
    cfg.pipe_name = unique_pipe_name("userdict-stress");
    cfg.watch_os_clipboard = false;
    cfg.write_remote_to_os_clipboard = false;

    let daemon = DaemonRuntime::start(cfg).await.unwrap();
    let mut client = DaemonPipeClient::connect(daemon.pipe_name()).await.unwrap();

    // Warm up SQLite / Tokio / Named Pipe allocations before measuring delta.
    for i in 0..10u64 {
        let resp = client
            .request(&IpcRequest::RecordImeCommit {
                text: format!("词条{i}"),
                syllables: "ci tiao".to_string(),
                pinyin_code: "citiao".to_string(),
                committed_at_ms: 1_700_000_000_000 + i,
            })
            .await
            .unwrap();
        assert!(matches!(resp, IpcResponse::Ack { ok: true, .. }));
    }
    let _ = client
        .request(&IpcRequest::QueryUserDictDelta {
            since_version: 0,
            limit: 64,
        })
        .await
        .unwrap();

    let mem_before = current_process_memory().expect("K32GetProcessMemoryInfo before stress");
    let mut last_ver = 0u64;
    for i in 0..1000u64 {
        let word_idx = i % 32;
        let commit_resp = client
            .request(&IpcRequest::RecordImeCommit {
                text: format!("热词{word_idx}"),
                syllables: "re ci".to_string(),
                pinyin_code: "reci".to_string(),
                committed_at_ms: 1_700_000_010_000 + i,
            })
            .await
            .unwrap();
        assert!(matches!(commit_resp, IpcResponse::Ack { ok: true, .. }));

        let delta_resp = client
            .request(&IpcRequest::QueryUserDictDelta {
                since_version: last_ver,
                limit: 32,
            })
            .await
            .unwrap();
        match delta_resp {
            IpcResponse::UserDictDelta(d) => {
                assert!(d.current_version >= last_ver);
                last_ver = d.current_version;
            }
            other => panic!("unexpected delta response: {other:?}"),
        }
    }
    let mem_after = current_process_memory().expect("K32GetProcessMemoryInfo after stress");
    let delta_bytes = mem_after
        .private_usage_bytes
        .saturating_sub(mem_before.private_usage_bytes);
    assert!(
        delta_bytes < 5 * 1024 * 1024,
        "1000-iteration IME Named Pipe stress exceeded 5 MiB memory delta: {delta_bytes} bytes"
    );

    daemon.shutdown().await;
}
