# TactInput — AI-First Engineering Guide (`AGENTS.md`)

> Authoritative operational reference for AI coding agents and contributors working on **TactInput**.
> Master product vision, architecture, and phased milestones live in [`e2ee.md`](e2ee.md).

---

## 1. Mission & Engineering Pillars (`e2ee.md` §2)

TactInput is a cross-platform, physically verifiable **zero-network Input Method Editor (IME)** paired with an **end-to-end encrypted (E2EE) clipboard sync** architecture (LAN-first mDNS + self-hosted zero-knowledge WebSocket relay).

Every change MUST uphold these 4 pillars:

1. **Monorepo with Strict Crate Isolation**: Rust shared core + native platform UI shells (`UniFFI` typed cross-language bindings). Never merge offline IME logic and networking/sync code into a single crate.
2. **Headless Testing**: Gesture state machine, sensitive clipboard filtering, 2-second SHA-256 anti-loopback, E2EE crypto, RIME/Pinyin engine, and IPC wire codecs MUST run headlessly in seconds via `cargo test` with no GUI or emulator required.
3. **Binary & Manifest Static Gates**: CI statically audits compiled IME binaries (`dumpbin /imports` on Windows) and dependency trees (`cargo tree`) to guarantee physical offline isolation can never silently regress.
4. **Hard Performance, Security & Memory Redlines**: Zero clippy warnings, sensitive clipboard drop-on-sight, 2-second SHA-256 anti-loopback, `< 16 ms` key/frame latency, iOS `< 35 MB` peak memory ceiling, and coordinate-sequence online handwriting (never image OCR).

---

## 2. Monorepo Structure & Zero-Network Crate Split

```text
/
├── Cargo.toml                            # Root workspace manifest (resolver = "2", all 9 Rust crates)
├── Cargo.lock                            # Single unified workspace lockfile
├── AGENTS.md                             # This file — AI build/test/redline contract
├── README.md                             # Project overview, Windows quickstart & release guide
├── e2ee.md                               # Master architecture blueprint & roadmap
├── .github/workflows/
│   ├── ci.yml                            # CI gates (fmt, clippy, tests, trajectories, dumpbin, Docker)
│   └── release-windows.yml               # Windows tag/manual release build + zero-network audit + GitHub Release upload
├── scripts/
│   └── build_windows_release.ps1         # Local/CI Windows release pipeline -> dist/TactInputSetup-<ver>-x64.exe
├── core-rust/
│   ├── tact-core/                        # 100% PURE OFFLINE shared crate (ZERO network dependencies)
│   └── tact-sync/                        # Networking + encrypted storage crate (sync daemons ONLY)
├── relay-server/                         # Self-hosted zero-knowledge WebSocket relay (Rust + Dockerfile)
├── apps/
│   ├── windows-daemon/                   # Windows background sync daemon (clipboard listener + tray + Named Pipe server)
│   ├── windows-ime-engine/               # Pure-offline out-of-process Windows IME engine (tactinput-ime-engine.exe)
│   ├── windows-tsf/                      # Windows pure-offline thin TSF IME DLL (tactinput_tsf.dll) + layered Direct2D UI
│   ├── windows-app/                      # Standalone native Win32 desktop client & WinHTTP updater (TactInput.exe)
│   ├── windows-installer/                # Self-contained Win32 SFX installer, safe updater & uninstaller (tactinput-setup)
│   ├── ios/                              # Phase 2: iOS Host App (sync) + pure UIKit Keyboard Extension
│   ├── android-ime/                      # Phase 4: Android network-free IME APK (no INTERNET permission)
│   ├── android-sync/                     # Phase 4: Android companion sync APK (signature-protected AIDL)
│   └── macos/                            # Phase 4: macOS offline IMK IME + LaunchAgent daemon (XPC/Unix Socket)
├── tools/
│   └── tact-dict-builder/                # Pure-offline TACTDICT v2 compiler, manifest builder & inspector CLI
└── tests/
    └── trajectories/                     # Automated JSON touch trajectory playback test fixtures
```

