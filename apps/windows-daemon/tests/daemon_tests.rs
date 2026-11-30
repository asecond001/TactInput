//! Automated end-to-end verification tests for Milestone W1 (`windows-daemon`).
//!
//! Zero manual steps — exercises real Win32 Clipboard APIs (`AddClipboardFormatListener`,
//! `WM_CLIPBOARDUPDATE`, `SetClipboardData`, `EnumClipboardFormats`), real Windows Named
//! Pipes (`\\.\pipe\...`), real `tact-sync` E2EE encryption + encrypted SQLite storage,
//! in-process `relay-server`, and Win32 `K32GetProcessMemoryInfo` memory bounds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tact_core::crypto::derive_room_keys;
use tact_core::ipc::{IpcRequest, IpcResponse};
use tact_sync::{LanConfig, RelayClientConfig, RoutingPolicy, SyncEvent};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use windows_daemon::clipboard::{
    read_clipboard_text, write_clipboard_text, write_clipboard_text_excluded_from_monitor,
    write_clipboard_text_viewer_ignore, write_clipboard_text_with_cloud_flag,
    write_clipboard_text_with_history_flag,
};
use windows_daemon::pipe_server::PipeClient;
use windows_daemon::{current_process_memory, DaemonConfig, DaemonRuntime};

static TEST_SERIAL_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

async fn acquire_test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    TEST_SERIAL_LOCK.get_or_init(|| Mutex::new(())).lock().await
}

fn unique_pipe_name(tag: &str) -> String {
    let pid = std::process::id();
    let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(r"\\.\pipe\TactInputTest_{tag}_{pid}_{seq}")
}

fn loopback_lan_config() -> LanConfig {
    LanConfig {
        enabled: true,
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        discovery_enabled: false,
        static_peers: Vec::new(),
        ..LanConfig::default()
    }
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

#[tokio::test]
async fn dual_instance_lan_direct_e2ee_loopback_under_100ms() {
    let _guard = acquire_test_lock().await;

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let keys = derive_room_keys(b"w1-lan-direct-e2ee-secret", b"lan-test").unwrap();

    let mut cfg_a = DaemonConfig::new("win-daemon-lan-a", keys.clone());
    cfg_a.db_path = Some(dir_a.path().join("daemon_a.db"));
    cfg_a.pipe_name = unique_pipe_name("lan_a");
    cfg_a.routing = RoutingPolicy::LanOnly;
    cfg_a.lan = loopback_lan_config();
    cfg_a.watch_os_clipboard = true;
    cfg_a.write_remote_to_os_clipboard = false;

    let mut cfg_b = DaemonConfig::new("win-daemon-lan-b", keys);
    cfg_b.db_path = Some(dir_b.path().join("daemon_b.db"));
    cfg_b.pipe_name = unique_pipe_name("lan_b");
    cfg_b.routing = RoutingPolicy::LanOnly;
    cfg_b.lan = loopback_lan_config();
    cfg_b.watch_os_clipboard = false;
    cfg_b.write_remote_to_os_clipboard = false;

    let daemon_a = DaemonRuntime::start(cfg_a).await.unwrap();
    let daemon_b = DaemonRuntime::start(cfg_b).await.unwrap();

    let addr_a = daemon_a.lan_listen_addr().expect("LAN listener A");
    let addr_b = daemon_b.lan_listen_addr().expect("LAN listener B");
    assert_ne!(addr_a.port(), addr_b.port());
    daemon_a.add_lan_peer(addr_b);
    daemon_b.add_lan_peer(addr_a);

    // Connect a Named Pipe subscriber on Daemon B to verify real-time IPC streaming too.
    let mut sub_client = PipeClient::connect(daemon_b.pipe_name()).await.unwrap();
    let ack = sub_client
        .request(&IpcRequest::SubscribeUpdates)
        .await
        .unwrap();
    assert!(matches!(ack, IpcResponse::Ack { ok: true, .. }));

    let mut rx_b = daemon_b.subscribe();
    let payload = "你好 TactInput LAN Direct E2EE Loopback 2026!";

    let started = Instant::now();
    tokio::task::spawn_blocking(move || write_clipboard_text(payload))
        .await
        .unwrap()
        .unwrap();

    let event = timeout(Duration::from_secs(2), async {
        loop {
            match rx_b.recv().await.unwrap() {
                SyncEvent::RemoteClipboardReceived(entry) => return entry,
                SyncEvent::LocalClipboardSynced(_) | SyncEvent::RemoteUserDictMerged { .. } => {}
            }
        }
    })
    .await
    .expect("timed out waiting for LAN direct E2EE clipboard delivery");
    let elapsed = started.elapsed();

    assert_eq!(event.text, payload);
    assert_eq!(event.source_device_id, "win-daemon-lan-a");
    assert!(!event.is_local);
    assert!(
        elapsed < Duration::from_millis(100),
        "LAN direct Win32-clipboard E2EE round-trip exceeded 100ms redline: {elapsed:?}"
    );
    eprintln!(
        "[W1 Benchmark] LAN Direct Win32 Clipboard -> E2EE -> Daemon B decrypted in {:.2} ms",
        elapsed.as_secs_f64() * 1000.0
    );

    // Verify Named Pipe streaming push arrived on Daemon B.
    let pushed = timeout(Duration::from_secs(2), sub_client.recv())
        .await
        .expect("timed out waiting for Named Pipe ClipboardUpdated push")
        .unwrap();
    assert!(matches!(
        pushed,
        IpcResponse::ClipboardUpdated(ref entry) if entry.text == payload
    ));

    // Verify Named Pipe GetHistory on Daemon B returns the decrypted item.
    let mut query_client = PipeClient::connect(daemon_b.pipe_name()).await.unwrap();
    match query_client
        .request(&IpcRequest::GetHistory {
            limit: 10,
            offset: 0,
        })
        .await
        .unwrap()
    {
        IpcResponse::History { entries, total } => {
            assert_eq!(total, 1);
            assert_eq!(entries[0].text, payload);
        }
        other => panic!("unexpected IPC response: {other:?}"),
    }

    assert_eq!(daemon_a.outbound_packet_count(), 1);
    assert_eq!(daemon_b.inbound_packet_count(), 1);

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;

    // Verify zero plaintext ever touched SQLite files on disk (.db / -wal / -shm).
    for dir in [dir_a.path(), dir_b.path()] {
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            if path.is_file() {
                let raw = std::fs::read(&path).unwrap();
                assert!(
                    !raw.windows(payload.len())
                        .any(|window| window == payload.as_bytes()),
                    "plaintext clipboard leaked into database file {}",
                    path.display()
                );
            }
        }
    }
}

