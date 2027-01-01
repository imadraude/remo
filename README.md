# Remo

**English** | [Українська](README.uk.md)

Lightweight, high-performance software for controlling a **Windows 10/11** PC from an **Android phone or tablet** over a local network (LAN / Wi-Fi 5–6). Combines ultra-low-latency game streaming with KDE Connect-style companion features.

## Architecture

- **Rust core (no Electron / Chromium / WebRTC):**
  - `crates/remo-proto` — binary 24-byte UDP header, dynamic codec negotiation (`AV1 → HEVC → H.264`), control messages, gaming input events, zero-latency **IMA-ADPCM** audio codec (48 kHz stereo, 4:1).
  - `crates/remo-crypto` — Ed25519 self-signed certificates, **mTLS 1.3** (TOFU during initial pairing + strict pinned SHA-256 fingerprint), **6-digit SAS PIN** via HKDF-SHA256, **ChaCha20-Poly1305 AEAD** with per-channel `ReplayWindow`.
  - `crates/remo-transport` — MTU-safe fragmentation (`≤ 1200 B`), adaptive **Reed-Solomon FEC** (`10–35%`), relative mouse motion coalescer, **InputWatchdog** (automatically releases all held keys/buttons/sticks after 500 ms of silence), streaming file transfer with SHA-256 verification.
  - `crates/remo-host` — Windows 10/11 daemon: **DXGI Desktop Duplication** (zero-copy VRAM), **D3D11 Video Processor** (`BGRA8 → NV12` in VRAM), **Media Foundation Async Hardware MFT** (`NVENC / AMF / QSV`), **WASAPI Loopback**, **SendInput** (`MOUSEEVENTF_MOVE` + PS/2 Set 1 `KEYEVENTF_SCANCODE`), **ViGEmBus** (virtual Xbox 360 + rumble), lightweight Win32 tray, and KDE Connect-style features (clipboard, files, media keys, volume, Toast notifications, power commands).
  - `crates/remo-client-core` — shared Rust client core with Android JNI (`libremo_client_core.so`).
  - `crates/remo-cli` — cross-platform diagnostic CLI benchmark (loopback UDP+AEAD+FEC with simulated packet loss) and mTLS/SAS self-test.
- **Android client (`android/`):** Kotlin + Jetpack Compose (Material 3, `minSdk 29`), hardware **`MediaCodec` (`KEY_LOW_LATENCY`) → `SurfaceView`**, **`AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`)**, `NsdManager` mDNS, `PointerCapture` for external mice (move, buttons, scroll wheel), physical gamepad passthrough, touch Xbox overlay, `NotificationListenerService` forwarding to Windows Toast, `Share`-intent receiver (preserving original filenames).

## LAN Ports

| Port | Protocol | Purpose |
| --- | --- | --- |
| `48900` | TCP (mTLS 1.3) | Pairing, control, clipboard, media, notifications |
| `48901` | UDP (ChaCha20-Poly1305) | Video + FEC, audio, game input, rumble/feedback |
| `48902` | TCP (mTLS 1.3) | Streaming file transfer (does not stall video/input) |
| `5353` | UDP (multicast) | mDNS auto-discovery `_remo._tcp.local.` |

## Installers