### CRITICAL: Why `core-rust` Is Split Into `tact-core` vs `tact-sync`

Cargo workspace feature unification can pull optional dependencies of one workspace member into another if networking features live behind feature flags in the same crate. To **physically guarantee** that `apps/windows-tsf` (`tactinput_tsf.dll`) and mobile IME extensions NEVER transitively link `WS2_32.dll`, `WINHTTP.dll`, or `WININET.dll`:

| Crate | Allowed Consumers | Forbidden Dependencies | Responsibilities |
| :--- | :--- | :--- | :--- |
| **`core-rust/tact-core`** | `windows-tsf`, `windows-app`, `ios` Keyboard Extension, `android-ime`, `macos` IMK, AND `tact-sync` | **ZERO networking**: NO `tokio`, `mio`, `socket2`, `tungstenite`, `mdns`, `reqwest`, `hyper`, `std::net`, `WS2_32`, `WINHTTP`, `WININET` | `crypto` (X25519 + HKDF-SHA256 + XChaCha20-Poly1305 / AES-256-GCM), `antiloop` (2s SHA-256), `sensitive` (cross-platform clipboard filter), `gesture` (Swipe 3-in-1 state machine), `ime` (offline RIME/Pinyin engine + `mmap` dicts), `ipc` (pure-data Named Pipe wire framing), `uniffi_api` |
| **`core-rust/tact-sync`** | `windows-daemon`, `ios` Host App, `android-sync`, `macos` LaunchAgent (**NEVER** `windows-tsf` or any IME!) | Must never leak plaintext clipboard data to disk or logs | `storage` (SQLCipher / per-record AEAD encrypted clipboard history), `transport` (LAN-first mDNS + direct sync + WebSocket relay fallback), `engine` (E2EE sync orchestrator) |

**Rule**: `apps/windows-tsf` MAY ONLY depend on `core-rust/tact-core` (plus offline Win32 COM/TSF/Direct2D/Named Pipe APIs). It MUST NEVER depend on `core-rust/tact-sync` or any networking crate. `apps/windows-app` (`TactInput.exe` — native Win32 GUI + WinHTTP updater, zero Electron/WebView2) and `apps/windows-installer` (`tactinput-setup` SFX packager/installer/updater/uninstaller) are separate user-facing processes that share `%LOCALAPPDATA%\TactInput\data\` (`config.json`, `clipboard.db`, `app_settings.json`, `updates\`) and the `Local\TactInputDaemonShutdown` Win32 event with `apps/windows-daemon`.

---

## 3. Environment Setup

### Windows (PowerShell — Primary Local Development)

Prepend Cargo to `PATH` in every fresh shell session if not already present:

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
```

Expected local tool paths:
- **Rust / Cargo**: `C:\Users\black\.cargo\bin` (Rust 1.100.0+)
- **MSVC `cl.exe` / `dumpbin.exe`**: `C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64`
  - Portable discovery (CI & other machines): locate via `${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe`.

### Linux (Cross-Platform Core, Relay & CI)

- Standard Rust stable toolchain (`rustfmt`, `clippy`) + Docker Engine (for `relay-server/Dockerfile`).
- `apps/windows-daemon` and `apps/windows-tsf` target Win32/COM/Direct2D and are built/tested on Windows (`windows-latest` in CI); `core-rust/tact-core`, `core-rust/tact-sync`, and `relay-server` build and test natively on both Linux and Windows.

---

## 4. Exact Build, Lint, Test & Audit Commands

### 4.1 Formatting Check

```powershell
# Windows (PowerShell) — checks all 8 Rust workspace crates
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo fmt --all -- --check
```

```bash
# Linux (cross-platform crates)
for m in core-rust/tact-core/Cargo.toml core-rust/tact-sync/Cargo.toml relay-server/Cargo.toml; do
  cargo fmt --manifest-path "$m" -- --check
done
```