#[tokio::test]
async fn dual_instance_relay_e2ee_loopback_under_100ms() {
    let _guard = acquire_test_lock().await;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr());

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let keys = derive_room_keys(b"w1-relay-e2ee-secret", b"relay-test").unwrap();

    let mut cfg_a = DaemonConfig::new("win-daemon-relay-a", keys.clone());
    cfg_a.db_path = Some(dir_a.path().join("relay_a.db"));
    cfg_a.pipe_name = unique_pipe_name("relay_a");
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_a.watch_os_clipboard = true;
    cfg_a.write_remote_to_os_clipboard = false;

    let mut cfg_b = DaemonConfig::new("win-daemon-relay-b", keys);
    cfg_b.db_path = Some(dir_b.path().join("relay_b.db"));
    cfg_b.pipe_name = unique_pipe_name("relay_b");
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

    let mut rx_b = daemon_b.subscribe();
    let payload = "你好 TactInput Zero-Knowledge Relay E2EE!";

    let started = Instant::now();
    tokio::task::spawn_blocking(move || write_clipboard_text(payload))
        .await
        .unwrap()
        .unwrap();

    let entry = timeout(Duration::from_secs(2), async {
        loop {
            match rx_b.recv().await.unwrap() {
                SyncEvent::RemoteClipboardReceived(entry) => return entry,
                SyncEvent::LocalClipboardSynced(_) | SyncEvent::RemoteUserDictMerged { .. } => {}
            }
        }
    })
    .await
    .expect("timed out waiting for relay E2EE clipboard delivery");
    let elapsed = started.elapsed();

    assert_eq!(entry.text, payload);
    assert_eq!(entry.source_device_id, "win-daemon-relay-a");
    assert!(
        elapsed < Duration::from_millis(100),
        "Relay Win32-clipboard E2EE round-trip exceeded 100ms redline: {elapsed:?}"
    );
    eprintln!(
        "[W1 Benchmark] Zero-Knowledge Relay Win32 Clipboard -> E2EE -> Daemon B decrypted in {:.2} ms",
        elapsed.as_secs_f64() * 1000.0
    );

    let mut client_b = PipeClient::connect(daemon_b.pipe_name()).await.unwrap();
    match client_b.request(&IpcRequest::GetStatus).await.unwrap() {
        IpcResponse::Status(st) => {
            assert_eq!(st.inbound_packets, 1);
            assert_eq!(st.outbound_packets, 0);
            assert_eq!(st.history_count, 1);
        }
        other => panic!("unexpected GetStatus response: {other:?}"),
    }

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;
}