### Windows 10/11 (`Remo-Setup-x64.exe`)
Full Unicode **NSIS** installer (Ukrainian + English UI):
- Installs `remo-host.exe` to `C:\Program Files\Remo\`.
- Creates Windows Firewall rules (`Private`/`Domain` profiles).
- Adds optional autostart on Windows sign-in, Start Menu / desktop shortcuts, and an entry in **Settings → Apps**.
- Checks for the **ViGEmBus** v1.22.0 driver (for Xbox 360 gamepad emulation; automatically installs `ViGEmBus_1.22.0_x64_x86_arm64.exe` if placed next to the installer).
- Includes a built-in **GitHub Releases auto-updater** with SHA-256 verification (daily Toast check, tray menu **Check for updates...**, `--check-update` CLI flag; disable via `check_updates=false` in `%LOCALAPPDATA%\Remo\host.conf`).
- Supports Authenticode signing in CI — see [`packaging/windows/AUTHENTICODE.md`](packaging/windows/AUTHENTICODE.md).
- The uninstaller stops the process, removes Firewall rules and autostart entries, and asks whether to delete pairing keys in `%LOCALAPPDATA%\Remo`.

Build:
```bash
./packaging/windows/build_installer.sh
```

### Quick Android Install via Obtainium

[![Get it on Obtainium](https://raw.githubusercontent.com/ImranR98/Obtainium/main/assets/graphics/badge_obtainium.png)](https://apps.obtainium.imranr.dev/redirect.html?r=obtainium%3A%2F%2Fapp%2F%257B%2522id%2522%253A%2522dev.remo.app%2522%252C%2522url%2522%253A%2522https%253A%252F%252Fgithub.com%252Fimadraude%252Fremo%2522%252C%2522author%2522%253A%2522imadraude%2522%252C%2522name%2522%253A%2522Remo%2522%252C%2522preferredApkIndex%2522%253A0%252C%2522additionalSettings%2522%253A%2522%257B%255C%2522apkFilterRegEx%255C%2522%253A%255C%2522%255ERemo-android%255C%255C%255C%255C.apk%2524%255C%2522%252C%255C%2522includePrereleases%255C%2522%253Afalse%252C%255C%2522autoApkFilterByArch%255C%2522%253Afalse%252C%255C%2522verifyLatestTag%255C%2522%253Afalse%257D%2522%257D)

- **One tap (if Obtainium is already installed):** [Add Remo to Obtainium](https://apps.obtainium.imranr.dev/redirect.html?r=obtainium%3A%2F%2Fapp%2F%257B%2522id%2522%253A%2522dev.remo.app%2522%252C%2522url%2522%253A%2522https%253A%252F%252Fgithub.com%252Fimadraude%252Fremo%2522%252C%2522author%2522%253A%2522imadraude%2522%252C%2522name%2522%253A%2522Remo%2522%252C%2522preferredApkIndex%2522%253A0%252C%2522additionalSettings%2522%253A%2522%257B%255C%2522apkFilterRegEx%255C%2522%253A%255C%2522%255ERemo-android%255C%255C%255C%255C.apk%2524%255C%2522%252C%255C%2522includePrereleases%255C%2522%253Afalse%252C%255C%2522autoApkFilterByArch%255C%2522%253Afalse%252C%255C%2522verifyLatestTag%255C%2522%253Afalse%257D%2522%257D) — pre-fills the repository, package ID `dev.remo.app`, and filter `^Remo-android\.apk$`.
- **Via import file:** download [`packaging/android/obtainium-export.json`](packaging/android/obtainium-export.json) → in Obtainium open **Settings → Import/Export → Obtainium Import**.
- **Manually:** in Obtainium tap **Add App** and paste `https://github.com/imadraude/remo`.
- *(Tip: on first launch of Obtainium, dismiss the welcome dialogs before clicking the link. Make sure all public releases are signed with the same release keystore.)*

### Android (`Remo-android.apk`)
Installable APK (`dev.remo.app`, `arm64-v8a`, `minSdk 29 / Android 10+`, `targetSdk 35`), 16 KB page-size aligned.
For production signing, set `REMO_KEYSTORE_PATH`, `REMO_KEYSTORE_PASSWORD`, `REMO_KEY_ALIAS`, `REMO_KEY_PASSWORD` (or create `android/signing.properties`).

Build (requires Gradle 8.13+ for AGP 8.13.2; CI uses Gradle 8.14.9):
```bash
./packaging/android/build_apk.sh
```

## Tests & Benchmark

```bash
cargo test -p remo-proto -p remo-crypto -p remo-transport -p remo-client-core
cargo run --release -p remo-cli -- pair-demo
cargo run --release -p remo-cli -- bench --fps 120 --bitrate-mbps 35 --loss 0.05 --duration-sec 2
```

## Important Platform Limitations

- **Kernel-level anti-cheats** (Vanguard, EAC, BattlEye) may ignore `SendInput`.
- **ViGEmBus** requires a one-time installation of the signed driver (v1.22.0); all other features work without it.
- **Android 10+** blocks background clipboard reads — Android → PC sync works while the app is open or via **Share → Remo**.
- Clicking inside **UAC** Secure Desktop prompts on Windows requires a signed service with `uiAccess=true` (currently the host runs in user mode, with an optional elevated Task Scheduler autostart for admin apps/games).