### 4.2 Zero-Warning Clippy Gate (Mandatory)

**Rule**: Every crate MUST pass `cargo clippy --all-targets -- -D warnings` with **ZERO warnings**. Do not paper over real issues with broad `#[allow(...)]` attributes.

```powershell
# Windows (PowerShell) — all 9 workspace crates + UniFFI feature
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
foreach ($m in @(
  "core-rust/tact-core/Cargo.toml",
  "core-rust/tact-sync/Cargo.toml",
  "relay-server/Cargo.toml",
  "apps/windows-daemon/Cargo.toml",
  "apps/windows-ime-engine/Cargo.toml",
  "apps/windows-tsf/Cargo.toml",
  "apps/windows-app/Cargo.toml",
  "apps/windows-installer/Cargo.toml",
  "tools/tact-dict-builder/Cargo.toml"
)) {
  cargo clippy --manifest-path $m --all-targets -- -D warnings
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
cargo clippy --manifest-path core-rust/tact-core/Cargo.toml --features uniffi --all-targets -- -D warnings
```

```bash
# Linux (cross-platform crates)
for m in core-rust/tact-core/Cargo.toml core-rust/tact-sync/Cargo.toml relay-server/Cargo.toml; do
  cargo clippy --manifest-path "$m" --all-targets -- -D warnings
done
```

### 4.3 Test Execution

```powershell
# Windows (PowerShell) — full 9-crate workspace test suite
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
foreach ($m in @(
  "core-rust/tact-core/Cargo.toml",
  "core-rust/tact-sync/Cargo.toml",
  "relay-server/Cargo.toml",
  "apps/windows-daemon/Cargo.toml",
  "apps/windows-ime-engine/Cargo.toml",
  "apps/windows-tsf/Cargo.toml",
  "apps/windows-app/Cargo.toml",
  "apps/windows-installer/Cargo.toml",
  "tools/tact-dict-builder/Cargo.toml"
)) {
  cargo test --manifest-path $m --all-targets
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

# Run gesture trajectory playback tests explicitly
cargo test --manifest-path core-rust/tact-core/Cargo.toml trajector
```

```bash
# Linux (cross-platform crates + trajectory playback)
for m in core-rust/tact-core/Cargo.toml core-rust/tact-sync/Cargo.toml relay-server/Cargo.toml; do
  cargo test --manifest-path "$m" --all-targets
done
cargo test --manifest-path core-rust/tact-core/Cargo.toml trajector
```

### 4.4 Offline Dependency Tree Audit (`cargo tree`)

Verify `core-rust/tact-core` and `apps/windows-tsf` contain ZERO networking crates (`tokio`, `mio`, `socket2`, `tungstenite`, `mdns`, `reqwest`, `hyper`, `ws2_32`, `winhttp`, `wininet`):

```powershell
# Windows (PowerShell)
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
foreach ($m in @("core-rust/tact-core/Cargo.toml", "apps/windows-tsf/Cargo.toml", "apps/windows-ime-engine/Cargo.toml")) {
  $tree = cargo tree --manifest-path $m --prefix none
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  $bad = $tree | Select-String -Pattern '(?i)^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'
  if ($bad) {
    Write-Error "Forbidden networking crate in ${m}:`n$($bad -join "`n")"
    exit 1
  }
}
```

```bash
# Linux (bash)
TREE=$(cargo tree --manifest-path core-rust/tact-core/Cargo.toml --prefix none)
if echo "$TREE" | grep -iE '^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'; then
  echo "ERROR: Forbidden networking crate in core-rust/tact-core" >&2
  exit 1
