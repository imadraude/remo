# Remo

[English](README.md) | **Українська**

Легкий високопродуктивний софт для керування комп’ютером (**Windows 10/11**) з **Android-смартфона або планшета** у локальній мережі (LAN / Wi-Fi 5–6). Поєднує ігровий стрімінг екрана з ультранизькою затримкою та функції компаньйона у стилі KDE Connect.

## Архітектура

- **Ядро на Rust (без Electron/Chromium/WebRTC):**
  - `crates/remo-proto` — бінарний 24-байтний заголовок UDP, динамічне узгодження кодеків (`AV1 → HEVC → H.264`), повідомлення контролю, події ігрового вводу, zero-latency аудіокодек **IMA-ADPCM** (48 кГц stereo, 4:1).
  - `crates/remo-crypto` — Ed25519 self-signed сертифікати, **mTLS 1.3** (TOFU під час первинного спарювання + strict pinned SHA-256 fingerprint), **6-значний SAS PIN** через HKDF-SHA256, **ChaCha20-Poly1305 AEAD** із per-channel `ReplayWindow`.
  - `crates/remo-transport` — MTU-безпечна фрагментація (`≤ 1200 Б`), адаптивний **Reed-Solomon FEC** (`10–35%`), coalescer відносних рухів миші, **InputWatchdog** (автоматично відпускає всі затиснуті клавіші/кнопки/стіки через 500 мс тиші), потокова передача файлів із перевіркою SHA-256.
  - `crates/remo-host` — Windows 10/11 демон: **DXGI Desktop Duplication** (zero-copy VRAM), **D3D11 Video Processor** (`BGRA8 → NV12` у VRAM), **Media Foundation Async Hardware MFT** (`NVENC / AMF / QSV`), **WASAPI Loopback**, **SendInput** (`MOUSEEVENTF_MOVE` + PS/2 Set 1 `KEYEVENTF_SCANCODE`), **ViGEmBus** (віртуальний Xbox 360 + rumble), легкий Win32 tray і KDE Connect-функції (буфер обміну, файли, медіаклавіші, гучність, Toast-сповіщення, живлення).
  - `crates/remo-client-core` — спільне клієнтське Rust-ядро з Android JNI (`libremo_client_core.so`).
  - `crates/remo-cli` — кросплатформений діагностичний CLI-бенчмарк (loopback UDP+AEAD+FEC із симуляцією втрат пакетів) та тест mTLS/SAS.
- **Android-клієнт (`android/`):** Kotlin + Jetpack Compose (Material 3, `minSdk 29`), апаратний **`MediaCodec` (`KEY_LOW_LATENCY`) → `SurfaceView`**, **`AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`)**, `NsdManager` mDNS, `PointerCapture` для зовнішньої миші (рух, кнопки та колесо прокручування), прокидання фізичних геймпадів, сенсорний Xbox-оверлей, `NotificationListenerService` із пересиланням у Windows Toast, прийом `Share`-інтентів (зі збереженням оригінальних назв файлів).

## Порти у LAN

| Порт | Протокол | Призначення |
| --- | --- | --- |
| `48900` | TCP (mTLS 1.3) | Спарювання, контроль, буфер обміну, медіа, сповіщення |
| `48901` | UDP (ChaCha20-Poly1305) | Відео + FEC, аудіо, ігровий ввід, rumble/feedback |
| `48902` | TCP (mTLS 1.3) | Потокова передача файлів (не гальмує відео/ввід) |
| `5353` | UDP (multicast) | mDNS автовиявлення `_remo._tcp.local.` |

## Інсталятори

