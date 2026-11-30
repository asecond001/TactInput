use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use relay_server::{
    compute_room_hmac, start_server, start_server_with_config, AuthMode, RelayConfig,
    HEADER_RELAY_SIGNATURE, HEADER_RELAY_TIMESTAMP,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Bytes, Error as WsError, Message as WsMessage};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect_ws(url: &str) -> WsClient {
    let (stream, response) = connect_async(url)
        .await
        .unwrap_or_else(|e| panic!("failed to connect WS to {url}: {e}"));
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    stream
}

async fn expect_http_status(url: &str, expected: StatusCode) {
    match connect_async(url).await {
        Ok(_) => panic!("expected HTTP {expected} for {url}, but WebSocket upgrade succeeded"),
        Err(WsError::Http(resp)) => assert_eq!(resp.status(), expected),
        Err(other) => panic!("expected HTTP {expected} for {url}, got error: {other}"),
    }
}

async fn recv_data_frame(client: &mut WsClient, wait: Duration) -> WsMessage {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for data frame");
        match timeout(remaining, client.next()).await {
            Ok(Some(Ok(msg @ (WsMessage::Binary(_) | WsMessage::Text(_))))) => return msg,
            Ok(Some(Ok(WsMessage::Ping(p)))) => {
                let _ = client.send(WsMessage::Pong(p)).await;
            }
            Ok(Some(Ok(WsMessage::Pong(_)))) => {}
            Ok(Some(Ok(other))) => panic!("unexpected non-data WS frame: {other:?}"),
            Ok(Some(Err(err))) => panic!("WebSocket read error: {err}"),
            Ok(None) => panic!("WebSocket stream ended unexpectedly"),
            Err(_) => panic!("timed out waiting for data frame"),
        }
    }
}

async fn assert_no_data_frame(client: &mut WsClient, wait: Duration) {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        match timeout(remaining, client.next()).await {
            Err(_) => return,
            Ok(Some(Ok(WsMessage::Ping(p)))) => {
                let _ = client.send(WsMessage::Pong(p)).await;
            }
            Ok(Some(Ok(WsMessage::Pong(_)))) => {}
            Ok(Some(Ok(msg))) => panic!("expected silence, but received frame: {msg:?}"),
            Ok(Some(Err(err))) => panic!("unexpected error while expecting silence: {err}"),
            Ok(None) => panic!("stream closed unexpectedly while expecting silence"),
        }
    }
}

async fn expect_close_code(client: &mut WsClient, expected: CloseCode, wait: Duration) {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for close {expected:?}"
        );
        match timeout(remaining, client.next()).await {
            Ok(Some(Ok(WsMessage::Close(Some(frame))))) => {
                assert_eq!(frame.code, expected);
                return;
            }
            Ok(Some(Ok(WsMessage::Ping(p)))) => {
                let _ = client.send(WsMessage::Pong(p)).await;
            }
            Ok(Some(Ok(WsMessage::Pong(_)))) => {}
            Ok(Some(Ok(other))) => panic!("expected close {expected:?}, got {other:?}"),
            Ok(Some(Err(err))) => panic!("expected close {expected:?}, got error: {err}"),
            Ok(None) => panic!("stream ended without close frame {expected:?}"),
            Err(_) => panic!("timed out waiting for close {expected:?}"),
        }
    }
}

async fn wait_until<F>(wait: Duration, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cond(), "condition was not satisfied within {wait:?}");
}

#[tokio::test]
async fn health_endpoint_and_cli_healthcheck_probe() {
    let server = start_server("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr();

    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    tcp.read_to_end(&mut raw).await.unwrap();
    let response = String::from_utf8(raw).unwrap();

    assert!(
        response.starts_with("HTTP/1.1 200 OK"),
        "unexpected status line: {response}"
    );
    let body = response.split("\r\n\r\n").nth(1).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(parsed, serde_json::json!({ "status": "ok" }));

    // Verify the container HEALTHCHECK CLI flag works against the live relay.
    // Run the blocking child process via spawn_blocking so single-threaded tokio tests keep serving.
    let target = addr.to_string();
    let status = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_relay-server"))
            .arg("--healthcheck")
            .arg(target)
            .status()
            .expect("failed to execute relay-server --healthcheck")
    })
    .await
    .unwrap();
    assert!(status.success(), "CLI healthcheck probe failed");

    server.shutdown().await;

    // After shutdown, the healthcheck probe must exit non-zero.
    let target = addr.to_string();
    let after = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_relay-server"))
            .arg("--healthcheck")
            .arg(target)
            .status()
            .expect("failed to execute relay-server --healthcheck")
    })
    .await
    .unwrap();
    assert!(!after.success(), "healthcheck should fail after shutdown");
}

