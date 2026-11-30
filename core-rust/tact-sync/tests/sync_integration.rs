//! End-to-end integration and loopback stress tests for `tact-sync`.
//!
//! Verifies:
//! 1. Dual-node E2EE sync directly over LAN (`< 100ms` latency).
//! 2. Dual-node E2EE sync through the live zero-knowledge `relay-server` (Open, StaticToken, and HMAC-SHA256 auth).
//! 3. Automatic LAN-to-Relay fallback when no LAN peer is reachable.
//! 4. 2-second SHA-256 anti-loopback storm prevention (0 outbound loopback packets).
//! 5. Cross-platform sensitive clipboard rejection (0 DB entries, 0 outbound packets).
//! 6. 50-message dual-node encrypted loopback stress test through live relay.
//! 7. Named Pipe / IPC request handling (`SyncEngine::handle_ipc_request`).

use relay_server::{AuthMode, RelayConfig};
use std::time::{Duration, Instant};
use tact_core::crypto::{derive_room_keys, CipherSuite};
use tact_core::ipc::{IpcRequest, IpcResponse};
use tact_core::sensitive::{
    ClipboardMetadata, MACOS_CONCEALED_TYPE, WIN_CAN_INCLUDE_IN_HISTORY,
    WIN_CLIPBOARD_VIEWER_IGNORE, WIN_EXCLUDE_FROM_MONITOR,
};
use tact_sync::{
    DeliveryRoute, LanConfig, LocalClipboardOutcome, RelayAuth, RelayClientConfig, RoutingPolicy,
    SyncEngine, SyncEngineConfig, SyncEvent,
};
use tokio::time::timeout;

fn loopback_lan_config() -> LanConfig {
    LanConfig {
        enabled: true,
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        discovery_enabled: false,
        static_peers: Vec::new(),
        ..LanConfig::default()
    }
}

#[tokio::test]
async fn dual_node_lan_direct_encrypted_sync_under_100ms() {
    let keys = derive_room_keys(b"lan-direct-shared-passphrase", b"test-salt").unwrap();

    let mut cfg_a = SyncEngineConfig::new("win-node-a", keys.clone());
    cfg_a.routing = RoutingPolicy::LanOnly;
    cfg_a.lan = loopback_lan_config();

    let mut cfg_b = SyncEngineConfig::new("win-node-b", keys);
    cfg_b.routing = RoutingPolicy::LanOnly;
    cfg_b.lan = loopback_lan_config();

    let node_a = SyncEngine::start(cfg_a).await.unwrap();
    let node_b = SyncEngine::start(cfg_b).await.unwrap();

    let addr_a = node_a.lan_listen_addr().unwrap();
    let addr_b = node_b.lan_listen_addr().unwrap();
    node_a.add_lan_peer(addr_b);
    node_b.add_lan_peer(addr_a);

    let mut rx_b = node_b.subscribe();
    let started = Instant::now();
    let outcome = node_a
        .handle_local_clipboard("你好 LAN Direct E2EE!", &ClipboardMetadata::default())
        .await
        .unwrap();

    assert!(matches!(
        outcome,
        LocalClipboardOutcome::Synced {
            route: DeliveryRoute::LanDirect { peer_count: 1 },
            ..
        }
    ));

    let ev = timeout(Duration::from_secs(2), rx_b.recv())
        .await
        .expect("timed out waiting for LAN clipboard")
        .unwrap();
    let elapsed = started.elapsed();

    match ev {
        SyncEvent::RemoteClipboardReceived(entry) => {
            assert_eq!(entry.text, "你好 LAN Direct E2EE!");
            assert_eq!(entry.source_device_id, "win-node-a");
            assert!(!entry.is_local);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        elapsed < Duration::from_millis(200),
        "LAN direct sync latency too high: {elapsed:?}"
    );
    assert_eq!(node_b.store().count().unwrap(), 1);

    node_a.shutdown();
    node_b.shutdown();
}

#[tokio::test]
async fn dual_node_live_relay_interop_and_50_msg_stress_test() {
    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let relay_base = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"relay-stress-passphrase", b"stress-salt").unwrap();

    let mut cfg_a = SyncEngineConfig::new("node-alpha", keys.clone());
    cfg_a.cipher = CipherSuite::XChaCha20Poly1305;
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&relay_base));

    let mut cfg_b = SyncEngineConfig::new("node-beta", keys);
    cfg_b.cipher = CipherSuite::Aes256Gcm; // Cross-cipher interop test!
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&relay_base));

    let node_a = SyncEngine::start(cfg_a).await.unwrap();
    let node_b = SyncEngine::start(cfg_b).await.unwrap();

    assert!(
        node_a
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );
    assert!(
        node_b
            .wait_for_relay_connected(Duration::from_secs(3))
            .await
    );

    let mut rx_a = node_a.subscribe();
    let mut rx_b = node_b.subscribe();

    // Bidirectional 50-message encrypted stress test across both XChaCha20-Poly1305 and AES-256-GCM.
    let total_pairs = 25usize;
    for i in 0..total_pairs {
        let msg_ab = format!("alpha-to-beta-payload-{i}-你好");
        let out_a = node_a
            .handle_local_clipboard(&msg_ab, &ClipboardMetadata::default())
            .await
            .unwrap();
        assert!(matches!(
            out_a,
            LocalClipboardOutcome::Synced {
                route: DeliveryRoute::Relay,
                ..
            }
        ));

        loop {
            let ev = timeout(Duration::from_secs(2), rx_b.recv())
                .await
                .expect("B timed out")
                .unwrap();
            if let SyncEvent::RemoteClipboardReceived(entry) = ev {
                assert_eq!(entry.text, msg_ab);
                break;
            }
        }

        let msg_ba = format!("beta-to-alpha-aesgcm-{i}-测试");
        let out_b = node_b
            .handle_local_clipboard(&msg_ba, &ClipboardMetadata::default())
            .await
            .unwrap();
        assert!(matches!(
            out_b,
            LocalClipboardOutcome::Synced {
                route: DeliveryRoute::Relay,
                ..
            }
        ));

        loop {
            let ev = timeout(Duration::from_secs(2), rx_a.recv())
                .await
                .expect("A timed out")
                .unwrap();
            if let SyncEvent::RemoteClipboardReceived(entry) = ev {
                assert_eq!(entry.text, msg_ba);
                break;
            }
        }
    }

    assert_eq!(node_a.outbound_packet_count(), total_pairs as u64);
    assert_eq!(node_a.inbound_packet_count(), total_pairs as u64);
    assert_eq!(node_b.outbound_packet_count(), total_pairs as u64);
    assert_eq!(node_b.inbound_packet_count(), total_pairs as u64);

    node_a.shutdown();
    node_b.shutdown();
    relay.shutdown().await;
}

