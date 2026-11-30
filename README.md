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
| **`apps/windows-daemon`** | Rust + Win32 API | **Networking Allowed** (background process) | `AddClipboardFormatListener`, Windows sensitive format filtering, E2EE LAN/relay sync, encrypted history DB, Named Pipe IPC server, system tray, `Local\TactInputDaemonShutdown` clean stop |
| **`apps/windows-tsf`** | Rust + COM TSF + Direct2D | **Pure Offline** (`dumpbin /imports` audited) | Native Windows TSF IME (`tactinput_tsf.dll`), Direct2D high-DPI non-activating (`WS_EX_NOACTIVATE`) candidate & clipboard overlay, Named Pipe IPC client |
| **`apps/windows-app`** | Rust + pure Win32 GUI + WinHTTP | **Standalone Desktop Client** (zero Electron/WebView2) | `TactInput.exe`: Overview / IME Settings / Dict Manager (`.scel`/`.dict.yaml`/`.txt` + SHA-256 static feeds) / Sync Settings / Clipboard History / Updates UI, daemon control, TSF registration, WinHTTP software updater |
| **`apps/windows-installer`** | Rust + pure Win32 GUI (`TACTSFX1`) | **Self-Contained SFX Installer** | `TactInputSetup-<version>-x64.exe` & `Uninstall.exe`: GUI wizard + silent CLI install (includes `dicts/base_zh.tactdict` + `base_en.tactdict`), locked-DLL safe in-place update preserving `data\`, clean uninstall, ARP/shortcuts/autostart |
| **`tools/tact-dict-builder`** | Rust (`tact-core` offline) | **Pure Offline CLI Tool** | Compiles `.scel` / `.dict.yaml` / `.txt` + bigrams into `TACTDICT v2` `.tactdict` mmap packs and builds `dict-manifest.json` |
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

## Windows Quickstart & Verification (PowerShell)

### 1. Build, Lint & Full Workspace Tests

```powershell
# Ensure Cargo is on PATH
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

# Run formatting, zero-warning clippy, and unit/integration tests across all 8 workspace crates
cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$crates = @(
  "core-rust/tact-core/Cargo.toml",
  "core-rust/tact-sync/Cargo.toml",
  "relay-server/Cargo.toml",
  "apps/windows-daemon/Cargo.toml",
  "apps/windows-tsf/Cargo.toml",
  "apps/windows-app/Cargo.toml",
  "apps/windows-installer/Cargo.toml",
  "tools/tact-dict-builder/Cargo.toml"
)
foreach ($m in $crates) {
  cargo clippy --manifest-path $m --all-targets -- -D warnings
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  cargo test --manifest-path $m --all-targets
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

# Verify UniFFI feature gate, gesture trajectory playback, and cross-component Daemon <-> TSF E2EE interop
cargo clippy --manifest-path core-rust/tact-core/Cargo.toml --features uniffi --all-targets -- -D warnings
cargo test --manifest-path core-rust/tact-core/Cargo.toml trajector
cargo test --manifest-path apps/windows-daemon/Cargo.toml --test tsf_daemon_interop
```

### 2. Zero-Network Static & Binary Audits (`AGENTS.md` §4.4–§4.5)

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

# Verify zero networking crates in tact-core and windows-tsf
foreach ($m in @("core-rust/tact-core/Cargo.toml", "apps/windows-tsf/Cargo.toml")) {
  $tree = cargo tree --manifest-path $m --prefix none
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  $bad = $tree | Select-String -Pattern '(?i)^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'
  if ($bad) { throw "Forbidden networking crate in ${m}:`n$($bad -join "`n")" }
}

