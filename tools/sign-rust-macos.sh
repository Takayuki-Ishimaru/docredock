#!/usr/bin/env bash
set -euo pipefail

package=$(cd -- "$1" && pwd -P)
cli="$package/DocRedock.Cli"
app="$package/DocRedock.app"
status_path="$package/SIGNING-STATUS.json"

if [[ -z "${APPLE_DEVELOPER_ID_P12_BASE64:-}" ]]; then
  codesign --force --sign - "$cli"
  codesign --force --sign - "$app"
  codesign --verify --strict "$cli"
  codesign --verify --deep --strict "$app"
  printf '%s\n' '{"platform":"macos","status":"unsigned-and-not-notarized","reason":"Apple signing credentials not configured"}' > "$status_path"
  echo "::warning::Apple signing credentials are not configured. The archive uses ad hoc signatures."
  exit 0
fi

for variable in APPLE_DEVELOPER_ID_P12_PASSWORD APPLE_SIGNING_IDENTITY APPLE_ID APPLE_TEAM_ID APPLE_APP_SPECIFIC_PASSWORD; do
  if [[ -z "${!variable:-}" ]]; then
    echo "::error::$variable is required when an Apple certificate is configured."
    exit 1
  fi
done

umask 077
temporary=$(mktemp -d "${RUNNER_TEMP:?}/docredock-signing.XXXXXXXX")
certificate="$temporary/certificate.p12"
keychain="$temporary/signing.keychain-db"
notary_zip="$temporary/DocRedock-notary.zip"

cleanup() {
  local result=$? cleanup_failed=0
  if [[ -e "$keychain" ]]; then
    security delete-keychain "$keychain" || cleanup_failed=1
  fi
  rm -f "$certificate" "$notary_zip" || cleanup_failed=1
  rmdir "$temporary" || cleanup_failed=1
  if [[ "$cleanup_failed" != 0 ]]; then
    echo "::error::Temporary macOS signing files could not be removed."
    result=1
  fi
  exit "$result"
}
trap cleanup EXIT

keychain_password=$(uuidgen)
P12_PATH="$certificate" python3 - <<'PYTHON'
import base64
import os
from pathlib import Path

encoded = "".join(os.environ["APPLE_DEVELOPER_ID_P12_BASE64"].split())
Path(os.environ["P12_PATH"]).write_bytes(base64.b64decode(encoded, validate=True))
PYTHON
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$certificate" -k "$keychain" -P "$APPLE_DEVELOPER_ID_P12_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain"

codesign --force --options runtime --timestamp --keychain "$keychain" --sign "$APPLE_SIGNING_IDENTITY" "$cli"
codesign --force --options runtime --timestamp --keychain "$keychain" --sign "$APPLE_SIGNING_IDENTITY" "$app"
codesign --verify --strict "$cli"
codesign --verify --deep --strict "$app"
(
  cd "$package"
  zip -q -r -y "$notary_zip" DocRedock.app DocRedock.Cli
)
notary_result=$(xcrun notarytool submit "$notary_zip" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
  --password "$APPLE_APP_SPECIFIC_PASSWORD" --wait --output-format json)
printf '%s\n' "$notary_result" | python3 -c '
import json
import sys

if json.load(sys.stdin).get("status") != "Accepted":
    sys.exit("The macOS app and CLI notarization submission was not accepted.")
'
xcrun stapler staple "$app"
xcrun stapler validate "$app"
codesign --verify --strict "$cli"
printf '%s\n' '{"platform":"macos","status":"signed-and-notarized","verification":"codesign + notarytool + app stapler","app":{"notarization_ticket_stapled":true},"cli":{"signature_verified":true,"notarization":"included-in-accepted-submission","notarization_ticket_stapled":false}}' > "$status_path"
