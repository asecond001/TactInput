#!/usr/bin/env bash
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
export IPHONEOS_DEPLOYMENT_TARGET=17.0
SIM_TARGET=x86_64-apple-ios
[[ $(uname -m) != arm64 ]] || SIM_TARGET=aarch64-apple-ios-sim
TARGETS=("$SIM_TARGET")
[[ ${1:-} == --sim-only ]] || TARGETS+=(aarch64-apple-ios)
TREE=$(cargo tree --locked -p tact-core --features uniffi --prefix none)
if echo "$TREE" | grep -iE '^(mio|hyper)([_-]| )|^[^ ]*(tokio|socket2|tungstenite|mdns|reqwest|ws2_32|winhttp|wininet)'; then exit 1; fi
cargo build --locked -p tact-uniffi-bindgen
# Generate from proc-macro metadata, not the documentation-only UDL.
for crate in tact-core tact-sync; do
  lib=${crate//-/_}
  features=uniffi
  [[ $crate != tact-sync ]] || features=uniffi,tact-core/uniffi
  cargo build --locked -p "$crate" --features "$features" --lib
  target/debug/tact-uniffi-bindgen generate --library "target/debug/lib${lib}.dylib" --metadata-no-deps --language swift --no-format --out-dir "apps/ios/Generated/$crate"
done
for target in "${TARGETS[@]}"; do
  rustup target add "$target"
  sdk=iphonesimulator
  [[ $target != aarch64-apple-ios ]] || sdk=iphoneos
  # Separate invocations prevent sync networking features from entering the core archive.
  for crate in tact-core tact-sync; do
    features=uniffi
    # The host links one Rust archive, including both FFI interfaces. The
    # keyboard independently links only the offline core archive above.
    [[ $crate != tact-sync ]] || features=uniffi,tact-core/uniffi
    SDKROOT="$(xcrun --sdk "$sdk" --show-sdk-path)" cargo build --locked -p "$crate" --features "$features" --lib --release --target "$target"
  done
done
for crate in tact-core tact-sync; do
  lib=${crate//-/_}
  module=TactCoreNative
  [[ $crate != tact-sync ]] || module=TactSyncNative
  generated="apps/ios/Generated/$crate"
  headers="apps/ios/Frameworks/Headers/$module"
  mkdir -p "$headers"
  cp "$generated/$module.h" "$headers/"
  cp "$generated/$module.modulemap" "$headers/module.modulemap"
  # Xcode flattens static XCFramework Headers into one shared include directory.
  # Namespace each package so the two module.modulemap outputs never collide.
  packaged_headers="apps/ios/Frameworks/XCHeaders/$module"
  mkdir -p "$packaged_headers/$module"
  # Swift wrapper targets use the source Headers module map. Shipping another
  # copy in Xcode's global include path causes module redefinition diagnostics.
  rm -f "$packaged_headers/$module/module.modulemap"
  cp "$headers/$module.h" "$packaged_headers/$module/"
  args=()
  for target in "${TARGETS[@]}"; do
    args+=(-library "$ROOT_DIR/target/$target/release/lib${lib}.a" -headers "$ROOT_DIR/$packaged_headers")
  done
  output="$ROOT_DIR/apps/ios/Frameworks/$module.xcframework"
  rm -rf "$output"
  xcodebuild -create-xcframework "${args[@]}" -output "$output"
done
(cd apps/ios && xcodegen generate)