# Build release TSF DLL and audit PE import table with MSVC dumpbin /imports
cargo build --release --manifest-path apps/windows-tsf/Cargo.toml
$meta = cargo metadata --manifest-path apps/windows-tsf/Cargo.toml --no-deps --format-version 1 | ConvertFrom-Json
$dll = Join-Path $meta.target_directory "release\tactinput_tsf.dll"
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$dumpbin = Get-ChildItem (Join-Path $vsPath 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe') | Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName

$imports = & $dumpbin /imports $dll
if ($imports | Select-String -Pattern '(?i)\b(WS2_32|WINHTTP|WININET)\.dll\b') {
  throw "Zero-network audit failed: forbidden network DLL import detected!"
}
Write-Host "PASS: $dll has zero WS2_32.dll, WINHTTP.dll, or WININET.dll imports."
```

### 3. Running `relay-server` & `tactinput-daemon`

```powershell
# Optional: start a self-hosted zero-knowledge WebSocket relay locally (default: 0.0.0.0:8080)
cargo run --release -p relay-server

# Start the Windows E2EE clipboard sync daemon (system tray + Named Pipe \\.\pipe\TactInputDaemon)
# Supports LAN-first mDNS discovery with automatic WebSocket relay fallback:
cargo run --release -p windows-daemon --bin tactinput-daemon -- `
  --secret "your-shared-e2ee-passphrase" `
  --room "my-devices" `
  --relay "ws://127.0.0.1:8080"

# Headless mode (no tray icon) or custom config file:
# tactinput-daemon --config path\to\daemon.json --headless
# Run `cargo run -p windows-daemon --bin tactinput-daemon -- --help` for all flags.
```

### 4. Registering & Using the Pure-Offline Windows TSF IME (`tactinput_tsf.dll`)

```powershell
# Build release DLL (outputs to target\release\tactinput_tsf.dll)
cargo build --release -p windows-tsf

# Register COM server & zh-CN TSF profile (run as Administrator for system-wide HKLM;
# without elevation, DllRegisterServer falls back to per-user HKCU):
powershell -ExecutionPolicy Bypass -File apps/windows-tsf/scripts/register_tsf.ps1

# Optional: run standalone Notepad UIA E2E harness after activating TactInput zh-CN profile
python apps/windows-tsf/scripts/e2e_notepad_uia.py --iterations 500 --check-chinese

# Unregister cleanly when finished:
powershell -ExecutionPolicy Bypass -File apps/windows-tsf/scripts/unregister_tsf.ps1
```

**IME Controls (once active)**:
- Type Pinyin (e.g., `nihao` + `1` or `Space` -> `你好`), `PageUp`/`PageDown` or `-`/`=` to paginate candidates, `Shift` to toggle Chinese (`中`) / English (`EN`) mode.
- Press `Ctrl+Shift+V` to open the Direct2D encrypted clipboard history popup fetched over the local Named Pipe (`\\.\pipe\TactInputDaemon`), and press `1`–`9` (or click) to commit an entry directly into the focused app without stealing window focus (`WS_EX_NOACTIVATE`).

### 5. Standalone Desktop Client (`TactInput.exe`) & Software Updater

```powershell
# Launch the native Win32 desktop app (Overview, Sync Settings, Clipboard History, Updates)
cargo run --release -p windows-app --bin TactInput

# Open directly to a specific tab (overview | sync | history | update) or minimized:
TactInput.exe --tab sync
TactInput.exe --tab update --check-update
TactInput.exe --minimized

# Headless CLI update check & SHA-256 verified download (supports GitHub Releases or custom manifest URL):
TactInput.exe --check-update
TactInput.exe --download-update --update-url "https://example.com/manifest.json" --out "$env:LOCALAPPDATA\TactInput\data\updates"
```

User data defaults to `%LOCALAPPDATA%\TactInput\data\` (`config.json`, encrypted `clipboard.db`, `app_settings.json`, `updates\`).

### 6. Packaging & Installing the Standalone Windows `.exe` Installer

`scripts/build_windows_release.ps1` builds all 4 Windows release binaries, enforces the `cargo tree` + `dumpbin /imports` zero-network audit on `tactinput_tsf.dll`, packs the self-contained `TACTSFX1` installer, and runs `--verify`:

```powershell
# Build dist\TactInputSetup-0.2.0-x64.exe, dist\manifest.json, and dist\SHA256SUMS.txt
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build_windows_release.ps1 -Version 0.2.0
```

Installer / Updater / Uninstaller CLI (double-clicking opens the native Win32 Setup Wizard):

```powershell
# Verify embedded SFX manifest and per-file SHA-256 digests
.\dist\TactInputSetup-0.2.0-x64.exe --verify

# Silent install to %LOCALAPPDATA%\TactInput (or custom --dir)
.\dist\TactInputSetup-0.2.0-x64.exe --install --silent
.\dist\TactInputSetup-0.2.0-x64.exe --install --dir "C:\Apps\TactInput" --silent --no-shortcuts --no-tsf-register --no-autostart --no-launch --no-arp

# Safe in-place update (stops daemon via Local\TactInputDaemonShutdown, stages locked DLL rename, preserves data\)
.\dist\TactInputSetup-0.2.0-x64.exe --update --dir "$env:LOCALAPPDATA\TactInput" --silent

# Clean uninstall (preserves data\ by default; pass --purge-data to remove encrypted DB & config)
& "$env:LOCALAPPDATA\TactInput\Uninstall.exe" --uninstall --silent
& "$env:LOCALAPPDATA\TactInput\Uninstall.exe" --uninstall --silent --purge-data
```

### 7. Publishing Windows Updates via GitHub Releases

`.github/workflows/release-windows.yml` automates testing, zero-network auditing, SFX packaging, and GitHub Release publishing so `TactInput.exe` can discover updates automatically via `manifest.json` or the GitHub Releases API:

```powershell
# Option A: Tag and push a semantic version tag (triggers release-windows.yml automatically)
git tag v0.2.0
git push origin v0.2.0

# Option B: Trigger manually via GitHub Actions workflow_dispatch
gh workflow run release-windows.yml -f version=0.2.0
```

For complete audit gates and cross-platform redlines, see [`AGENTS.md`](AGENTS.md).

---

## Security & Privacy Guarantees

- **Zero-Network IME**: Statically verified in CI via `cargo tree` (`tact-core` & `windows-tsf`) and MSVC `dumpbin /imports` (`tactinput_tsf.dll` forbids `WS2_32.dll`, `WINHTTP.dll`, `WININET.dll`).
- **Sensitive Clipboard Protection**: Automatically drops password-manager / concealed clipboard entries (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `Clipboard Viewer Ignore`, `EXTRA_IS_SENSITIVE`, `org.nspasteboard.ConcealedType` / `TransientType`).
- **Anti-Loopback**: 2-second SHA-256 hash window prevents remote-to-local clipboard writes from triggering outbound sync loops.
- **Zero-Knowledge Relay**: Relay only routes opaque encrypted frames by room ID; plaintext never leaves user devices.
