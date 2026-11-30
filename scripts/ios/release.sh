#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
ACTION=${1:?Pass upload, inspect or deliver}
mkdir -p artifacts/ios/reports
if [[ $ACTION == inspect || $ACTION == deliver ]]; then
  node scripts/ios/testflight-owner.mjs --mode "$ACTION" \
    --api-identifiers "$APPLE_API_IDS" --private-key-path "$APPLE_API_KEY" \
    --output "artifacts/ios/reports/$ACTION.json"
  exit
fi
[[ $ACTION == upload ]]
python3 -m venv .tools/apple-venv
.tools/apple-venv/bin/python3 -m pip install cryptography==46.0.3
bash scripts/ios/archive-ios.sh \
  --p12 "$APPLE_P12_PATH" --p12-password-file "$APPLE_P12_PASSWORD_FILE" \
  --app-profile "$APPLE_APP_PROFILE_PATH" --keyboard-profile "$APPLE_KEYBOARD_PROFILE_PATH"
# altool requires a key filename derived from the API key ID. Keep it temporary.
KEY_DIR=$(mktemp -d "${AGENT_TEMPDIRECTORY:-/tmp}/tact-upload.XXXXXX")
trap 'rm -rf "$KEY_DIR"' EXIT
export KEY_DIR
node --input-type=module - <<'JS'
import fs from 'node:fs';
import path from 'node:path';
const {keyId} = JSON.parse(fs.readFileSync(process.env.APPLE_API_IDS, 'utf8'));
if (!/^[A-Z0-9]+$/.test(keyId)) throw new Error('Invalid API key identifier');
fs.copyFileSync(process.env.APPLE_API_KEY, path.join(process.env.KEY_DIR, `AuthKey_${keyId}.p8`));
fs.chmodSync(path.join(process.env.KEY_DIR, `AuthKey_${keyId}.p8`), 0o600);
JS
node scripts/ios/testflight-handoff.mjs --action upload \
  --ipa artifacts/ios/TactInput.ipa --signing-report artifacts/ios/device-signing.json \
  --api-identifiers "$APPLE_API_IDS" --private-keys-dir "$KEY_DIR" \
  --output artifacts/ios/reports/upload.json