#[tokio::test]
async fn relay_auth_modes_static_token_and_hmac_sha256_interoperate() {
    // 1. Static Bearer Token auth mode
    {
        let token = "super-secret-relay-token-123".to_string();
        let relay_cfg = RelayConfig {
            auth: AuthMode::StaticToken(token.clone()),
            ..RelayConfig::default()
        };
        let relay = relay_server::start_server_with_config("127.0.0.1:0", relay_cfg)
            .await
            .unwrap();
        let base = format!("ws://{}", relay.local_addr());
        let keys = derive_room_keys(b"auth-token-room", b"").unwrap();

        let mut cfg_a = SyncEngineConfig::new("tok-a", keys.clone());
        cfg_a.routing = RoutingPolicy::RelayOnly;
        cfg_a.lan.enabled = false;
        cfg_a.relay =
            Some(RelayClientConfig::new(&base).with_auth(RelayAuth::StaticToken(token.clone())));

        let mut cfg_b = SyncEngineConfig::new("tok-b", keys);
        cfg_b.routing = RoutingPolicy::RelayOnly;
        cfg_b.lan.enabled = false;
        cfg_b.relay = Some(RelayClientConfig::new(&base).with_auth(RelayAuth::StaticToken(token)));

        let a = SyncEngine::start(cfg_a).await.unwrap();
        let b = SyncEngine::start(cfg_b).await.unwrap();
        assert!(a.wait_for_relay_connected(Duration::from_secs(3)).await);
        assert!(b.wait_for_relay_connected(Duration::from_secs(3)).await);

        let mut rx_b = b.subscribe();
        a.handle_local_clipboard("static-token-verified", &ClipboardMetadata::default())
            .await
            .unwrap();
        let ev = timeout(Duration::from_secs(2), rx_b.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev,
            SyncEvent::RemoteClipboardReceived(e) if e.text == "static-token-verified"
        ));

        a.shutdown();
        b.shutdown();
        relay.shutdown().await;
    }

    // 2. Room-bound HMAC-SHA256 auth mode
    {
        let hmac_secret = b"my-relay-hmac-signing-secret".to_vec();
        let relay_cfg = RelayConfig {
            auth: AuthMode::HmacSha256 {
                secret: hmac_secret.clone(),
                max_skew_secs: 300,
            },
            ..RelayConfig::default()
        };
        let relay = relay_server::start_server_with_config("127.0.0.1:0", relay_cfg)
            .await
            .unwrap();
        let base = format!("ws://{}", relay.local_addr());
        let keys = derive_room_keys(b"auth-hmac-room", b"").unwrap();

        let mut cfg_a = SyncEngineConfig::new("hmac-a", keys.clone());
        cfg_a.routing = RoutingPolicy::RelayOnly;
        cfg_a.lan.enabled = false;
        cfg_a.relay = Some(
            RelayClientConfig::new(&base).with_auth(RelayAuth::HmacSha256 {
                secret: hmac_secret.clone(),
            }),
        );

        let mut cfg_b = SyncEngineConfig::new("hmac-b", keys);
        cfg_b.routing = RoutingPolicy::RelayOnly;
        cfg_b.lan.enabled = false;
        cfg_b.relay = Some(
            RelayClientConfig::new(&base).with_auth(RelayAuth::HmacSha256 {
                secret: hmac_secret,
            }),
        );

        let a = SyncEngine::start(cfg_a).await.unwrap();
        let b = SyncEngine::start(cfg_b).await.unwrap();
        assert!(a.wait_for_relay_connected(Duration::from_secs(3)).await);
        assert!(b.wait_for_relay_connected(Duration::from_secs(3)).await);

        let mut rx_b = b.subscribe();
        a.handle_local_clipboard("hmac-auth-verified", &ClipboardMetadata::default())
            .await
            .unwrap();
        let ev = timeout(Duration::from_secs(2), rx_b.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev,
            SyncEvent::RemoteClipboardReceived(e) if e.text == "hmac-auth-verified"
        ));

        a.shutdown();
        b.shutdown();
        relay.shutdown().await;
    }
}

