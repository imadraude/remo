#!/usr/bin/env bash
set -euo pipefail

OUT="${1:-$HOME/.remo-release/remo-release.jks}"
ALIAS="${2:-remo-release}"
if [[ -f "$OUT" ]]; then
  echo "Refusing to overwrite existing keystore: $OUT" >&2
  exit 1
fi
mkdir -p "$(dirname "$OUT")"
umask 077
keytool -genkeypair -v \
  -keystore "$OUT" \
  -alias "$ALIAS" \
  -keyalg RSA -keysize 4096 -validity 9125 \
  -dname "CN=Remo, O=Remo Contributors, C=UA"
chmod 600 "$OUT"
echo "Created $OUT (alias: $ALIAS). Back it up securely and NEVER commit it."
