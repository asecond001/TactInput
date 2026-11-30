# TactInput — iOS App & Keyboard Extension (Planned: Phase 2)

> **Status**: Placeholder — scheduled for **Phase 2 (Milestones I1–I4)** in [`e2ee.md`](../../e2ee.md).

## Planned Architecture

The iOS target uses a two-target **Host App + Pure UIKit Keyboard Extension** split backed by the shared Rust core packaged via `UniFFI` as an `XCFramework`:

1. **Host App (Sync Companion — `core-rust/tact-sync`)**:
   - Performs E2EE clipboard synchronization (LAN mDNS discovery + zero-knowledge WebSocket relay fallback + APNs silent push wakeup).
   - Writes encrypted clipboard history into the shared **App Groups** container (`SQLCipher` / AEAD encrypted database) and notifies the keyboard via **Darwin Notifications**.
2. **Keyboard Extension (Pure UIKit — `core-rust/tact-core` only)**:
   - Built with **pure UIKit** (no SwiftUI in the extension) to avoid layout jitter and memory overhead.
   - Links only the offline `core-rust/tact-core` crate via `UniFFI`.
   - Loads RIME dictionaries via read-only `mmap` (`< 5 MB` dirty memory delta).
   - Implements the headless **Swipe 3-in-1** state machine (glide typing, cursor movement, single-key `< 30°` swipe-up symbols).
   - Provides a one-tap pull/push clipboard toolbar to avoid iOS 16+ repeated system paste banners.

## Hard Architectural & CI Gates (`e2ee.md` §5)

- **Strict Memory Ceiling**: `XCTMemoryMetric` peak physical memory MUST stay strictly **`< 35 MB`** (2,000 continuous characters + 50 mode/panel switches; iOS Jetsam terminates extensions around 40–60 MB).
- **Offline Capability**: `Info.plist` with `RequestsOpenAccess = NO` MUST retain 100% core typing functionality.
- **Latency Gates**: `XCTClockMetric` cold-start load `< 150 ms`, single-key response `< 16 ms`.
- **Trajectory Playback**: 100% pass rate on [`tests/trajectories/`](../../tests/trajectories/).
- **Future Phase 5 Handwriting**: Coordinate-sequence online handwriting model only (3–8 MB CoreML/ONNX) — **no image OCR models**.