#[tokio::test]
async fn antiloop_suppresses_remote_clipboard_echo_with_zero_outbound_packets() {
    let _guard = acquire_test_lock().await;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"w1-antiloop-secret", b"antiloop-test").unwrap();

    // Daemon A simulates a remote peer pushing clipboard updates to Windows.
    let mut cfg_a = DaemonConfig::new("remote-peer-a", keys.clone());
    cfg_a.pipe_name = unique_pipe_name("antiloop_a");
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_a.watch_os_clipboard = false;
    cfg_a.write_remote_to_os_clipboard = false;

    // Daemon B is the live Windows daemon watching AND writing the real Win32 OS clipboard.
    let mut cfg_b = DaemonConfig::new("local-win-b", keys);
    cfg_b.pipe_name = unique_pipe_name("antiloop_b");
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_b.watch_os_clipboard = true;
    cfg_b.write_remote_to_os_clipboard = true;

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

    let remote_text = "remote-clipboard-echo-storm-must-stay-zero";
    let mut client_a = PipeClient::connect(daemon_a.pipe_name()).await.unwrap();
    let push_resp = client_a
        .request(&IpcRequest::PushClipboard {
            text: remote_text.to_string(),
        })
        .await
        .unwrap();
    assert!(matches!(push_resp, IpcResponse::Ack { ok: true, .. }));

    // Wait until Daemon B has applied the remote text to the real Windows OS clipboard
    // AND handled the resulting WM_CLIPBOARDUPDATE via the 2-second SHA-256 anti-loopback filter.
    let applied = wait_until(Duration::from_secs(3), || {
        daemon_b.metrics().remote_clipboard_applied >= 1
    })
    .await;
    assert!(
        applied,
        "Daemon B did not apply remote clipboard text to Windows clipboard"
    );

    let suppressed = wait_until(Duration::from_secs(3), || {
        daemon_b.metrics().antiloop_suppressed >= 1
    })
    .await;
    assert!(
        suppressed,
        "Expected real WM_CLIPBOARDUPDATE on Daemon B to be suppressed by 2s SHA-256 anti-loopback"
    );

    // Confirm the actual Windows OS clipboard contains the decrypted remote text.
    let os_text = tokio::task::spawn_blocking(read_clipboard_text)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(os_text.as_deref(), Some(remote_text));

    // Give the event loop extra time to surface any accidental loopback packet.
    sleep(Duration::from_millis(150)).await;

    assert_eq!(
        daemon_b.outbound_packet_count(),
        0,
        "Anti-loopback redline violated: Daemon B emitted outbound packet(s)!"
    );
    assert_eq!(
        daemon_a.inbound_packet_count(),
        0,
        "Daemon A received an echoed packet from Daemon B!"
    );

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;
}

