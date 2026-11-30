#!/usr/bin/env bash
set -euo pipefail

# Build TactCoreFFI.xcframework (100% pure offline) and TactSyncFFI.xcframework (Host App only)
# for iOS device + simulator, generate Swift UniFFI bindings, and run xcodegen.
# Usage: scripts/build_ios_xcframework.sh [--sim-only]

SIM_ONLY=false
if [[ "${1:-}" == "--sim-only" ]]; then
  SIM_ONLY=true
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IOS_DIR="${ROOT_DIR}/apps/ios"
FW_DIR="${IOS_DIR}/Frameworks"
GEN_DIR="${IOS_DIR}/Generated"
mkdir -p "${FW_DIR}/Headers" "${FW_DIR}/Libs" "${GEN_DIR}"

echo "==> Running mandatory zero-network cargo tree audit on core-rust/tact-core..."
TREE=$(cargo tree --manifest-path "${ROOT_DIR}/core-rust/tact-core/Cargo.toml" --features uniffi --prefix none)
if echo "${TREE}" | grep -iE '^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'; then
  echo "ERROR: Forbidden networking crate detected in core-rust/tact-core!" >&2
  exit 1
fi

ARCH=$(uname -m)
if [[ "${ARCH}" == "arm64" ]]; then
  SIM_TARGET="aarch64-apple-ios-sim"
else
  SIM_TARGET="x86_64-apple-ios"
fi
DEV_TARGET="aarch64-apple-ios"

rustup target add "${SIM_TARGET}"
if [[ "${SIM_ONLY}" == "false" ]]; then
  rustup target add "${DEV_TARGET}"
fi

echo "==> Building tact-core (uniffi) for ${SIM_TARGET}..."
cargo build --release --manifest-path "${ROOT_DIR}/core-rust/tact-core/Cargo.toml" --features uniffi --target "${SIM_TARGET}"

echo "==> Building tact-sync (uniffi) for ${SIM_TARGET}..."
cargo build --release --manifest-path "${ROOT_DIR}/core-rust/tact-sync/Cargo.toml" --features uniffi --target "${SIM_TARGET}"

if [[ "${SIM_ONLY}" == "false" ]]; then
  echo "==> Building tact-core & tact-sync for ${DEV_TARGET}..."
  cargo build --release --manifest-path "${ROOT_DIR}/core-rust/tact-core/Cargo.toml" --features uniffi --target "${DEV_TARGET}"
  cargo build --release --manifest-path "${ROOT_DIR}/core-rust/tact-sync/Cargo.toml" --features uniffi --target "${DEV_TARGET}"
fi

# Generate Swift UniFFI bindings if uniffi-bindgen is installed
if command -v uniffi-bindgen >/dev/null 2>&1; then
  echo "==> Generating Swift UniFFI bindings..."
  uniffi-bindgen generate "${ROOT_DIR}/core-rust/tact-core/src/tact_core.udl" --language swift --out-dir "${GEN_DIR}/TactCoreFFI"
  uniffi-bindgen generate "${ROOT_DIR}/core-rust/tact-sync/src/tact_sync.udl" --language swift --out-dir "${GEN_DIR}/TactSyncFFI"
else
  echo "NOTE: uniffi-bindgen not found in PATH; install uniffi-bindgen to regenerate Swift wrappers."
fi

create_xcframework() {
  local crate_lib="$1"
  local fw_name="$2"
  local header_src="$3"
  local out_xc="${FW_DIR}/${fw_name}.xcframework"
  rm -rf "${out_xc}"

  local sim_lib="${ROOT_DIR}/target/${SIM_TARGET}/release/lib${crate_lib}.a"
  local args=(-library "${sim_lib}" -headers "${header_src}")

  if [[ "${SIM_ONLY}" == "false" ]]; then
    local dev_lib="${ROOT_DIR}/target/${DEV_TARGET}/release/lib${crate_lib}.a"
    args+=(-library "${dev_lib}" -headers "${header_src}")
  fi

  xcodebuild -create-xcframework "${args[@]}" -output "${out_xc}"
}

if [[ -d "${GEN_DIR}/TactCoreFFI" ]]; then
  mkdir -p "${FW_DIR}/Headers/TactCoreFFI"
  cp "${GEN_DIR}/TactCoreFFI/"*.h "${FW_DIR}/Headers/TactCoreFFI/" 2>/dev/null || true
  cp "${GEN_DIR}/TactCoreFFI/"*.modulemap "${FW_DIR}/Headers/TactCoreFFI/module.modulemap" 2>/dev/null || true
  create_xcframework "tact_core" "TactCoreFFI" "${FW_DIR}/Headers/TactCoreFFI"
fi

if [[ -d "${GEN_DIR}/TactSyncFFI" ]]; then
  mkdir -p "${FW_DIR}/Headers/TactSyncFFI"
  cp "${GEN_DIR}/TactSyncFFI/"*.h "${FW_DIR}/Headers/TactSyncFFI/" 2>/dev/null || true
  cp "${GEN_DIR}/TactSyncFFI/"*.modulemap "${FW_DIR}/Headers/TactSyncFFI/module.modulemap" 2>/dev/null || true
  create_xcframework "tact_sync" "TactSyncFFI" "${FW_DIR}/Headers/TactSyncFFI"
fi

if command -v xcodegen >/dev/null 2>&1; then
  echo "==> Generating Xcode project via xcodegen..."
  (cd "${IOS_DIR}" && xcodegen generate)
fi

echo "DONE: iOS frameworks and Xcode project prepared under ${IOS_DIR}"
