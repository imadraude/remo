#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
DIST_DIR="$ROOT_DIR/dist"
mkdir -p "$DIST_DIR"

echo "==> [1/2] Cross-compiling remo-host.exe (x86_64-pc-windows-msvc)..."
cd "$ROOT_DIR"
cargo xwin build --release --target x86_64-pc-windows-msvc -p remo-host

HOST_EXE="$ROOT_DIR/target/x86_64-pc-windows-msvc/release/remo-host.exe"
cp "$HOST_EXE" "$DIST_DIR/remo-host.exe"

echo "==> [2/2] Building Windows installer Remo-Setup-x64.exe via NSIS..."
makensis \
  -DHOST_EXE_PATH="$HOST_EXE" \
  -DOUT_FILE="$DIST_DIR/Remo-Setup-x64.exe" \
  "$ROOT_DIR/packaging/windows/remo.nsi"

ls -lh "$DIST_DIR/Remo-Setup-x64.exe"
echo "Done! Windows installer ready at $DIST_DIR/Remo-Setup-x64.exe"
