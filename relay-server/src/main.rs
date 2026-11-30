use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

use relay_server::{start_server_with_config, RelayConfig};
use tracing_subscriber::EnvFilter;

const DEFAULT_BIND_ADDR: &str = "0.0.0.0:8080";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--help" | "-h" => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            "--version" | "-V" => {
                println!("relay-server {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--healthcheck" | "healthcheck" => {
                let target = args
                    .get(1)
                    .cloned()
                    .unwrap_or_else(default_healthcheck_addr);
                return if run_healthcheck(&target) {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                };
            }
            other => {
                eprintln!("unknown argument: {other}");
                print_usage();
                return ExitCode::FAILURE;
            }
        }
    }

    init_tracing();

    let bind_addr = std::env::var("RELAY_BIND_ADDR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_owned());

    let config = match RelayConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("configuration error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    rt.block_on(async move {
        let server = match start_server_with_config(&bind_addr, config).await {
            Ok(srv) => srv,
            Err(err) => {
                tracing::error!(bind = %bind_addr, error = %err, "failed to bind relay server");
                return ExitCode::FAILURE;
            }
        };

        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received, draining connections");
        server.shutdown().await;
        tracing::info!("relay server stopped cleanly");
        ExitCode::SUCCESS
    })
}

fn init_tracing() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("relay_server=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn default_healthcheck_addr() -> String {
    let bind = std::env::var("RELAY_BIND_ADDR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_owned());

    if let Ok(sock) = bind.parse::<SocketAddr>() {
        if sock.ip().is_unspecified() {
            return format!("127.0.0.1:{}", sock.port());
        }
        return sock.to_string();
    }

    if let Some((_, port)) = bind.rsplit_once(':') {
        return format!("127.0.0.1:{port}");
    }

    "127.0.0.1:8080".to_owned()
}

fn run_healthcheck(target: &str) -> bool {
    let Ok(addr) = target.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    if stream.write_all(req).is_err() {
        return false;
    }

    let mut buf = Vec::with_capacity(128);
    let mut chunk = [0u8; 64];
    while buf.len() < 128 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(2).any(|w| w == b"\r\n") {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    let header = std::str::from_utf8(&buf).unwrap_or("");
    header.starts_with("HTTP/1.1 200") || header.starts_with("HTTP/1.0 200")
}

fn print_usage() {
    println!(
        "\
TactInput Zero-Knowledge WebSocket Relay (relay-server {})

USAGE:
    relay-server                    Start the relay server
    relay-server --healthcheck [ADDR]
                                    Probe GET /health on local server (for Docker HEALTHCHECK)
    relay-server --version          Print version
    relay-server --help             Print this help

ENVIRONMENT VARIABLES:
    RELAY_BIND_ADDR                 Listen address (default: 0.0.0.0:8080)
    RELAY_AUTH_TOKEN                Optional shared bearer/query token (mutually exclusive with HMAC)
    RELAY_HMAC_SECRET               Optional HMAC-SHA256 secret for per-room signed auth
    RELAY_HMAC_MAX_SKEW_SECS        Allowed clock skew for HMAC timestamps (default: 300)
    RELAY_MAX_PAYLOAD_BYTES         Max WS message payload in bytes (default: 1048576)
    RELAY_RATE_LIMIT_PER_SEC        Per-connection sustained messages/sec (default: 100)
    RELAY_RATE_LIMIT_BURST          Per-connection burst capacity, 0 disables (default: 200)
    RELAY_PING_INTERVAL_SECS        Keepalive ping interval in seconds (default: 30)
    RELAY_PONG_TIMEOUT_SECS         Pong timeout in seconds (default: 60)
    RELAY_WRITE_TIMEOUT_SECS        Per-frame socket write timeout in seconds (default: 10)
    RELAY_MAX_CONNECTIONS_PER_ROOM  Max peers per room (default: 64)
    RELAY_MAX_TOTAL_CONNECTIONS     Max total peers across relay (default: 10000)
    RELAY_OUTBOUND_QUEUE_CAPACITY   Bounded per-peer send buffer frames (default: 128)
    RUST_LOG                        Tracing filter (default: relay_server=info)
",
        env!("CARGO_PKG_VERSION")
    );
}