#[tokio::test]
async fn two_client_opaque_binary_and_text_forwarding_without_sender_echo() {
    let server = start_server("127.0.0.1:0").await.unwrap();

    let mut alice = connect_ws(&server.ws_url_with_device("room-e2ee-01", "alice")).await;
    let mut bob = connect_ws(&server.ws_url_with_device("room-e2ee-01", "bob")).await;

    // Opaque non-UTF8 encrypted binary envelope: Alice -> Bob.
    let opaque_cipher: Vec<u8> = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF, 0x80, 0x7F, 0x13, 0x37];
    alice
        .send(WsMessage::Binary(Bytes::from(opaque_cipher.clone())))
        .await
        .unwrap();

    let received = recv_data_frame(&mut bob, Duration::from_secs(2)).await;
    assert_eq!(received, WsMessage::Binary(Bytes::from(opaque_cipher)));
    // Sender must NEVER receive its own frame echoed back.
    assert_no_data_frame(&mut alice, Duration::from_millis(120)).await;

    // Opaque text envelope: Bob -> Alice.
    let opaque_text = "v1:base64ciphertext==not-json-at-all";
    bob.send(WsMessage::Text(opaque_text.into())).await.unwrap();

    let received_text = recv_data_frame(&mut alice, Duration::from_secs(2)).await;
    assert_eq!(received_text, WsMessage::Text(opaque_text.into()));
    assert_no_data_frame(&mut bob, Duration::from_millis(120)).await;

    server.shutdown().await;
}

#[tokio::test]
async fn path_alias_interoperates_with_canonical_query_route() {
    let server = start_server("127.0.0.1:0").await.unwrap();

    let mut query_peer = connect_ws(&server.ws_url("shared-room_42")).await;
    let path_url = format!(
        "ws://{}/ws/shared-room_42?device=peer2",
        server.local_addr()
    );
    let mut path_peer = connect_ws(&path_url).await;

    let payload = Bytes::from_static(b"\x01\x02\x03opaque-envelope");
    query_peer
        .send(WsMessage::Binary(payload.clone()))
        .await
        .unwrap();
    assert_eq!(
        recv_data_frame(&mut path_peer, Duration::from_secs(2)).await,
        WsMessage::Binary(payload)
    );

    let reply = Bytes::from_static(b"\xff\xfe\xfdreply-envelope");
    path_peer
        .send(WsMessage::Binary(reply.clone()))
        .await
        .unwrap();
    assert_eq!(
        recv_data_frame(&mut query_peer, Duration::from_secs(2)).await,
        WsMessage::Binary(reply)
    );

    server.shutdown().await;
}

#[tokio::test]
async fn multi_client_fanout_excludes_only_sender() {
    let server = start_server("127.0.0.1:0").await.unwrap();

    let mut clients = Vec::new();
    for idx in 0..5 {
        let url = server.ws_url_with_device("fanout-room", &format!("dev-{idx}"));
        clients.push(connect_ws(&url).await);
    }

    let envelope_a = Bytes::from_static(b"encrypted-envelope-from-0");
    clients[0]
        .send(WsMessage::Binary(envelope_a.clone()))
        .await
        .unwrap();

    for client in clients.iter_mut().skip(1) {
        assert_eq!(
            recv_data_frame(client, Duration::from_secs(2)).await,
            WsMessage::Binary(envelope_a.clone())
        );
    }
    assert_no_data_frame(&mut clients[0], Duration::from_millis(120)).await;

    let envelope_b = Bytes::from_static(b"encrypted-envelope-from-3");
    clients[3]
        .send(WsMessage::Binary(envelope_b.clone()))
        .await
        .unwrap();

    for (idx, client) in clients.iter_mut().enumerate() {
        if idx == 3 {
            assert_no_data_frame(client, Duration::from_millis(120)).await;
        } else {
            assert_eq!(
                recv_data_frame(client, Duration::from_secs(2)).await,
                WsMessage::Binary(envelope_b.clone())
            );
        }
    }

    server.shutdown().await;
}