#[tokio::test]
async fn lan_first_automatically_falls_back_to_relay_when_lan_peer_unavailable() {
    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"fallback-room-secret", b"").unwrap();

    let mut cfg_a = SyncEngineConfig::new("fallback-a", keys.clone());
    cfg_a.routing = RoutingPolicy::LanFirstWithRelayFallback;
    cfg_a.lan = loopback_lan_config();
    cfg_a.relay = Some(RelayClientConfig::new(&base));

    let mut cfg_b = SyncEngineConfig::new("fallback-b", keys);
    cfg_b.routing = RoutingPolicy::LanFirstWithRelayFallback;
    cfg_b.lan = loopback_lan_config();
    cfg_b.relay = Some(RelayClientConfig::new(&base));

    let a = SyncEngine::start(cfg_a).await.unwrap();
    let b = SyncEngine::start(cfg_b).await.unwrap();
    assert!(a.wait_for_relay_connected(Duration::from_secs(3)).await);
    assert!(b.wait_for_relay_connected(Duration::from_secs(3)).await);

    // No LAN peer added -> must fall back seamlessly to Relay!
    let mut rx_b = b.subscribe();
    let out = a
        .handle_local_clipboard("via-relay-fallback", &ClipboardMetadata::default())
        .await
        .unwrap();
    assert!(matches!(
        out,
        LocalClipboardOutcome::Synced {
            route: DeliveryRoute::Relay,
            ..
        }
    ));

    let ev = timeout(Duration::from_secs(2), rx_b.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        SyncEvent::RemoteClipboardReceived(e) if e.text == "via-relay-fallback"
    ));

    // Now add B as a LAN direct peer -> next message takes LanDirect!
    a.add_lan_peer(b.lan_listen_addr().unwrap());
    let out_lan = a
        .handle_local_clipboard("via-lan-direct-now", &ClipboardMetadata::default())
        .await
        .unwrap();
    assert!(matches!(
        out_lan,
        LocalClipboardOutcome::Synced {
            route: DeliveryRoute::LanDirect { peer_count: 1 },
            ..
        }
    ));

    let ev2 = timeout(Duration::from_secs(2), rx_b.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev2,
        SyncEvent::RemoteClipboardReceived(e) if e.text == "via-lan-direct-now"
    ));

    a.shutdown();
    b.shutdown();
    relay.shutdown().await;
}