### Windows 10/11 (`Remo-Setup-x64.exe`)
Повноцінний Unicode **NSIS**-інсталятор (український + англійський UI):
- Встановлює `remo-host.exe` у `C:\Program Files\Remo\`.
- Створює правила Windows Firewall (профіль Private/Domain).
- Додає опційний автозапуск при вході у Windows, ярлики в меню «Пуск» / на робочому столі та запис у **«Параметри → Програми»**.
- Перевіряє наявність драйвера **ViGEmBus** v1.22.0 (для емуляції Xbox 360 геймпада; якщо поруч з інсталятором лежить `ViGEmBus_1.22.0_x64_x86_arm64.exe`, встановлює його автоматично).
- Містить вбудоване **автооновлення з GitHub Releases** із перевіркою SHA-256 (щоденне Toast-сповіщення, пункт трею **«Перевірити оновлення...»**, прапорець `--check-update`; вимикається через `check_updates=false` у `%LOCALAPPDATA%\Remo\host.conf`).
- Підтримує Authenticode-підпис у CI — див. [`packaging/windows/AUTHENTICODE.md`](packaging/windows/AUTHENTICODE.md).
- Деінсталятор коректно зупиняє процес, прибирає правила Firewall, автозапуск і запитує, чи видаляти ключі спарювання в `%LOCALAPPDATA%\Remo`.

Збірка:
```bash
./packaging/windows/build_installer.sh
```

### Швидка установка Android через Obtainium

[![Get it on Obtainium](https://raw.githubusercontent.com/ImranR98/Obtainium/main/assets/graphics/badge_obtainium.png)](https://apps.obtainium.imranr.dev/redirect.html?r=obtainium%3A%2F%2Fapp%2F%257B%2522id%2522%253A%2522dev.remo.app%2522%252C%2522url%2522%253A%2522https%253A%252F%252Fgithub.com%252Fimadraude%252Fremo%2522%252C%2522author%2522%253A%2522imadraude%2522%252C%2522name%2522%253A%2522Remo%2522%252C%2522preferredApkIndex%2522%253A0%252C%2522additionalSettings%2522%253A%2522%257B%255C%2522apkFilterRegEx%255C%2522%253A%255C%2522%255ERemo-android%255C%255C%255C%255C.apk%2524%255C%2522%252C%255C%2522includePrereleases%255C%2522%253Afalse%252C%255C%2522autoApkFilterByArch%255C%2522%253Afalse%252C%255C%2522verifyLatestTag%255C%2522%253Afalse%257D%2522%257D)

- **В один тап (якщо Obtainium уже встановлено):** [Додати Remo в Obtainium](https://apps.obtainium.imranr.dev/redirect.html?r=obtainium%3A%2F%2Fapp%2F%257B%2522id%2522%253A%2522dev.remo.app%2522%252C%2522url%2522%253A%2522https%253A%252F%252Fgithub.com%252Fimadraude%252Fremo%2522%252C%2522author%2522%253A%2522imadraude%2522%252C%2522name%2522%253A%2522Remo%2522%252C%2522preferredApkIndex%2522%253A0%252C%2522additionalSettings%2522%253A%2522%257B%255C%2522apkFilterRegEx%255C%2522%253A%255C%2522%255ERemo-android%255C%255C%255C%255C.apk%2524%255C%2522%252C%255C%2522includePrereleases%255C%2522%253Afalse%252C%255C%2522autoApkFilterByArch%255C%2522%253Afalse%252C%255C%2522verifyLatestTag%255C%2522%253Afalse%257D%2522%257D) — автоматично підставить репозиторій, пакет `dev.remo.app` і фільтр `^Remo-android\.apk$`.
- **Через файл імпорту:** завантажте [`packaging/android/obtainium-export.json`](packaging/android/obtainium-export.json) → в Obtainium відкрийте **Налаштування → Імпорт/Експорт → Імпорт Obtainium**.
- **Вручну:** в Obtainium натисніть **Додати застосунок** і вставте `https://github.com/imadraude/remo`.
- *(Порада: на першому запуску Obtainium спершу закрийте вітальні діалоги перед кліком по посиланню. Переконайтесь, що всі публічні релізи підписані одним і тим самим release keystore.)*

### Android (`Remo-android.apk`)
Повноцінний інсталяційний APK (`dev.remo.app`, `arm64-v8a`, `minSdk 29 / Android 10+`, `targetSdk 35`) із вирівнюванням 16 KB page-size.
Для продакшн-підпису задайте змінні середовища `REMO_KEYSTORE_PATH`, `REMO_KEYSTORE_PASSWORD`, `REMO_KEY_ALIAS`, `REMO_KEY_PASSWORD` (або файл `android/signing.properties`).

Збірка (потрібен Gradle 8.13+ для AGP 8.13.2; у CI використовується Gradle 8.14.9):
```bash
./packaging/android/build_apk.sh
```

## Тести та бенчмарк

```bash
cargo test -p remo-proto -p remo-crypto -p remo-transport -p remo-client-core
cargo run --release -p remo-cli -- pair-demo
cargo run --release -p remo-cli -- bench --fps 120 --bitrate-mbps 35 --loss 0.05 --duration-sec 2
```

## Важливі обмеження платформ

- **Kernel-level античіти** (Vanguard, EAC, BattlEye) можуть ігнорувати `SendInput`.
- **ViGEmBus** потребує разової установки підписаного драйвера (v1.22.0); решта функцій працює і без нього.
- **Android 10+** забороняє фонове читання буфера обміну — синхронізація Android → ПК працює при відкритому застосунку або через меню «Поділитися → Remo».
- Для кліків по вікнах **UAC** на Windows потрібна служба з `uiAccess=true` (у поточній версії хост запускається у user-mode, з опційним підвищеним автозапуском Task Scheduler для адмін-програм/ігор).