#[tokio::test]
async fn sensitive_clipboard_formats_are_dropped_with_zero_db_and_zero_outbound() {
    let _guard = acquire_test_lock().await;

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_url = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"w1-sensitive-filter-secret", b"sensitive-test").unwrap();

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();

    let mut cfg_a = DaemonConfig::new("win-sensitive-a", keys.clone());
    cfg_a.db_path = Some(dir_a.path().join("sens_a.db"));
    cfg_a.pipe_name = unique_pipe_name("sens_a");
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_url));
    cfg_a.watch_os_clipboard = true;
    cfg_a.write_remote_to_os_clipboard = false;

    let mut cfg_b = DaemonConfig::new("win-sensitive-b", keys);
    cfg_b.db_path = Some(dir_b.path().join("sens_b.db"));
    cfg_b.pipe_name = unique_pipe_name("sens_b");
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

    // 1. ExcludeClipboardContentFromMonitorProcessing
    tokio::task::spawn_blocking(|| {
        write_clipboard_text_excluded_from_monitor("P@ssw0rd-ExcludeMonitor-1")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 1
        })
        .await,
        "ExcludeClipboardContentFromMonitorProcessing was not caught"
    );

    // 2. CanIncludeInClipboardHistory = 0
    tokio::task::spawn_blocking(|| {
        write_clipboard_text_with_history_flag("P@ssw0rd-NoHistory-2", false)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 2
        })
        .await,
        "CanIncludeInClipboardHistory=0 was not caught"
    );

    // 3. CanUploadClipboardContentToCloud = 0
    tokio::task::spawn_blocking(|| {
        write_clipboard_text_with_cloud_flag("P@ssw0rd-NoCloud-3", false)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 3
        })
        .await,
        "CanUploadClipboardContentToCloud=0 was not caught"
    );

    // 4. Legacy "Clipboard Viewer Ignore"
    tokio::task::spawn_blocking(|| write_clipboard_text_viewer_ignore("P@ssw0rd-ViewerIgnore-4"))
        .await
        .unwrap()
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || {
            daemon_a.metrics().sensitive_rejected >= 4
        })
        .await,
        "Clipboard Viewer Ignore was not caught"
    );

    sleep(Duration::from_millis(120)).await;

    assert_eq!(daemon_a.metrics().sensitive_rejected, 4);
    assert_eq!(
        daemon_a.engine().store().count().unwrap(),
        0,
        "Sensitive clipboard content must NEVER enter local DB!"
    );
    assert_eq!(
        daemon_a.outbound_packet_count(),
        0,
        "Sensitive clipboard content must NEVER produce outbound packets!"
    );
    assert_eq!(daemon_b.inbound_packet_count(), 0);
    assert_eq!(daemon_b.engine().store().count().unwrap(), 0);

    // 5. Positive control: CanIncludeInClipboardHistory = 1 IS permitted and syncs cleanly.
    let mut rx_b = daemon_b.subscribe();
    let allowed_text = "OrdinaryAllowedTextWithHistoryFlag1";
    tokio::task::spawn_blocking(move || write_clipboard_text_with_history_flag(allowed_text, true))
        .await
        .unwrap()
        .unwrap();

    let received = timeout(Duration::from_secs(2), async {
        loop {
            if let SyncEvent::RemoteClipboardReceived(entry) = rx_b.recv().await.unwrap() {
                return entry;
            }
        }
    })
    .await
    .expect("CanIncludeInClipboardHistory=1 should sync normally");
    assert_eq!(received.text, allowed_text);
    assert_eq!(daemon_a.outbound_packet_count(), 1);
    assert_eq!(daemon_b.engine().store().count().unwrap(), 1);

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    relay.shutdown().await;
}

