#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
DIST_DIR="$ROOT_DIR/dist"
mkdir -p "$DIST_DIR"

echo "==> [1/3] Cross-compiling remo-host.exe (x86_64-pc-windows-msvc)..."
cd "$ROOT_DIR"
cargo xwin build --release --target x86_64-pc-windows-msvc -p remo-host

HOST_EXE="$ROOT_DIR/target/x86_64-pc-windows-msvc/release/remo-host.exe"
cp "$HOST_EXE" "$DIST_DIR/remo-host.exe"

SIGN_ENABLED=0
if [[ -n "${CERT_PFX:-}" && -n "${CERT_PASS:-}" ]]; then
  SIGN_ENABLED=1
  echo "==> Signing dist/remo-host.exe BEFORE packing into NSIS installer..."
  "$ROOT_DIR/packaging/windows/sign_windows.sh" "$DIST_DIR/remo-host.exe"
else
  echo "NOTE: No Authenticode certificate configured (CERT_PFX / CERT_PASS)."
  echo "      Building unsigned Windows artifacts (SmartScreen warning expected)."
fi

echo "==> [2/3] Building Windows installer Remo-Setup-x64.exe via NSIS..."
makensis \
  -DHOST_EXE_PATH="$DIST_DIR/remo-host.exe" \
  -DOUT_FILE="$DIST_DIR/Remo-Setup-x64.exe" \
  "$ROOT_DIR/packaging/windows/remo.nsi"

if [[ "$SIGN_ENABLED" -eq 1 ]]; then
  echo "==> [3/3] Signing dist/Remo-Setup-x64.exe..."
  "$ROOT_DIR/packaging/windows/sign_windows.sh" "$DIST_DIR/Remo-Setup-x64.exe"
else
  echo "==> [3/3] Skipping installer signature (unsigned build)."
fi

ls -lh "$DIST_DIR/remo-host.exe" "$DIST_DIR/Remo-Setup-x64.exe"
echo "Done! Windows installer ready at $DIST_DIR/Remo-Setup-x64.exe"
