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
XCODE_ARGS=(-project apps/ios/TactInput.xcodeproj -scheme TactInputApp
  -configuration Release
  -destination "platform=iOS Simulator,id=$SIM_ID" -derivedDataPath artifacts/ios/DerivedData
  CODE_SIGNING_ALLOWED=NO ONLY_ACTIVE_ARCH=YES)
# Boot the simulator while the tests compile, then wait for boot to finish before running
# them. `xcodebuild test` would otherwise boot it on demand and start the cold-start test while
# post-boot system work is still running, which showed up as random multi-second stalls.
xcrun simctl boot "$SIM_ID" 2>/dev/null || true
xcodebuild build-for-testing "${XCODE_ARGS[@]}" 2>&1 | tee artifacts/ios/native-tests.log
build_status=${PIPESTATUS[0]}
if [[ $build_status -ne 0 ]]; then
  echo "error: xcodebuild build-for-testing failed ($build_status)" >&2
  exit "$build_status"
fi
xcrun simctl bootstatus "$SIM_ID" -b
xcodebuild test-without-building "${XCODE_ARGS[@]}" \
  -resultBundlePath artifacts/ios/NativeTests.xcresult \
  2>&1 | tee -a artifacts/ios/native-tests.log
test_status=${PIPESTATUS[0]}
if [[ $test_status -ne 0 ]]; then
  echo "error: xcodebuild test-without-building failed ($test_status)" >&2
  exit "$test_status"
fi
# A green step must mean the native tests (including the cold-start budget) actually ran.
if [[ ! -d artifacts/ios/NativeTests.xcresult ]] || ! grep -q '\*\* TEST EXECUTE SUCCEEDED \*\*' artifacts/ios/native-tests.log; then
  echo "error: native XCTest results are missing; the tests did not run" >&2
  exit 1
fi
APPEX=artifacts/ios/DerivedData/Build/Products/Release-iphonesimulator/TactInputKeyboard.appex/TactInputKeyboard
test -f "$APPEX"
bash scripts/audit_ios_isolation.sh "$APPEX"
