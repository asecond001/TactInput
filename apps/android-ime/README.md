# TactInput — Android Pure-Offline IME (Planned: Phase 4)

> **Status**: Placeholder — scheduled for **Phase 4** in [`e2ee.md`](../../e2ee.md) (§3 & §6.1).

## Planned Architecture

`apps/android-ime` is the primary Android Input Method (`InputMethodService`), implemented with **Kotlin + custom `Canvas` View** (no Flutter/React Native) and linked exclusively against the pure-offline **`core-rust/tact-core`** crate via `UniFFI` JNI bindings.

- Reuses the shared RIME/Pinyin offline engine and **Swipe 3-in-1** gesture state machine verified by [`tests/trajectories/`](../../tests/trajectories/).
- Communicates with the companion sync APK ([`apps/android-sync`](../android-sync/README.md)) over a signature-protected **AIDL** IPC channel.

## Hard Architectural & CI Gates (`e2ee.md` §2, §3, §6.1)

- **Zero Network Permissions (CI-Enforced)**: `AndroidManifest.xml` MUST **NEVER** declare `android.permission.INTERNET` or any network access permission.
- **Signature-Level IPC Isolation**:
  - Signed with the exact same private signing certificate as `apps/android-sync`.
  - Binds via a custom `android:protectionLevel="signature"` permission.
  - Performs secondary verification of the peer UID's signing certificate **SHA-256 fingerprint** in `onBind()`.
- **Large Clipboard Streaming**: Clipboard payloads larger than **100 KB** are streamed via `ParcelFileDescriptor` to avoid Android's 1 MB Binder transaction buffer limit.
- **Latency & Cleanliness**: Single-key / first-frame latency `< 16 ms`; zero telemetry or cloud dictionary traffic.
