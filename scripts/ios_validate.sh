#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p artifacts/ios
node --test scripts/ios/test-release.mjs
bash scripts/audit_ios_isolation.sh
python3 scripts/build_base_dicts.py
# Measure the shipped optimization level without parallel benchmark contention.
cargo test --release --locked -p tact-core -p tact-sync --features tact-core/uniffi,tact-sync/uniffi --all-targets -- --test-threads=1
cargo clippy --locked -p tact-core -p tact-sync --features tact-core/uniffi,tact-sync/uniffi --all-targets -- -D warnings
bash scripts/build_ios_xcframework.sh "${1:---sim-only}"
SIM_ID=$(xcrun simctl list devices available -j | python3 -c 'import json,sys; ds=[d for devices in json.load(sys.stdin)["devices"].values() for d in devices if d.get("isAvailable") and "iPhone" in d["name"]]; print(ds[0]["udid"])')
xcodebuild test -project apps/ios/TactInput.xcodeproj -scheme TactInputApp \
  -destination "platform=iOS Simulator,id=$SIM_ID" -derivedDataPath artifacts/ios/DerivedData \
  -resultBundlePath artifacts/ios/NativeTests.xcresult CODE_SIGNING_ALLOWED=NO \
  2>&1 | tee artifacts/ios/native-tests.log
APPEX=artifacts/ios/DerivedData/Build/Products/Debug-iphonesimulator/TactInputKeyboard.appex/TactInputKeyboard
test -f "$APPEX"
bash scripts/audit_ios_isolation.sh "$APPEX"
