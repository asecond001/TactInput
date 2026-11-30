# TactInput — macOS IMK Input Method & LaunchAgent (Planned: Phase 4)

> **Status**: Placeholder — scheduled for **Phase 4** in [`e2ee.md`](../../e2ee.md) (§1.2, §2, §3).

## Planned Architecture

The macOS target follows TactInput's strict two-process isolation model using native **Swift + AppKit + InputMethodKit (IMK)**:

1. **Pure-Offline IMK Input Method (`core-rust/tact-core` only)**:
   - Native `InputMethodKit` server rendering candidate and clipboard overlays with AppKit (`< 16 ms` frame latency).
   - Links only the pure-offline `core-rust/tact-core` crate via `UniFFI`; carries no networking dependencies.
2. **Independent `LaunchAgent` Sync Daemon (`core-rust/tact-sync`)**:
   - Background user agent running the E2EE clipboard sync engine (LAN mDNS + self-hosted zero-knowledge WebSocket relay) and local encrypted clipboard history store.
   - Exchanges clipboard queries and sync state with the offline IMK bundle strictly over **XPC** or a local **Unix Domain Socket**.

## Hard Architectural & Security Redlines (`e2ee.md` §2)

- **Zero-Network IME Isolation**: The IMK binary must remain network-free and delegate all sync traffic to the `LaunchAgent`.
- **Sensitive Pasteboard Filtering**: Inspects `NSPasteboard` types and immediately discards `org.nspasteboard.ConcealedType` and `org.nspasteboard.TransientType` entries (password managers / ephemeral secrets) — never stored or synced.
- **2-Second SHA-256 Anti-Loopback**: Records SHA-256 hash + timestamp before remote-to-local pasteboard writes and ignores matching pasteboard changes for 2 seconds to prevent sync echo loops.
- **Protocol & Test Reuse**: Reuses the shared `core-rust` sync protocol, crypto suite, and [`tests/trajectories/`](../../tests/trajectories/) test suite.
