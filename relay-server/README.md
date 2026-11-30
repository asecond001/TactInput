# TactInput Zero-Knowledge WebSocket Relay (`relay-server`)

Ultra-lightweight, self-hosted Rust WebSocket relay for [TactInput](../e2ee.md) end-to-end encrypted (E2EE) clipboard synchronization.

## Zero-Knowledge Architecture

- **Opaque forwarding**: Binary and Text WebSocket frames are routed verbatim between peers in the same room without ever inspecting, parsing, or decrypting payloads.
- **Zero disk persistence**: Room membership tables live strictly in RAM; empty rooms are pruned immediately when the last peer disconnects. The container runs cleanly with `--read-only`.
- **Zero payload logging**: Logs record only lifecycle events and transport errors—never message contents, room secrets, or auth tokens.
- **Strict isolation & anti-echo**: Room A never sees Room B traffic, and frames are never echoed back to the sending connection.

---

## Wire Protocol

### Health Check

```http
GET /health HTTP/1.1
```

Response (`200 OK`, `application/json`):

```json
{"status":"ok"}
```

### WebSocket Endpoint

Canonical URL (with optional `device` identifier):

```text
ws://<host>:<port>/ws?room=<room_id>[&device=<device_id>]
```

Path alias (equivalent):

```text
ws://<host>:<port>/ws/<room_id>[?device=<device_id>]
```

- `room_id`: Required opaque identifier matching `[A-Za-z0-9_-]{1,128}` (e.g., HKDF-SHA256 derived hex or base64url room ID).
- `device_id`: Optional opaque identifier matching `[A-Za-z0-9_-]{1,128}`. Sender exclusion is enforced per socket connection regardless of `device_id`.
- **Framing**: Send encrypted `Binary` (recommended) or `Text` WebSocket frames directly after upgrade—no relay JSON wrapper is needed.
- **Control & Error Close Codes**:
  - `1001` (`Going Away`): Server graceful shutdown.
  - `1008` (`Policy Violation`): Per-connection rate limit exceeded, keepalive timeout, or slow consumer eviction.
  - `1009` (`Message Too Big`): Payload exceeds `RELAY_MAX_PAYLOAD_BYTES` (default `1048576` bytes / 1 MiB).
  - Standard WebSocket `Ping`/`Pong` keepalive frames are supported in both directions.

### Optional Authentication

Authentication is disabled by default for local/private networks and enabled by configuring **either** `RELAY_AUTH_TOKEN` **or** `RELAY_HMAC_SECRET` (mutually exclusive):

1. **Static Bearer Token (`RELAY_AUTH_TOKEN`)**
   - Header: `Authorization: Bearer <token>`
   - Or query parameter: `?token=<token>`
   - Verified in constant time via SHA-256 digest comparison.

2. **Per-Room HMAC-SHA256 (`RELAY_HMAC_SECRET`)**
   - Signature formula: `sig = lowercase_hex(HMAC-SHA256(secret, "{room_id}:{timestamp_unix_secs}"))`
   - Headers: `X-Relay-Timestamp: <unix_secs>` and `X-Relay-Signature: <sig>`
   - Or query parameters: `?ts=<unix_secs>&sig=<sig>`
   - Timestamp must be within `±RELAY_HMAC_MAX_SKEW_SECS` (default `300` seconds).

---

## Configuration (Environment Variables)

| Variable | Default | Description |
| :--- | :--- | :--- |
| `RELAY_BIND_ADDR` | `0.0.0.0:8080` | TCP listen address (`host:port`) |
| `RELAY_AUTH_TOKEN` | *(unset)* | Optional static bearer/query token |
| `RELAY_HMAC_SECRET` | *(unset)* | Optional HMAC-SHA256 secret for per-room signed auth |
| `RELAY_HMAC_MAX_SKEW_SECS` | `300` | Allowed clock skew in seconds for HMAC timestamps |
| `RELAY_MAX_PAYLOAD_BYTES` | `1048576` | Maximum WebSocket message size in bytes (1 MiB) |
| `RELAY_RATE_LIMIT_PER_SEC` | `100` | Per-connection sustained message refill rate |
| `RELAY_RATE_LIMIT_BURST` | `200` | Per-connection burst limit (`0` disables rate limiting) |
| `RELAY_PING_INTERVAL_SECS` | `30` | Server keepalive Ping interval in seconds |
| `RELAY_PONG_TIMEOUT_SECS` | `60` | Maximum wait for client Pong before disconnect |
| `RELAY_WRITE_TIMEOUT_SECS` | `10` | Per-frame socket write timeout in seconds |
| `RELAY_MAX_CONNECTIONS_PER_ROOM` | `64` | Maximum concurrent peers in a single room |
| `RELAY_MAX_TOTAL_CONNECTIONS` | `10000` | Maximum total concurrent connections |
| `RELAY_OUTBOUND_QUEUE_CAPACITY` | `128` | Per-peer bounded outbound queue length |
| `RUST_LOG` | `relay_server=info` | Tracing log filter |

---

## Self-Hosting with Docker

### Build & Run

```bash
cd relay-server
docker build -t tactinput-relay:latest .

docker run -d \
  --name tactinput-relay \
  --restart unless-stopped \
  --read-only \
  --cap-drop=ALL \
  --security-opt=no-new-privileges:true \
  -p 127.0.0.1:8080:8080 \
  -e RELAY_HMAC_SECRET="replace-with-strong-random-secret" \
  tactinput-relay:latest
```

The container runs as non-root UID/GID `10001` and uses its built-in `relay-server --healthcheck` probe for Docker `HEALTHCHECK` (no `curl`/`wget` needed).

### TLS Reverse Proxy (Recommended for Internet Exposure)

Terminate TLS (`wss://`) in front of the relay using Caddy or Nginx:

**Caddy (`Caddyfile`)**

```caddyfile
relay.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

**Nginx**

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header Host $host;
    proxy_read_timeout 3600s;
}
```

---

## Local Development & Testing

```bash
cd relay-server
cargo test
cargo clippy --all-targets -- -D warnings
cargo run
```

### Embedding in Integration Tests

The library exposes `relay_server::start_server` (and `start_server_with_config`) for spinning up an ephemeral in-process relay on `127.0.0.1:0`:

```rust
let server = relay_server::start_server("127.0.0.1:0").await?;
let ws_url = server.ws_url("my-room-id");
// ... run sync clients against `ws_url` ...
server.shutdown().await;
```