fi
```

### 4.5 Windows TSF DLL Build & `dumpbin /imports` Zero-Network Audit

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo build --release --manifest-path apps/windows-tsf/Cargo.toml
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$meta = cargo metadata --manifest-path apps/windows-tsf/Cargo.toml --no-deps --format-version 1 | ConvertFrom-Json
$dll = Join-Path $meta.target_directory "release\tactinput_tsf.dll"
$dumpbin = "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\dumpbin.exe"

$imports = & $dumpbin /imports $dll
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$banned = $imports | Select-String -Pattern '(?i)\b(WS2_32|WINHTTP|WININET)\.dll\b'
if ($banned) {
  Write-Error "ZERO-NETWORK AUDIT FAILED — forbidden DLL imports:`n$($banned -join "`n")"
  exit 1
}
Write-Host "PASS: $dll contains ZERO WS2_32.dll, WINHTTP.dll, or WININET.dll imports."
```

### 4.6 Relay Server Docker Build Validation

```bash
docker build -f relay-server/Dockerfile -t tactinput-relay:ci ./relay-server
```

### 4.7 Windows Standalone `.exe` Release Packaging

Builds all 4 Windows release binaries (`windows-daemon`, `windows-tsf`, `windows-app`, `windows-installer`), runs the mandatory `cargo tree` + `dumpbin /imports` zero-network audit on `tactinput_tsf.dll`, packs `dist\TactInputSetup-<version>-x64.exe` + `dist\manifest.json` + `dist\SHA256SUMS.txt`, and executes `--verify`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build_windows_release.ps1 -Version 0.2.0
```

---

## 5. Headless Testing Rules (`e2ee.md` §2.2)

1. **Zero-UI Core Verification**: All domain logic — gesture state machine, sensitive clipboard detector, 2-second SHA-256 anti-loopback, E2EE cryptographic primitives, RIME/Pinyin composition (`nihao` -> `你好`), and IPC framing — MUST be unit- and integration-tested via `cargo test` in seconds with no desktop window, display server, or mobile simulator.
2. **Gesture Trajectory Playback (`tests/trajectories/`)**:
   - Store deterministic JSON coordinate sequences in `tests/trajectories/*.json` covering:
     - Normal tap & rapid consecutive typing
     - Single-key short upward swipe-up symbol (`vertical angle < 30°`)
     - Horizontal cursor movement (spacebar or full keyboard)
     - Cross-2+-key / cross-4-key glide typing trajectory decode
     - Swipe-up symbol vs. glide typing conflict resolution
     - Accidental touch jitter rejection
   - `tact-core` tests MUST load `tests/trajectories/*.json` and assert **100% event-stream match**.
3. **Ephemeral In-Process Network Loopback**:
   - `relay-server` exposes `start_server(bind_addr)` supporting `127.0.0.1:0` so `relay-server`, `tact-sync`, and `windows-daemon` tests run full dual-node encrypted sync loopback stress tests in-process with zero external infrastructure.
4. **Coverage & Quality Target**: Phase 0 shared core targets `> 85%` test coverage and `0` clippy warnings.

---

## 6. Hard Architectural, Security & Performance Redlines

Violating any item below is a **CI-blocking defect**:

### 6.1 Zero-Network Physical Isolation (IME Binaries)
- **Windows TSF (`tactinput_tsf.dll`)**: `dumpbin /imports` MUST show **ZERO** `WS2_32.dll`, `WINHTTP.dll`, or `WININET.dll` imports. All daemon communication happens strictly over Windows Named Pipes (`apps/windows-daemon`).
- **`core-rust/tact-core`**: MUST NOT depend on any async runtime, socket, HTTP, WebSocket, or mDNS crate, and MUST NOT use `std::net`.
- **Android (`apps/android-ime`)**: `AndroidManifest.xml` MUST NOT declare `android.permission.INTERNET` (CI-enforced); IPC uses same-cert `android:protectionLevel="signature"` AIDL + UID cert SHA-256 verification in `onBind()` + `ParcelFileDescriptor` for payloads `> 100 KB`.
- **iOS (`apps/ios`)**: Keyboard Extension MUST function with `RequestsOpenAccess = NO` for core typing; communicates with Host App solely via App Groups + Darwin Notifications.
- **macOS (`apps/macos`)**: Offline IMK bundle communicates with `LaunchAgent` solely via XPC / Unix Domain Socket.

