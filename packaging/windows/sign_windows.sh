#!/usr/bin/env bash
set -euo pipefail
# Signs remo-host.exe and Remo-Setup-x64.exe via osslsigncode (Authenticode).
# Usage: CERT_PFX=cert.pfx CERT_PASS=... ./packaging/windows/sign_windows.sh
ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
: "${CERT_PFX:?Set CERT_PFX to OV/EV code-signing .pfx path}"
: "${CERT_PASS:?Set CERT_PASS}"
TSA="http://timestamp.digicert.com"
for f in "$ROOT_DIR/dist/remo-host.exe" "$ROOT_DIR/dist/Remo-Setup-x64.exe"; do
  [[ -f "$f" ]] || continue
  osslsigncode sign -pkcs12 "$CERT_PFX" -pass "$CERT_PASS" -n "Remo" \
    -t "$TSA" -h sha256 -in "$f" -out "${f}.signed"
  mv "${f}.signed" "$f"
done
echo "Signed Windows artifacts in $ROOT_DIR/dist/"
