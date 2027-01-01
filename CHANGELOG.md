# Changelog

Усі помітні зміни у **Remo** документуються тут за стандартом [Keep a Changelog](https://keepachangelog.com/uk/1.1.0/).

## [0.1.0] — 2027-01-01

### Додано
- Власний легкий протокол на Rust: `remo-proto`, `remo-crypto`, `remo-transport`, `remo-client-core`, `remo-cli`.
- Шифроване спарювання: Ed25519 self-signed сертифікати, mTLS 1.3 (TOFU + pinned SHA-256 fingerprint), 6-значний SAS PIN (`HKDF-SHA256`).
- Низьколатентний UDP-транспорт: ChaCha20-Poly1305 AEAD, незалежні per-channel `ReplayWindow`, адаптивний Reed-Solomon FEC (`10–35%`), MTU-безпечна фрагментація (`≤ 1200 Б`).
- Zero-copy Windows 10/11 хост (`remo-host.exe`): DXGI Desktop Duplication, D3D11 Video Processor (`BGRA8 → NV12`), Media Foundation Async Hardware MFT (`AV1 → HEVC → H.264`), WASAPI Loopback + zero-latency IMA-ADPCM, `SendInput` (relative mouse + PS/2 Set 1 scan-коди), `ViGEmBus` (Xbox 360 + rumble), `InputWatchdog` (500 мс), single-instance mutex і Win32 system tray із відображенням LAN IP.
- Функції компаньйона у стилі KDE Connect: буфер обміну, потокова передача файлів (`TCP 48902`, SHA-256, захист від path traversal), медіаклавіші та гучність, Toast-сповіщення, керування живленням (вимкнено за замовчуванням).
- Android 10+ клієнт (`dev.remo.app`, `arm64-v8a`): Jetpack Compose UI, `MediaCodec` (`KEY_LOW_LATENCY`) → `SurfaceView`, `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`), `NsdManager` mDNS, `PointerCapture`, фізичні геймпади, сенсорний Xbox-оверлей із двома аналоговими стіками, LB/RB/LT/RT/Start/Back, `NotificationListenerService`, `Share`-інтент і майстер дозволів.
- Повноцінні інсталятори: `Remo-Setup-x64.exe` (Unicode NSIS, Firewall, Autostart, перевірка `ViGEmBus`, деінсталятор) та `Remo-android.apk` / AAB (підтримка 16 KB page-size, скрипти release-підпису).
- GitHub Actions CI/CD workflow для автоматичних тестів та збірки релізів.