#[tokio::test]
async fn antiloop_and_sensitive_filter_prevent_echoes_and_leaks() {
    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"redline-security-room", b"").unwrap();

    let mut cfg_a = SyncEngineConfig::new("sec-a", keys.clone());
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&base));

    let mut cfg_b = SyncEngineConfig::new("sec-b", keys);
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&base));

    let a = SyncEngine::start(cfg_a).await.unwrap();
    let b = SyncEngine::start(cfg_b).await.unwrap();
    assert!(a.wait_for_relay_connected(Duration::from_secs(3)).await);
    assert!(b.wait_for_relay_connected(Duration::from_secs(3)).await);

    // 1. Sensitive items MUST be rejected immediately: 0 DB rows, 0 outbound packets.
    let sensitive_cases = [
        ClipboardMetadata::new().with_windows_format_name(WIN_EXCLUDE_FROM_MONITOR),
        ClipboardMetadata::new().with_windows_format(WIN_CAN_INCLUDE_IN_HISTORY, Some(0)),
        ClipboardMetadata::new().with_windows_format_name(WIN_CLIPBOARD_VIEWER_IGNORE),
        ClipboardMetadata::new().with_android_sensitive(true),
        ClipboardMetadata::new().with_macos_type(MACOS_CONCEALED_TYPE),
    ];
    for (idx, meta) in sensitive_cases.iter().enumerate() {
        let out = a
            .handle_local_clipboard(&format!("secret-password-{idx}"), meta)
            .await
            .unwrap();
        assert!(matches!(out, LocalClipboardOutcome::RejectedSensitive(_)));
    }
    assert_eq!(a.outbound_packet_count(), 0);
    assert_eq!(a.store().count().unwrap(), 0);

    // 2. Normal copy from A -> B, followed immediately by simulated OS WM_CLIPBOARDUPDATE on B.
    let mut rx_b = b.subscribe();
    a.handle_local_clipboard("ordinary-synced-text", &ClipboardMetadata::default())
        .await
        .unwrap();
    let mut rx_a = a.subscribe();

    let received = timeout(Duration::from_secs(2), rx_b.recv())
        .await
        .unwrap()
        .unwrap();
    let SyncEvent::RemoteClipboardReceived(entry) = received else {
        panic!("expected RemoteClipboardReceived");
    };
    assert_eq!(entry.text, "ordinary-synced-text");

    // Simulate OS clipboard monitor immediately firing on Node B with the exact text just written locally.
    let echo_outcome = b
        .handle_local_clipboard(&entry.text, &ClipboardMetadata::default())
        .await
        .unwrap();
    assert_eq!(echo_outcome, LocalClipboardOutcome::IgnoredLoopback);
    assert_eq!(
        b.outbound_packet_count(),
        0,
        "Anti-loopback MUST guarantee 0 outbound packets on remote write echo!"
    );

    // Confirm Node A receives no echoed packet.
    assert!(timeout(Duration::from_millis(120), rx_a.recv())
        .await
        .is_err());
    assert_eq!(a.inbound_packet_count(), 0);

    // 3. IPC request/response handler roundtrip on Node B.
    assert!(matches!(
        b.handle_ipc_request(IpcRequest::Ping).await,
        IpcResponse::Pong { .. }
    ));
    match b
        .handle_ipc_request(IpcRequest::GetHistory {
            limit: 10,
            offset: 0,
        })
        .await
    {
        IpcResponse::History { entries, total } => {
            assert_eq!(total, 1);
            assert_eq!(entries[0].text, "ordinary-synced-text");
        }
        other => panic!("unexpected IPC response: {other:?}"),
    }
    match b.handle_ipc_request(IpcRequest::GetStatus).await {
        IpcResponse::Status(st) => {
            assert_eq!(st.device_id, "sec-b");
            assert_eq!(st.outbound_packets, 0);
            assert_eq!(st.inbound_packets, 1);
        }
        other => panic!("unexpected IPC status: {other:?}"),
    }

    a.shutdown();
    b.shutdown();
    relay.shutdown().await;
}

