# TactInput — Android E2EE Sync Companion App (Planned: Phase 4)

> **Status**: Placeholder — scheduled for **Phase 4** in [`e2ee.md`](../../e2ee.md) (§3 & §6.1).

## Planned Architecture

`apps/android-sync` is the standalone companion APK that isolates all networking and encrypted clipboard storage away from [`apps/android-ime`](../android-ime/README.md). It links against **`core-rust/tact-sync`** (which depends on `core-rust/tact-core`) via `UniFFI` JNI bindings.

- **Network Isolation Boundary**: Holds `android.permission.INTERNET` and LAN discovery permissions so the main IME APK stays physically offline.
- **E2EE Sync Engine**: Performs LAN-first mDNS discovery and direct encrypted peer sync, automatically falling back to the self-hosted zero-knowledge WebSocket relay (`relay-server`).
- **Encrypted Local History**: Persists clipboard history exclusively in encrypted storage (`SQLCipher` / AEAD); plaintext is never written to disk.

## Hard Architectural & Security Redlines (`e2ee.md` §2 & §6.1)

- **Sensitive Clipboard Filtering**: Detects `ClipDescription.EXTRA_IS_SENSITIVE` (Android 13+ / password managers) and immediately drops matching items — never stored, logged, or synced.
- **2-Second SHA-256 Anti-Loopback**: Records the SHA-256 hash and timestamp of remote clipboard payloads before writing to `ClipboardManager`; suppresses matching clipboard change events within 2 seconds (0 outbound echo packets).
- **Signature-Protected AIDL Service**:
  - Same signing certificate as `apps/android-ime` with `android:protectionLevel="signature"`.
  - Verifies caller UID certificate **SHA-256 fingerprint** inside `onBind()`.
  - Uses `ParcelFileDescriptor` streaming for clipboard items exceeding **100 KB**.
