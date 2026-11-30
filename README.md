# TactInput

**TactInput** is a clean, physically verifiable **zero-network Input Method Editor (IME)** with **end-to-end encrypted (E2EE) cross-platform clipboard synchronization**.

- **Physically Verifiable Offline Input**: No ads, no keystroke telemetry, no closed-source cloud dictionaries. Every platform's IME binary is architecturally isolated with **zero network access** and verified statically in CI (`dumpbin /imports` on Windows, `cargo tree` on Rust core, zero `INTERNET` permission on Android).
- **Zero-Knowledge E2EE Clipboard Sync**: Seamlessly syncs clipboard entries across Windows, iOS, Android, and macOS using X25519 + HKDF-SHA256 + XChaCha20-Poly1305 / AES-256-GCM, prioritizing LAN-first mDNS peer discovery with automatic fallback to a lightweight self-hosted zero-knowledge WebSocket relay.
- **Native UI Shells**: No Flutter, React Native, or Electron. Each platform renders natively to meet `< 16 ms` key/frame latency and iOS's strict `< 35 MB` Keyboard Extension memory ceiling.
- **Customizable Input**: Headless **Swipe 3-in-1** gesture state machine (glide typing, cursor slide, `< 30°` swipe-up symbols) and planned Phase 5 offline coordinate-sequence online handwriting recognition (non-OCR).

See [`e2ee.md`](e2ee.md) for the full architectural blueprint and [`AGENTS.md`](AGENTS.md) for AI-First engineering rules, exact commands, and CI redlines.

---

## Architecture Overview

| Layer / Directory | Tech Stack | Network Boundary | Core Responsibilities |
| :--- | :--- | :--- | :--- |
| **`core-rust/tact-core`** | Rust + `UniFFI` | **Pure Offline** (ZERO network deps) | E2EE crypto (X25519 + XChaCha20-Poly1305 / AES-256-GCM), 2s SHA-256 anti-loopback, sensitive clipboard filter, Swipe 3-in-1 gesture state machine, offline RIME/Pinyin engine, pure-data IPC wire codec |
| **`core-rust/tact-sync`** | Rust + `tokio` + `SQLCipher`/AEAD | **Sync Daemons Only** (never linked by IMEs) | Encrypted local clipboard history store, LAN-first mDNS peer discovery & direct sync, WebSocket relay client, E2EE sync orchestrator |
| **`relay-server`** | Rust (`tokio`) + multi-stage `Dockerfile` | **Self-Hosted Zero-Knowledge Relay** | Room-isolated, sender-excluded opaque encrypted frame forwarding (`/ws`, `/health`); never decrypts, logs, or persists payloads |
| **`apps/windows-daemon`** | Rust + Win32 API | **Networking Allowed** (background process) | `AddClipboardFormatListener`, Windows sensitive format filtering, E2EE LAN/relay sync, encrypted history DB, Named Pipe IPC server |
| **`apps/windows-tsf`** | Rust/C++ + COM TSF + Direct2D | **Pure Offline** (`dumpbin /imports` audited) | Native Windows TSF IME (`tactinput_tsf.dll`), Direct2D high-DPI non-activating (`WS_EX_NOACTIVATE`) candidate & clipboard overlay, Named Pipe IPC client |
| **`apps/ios`** *(Phase 2)* | Swift + pure UIKit | Host App (sync) / Extension (offline) | App Groups encrypted container + Darwin Notifications; `< 35 MB` peak memory ceiling |
| **`apps/android-ime`** & **`apps/android-sync`** *(Phase 4)* | Kotlin + Canvas View + AIDL | Dual-APK: IME has zero `INTERNET`; Companion syncs | Signature-protected AIDL + UID SHA-256 cert verification + `ParcelFileDescriptor` (`> 100 KB`) |
| **`apps/macos`** *(Phase 4)* | Swift + AppKit + IMK | Offline IMK + LaunchAgent | XPC / Unix Socket IPC; `ConcealedType` / `TransientType` filtering |

> **Why `tact-core` and `tact-sync` are separate crates**: Splitting pure-offline core logic from networking/storage prevents Cargo workspace feature unification from ever leaking `WS2_32.dll`, `WINHTTP.dll`, or `WININET.dll` into `apps/windows-tsf`.

---

## Roadmap Summary (`e2ee.md` §3)

