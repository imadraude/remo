# Contributing

**English** | [Українська](#українська)

## English

Thank you for your interest in **Remo**!

### Project Structure
- `crates/remo-proto` — protocol, UDP headers, control messages, codec negotiation, IMA-ADPCM.
- `crates/remo-crypto` — Ed25519 identities, mTLS 1.3 (TOFU/Pinned), SAS PIN, ChaCha20-Poly1305 AEAD.
- `crates/remo-transport` — fragmentation, adaptive Reed-Solomon FEC, `InputCoalescer`, `InputWatchdog`, file transfer.
- `crates/remo-host` — Windows 10/11 host (DXGI, D3D11 NV12, Media Foundation MFT, WASAPI, SendInput, ViGEmBus, Win32 tray).
- `crates/remo-client-core` — shared client core with the Android JNI bridge.
- `crates/remo-cli` — cross-platform loopback benchmark and pairing self-test.
- `android/` — Android client (Kotlin + Jetpack Compose + `MediaCodec` + `AudioTrack`).
- `packaging/` — Windows NSIS installer, signing scripts, and APK/AAB build scripts.

### Local Checks Before a PR
```bash
cargo fmt --all -- --check
cargo test -p remo-proto -p remo-crypto -p remo-transport -p remo-client-core
cargo clippy --workspace --exclude remo-host --all-targets -- -D warnings
cargo run --release -p remo-cli -- pair-demo
cargo run --release -p remo-cli -- bench --fps 120 --bitrate-mbps 35 --loss 0.05 --duration-sec 2
```

### Building Installers
```bash
./packaging/windows/build_installer.sh
./packaging/android/build_apk.sh
```

### Security Rules
- Never commit `.jks`, `.keystore`, `.pfx`, `.pem`, `signing.properties`, or `peers.tsv`.
- Isolate new platform drivers or OS-specific calls behind traits/modules so the core compiles and passes tests on Linux CI.

---

## Українська

Дякуємо за інтерес до **Remo**!

### Структура проєкту
- `crates/remo-proto` — протокол, заголовки UDP, повідомлення контролю, узгодження кодеків, IMA-ADPCM.
- `crates/remo-crypto` — Ed25519 ідентичності, mTLS 1.3 (TOFU/Pinned), SAS PIN, ChaCha20-Poly1305 AEAD.
- `crates/remo-transport` — фрагментація, адаптивний Reed-Solomon FEC, `InputCoalescer`, `InputWatchdog`, передача файлів.
- `crates/remo-host` — Windows 10/11 хост (DXGI, D3D11 NV12, Media Foundation MFT, WASAPI, SendInput, ViGEmBus, Win32 tray).
- `crates/remo-client-core` — спільне клієнтське ядро з JNI-мостом для Android.
- `crates/remo-cli` — кросплатформений loopback-бенчмарк і self-test спарювання.
- `android/` — Android-клієнт (Kotlin + Jetpack Compose + `MediaCodec` + `AudioTrack`).
- `packaging/` — NSIS-інсталятор Windows, скрипти підпису та збірки APK/AAB.

### Локальні перевірки перед PR
```bash
cargo fmt --all -- --check
cargo test -p remo-proto -p remo-crypto -p remo-transport -p remo-client-core
cargo clippy --workspace --exclude remo-host --all-targets -- -D warnings
cargo run --release -p remo-cli -- pair-demo
cargo run --release -p remo-cli -- bench --fps 120 --bitrate-mbps 35 --loss 0.05 --duration-sec 2
```

### Збірка інсталяторів
```bash
./packaging/windows/build_installer.sh
./packaging/android/build_apk.sh
```

### Правила безпеки
- Ніколи не комітьте `.jks`, `.keystore`, `.pfx`, `.pem`, `signing.properties` або `peers.tsv`.
- Нові платформні драйвери чи системні виклики ізолюйте за трейтами (як `GamepadBackend`), щоб ядро компілювалось і тестувалось на Linux CI.
