# Changelog

**English** | [Українська](#українська)

## English

All notable changes to **Remo** are documented here following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

### [0.1.0] — 2027-01-01

#### Added
- Custom lightweight Rust protocol: `remo-proto`, `remo-crypto`, `remo-transport`, `remo-client-core`, `remo-cli`.
- Encrypted pairing: Ed25519 self-signed certificates, mTLS 1.3 (TOFU + pinned SHA-256 fingerprint), 6-digit SAS PIN (`HKDF-SHA256`).
- Low-latency UDP transport: ChaCha20-Poly1305 AEAD, independent per-channel `ReplayWindow`, adaptive Reed-Solomon FEC (`10–35%`), MTU-safe fragmentation (`≤ 1200 B`).
- Zero-copy Windows 10/11 host (`remo-host.exe`): DXGI Desktop Duplication, D3D11 Video Processor (`BGRA8 → NV12`), Media Foundation Async Hardware MFT (`AV1 → HEVC → H.264`), WASAPI Loopback + zero-latency IMA-ADPCM, `SendInput` (relative mouse + PS/2 Set 1 scan codes), `ViGEmBus` (Xbox 360 + rumble), `InputWatchdog` (500 ms), single-instance mutex, and Win32 system tray showing LAN IP.
- KDE Connect-style companion features: clipboard, streaming file transfer (`TCP 48902`, SHA-256, path-traversal protection), media keys and volume, Toast notifications, power control (disabled by default).
- Android 10+ client (`dev.remo.app`, `arm64-v8a`): Jetpack Compose UI, `MediaCodec` (`KEY_LOW_LATENCY`) → `SurfaceView`, `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`), `NsdManager` mDNS, `PointerCapture` (movement, mouse buttons, scroll wheel), physical gamepads, touch Xbox overlay with dual analog sticks and LB/RB/LT/RT/Start/Back, `NotificationListenerService` forwarding to Windows Toast, `Share` intent preserving original filenames, and permission wizard.
- Installers: `Remo-Setup-x64.exe` (Unicode NSIS, Firewall, Autostart, `ViGEmBus` check, uninstaller) and signed `Remo-android.apk` / AAB (16 KB page-size support, release signing scripts, Obtainium export).
- GitHub Actions CI/CD workflow for automated tests, cross-compilation, and tagged releases.

#### Fixed
- Added missing `actions/checkout@v4` and `fail_on_unmatched_files: true` in the CI `release` job so `obtainium-export.json` is attached to releases; passed Android signing secrets via `env:` and derived `ANDROID_NDK_HOME` from `$ANDROID_HOME`.
- Wrapped JNI callbacks in `with_local_frame(16, ...)` with exception clearing to prevent ART local reference table overflows on long-lived worker threads.
- Switched `ClientEngine::offer_file` SHA-256 hashing to 64 KiB streaming reads instead of loading entire files into RAM.
- Recreated DXGI `staging_gpu` texture when resolution changes after `DXGI_ERROR_ACCESS_LOST` and avoided dropping encoded MFT packets when `METransformHaveOutput` arrives before `METransformNeedInput`.
- Upgraded Android build toolchain to AGP `8.13.2`, Kotlin `2.2.21` (with Compose compiler plugin), and Gradle `8.14.9` in CI; cleaned up dead code and `clippy` warnings.

---

## Українська

Усі помітні зміни у **Remo** документуються тут за стандартом [Keep a Changelog](https://keepachangelog.com/uk/1.1.0/).

### [0.1.0] — 2027-01-01

#### Додано
- Власний легкий протокол на Rust: `remo-proto`, `remo-crypto`, `remo-transport`, `remo-client-core`, `remo-cli`.
- Шифроване спарювання: Ed25519 self-signed сертифікати, mTLS 1.3 (TOFU + pinned SHA-256 fingerprint), 6-значний SAS PIN (`HKDF-SHA256`).
- Низьколатентний UDP-транспорт: ChaCha20-Poly1305 AEAD, незалежні per-channel `ReplayWindow`, адаптивний Reed-Solomon FEC (`10–35%`), MTU-безпечна фрагментація (`≤ 1200 Б`).
- Zero-copy Windows 10/11 хост (`remo-host.exe`): DXGI Desktop Duplication, D3D11 Video Processor (`BGRA8 → NV12`), Media Foundation Async Hardware MFT (`AV1 → HEVC → H.264`), WASAPI Loopback + zero-latency IMA-ADPCM, `SendInput` (relative mouse + PS/2 Set 1 scan-коди), `ViGEmBus` (Xbox 360 + rumble), `InputWatchdog` (500 мс), single-instance mutex і Win32 system tray із відображенням LAN IP.
- Функції компаньйона у стилі KDE Connect: буфер обміну, потокова передача файлів (`TCP 48902`, SHA-256, захист від path traversal), медіаклавіші та гучність, Toast-сповіщення, керування живленням (вимкнено за замовчуванням).
- Android 10+ клієнт (`dev.remo.app`, `arm64-v8a`): Jetpack Compose UI, `MediaCodec` (`KEY_LOW_LATENCY`) → `SurfaceView`, `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`), `NsdManager` mDNS, `PointerCapture` (рух, кнопки миші та скрол), фізичні геймпади, сенсорний Xbox-оверлей із двома аналоговими стіками, LB/RB/LT/RT/Start/Back, `NotificationListenerService` із пересиланням у Windows Toast, `Share`-інтент зі збереженням оригінальних назв файлів і майстер дозволів.
- Повноцінні інсталятори: `Remo-Setup-x64.exe` (Unicode NSIS, Firewall, Autostart, перевірка `ViGEmBus`, деінсталятор) та підписані `Remo-android.apk` / AAB (підтримка 16 KB page-size, скрипти release-підпису, конфіг Obtainium).
- GitHub Actions CI/CD workflow для автоматичних тестів та збірки релізів.

#### Виправлено
- Додано `actions/checkout@v4` і `fail_on_unmatched_files: true` у job `release` (щоб `obtainium-export.json` потрапляв у реліз), перенесено Android-секрети в `env:`, а `ANDROID_NDK_HOME` тепер формується від `$ANDROID_HOME`.
- Обгорнуто JNI-колбеки у `with_local_frame(16, ...)` з очищенням винятків, щоб уникнути переповнення таблиці локальних посилань ART на постійних worker-потоках.
- Переведено хешування SHA-256 у `ClientEngine::offer_file` на потокове читання (буфер 64 КіБ) замість завантаження всього файлу в RAM.
- Додано перестворення текстури `staging_gpu` у DXGI при зміні роздільності після `DXGI_ERROR_ACCESS_LOST` та збереження закодованих пакетів MFT, якщо `METransformHaveOutput` надходить раніше за `METransformNeedInput`.
- Оновлено Android-інструментарій до AGP `8.13.2`, Kotlin `2.2.21` (із Compose compiler plugin) і Gradle `8.14.9` у CI; прибрано dead code та попередження `clippy`.