- **Phase 0**: Monorepo infrastructure, `core-rust/tact-core`, `core-rust/tact-sync`, `relay-server` + Docker image, trajectory fixtures (`tests/trajectories/`), and CI gates.
- **Phase 1**: Windows clipboard sync daemon (`apps/windows-daemon`) with E2EE loopback, anti-loopback, sensitive filtering, and Named Pipe server.
- **Phase 2**: iOS Host App + pure UIKit Keyboard Extension (`< 35 MB` `XCTMemoryMetric` gate).
- **Phase 3**: Windows pure-offline TSF IME (`apps/windows-tsf`, Direct2D candidate & clipboard UI, `dumpbin /imports` audit).
- **Phase 4**: Android dual-APK (`apps/android-ime`, `apps/android-sync`) & macOS IMK + LaunchAgent (`apps/macos`).
- **Phase 5**: Lightweight offline online-handwriting recognition (3–8 MB coordinate-sequence ONNX/CoreML model — strictly non-OCR).

---

## Build & Test Instructions

### Prerequisites

- **Rust / Cargo** (stable, with `rustfmt` and `clippy` components)
- **Windows**: Visual Studio 2022 Build Tools with MSVC (`cl.exe`, `dumpbin.exe`)
- **Docker** *(optional, for self-hosted `relay-server` container validation)*

### Linux (Cross-Platform Core & Relay)

```bash
# Format check, zero-warning Clippy, and tests across cross-platform crates
for m in core-rust/tact-core/Cargo.toml core-rust/tact-sync/Cargo.toml relay-server/Cargo.toml; do
  cargo fmt --manifest-path "$m" -- --check
  cargo clippy --manifest-path "$m" --all-targets -- -D warnings
  cargo test --manifest-path "$m" --all-targets
done

# Gesture trajectory playback tests
cargo test --manifest-path core-rust/tact-core/Cargo.toml trajector

# Relay server Docker build validation
docker build -f relay-server/Dockerfile -t tactinput-relay:ci ./relay-server
```

---

## Windows Quickstart (PowerShell)

```powershell
# 1. Ensure Cargo is on PATH
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

# 2. Run formatting, zero-warning clippy, and unit/integration tests across all crates
$crates = @(
  "core-rust/tact-core/Cargo.toml",
  "core-rust/tact-sync/Cargo.toml",
  "relay-server/Cargo.toml",
  "apps/windows-daemon/Cargo.toml",
  "apps/windows-tsf/Cargo.toml"
)
foreach ($m in $crates) {
  cargo fmt --manifest-path $m -- --check
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  cargo clippy --manifest-path $m --all-targets -- -D warnings
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  cargo test --manifest-path $m --all-targets
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

# 3. Verify gesture trajectory playback tests
cargo test --manifest-path core-rust/tact-core/Cargo.toml trajector

# 4. Build the pure-offline Windows TSF DLL and run the zero-network dumpbin audit
cargo build --release --manifest-path apps/windows-tsf/Cargo.toml
$meta = cargo metadata --manifest-path apps/windows-tsf/Cargo.toml --no-deps --format-version 1 | ConvertFrom-Json
$dll = Join-Path $meta.target_directory "release\tactinput_tsf.dll"
$dumpbin = "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\dumpbin.exe"
$imports = & $dumpbin /imports $dll
if ($imports | Select-String -Pattern '(?i)\b(WS2_32|WINHTTP|WININET)\.dll\b') {
  throw "Zero-network audit failed: forbidden network DLL import detected!"
}
Write-Host "PASS: tactinput_tsf.dll has zero network DLL imports."
```

### Running the Self-Hosted Relay & Windows Daemon Locally

```powershell
# Start the local zero-knowledge WebSocket relay server
cargo run --manifest-path relay-server/Cargo.toml

# In another terminal, start the Windows clipboard sync daemon
cargo run --manifest-path apps/windows-daemon/Cargo.toml
```

---

## Security & Privacy Guarantees

- **Zero-Network IME**: Statically verified in CI via `cargo tree` (`tact-core` & `windows-tsf`) and MSVC `dumpbin /imports` (`tactinput_tsf.dll` forbids `WS2_32.dll`, `WINHTTP.dll`, `WININET.dll`).
- **Sensitive Clipboard Protection**: Automatically drops password-manager / concealed clipboard entries (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore`, `EXTRA_IS_SENSITIVE`, `org.nspasteboard.ConcealedType` / `TransientType`).
- **Anti-Loopback**: 2-second SHA-256 hash window prevents remote-to-local clipboard writes from triggering outbound sync loops.
- **Zero-Knowledge Relay**: Relay only routes opaque encrypted frames by room ID; plaintext never leaves user devices.