#[tokio::test]
async fn room_isolation_prevents_cross_room_leakage() {
    let server = start_server("127.0.0.1:0").await.unwrap();

    let mut a1 = connect_ws(&server.ws_url("room-alpha")).await;
    let mut a2 = connect_ws(&server.ws_url("room-alpha")).await;
    let mut b1 = connect_ws(&server.ws_url("room-beta")).await;
    let mut b2 = connect_ws(&server.ws_url("room-beta")).await;

    let msg_a = Bytes::from_static(b"secret-for-alpha");
    a1.send(WsMessage::Binary(msg_a.clone())).await.unwrap();

    assert_eq!(
        recv_data_frame(&mut a2, Duration::from_secs(2)).await,
        WsMessage::Binary(msg_a)
    );
    assert_no_data_frame(&mut b1, Duration::from_millis(150)).await;
    assert_no_data_frame(&mut b2, Duration::from_millis(150)).await;

    let msg_b = Bytes::from_static(b"secret-for-beta");
    b1.send(WsMessage::Binary(msg_b.clone())).await.unwrap();

    assert_eq!(
        recv_data_frame(&mut b2, Duration::from_secs(2)).await,
        WsMessage::Binary(msg_b)
    );
    assert_no_data_frame(&mut a1, Duration::from_millis(150)).await;
    assert_no_data_frame(&mut a2, Duration::from_millis(150)).await;

    server.shutdown().await;
}

