# TactInput — iOS App & Pure UIKit Keyboard Extension (Phase 2 · Liquid Glass)

> **Status**: Implemented with full PC feature parity (`apps/windows-app`, `apps/windows-daemon`, `apps/windows-tsf`) and native iOS 26 Liquid Glass UI (with graceful pre-iOS 26 fallback).

## Architecture & Zero-Network Split

1. **Host App (`TactInputApp` — SwiftUI + `core-rust/tact-sync` via `TactSyncFFI`)**:
   - Performs E2EE clipboard sync (LAN discovery + direct sync + zero-knowledge WebSocket relay fallback with None / Bearer Token / HMAC-SHA256 auth + APNs silent push wakeup).
   - Stores encrypted clipboard history in `<AppGroup>/data/clipboard.db` (`XChaCha20-Poly1305` per-row AEAD + key verification header) and shares `config.json`, `app_settings.json`, `gesture_settings.json`, and `sync_status.json` identically to PC's `%LOCALAPPDATA%\TactInput\data\`.
   - Implements all 4 Chinese desktop-parity tabs: **开始使用**, **剪贴板历史**, **多设备同步** (incl. QR pairing & collapsible **高级网络设置**), and **设置与更新** (Swipe 3-in-1 + Liquid Glass style + GitHub Releases / custom manifest checker).
2. **Keyboard Extension (`TactInputKeyboard` — Pure UIKit + `core-rust/tact-core` ONLY)**:
   - **Zero `SwiftUI`**, **Zero `TactSyncFFI`**, **Zero `Network`**, and `RequestsOpenAccess = NO` in `Info.plist`.
   - Loads RIME/Pinyin dictionary via read-only `mmap` (`tact_pinyin.tactdict`) + Swipe 3-in-1 state machine (glide typing, spacebar/full-keyboard cursor slide, `< 30°` single-key swipe-up symbols).
   - Renders native iOS 26 Liquid Glass (`UIGlassEffect`, `UIGlassContainerEffect`, `UICornerConfiguration`, `UIButton.Configuration.glass()`) with a single outer chassis glass view, capsule top toolbar container, and single reused key-press loupe so peak physical memory stays strictly **`< 35 MB`**.
   - Provides explicit **拉取 / 推送 / 剪贴板** toolbar controls backed by encrypted `keyboard_outbox.enc` + Darwin Notifications (`com.tactinput.ios.*`).

## Build & Verification (macOS)

```bash
# 1. Static isolation & Liquid Glass plist audit
bash scripts/audit_ios_isolation.sh

# 2. Build Rust UniFFI XCFrameworks + generate TactInput.xcodeproj via XcodeGen
bash scripts/build_ios_xcframework.sh --sim-only

# 3. Run XCTest suite (I1–I4: App Group crypto, 8 trajectory fixtures, offline gate, <35MB memory, Liquid Glass)
cd apps/ios
xcodebuild test -project TactInput.xcodeproj -scheme TactInputApp -destination "platform=iOS Simulator,name=iPhone 16" CODE_SIGNING_ALLOWED=NO
```