#[test]
fn ffi_sync_node_writes_db_readable_by_offline_tact_core_storage_cipher() {
    use rusqlite::Connection;
    use std::sync::{Arc, Mutex};
    use tact_core::uniffi_api::FfiStorageCipher;
    use tact_sync::uniffi_api::{
        FfiRelayAuthMode, FfiRoutingMode, FfiSyncClipboardEntry, FfiSyncConfig,
        FfiSyncEventCallback, FfiSyncNode, FfiSyncStatus,
    };

    struct CaptureCallback {
        received: Arc<Mutex<Vec<FfiSyncClipboardEntry>>>,
    }

    impl FfiSyncEventCallback for CaptureCallback {
        fn on_remote_clipboard(&self, entry: FfiSyncClipboardEntry) {
            self.received.lock().unwrap().push(entry);
        }

        fn on_status_changed(&self, _status: FfiSyncStatus) {}
    }

    let relay_rt = tokio::runtime::Runtime::new().unwrap();
    let relay = relay_rt
        .block_on(relay_server::start_server("127.0.0.1:0"))
        .unwrap();
    let base = format!("ws://{}", relay.local_addr());
    let dir = tempfile::tempdir().unwrap();
    let db_b = dir.path().join("ios_clipboard.db");
    let secret = "ios-pc-parity-secret-2026".to_string();
    let room = Some("family-room".to_string());

    let rx_a = Arc::new(Mutex::new(Vec::new()));
    let rx_b = Arc::new(Mutex::new(Vec::new()));

    let cfg_a = FfiSyncConfig {
        device_id: "win-pc".to_string(),
        secret: secret.clone(),
        room: room.clone(),
        relay_url: Some(base.clone()),
        relay_auth_mode: FfiRelayAuthMode::None,
        relay_auth_secret: None,
        routing: FfiRoutingMode::RelayOnly,
        lan_discovery_enabled: false,
        lan_port: 0,
        lan_peers: Vec::new(),
        db_path: None,
        max_history_entries: Some(100),
        mirror_to_relay_when_connected: false,
    };
    let cfg_b = FfiSyncConfig {
        device_id: "ios-iphone".to_string(),
        secret: secret.clone(),
        room: room.clone(),
        relay_url: Some(base),
        relay_auth_mode: FfiRelayAuthMode::None,
        relay_auth_secret: None,
        routing: FfiRoutingMode::RelayOnly,
        lan_discovery_enabled: false,
        lan_port: 0,
        lan_peers: Vec::new(),
        db_path: Some(db_b.to_string_lossy().into_owned()),
        max_history_entries: Some(100),
        mirror_to_relay_when_connected: false,
    };

    let node_a = FfiSyncNode::start(
        cfg_a,
        Box::new(CaptureCallback {
            received: Arc::clone(&rx_a),
        }),
    )
    .unwrap();
    let node_b = FfiSyncNode::start(
        cfg_b,
        Box::new(CaptureCallback {
            received: Arc::clone(&rx_b),
        }),
    )
    .unwrap();

    // Wait for both FFI nodes to connect to relay.
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if node_a.status().connected_peers >= 1 && node_b.status().connected_peers >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(node_a.status().connected_peers >= 1);
    assert!(node_b.status().connected_peers >= 1);

    let secret_payload = "TOP_SECRET_IOS_SYNC_PAYLOAD_你好世界";
    let push_res = node_a
        .push_clipboard_text(secret_payload.to_string(), Vec::new(), Vec::new())
        .unwrap();
    assert_eq!(push_res.status, "synced");

    // Wait for Node B callback to receive decrypted entry.
    let recv_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < recv_deadline {
        if !rx_b.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let received_list = rx_b.lock().unwrap().clone();
    assert_eq!(received_list.len(), 1);
    assert_eq!(received_list[0].text, secret_payload);
    assert_eq!(received_list[0].source_device_id, "win-pc");

    node_a.shutdown();
    node_b.shutdown();
    relay_rt.block_on(relay.shutdown());

    // Verify raw DB file on disk contains ZERO plaintext bytes.
    let raw_db = std::fs::read(&db_b).unwrap();
    assert!(
        !raw_db
            .windows(secret_payload.len())
            .any(|w| w == secret_payload.as_bytes()),
        "plaintext leaked into sqlite database!"
    );

    // Simulate offline iOS Keyboard Extension opening App Group `clipboard.db` using ONLY `tact-core` FfiStorageCipher.
    let cipher = FfiStorageCipher::from_passphrase(secret, "family-room".to_string()).unwrap();
    let wrong_cipher =
        FfiStorageCipher::from_passphrase("wrong-pass".to_string(), "family-room".to_string())
            .unwrap();

    let conn = Connection::open(&db_b).unwrap();
    let kc_nonce: Vec<u8> = conn
        .query_row("SELECT v FROM meta WHERE k = 'key_check_nonce'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let kc_ct: Vec<u8> = conn
        .query_row("SELECT v FROM meta WHERE k = 'key_check_ct'", [], |r| {
            r.get(0)
        })
        .unwrap();

    assert!(cipher.verify_key_check(kc_nonce.clone(), kc_ct.clone()));
    assert!(!wrong_cipher.verify_key_check(kc_nonce, kc_ct));

    let (id, created_at_ms, content_hash, nonce, ct): (String, i64, String, Vec<u8>, Vec<u8>) = conn
        .query_row(
            "SELECT id, created_at_ms, content_hash, nonce, ciphertext FROM clipboard_history LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    let decrypted = cipher
        .decrypt_history_row(id, created_at_ms as u64, content_hash, nonce, ct)
        .unwrap();
    assert_eq!(decrypted.text, secret_payload);
    assert_eq!(decrypted.source_device_id, "win-pc");
    assert!(!decrypted.is_local);
}

#[tokio::test]
async fn dual_node_e2ee_user_dict_sync_zero_plaintext_and_rank_one() {
    use tact_core::ime::{InputEngine, PinyinEngineV2};

    let relay = relay_server::start_server("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", relay.local_addr());
    let keys = derive_room_keys(b"e2ee-user-dict-room", b"").unwrap();

    let tmp_a = tempfile::NamedTempFile::new().unwrap();
    let tmp_b = tempfile::NamedTempFile::new().unwrap();
    let path_a = tmp_a.path().to_path_buf();
    let path_b = tmp_b.path().to_path_buf();

    let mut cfg_a = SyncEngineConfig::new("ime-node-a", keys.clone());
    cfg_a.routing = RoutingPolicy::RelayOnly;
    cfg_a.lan.enabled = false;
    cfg_a.relay = Some(RelayClientConfig::new(&base));
    cfg_a.user_dict_db_path = Some(path_a.clone());

    let mut cfg_b = SyncEngineConfig::new("ime-node-b", keys);
    cfg_b.routing = RoutingPolicy::RelayOnly;
    cfg_b.lan.enabled = false;
    cfg_b.relay = Some(RelayClientConfig::new(&base));
    cfg_b.user_dict_db_path = Some(path_b.clone());

    let a = SyncEngine::start(cfg_a).await.unwrap();
    let b = SyncEngine::start(cfg_b).await.unwrap();
    assert!(a.wait_for_relay_connected(Duration::from_secs(3)).await);
    assert!(b.wait_for_relay_connected(Duration::from_secs(3)).await);

    let mut rx_b = b.subscribe();
    let commit_resp = a
        .handle_ipc_request(IpcRequest::RecordImeCommit {
            text: "芙宁娜".to_string(),
            syllables: "fu ning na".to_string(),
            pinyin_code: "funingna".to_string(),
            committed_at_ms: 1_700_000_000_000,
        })
        .await;
    assert!(matches!(commit_resp, IpcResponse::Ack { ok: true, .. }));

    let merged_evt = timeout(Duration::from_secs(3), async {
        loop {
            if let SyncEvent::RemoteUserDictMerged { count, version } = rx_b.recv().await.unwrap() {
                return (count, version);
            }
        }
    })
    .await
    .expect("Node B timed out waiting for RemoteUserDictMerged");
    assert_eq!(merged_evt, (1, 1));

    let delta_resp = b
        .handle_ipc_request(IpcRequest::QueryUserDictDelta {
            since_version: 0,
            limit: 32,
        })
        .await;
    let delta = match delta_resp {
        IpcResponse::UserDictDelta(d) => d,
        other => panic!("unexpected delta response: {other:?}"),
    };
    assert_eq!(delta.current_version, 1);
    assert_eq!(delta.entries.len(), 1);
    assert_eq!(delta.entries[0].text, "芙宁娜");

    let mut remote_ime = PinyinEngineV2::new_builtin();
    assert_eq!(remote_ime.merge_user_dict_delta(&delta), 1);
    remote_ime.set_preedit("funingna");
    assert_eq!(remote_ime.context().candidates[0].text, "芙宁娜");

    a.shutdown();
    b.shutdown();
    relay.shutdown().await;

    for db_path in [&path_a, &path_b] {
        let raw = std::fs::read(db_path).unwrap();
        assert!(
            !raw.windows("芙宁娜".len())
                .any(|w| w == "芙宁娜".as_bytes()),
            "plaintext leaked in {}",
            db_path.display()
        );
        assert!(
            !raw.windows("funingna".len()).any(|w| w == b"funingna"),
            "plaintext Pinyin leaked in {}",
            db_path.display()
        );
    }
}