### 6.2 Sensitive Clipboard Filtering
Immediately discard clipboard payloads carrying OS password-manager / concealed markers — **NEVER store locally, NEVER log, NEVER encrypt/sync**:
- **Windows**: `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore`
- **Android**: `ClipDescription.EXTRA_IS_SENSITIVE`
- **macOS**: `org.nspasteboard.ConcealedType`, `org.nspasteboard.TransientType`

### 6.3 2-Second SHA-256 Anti-Loopback
- Before writing any remotely received payload into the local OS clipboard, record its **SHA-256 hash** and timestamp.
- Any local clipboard-change event matching that SHA-256 hash within **2 seconds** MUST be silently suppressed (**0 outbound packets**) to prevent infinite sync echo storms.

### 6.4 Zero-Knowledge E2EE & Encrypted-at-Rest Storage
- Key exchange & AEAD: **X25519 + HKDF-SHA256 + XChaCha20-Poly1305 / AES-256-GCM**.
- **Zero-Knowledge Relay (`relay-server`)**: Forwards opaque encrypted frames verbatim to other peers in the same room (never echoes back to sender). MUST NEVER inspect, decrypt, persist to disk, or log payload contents.
- **Encrypted Local Storage (`tact-sync`)**: Plaintext clipboard history MUST NEVER touch disk (`SQLCipher` / per-record XChaCha20-Poly1305 AEAD).

### 6.5 Native UI & Performance / Memory Ceilings
- **NO heavy cross-platform UI frameworks**: Strictly NO Flutter, React Native, or Electron on any platform.
- **Latency**: Single-key / first-frame response `< 16 ms`.
- **Windows Daemon (W1)**: Dual-instance E2EE round-trip `< 100 ms` (Phase 1 CI) / `< 200 ms` (W1); Named Pipe 1,000-request stress test `< 5 MB` memory delta and zero deadlocks.
- **Windows Direct2D Candidate UI (W3)**: High-DPI aware (`100%`, `150%`, `200%` offscreen snapshot verified), non-activating (`WS_EX_NOACTIVATE`), P99 frame render time `< 8 ms` at 30 updates/sec.
- **iOS Keyboard Extension Memory Ceiling (I4)**: Peak physical memory strictly **`< 35 MB`** under `XCTMemoryMetric` (2,000 continuous chars + 50 mode/panel switches; Jetsam kills extensions at ~40–60 MB). Pure UIKit only, read-only `mmap` RIME dictionaries (`< 5 MB` dirty memory), cold start `< 150 ms` (controller creation through first layout, excluding Apple's `UIInputViewController.init`, which the test reports separately because it swings ~60–700 ms on CI simulators).

### 6.6 Offline Online-Handwriting Recognition (Phase 5 — Non-OCR Mandate)
- **NEVER use image-based OCR models**: Image OCR networks are far too large in binary size and RAM and will immediately OOM iOS Keyboard Extensions.
- **MUST use Online Handwriting Recognition** over stroke coordinate sequences `[(dx, dy, pen_state), ...]`: lightweight 1D-CNN + GRU or tiny Transformer trained on **CASIA-OLHWDB**, quantized to **3–8 MB** ONNX / CoreML, Top-5 accuracy `> 92%`, single inference `< 15 ms` (target `< 10 ms`), respecting the iOS `< 35 MB` ceiling.

---

## 7. Multi-Agent & Git Hygiene

- Respect directory ownership boundaries; do not edit crates owned by another parallel agent without coordination.
- **NEVER run `git add .` or `git add -A`** when parallel agents are active in the workspace — stage only explicit file paths (`git add <path1> <path2> ...`).
- Never commit local SQLite databases (`*.db`, `*.sqlcipher`), key material (`*.key`, `*.pem`), `.env` files, or build/release artifacts (`target/`, `dist/`, `*.dll`, `*.exe`).
- Keep `UniFFI` definitions strongly typed so cross-language contract breaks fail at compile time.
