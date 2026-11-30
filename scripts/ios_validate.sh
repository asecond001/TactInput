#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p artifacts/ios
node --test scripts/ios/test-release.mjs
bash scripts/audit_ios_isolation.sh
# Azure gates this job on a successful Linux headless job; standalone runs
# retain the complete gate. iOS-specific performance remains in XCTest below.
if [[ ${TACT_HEADLESS_VALIDATED:-false} != true ]]; then
  bash scripts/ios_headless_validate.sh
fi
if [[ ${TACT_NATIVE_PREPARED:-false} != true ]]; then
  python3 scripts/build_base_dicts.py
  bash scripts/build_ios_xcframework.sh "${1:---sim-only}"
fi
SIM_ID=$(xcrun simctl list devices available -j | python3 -c 'import json,sys; ds=[d for devices in json.load(sys.stdin)["devices"].values() for d in devices if d.get("isAvailable") and "iPhone" in d["name"]]; print(ds[0]["udid"])')
xcodebuild test -project apps/ios/TactInput.xcodeproj -scheme TactInputApp \
  -configuration Release \
  -destination "platform=iOS Simulator,id=$SIM_ID" -derivedDataPath artifacts/ios/DerivedData \
  -resultBundlePath artifacts/ios/NativeTests.xcresult CODE_SIGNING_ALLOWED=NO ONLY_ACTIVE_ARCH=YES \
  2>&1 | tee artifacts/ios/native-tests.log
APPEX=artifacts/ios/DerivedData/Build/Products/Release-iphonesimulator/TactInputKeyboard.appex/TactInputKeyboard
test -f "$APPEX"
bash scripts/audit_ios_isolation.sh "$APPEX"