#[tokio::test]
async fn named_pipe_1000_request_stress_test_zero_failures_and_memory_under_5mb() {
    let _guard = acquire_test_lock().await;

    let dir = tempfile::tempdir().unwrap();
    let keys = derive_room_keys(b"w1-pipe-stress-secret", b"pipe-stress").unwrap();

    let mut cfg = DaemonConfig::new("win-pipe-stress", keys);
    cfg.db_path = Some(dir.path().join("stress.db"));
    cfg.pipe_name = unique_pipe_name("stress");
    cfg.routing = RoutingPolicy::LanOnly;
    cfg.lan.enabled = false;
    cfg.max_history_entries = Some(64);
    cfg.watch_os_clipboard = false;
    cfg.write_remote_to_os_clipboard = false;

    let daemon = DaemonRuntime::start(cfg).await.unwrap();
    let pipe_name = daemon.pipe_name().to_string();

    // Warm up Tokio worker threads, Named Pipe buffers, and SQLite WAL pages before sampling memory.
    {
        let mut warm_handles = Vec::new();
        for w in 0..8usize {
            let pipe = pipe_name.clone();
            warm_handles.push(tokio::spawn(async move {
                let mut warm = PipeClient::connect(&pipe).await.unwrap();
                for i in 0..4usize {
                    assert!(matches!(
                        warm.request(&IpcRequest::Ping).await.unwrap(),
                        IpcResponse::Pong { .. }
                    ));
                    assert!(matches!(
                        warm.request(&IpcRequest::PushClipboard {
                            text: format!("warmup-{w}-{i}"),
                        })
                        .await
                        .unwrap(),
                        IpcResponse::Ack { ok: true, .. }
                    ));
                    assert!(matches!(
                        warm.request(&IpcRequest::GetHistory {
                            limit: 10,
                            offset: 0,
                        })
                        .await
                        .unwrap(),
                        IpcResponse::History { .. }
                    ));
                }
            }));
        }
        for h in warm_handles {
            h.await.unwrap();
        }
        let mut warm = PipeClient::connect(&pipe_name).await.unwrap();
        assert!(matches!(
            warm.request(&IpcRequest::ClearHistory).await.unwrap(),
            IpcResponse::Ack { ok: true, .. }
        ));
    }

    let mem_before = current_process_memory().expect("K32GetProcessMemoryInfo before stress");
    let started = Instant::now();

    // 1. Sequential phase: 200 requests exercising Ping, GetStatus, PushClipboard, GetHistory, GetEntry, DeleteEntry.
    let mut seq_client = PipeClient::connect(&pipe_name).await.unwrap();
    let mut seq_count = 0usize;
    for i in 0..40usize {
        assert!(matches!(
            seq_client.request(&IpcRequest::Ping).await.unwrap(),
            IpcResponse::Pong { .. }
        ));
        assert!(matches!(
            seq_client.request(&IpcRequest::GetStatus).await.unwrap(),
            IpcResponse::Status(_)
        ));
        assert!(matches!(
            seq_client
                .request(&IpcRequest::PushClipboard {
                    text: format!("seq-payload-{i}-你好"),
                })
                .await
                .unwrap(),
            IpcResponse::Ack { ok: true, .. }
        ));
        let entry_id = match seq_client
            .request(&IpcRequest::GetHistory {
                limit: 5,
                offset: 0,
            })
            .await
            .unwrap()
        {
            IpcResponse::History { entries, .. } => {
                assert!(!entries.is_empty());
                entries[0].id.clone()
            }
            other => panic!("unexpected GetHistory response: {other:?}"),
        };
        match seq_client
            .request(&IpcRequest::GetEntry { id: entry_id })
            .await
            .unwrap()
        {
            IpcResponse::Entry { entry } => assert!(entry.is_some()),
            other => panic!("unexpected GetEntry response: {other:?}"),
        }
        seq_count += 5;
    }
    assert_eq!(seq_count, 200);
    drop(seq_client);

    // 2. Concurrent phase: 8 simultaneous Named Pipe clients x 100 requests = 800 requests.
    let worker_count = 8usize;
    let reqs_per_worker = 100usize;
    let mut handles = Vec::with_capacity(worker_count);
    for worker_id in 0..worker_count {
        let pipe = pipe_name.clone();
        handles.push(tokio::spawn(async move {
            let mut client = PipeClient::connect(&pipe).await.unwrap();
            for j in 0..reqs_per_worker {
                let req = match j % 5 {
                    0 => IpcRequest::Ping,
                    1 => IpcRequest::GetStatus,
                    2 => IpcRequest::PushClipboard {
                        text: format!("worker-{worker_id}-item-{j}"),
                    },
                    3 => IpcRequest::GetHistory {
                        limit: 10,
                        offset: 0,
                    },
                    _ => IpcRequest::GetEntry {
                        id: "nonexistent-id-check".to_string(),
                    },
                };
                let resp = client.request(&req).await.unwrap();
                match (&req, &resp) {
                    (IpcRequest::Ping, IpcResponse::Pong { .. })
                    | (IpcRequest::GetStatus, IpcResponse::Status(_))
                    | (IpcRequest::PushClipboard { .. }, IpcResponse::Ack { ok: true, .. })
                    | (IpcRequest::GetHistory { .. }, IpcResponse::History { .. })
                    | (IpcRequest::GetEntry { .. }, IpcResponse::Entry { .. }) => {}
                    _ => panic!("mismatched response for {req:?}: {resp:?}"),
                }
            }
            reqs_per_worker
        }));
    }

    let concurrent_total: usize = timeout(Duration::from_secs(15), async {
        let mut sum = 0usize;
        for h in handles {
            sum += h.await.expect("concurrent pipe client task failed");
        }
        sum
    })
    .await
    .expect("Named Pipe stress test deadlocked / timed out!");

    let total_requests = seq_count + concurrent_total;
    assert_eq!(total_requests, 1_000);

    // Also verify DeleteEntry & ClearHistory cleanly over Named Pipe.
    {
        let mut cleanup = PipeClient::connect(&pipe_name).await.unwrap();
        if let IpcResponse::History { entries, .. } = cleanup
            .request(&IpcRequest::GetHistory {
                limit: 1,
                offset: 0,
            })
            .await
            .unwrap()
        {
            if let Some(first) = entries.first() {
                assert!(matches!(
                    cleanup
                        .request(&IpcRequest::DeleteEntry {
                            id: first.id.clone(),
                        })
                        .await
                        .unwrap(),
                    IpcResponse::Ack { ok: true, .. }
                ));
            }
        }
        assert!(matches!(
            cleanup.request(&IpcRequest::ClearHistory).await.unwrap(),
            IpcResponse::Ack { ok: true, .. }
        ));
    }

    let elapsed = started.elapsed();
    let mem_after = current_process_memory().expect("K32GetProcessMemoryInfo after stress");

    let private_delta = mem_after
        .private_usage_bytes
        .saturating_sub(mem_before.private_usage_bytes);
    let working_set_delta = mem_after
        .working_set_bytes
        .saturating_sub(mem_before.working_set_bytes);
    const MAX_ALLOWED_DELTA_BYTES: usize = 5 * 1024 * 1024;

    eprintln!(
        "[W1 Benchmark] Named Pipe 1,000-request stress test completed in {:.2} ms ({:.0} req/s) | \
         private delta: {:.1} KiB, working-set delta: {:.1} KiB (limit: 5120 KiB)",
        elapsed.as_secs_f64() * 1000.0,
        (total_requests as f64) / elapsed.as_secs_f64().max(1e-6),
        private_delta as f64 / 1024.0,
        working_set_delta as f64 / 1024.0,
    );

    assert!(
        daemon.metrics().pipe_requests_handled >= 1_000,
        "expected >= 1,000 recorded pipe requests, got {}",
        daemon.metrics().pipe_requests_handled
    );
    assert!(
        private_delta < MAX_ALLOWED_DELTA_BYTES,
        "Named Pipe stress test private memory delta {} bytes exceeded 5 MiB redline",
        private_delta
    );
    assert!(
        working_set_delta < MAX_ALLOWED_DELTA_BYTES,
        "Named Pipe stress test working-set delta {} bytes exceeded 5 MiB redline",
        working_set_delta
    );

    daemon.shutdown().await;
}

