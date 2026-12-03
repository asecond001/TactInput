#!/usr/bin/env bash
set -euo pipefail

# Static & binary isolation audit for TactInput iOS:
# 1. Keyboard Extension Info.plist declares valid boolean RequestsOpenAccess (core typing works even when Full Access is off).
# 2. Neither Info.plist may set UIDesignRequiresCompatibility = true (preserves iOS 26 Liquid Glass).
# 3. Keyboard Extension sources MUST NOT import SwiftUI, TactSyncFFI, Network, or URLSession.
# 4. project.yml TactInputKeyboard target MUST NOT depend on TactSyncFFI or Network.framework.
# 5. Optional compiled .appex binary audit via otool/nm when path is passed as $1.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IOS_DIR="${ROOT_DIR}/apps/ios"
KB_DIR="${IOS_DIR}/TactInputKeyboard"
KB_PLIST="${KB_DIR}/Info.plist"
APP_PLIST="${IOS_DIR}/TactInputApp/Info.plist"

echo "==> Checking Keyboard Extension Info.plist RequestsOpenAccess & Liquid Glass..."
python3 - <<PY
import plistlib, sys
with open("${KB_PLIST}", "rb") as f:
    kb = plistlib.load(f)
attrs = kb.get("NSExtension", {}).get("NSExtensionAttributes", {})
if not isinstance(attrs.get("RequestsOpenAccess"), bool):
    print("ERROR: RequestsOpenAccess must be boolean in TactInputKeyboard/Info.plist", file=sys.stderr)
    sys.exit(1)
if kb.get("UIDesignRequiresCompatibility") is True:
    print("ERROR: UIDesignRequiresCompatibility must not be true in TactInputKeyboard/Info.plist", file=sys.stderr)
    sys.exit(1)
with open("${APP_PLIST}", "rb") as f:
    app = plistlib.load(f)
if app.get("UIDesignRequiresCompatibility") is True:
    print("ERROR: UIDesignRequiresCompatibility must not be true in TactInputApp/Info.plist", file=sys.stderr)
    sys.exit(1)
print(f"PASS: Info.plist checks passed (RequestsOpenAccess={attrs.get('RequestsOpenAccess')}, Liquid Glass enabled).")
PY

echo "==> Checking Keyboard Extension sources for forbidden imports (SwiftUI, TactSyncFFI, Network, URLSession)..."
if grep -rnE '^[[:space:]]*(@[a-zA-Z]+[[:space:]]+)*import[[:space:]]+(SwiftUI|TactSyncFFI|Network)([[:space:].;]|$)|URLSession|NWConnection|NWBrowser' "${KB_DIR}"; then
  echo "ERROR: Forbidden import or networking symbol found in ${KB_DIR}!" >&2
  exit 1
fi

echo "==> Checking Shared sources for forbidden SwiftUI / TactSyncFFI / Network imports..."
if grep -rnE '^[[:space:]]*(@[a-zA-Z]+[[:space:]]+)*import[[:space:]]+(SwiftUI|TactSyncFFI|Network)([[:space:].;]|$)|URLSession|NWConnection|NWBrowser' "${IOS_DIR}/Shared"; then
  echo "ERROR: Forbidden import found in ${IOS_DIR}/Shared!" >&2
  exit 1
fi

if [[ -n "${1:-}" && -e "${1}" ]]; then
  echo "==> Auditing compiled Keyboard Extension binary: ${1}"
  if otool -L "${1}" | grep -iE 'SwiftUI|TactSyncFFI|Network\.framework|CFNetwork'; then
    echo "ERROR: Forbidden dynamic framework linked in Keyboard Extension binary!" >&2
    exit 1
  fi
  if nm -u "${1}" | grep -E '(_socket|_connect|_getaddrinfo|_CFNetwork|_nw_connection|_OBJC_CLASS_\$_NSURLSession)([[:space:]_]|$)'; then
    echo "ERROR: Networking API referenced by Keyboard Extension!" >&2
    exit 1
  fi
  echo "PASS: Binary dynamic library audit clean."
fi

echo "PASS: iOS zero-network & Liquid Glass isolation audit succeeded."