#[tokio::test]
async fn oversized_payloads_rejected_and_never_relayed() {
    let config = RelayConfig {
        max_payload_bytes: 256,
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    let mut receiver = connect_ws(&server.ws_url("room-limit")).await;

    // 1. Exact limit (256 bytes) succeeds.
    let mut sender_ok = connect_ws(&server.ws_url("room-limit")).await;
    let exact = Bytes::from(vec![0xAB; 256]);
    sender_ok
        .send(WsMessage::Binary(exact.clone()))
        .await
        .unwrap();
    assert_eq!(
        recv_data_frame(&mut receiver, Duration::from_secs(2)).await,
        WsMessage::Binary(exact)
    );

    // 2. Just over limit (257 bytes Binary) receives Close 1009 and is not relayed.
    sender_ok
        .send(WsMessage::Binary(Bytes::from(vec![0xCD; 257])))
        .await
        .unwrap();
    expect_close_code(&mut sender_ok, CloseCode::Size, Duration::from_secs(2)).await;
    assert_no_data_frame(&mut receiver, Duration::from_millis(150)).await;

    // 3. Just over limit (257 bytes Text) receives Close 1009 and is not relayed.
    let mut sender_text = connect_ws(&server.ws_url("room-limit")).await;
    sender_text
        .send(WsMessage::Text("x".repeat(257).into()))
        .await
        .unwrap();
    expect_close_code(&mut sender_text, CloseCode::Size, Duration::from_secs(2)).await;
    assert_no_data_frame(&mut receiver, Duration::from_millis(150)).await;

    // 4. Huge payload exceeding transport headroom (128 KiB) is dropped at framing layer and not relayed.
    let mut sender_huge = connect_ws(&server.ws_url("room-limit")).await;
    let _ = sender_huge
        .send(WsMessage::Binary(Bytes::from(vec![0xEE; 128 * 1024])))
        .await;
    // Server must close the connection (either with Close 1009 or abrupt close/error).
    let closed_or_err = timeout(Duration::from_secs(2), sender_huge.next()).await;
    assert!(
        matches!(
            closed_or_err,
            Ok(Some(Ok(WsMessage::Close(_)))) | Ok(Some(Err(_))) | Ok(None)
        ),
        "expected oversized huge payload connection to close, got {closed_or_err:?}"
    );
    assert_no_data_frame(&mut receiver, Duration::from_millis(150)).await;

    server.shutdown().await;
}

#[tokio::test]
async fn per_connection_rate_limit_closes_with_policy_violation() {
    let config = RelayConfig {
        rate_limit_per_sec: 1,
        rate_limit_burst: 3,
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    let mut sender = connect_ws(&server.ws_url("room-rl")).await;
    let mut receiver = connect_ws(&server.ws_url("room-rl")).await;

    for i in 0u8..3 {
        sender
            .send(WsMessage::Binary(Bytes::from(vec![i; 8])))
            .await
            .unwrap();
    }
    for i in 0u8..3 {
        assert_eq!(
            recv_data_frame(&mut receiver, Duration::from_secs(2)).await,
            WsMessage::Binary(Bytes::from(vec![i; 8]))
        );
    }

    // 4th immediate message exceeds burst=3 -> Close 1008 and not forwarded.
    sender
        .send(WsMessage::Binary(Bytes::from_static(b"overflow")))
        .await
        .unwrap();
    expect_close_code(&mut sender, CloseCode::Policy, Duration::from_secs(2)).await;
    assert_no_data_frame(&mut receiver, Duration::from_millis(150)).await;

    server.shutdown().await;
}

#[tokio::test]
async fn static_token_auth_supports_bearer_header_and_query_param() {
    let config = RelayConfig {
        auth: AuthMode::StaticToken("s3cr3t-relay-token".to_owned()),
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    let base = server.ws_url("auth-room");
    expect_http_status(&base, StatusCode::UNAUTHORIZED).await;
    expect_http_status(&format!("{base}&token=wrong"), StatusCode::UNAUTHORIZED).await;

    // Peer 1 authenticates via Authorization: Bearer header.
    let mut req = base.as_str().into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_static("Bearer s3cr3t-relay-token"),
    );
    let (mut p1, resp1) = connect_async(req).await.unwrap();
    assert_eq!(resp1.status(), StatusCode::SWITCHING_PROTOCOLS);

    // Peer 2 authenticates via ?token= query parameter.
    let mut p2 = connect_ws(&format!("{base}&token=s3cr3t-relay-token")).await;

    p1.send(WsMessage::Binary(Bytes::from_static(b"authed-msg")))
        .await
        .unwrap();
    assert_eq!(
        recv_data_frame(&mut p2, Duration::from_secs(2)).await,
        WsMessage::Binary(Bytes::from_static(b"authed-msg"))
    );

    server.shutdown().await;
}

#[tokio::test]
async fn hmac_auth_enforces_room_binding_and_timestamp_window() {
    let secret = b"super-strong-hmac-secret";
    let config = RelayConfig {
        auth: AuthMode::HmacSha256 {
            secret: secret.to_vec(),
            max_skew_secs: 60,
        },
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let room = "hmac-room-1";
    let valid_sig = compute_room_hmac(secret, room, now);
    let expired_sig = compute_room_hmac(secret, room, now - 120);

    // Missing credentials -> 401.
    expect_http_status(&server.ws_url(room), StatusCode::UNAUTHORIZED).await;

    // Expired timestamp -> 401.
    expect_http_status(
        &format!("{}&ts={}&sig={expired_sig}", server.ws_url(room), now - 120),
        StatusCode::UNAUTHORIZED,
    )
    .await;

    // Valid signature for `hmac-room-1` reused on `hmac-room-2` -> 401.
    expect_http_status(
        &format!("{}&ts={now}&sig={valid_sig}", server.ws_url("hmac-room-2")),
        StatusCode::UNAUTHORIZED,
    )
    .await;

    // Peer 1 authenticates via headers.
    let mut req = server.ws_url(room).into_client_request().unwrap();
    req.headers_mut().insert(
        HEADER_RELAY_TIMESTAMP,
        HeaderValue::from_str(&now.to_string()).unwrap(),
    );
    req.headers_mut().insert(
        HEADER_RELAY_SIGNATURE,
        HeaderValue::from_str(&valid_sig).unwrap(),
    );
    let (mut p1, resp) = connect_async(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);

    // Peer 2 authenticates via query parameters.
    let mut p2 = connect_ws(&format!("{}&ts={now}&sig={valid_sig}", server.ws_url(room))).await;

    p1.send(WsMessage::Binary(Bytes::from_static(b"hmac-ok")))
        .await
        .unwrap();
    assert_eq!(
        recv_data_frame(&mut p2, Duration::from_secs(2)).await,
        WsMessage::Binary(Bytes::from_static(b"hmac-ok"))
    );

    server.shutdown().await;
}

#[tokio::test]
async fn invalid_identifiers_and_capacity_limits_return_expected_http_codes() {
    let config = RelayConfig {
        max_connections_per_room: 2,
        max_total_connections: 3,
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    let addr = server.local_addr();
    expect_http_status(&format!("ws://{addr}/ws"), StatusCode::BAD_REQUEST).await;
    expect_http_status(
        &format!("ws://{addr}/ws?room=bad%20space"),
        StatusCode::BAD_REQUEST,
    )
    .await;
    expect_http_status(
        &format!("ws://{addr}/ws?room={}", "a".repeat(129)),
        StatusCode::BAD_REQUEST,
    )
    .await;
    expect_http_status(
        &format!("ws://{addr}/ws?room=good&device=bad/id"),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let _r1_a = connect_ws(&server.ws_url("room-1")).await;
    let _r1_b = connect_ws(&server.ws_url("room-1")).await;
    // 3rd client in room-1 exceeds per-room cap (2) -> 503.
    expect_http_status(&server.ws_url("room-1"), StatusCode::SERVICE_UNAVAILABLE).await;

    let _r2_a = connect_ws(&server.ws_url("room-2")).await;
    // 4th total client exceeds global cap (3) -> 503.
    expect_http_status(&server.ws_url("room-3"), StatusCode::SERVICE_UNAVAILABLE).await;

    server.shutdown().await;
}

#[tokio::test]
async fn disconnect_cleanup_prunes_empty_rooms() {
    let server = start_server("127.0.0.1:0").await.unwrap();

    let mut a1 = connect_ws(&server.ws_url("cleanup-a")).await;
    let a2 = connect_ws(&server.ws_url("cleanup-a")).await;
    let b1 = connect_ws(&server.ws_url("cleanup-b")).await;

    wait_until(Duration::from_secs(1), || {
        server.active_rooms() == 2 && server.active_connections() == 3
    })
    .await;

    // Clean WebSocket close on a1.
    a1.close(None).await.unwrap();
    drop(a1);
    wait_until(Duration::from_secs(1), || {
        server.active_rooms() == 2 && server.active_connections() == 2
    })
    .await;

    // Abrupt TCP drop on a2 and b1.
    drop(a2);
    drop(b1);
    wait_until(Duration::from_secs(1), || {
        server.active_rooms() == 0 && server.active_connections() == 0
    })
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn ping_pong_keepalive_and_dead_peer_timeout() {
    let config = RelayConfig {
        ping_interval: Duration::from_millis(40),
        pong_timeout: Duration::from_millis(100),
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    // 1. Client-initiated Ping receives matching Pong.
    let mut alive = connect_ws(&server.ws_url("keepalive-room")).await;
    alive
        .send(WsMessage::Ping(Bytes::from_static(b"heartbeat")))
        .await
        .unwrap();

    let mut got_pong = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(msg))) = timeout(Duration::from_millis(200), alive.next()).await {
            match msg {
                WsMessage::Pong(p) if p.as_ref() == b"heartbeat" => {
                    got_pong = true;
                    break;
                }
                WsMessage::Ping(p) => {
                    let _ = alive.send(WsMessage::Pong(p)).await;
                }
                _ => {}
            }
        }
    }
    assert!(got_pong, "did not receive matching Pong for client Ping");
    drop(alive);

    // 2. Unresponsive peer (never reads/pongs server Pings) is evicted automatically.
    let _stalled = connect_ws(&server.ws_url("timeout-room")).await;
    wait_until(Duration::from_secs(1), || server.active_connections() == 1).await;
    wait_until(Duration::from_secs(2), || {
        server.active_connections() == 0 && server.active_rooms() == 0
    })
    .await;

    server.shutdown().await;
}

#[tokio::test]
async fn graceful_shutdown_notifies_clients_with_close_1001() {
    let server = start_server("127.0.0.1:0").await.unwrap();
    let mut client = connect_ws(&server.ws_url("shutdown-room")).await;

    let shutdown_task = tokio::spawn(async move {
        server.shutdown().await;
    });

    expect_close_code(&mut client, CloseCode::Away, Duration::from_secs(2)).await;
    shutdown_task.await.unwrap();
}

#[tokio::test]
async fn concurrent_multi_room_throughput_and_integrity() {
    let config = RelayConfig {
        rate_limit_burst: 500,
        rate_limit_per_sec: 500,
        outbound_queue_capacity: 512,
        ..RelayConfig::default()
    };
    let server = start_server_with_config("127.0.0.1:0", config)
        .await
        .unwrap();

    const ROOMS: usize = 6;
    const PEERS_PER_ROOM: usize = 3;
    const MSGS_PER_PEER: usize = 40;
    const EXPECTED_RECEIVED_PER_PEER: usize = (PEERS_PER_ROOM - 1) * MSGS_PER_PEER;

    let mut all_clients: HashMap<(usize, usize), WsClient> = HashMap::new();
    for room in 0..ROOMS {
        let room_id = format!("stress-room-{room}");
        for peer in 0..PEERS_PER_ROOM {
            let url = server.ws_url_with_device(&room_id, &format!("p{peer}"));
            all_clients.insert((room, peer), connect_ws(&url).await);
        }
    }

    assert_eq!(server.active_rooms(), ROOMS);
    assert_eq!(server.active_connections(), ROOMS * PEERS_PER_ROOM);

    let mut handles = Vec::new();
    for ((room, peer), client) in all_clients {
        handles.push(tokio::spawn(async move {
            let (mut sink, mut stream) = client.split();

            let sender_task = tokio::spawn(async move {
                for seq in 0..MSGS_PER_PEER {
                    // Structured opaque binary envelope: [room, peer, seq_hi, seq_lo, padding...]
                    let mut payload = vec![0xA5u8; 256];
                    payload[0] = room as u8;
                    payload[1] = peer as u8;
                    payload[2] = (seq >> 8) as u8;
                    payload[3] = (seq & 0xFF) as u8;
                    sink.send(WsMessage::Binary(Bytes::from(payload)))
                        .await
                        .unwrap();
                }
                sink
            });

            let mut seen: HashSet<(u8, u8, u16)> = HashSet::with_capacity(EXPECTED_RECEIVED_PER_PEER);
            while seen.len() < EXPECTED_RECEIVED_PER_PEER {
                match timeout(Duration::from_secs(10), stream.next()).await {
                    Ok(Some(Ok(WsMessage::Binary(bytes)))) => {
                        assert_eq!(bytes.len(), 256);
                        let src_room = bytes[0];
                        let src_peer = bytes[1];
                        let seq = u16::from_be_bytes([bytes[2], bytes[3]]);

                        // Strict room isolation and sender exclusion checks.
                        assert_eq!(
                            src_room as usize, room,
                            "cross-room leak detected: room {room} received frame from room {src_room}"
                        );
                        assert_ne!(
                            src_peer as usize, peer,
                            "sender echo detected on room {room} peer {peer}"
                        );
                        assert!(
                            seen.insert((src_room, src_peer, seq)),
                            "duplicate frame ({src_room}, {src_peer}, {seq})"
                        );
                    }
                    Ok(Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_)))) => {}
                    other => panic!("unexpected stream item in stress test: {other:?}"),
                }
            }

            let mut sink = sender_task.await.unwrap();
            let _ = sink.close().await;
            seen.len()
        }));
    }

    let mut total_received = 0usize;
    for handle in handles {
        total_received += handle.await.unwrap();
    }
    assert_eq!(
        total_received,
        ROOMS * PEERS_PER_ROOM * EXPECTED_RECEIVED_PER_PEER
    );

    wait_until(Duration::from_secs(2), || {
        server.active_connections() == 0 && server.active_rooms() == 0
    })
    .await;

    server.shutdown().await;
}