#[tokio::test]
async fn pause_resume_and_oversized_pipe_frame_rejection_preserve_server_health() {
    use tact_core::ipc::MAX_IPC_FRAME_BYTES;
    use tokio::io::AsyncWriteExt;
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_daemon::pipe_server::AsyncFrameReader;

    let _guard = acquire_test_lock().await;

    let keys = derive_room_keys(b"w1-pause-and-frame-test", b"pause").unwrap();
    let mut cfg = DaemonConfig::new("win-pause-test", keys);
    cfg.pipe_name = unique_pipe_name("pause_frame");
    cfg.routing = RoutingPolicy::LanOnly;
    cfg.lan.enabled = false;
    cfg.watch_os_clipboard = false;
    cfg.write_remote_to_os_clipboard = false;

    let daemon = DaemonRuntime::start(cfg).await.unwrap();
    let mut client = PipeClient::connect(daemon.pipe_name()).await.unwrap();

    // Pause blocks PushClipboard while GetStatus/Ping still succeed.
    daemon.set_paused(true);
    assert!(daemon.is_paused());
    assert!(matches!(
        client
            .request(&IpcRequest::PushClipboard {
                text: "blocked-while-paused".to_string(),
            })
            .await
            .unwrap(),
        IpcResponse::Ack {
            ok: false,
            message: Some(ref msg)
        } if msg == "sync_paused"
    ));
    assert_eq!(daemon.engine().store().count().unwrap(), 0);

    // Resume restores normal PushClipboard persistence.
    daemon.set_paused(false);
    assert!(matches!(
        client
            .request(&IpcRequest::PushClipboard {
                text: "allowed-after-resume".to_string(),
            })
            .await
            .unwrap(),
        IpcResponse::Ack { ok: true, .. }
    ));
    assert_eq!(daemon.engine().store().count().unwrap(), 1);

    // Send a raw oversized frame header (> MAX_IPC_FRAME_BYTES) and verify clean 413 error.
    let mut raw_pipe = ClientOptions::new().open(daemon.pipe_name()).unwrap();
    let bad_len = ((MAX_IPC_FRAME_BYTES as u32) + 128).to_be_bytes();
    raw_pipe.write_all(&bad_len).await.unwrap();
    raw_pipe.flush().await.unwrap();
    let mut raw_reader = AsyncFrameReader::new();
    let err_resp: IpcResponse = raw_reader.read_frame(&mut raw_pipe).await.unwrap().unwrap();
    assert!(matches!(err_resp, IpcResponse::Error { code: 413, .. }));
    drop(raw_pipe);

    // Existing/new healthy clients continue operating normally after bad client disconnects.
    assert!(matches!(
        client.request(&IpcRequest::Ping).await.unwrap(),
        IpcResponse::Pong { .. }
    ));

    daemon.shutdown().await;
}

