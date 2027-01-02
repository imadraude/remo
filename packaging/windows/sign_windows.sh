#!/usr/bin/env bash
set -euo pipefail
# Signs one or more Windows PE binaries via osslsigncode (Authenticode SHA-256 + RFC 3161 timestamp).
# Usage:
#   CERT_PFX=cert.pfx CERT_PASS=... ./packaging/windows/sign_windows.sh [file1 file2 ...]
# Defaults to dist/remo-host.exe and dist/Remo-Setup-x64.exe if no files are passed.

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
: "${CERT_PFX:?Set CERT_PFX to OV/EV code-signing .pfx path}"
: "${CERT_PASS:?Set CERT_PASS}"
TSA="${TSA_URL:-https://timestamp.digicert.com}"
APP_URL="${SIGN_URL:-https://github.com/imadraude/remo}"
APP_NAME="${SIGN_NAME:-Remo}"

if [[ $# -gt 0 ]]; then
  TARGETS=("$@")
else
  TARGETS=("$ROOT_DIR/dist/remo-host.exe" "$ROOT_DIR/dist/Remo-Setup-x64.exe")
fi

# Передаємо пароль через тимчасовий файл 0600, а не у /proc/<pid>/cmdline.
PASS_FILE="$(mktemp)"
chmod 600 "$PASS_FILE"
trap 'rm -f "$PASS_FILE"' EXIT
printf '%s' "$CERT_PASS" > "$PASS_FILE"

SIGNED_ANY=0
for f in "${TARGETS[@]}"; do
  [[ -f "$f" ]] || continue
  echo "==> Signing $(basename "$f") (Authenticode SHA-256)..."
  osslsigncode sign \
    -pkcs12 "$CERT_PFX" \
    -readpass "$PASS_FILE" \
    -n "$APP_NAME" \
    -i "$APP_URL" \
    -t "$TSA" \
    -h sha256 \
    -in "$f" \
    -out "${f}.signed"
  mv "${f}.signed" "$f"
  if [[ "${VERIFY_SIGNATURE:-1}" == "1" ]]; then
    osslsigncode verify -in "$f"
  fi
  SIGNED_ANY=1
done

if [[ "$SIGNED_ANY" -eq 0 ]]; then
  echo "No matching Windows artifacts found to sign." >&2
  exit 1
fi

echo "Signed Windows artifact(s) successfully."