#[tokio::test]
async fn tray_controller_lifecycle_starts_updates_and_shuts_down_cleanly() {
    use tact_core::ipc::{SyncConnectionState, SyncStatus};
    use tokio::sync::mpsc;
    use windows_daemon::tray::{TrayCommand, TrayController, TrayDisplayState};

    let _guard = acquire_test_lock().await;

    let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel::<TrayCommand>();
    let status = SyncStatus {
        device_id: "tray-test".to_string(),
        room_id: "room-test".to_string(),
        state: SyncConnectionState::RelayConnected,
        connected_peers: 1,
        history_count: 3,
        last_sync_at_ms: Some(1_700_000_000_000),
        outbound_packets: 1,
        inbound_packets: 2,
    };
    let initial = TrayDisplayState::from_sync_status(&status, false);
    let mut tray = TrayController::start(initial, cmd_tx).unwrap();
    tray.update_state(TrayDisplayState::from_sync_status(&status, true));
    tokio::task::spawn_blocking(move || tray.shutdown())
        .await
        .unwrap();
}

#[tokio::test]
async fn named_shutdown_event_gracefully_terminates_daemon_runtime_and_binary() {
    use windows_daemon::signal_shutdown_event;

    let _guard = acquire_test_lock().await;
    let pid = std::process::id();
    let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);

    // 1. Signaling a non-existent named event returns Ok(false).
    let missing_event = format!(r"Local\TactInputTestMissing_{pid}_{seq}");
    assert!(!signal_shutdown_event(&missing_event).unwrap());

    // 2. In-process DaemonRuntime exits cleanly when its Win32 named shutdown event is signaled.
    let runtime_event = format!(r"Local\TactInputTestShutdownRt_{pid}_{seq}");
    let keys = derive_room_keys(b"w1-shutdown-event-test", b"shutdown").unwrap();
    let mut cfg = DaemonConfig::new("win-shutdown-rt", keys);
    cfg.pipe_name = unique_pipe_name("shutdown_rt");
    cfg.routing = RoutingPolicy::LanOnly;
    cfg.lan.enabled = false;
    cfg.watch_os_clipboard = false;
    cfg.write_remote_to_os_clipboard = false;
    cfg.shutdown_event_name = Some(runtime_event.clone());

    let daemon = DaemonRuntime::start(cfg).await.unwrap();
    let rt_pipe = daemon.pipe_name().to_string();

    let mut rt_client = PipeClient::connect(&rt_pipe).await.unwrap();
    assert!(matches!(
        rt_client.request(&IpcRequest::Ping).await.unwrap(),
        IpcResponse::Pong { .. }
    ));
    drop(rt_client);

    let runner = tokio::spawn(async move {
        daemon.run_until_shutdown().await;
    });

    assert!(signal_shutdown_event(&runtime_event).unwrap());
    timeout(Duration::from_secs(3), runner)
        .await
        .expect("DaemonRuntime did not shut down after Win32 named event was signaled")
        .expect("DaemonRuntime shutdown task panicked");

    // 3. Real compiled `tactinput-daemon.exe --headless` binary exits cleanly with code 0.
    let bin_event = format!(r"Local\TactInputTestShutdownBin_{pid}_{seq}");
    let bin_pipe = unique_pipe_name("shutdown_bin");
    let bin_path = env!("CARGO_BIN_EXE_tactinput-daemon");

    let mut child = std::process::Command::new(bin_path)
        .args([
            "--headless",
            "--pipe",
            &bin_pipe,
            "--shutdown-event",
            &bin_event,
            "--db",
            ":memory:",
            "--routing",
            "lan-only",
            "--no-lan-discovery",
            "--secret",
            "shutdown-bin-test-secret",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("failed to spawn tactinput-daemon binary");

    // Wait until the daemon binary is serving its Named Pipe (and has registered its shutdown event).
    let mut bin_client = PipeClient::connect_with_timeout(&bin_pipe, Duration::from_secs(5))
        .await
        .expect("tactinput-daemon binary did not open its Named Pipe");
    assert!(matches!(
        bin_client.request(&IpcRequest::Ping).await.unwrap(),
        IpcResponse::Pong { .. }
    ));
    drop(bin_client);

    assert!(
        signal_shutdown_event(&bin_event).unwrap(),
        "expected tactinput-daemon binary to own named shutdown event {bin_event}"
    );

    let exit_status = timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || child.wait()),
    )
    .await
    .expect("tactinput-daemon binary did not exit within 5s after shutdown event")
    .unwrap()
    .unwrap();

    assert_eq!(
        exit_status.code(),
        Some(0),
        "tactinput-daemon binary must exit cleanly with exit code 0 on shutdown event"
    );
}

#[tokio::test]
async fn default_config_and_data_dir_roundtrip_starts_daemon_cleanly() {
    use clap::Parser;
    use windows_daemon::config::{CliArgs, FileConfig, RoutingArg};

    let _guard = acquire_test_lock().await;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("TactInput").join("data");
    let cfg_path = data_dir.join("config.json");
    let pipe_name = unique_pipe_name("default_cfg");

    let file_cfg = FileConfig {
        device_id: Some("win-shared-cfg-test".to_string()),
        pipe: Some(pipe_name.clone()),
        secret: Some("shared-app-daemon-secret-2026".to_string()),
        room: Some("desktop-sync".to_string()),
        routing: Some(RoutingArg::LanOnly),
        no_lan_discovery: Some(true),
        headless: Some(true),
        ..FileConfig::default()
    };
    file_cfg.save(&cfg_path).unwrap();

    // Parse CLI with NO --config and NO --db -> auto-loads <data_dir>/config.json and defaults DB to <data_dir>/clipboard.db.
    let cli = CliArgs::try_parse_from(["tactinput-daemon", "--shutdown-event", "none"]).unwrap();
    let mut resolved = cli.resolve_with_data_dir(&data_dir).unwrap();
    assert_eq!(
        resolved.loaded_config_path.as_deref(),
        Some(cfg_path.as_path())
    );
    assert_eq!(
        resolved.daemon.db_path.as_deref(),
        Some(data_dir.join("clipboard.db").as_path())
    );
    assert!(resolved.daemon.shutdown_event_name.is_none());

    resolved.daemon.watch_os_clipboard = false;
    resolved.daemon.write_remote_to_os_clipboard = false;

    let daemon = DaemonRuntime::start(resolved.daemon).await.unwrap();
    let secret_payload = "SharedDataDirEncryptedPayload-XYZ987";

    let mut client = PipeClient::connect(&pipe_name).await.unwrap();
    assert!(matches!(
        client
            .request(&IpcRequest::PushClipboard {
                text: secret_payload.to_string(),
            })
            .await
            .unwrap(),
        IpcResponse::Ack { ok: true, .. }
    ));
    drop(client);
    daemon.shutdown().await;

    let db_file = data_dir.join("clipboard.db");
    assert!(
        db_file.is_file(),
        "expected default encrypted clipboard.db to exist"
    );
    for entry in std::fs::read_dir(&data_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) != Some("config.json") {
            let raw = std::fs::read(&path).unwrap();
            assert!(
                !raw.windows(secret_payload.len())
                    .any(|w| w == secret_payload.as_bytes()),
                "plaintext leaked into {}",
                path.display()
            );
        }
    }
}
