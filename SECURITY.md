# Security Policy / Політика безпеки

**English** | [Українська](#українська)

## English

### Reporting Vulnerabilities
Please do **not** open public GitHub Issues for security vulnerabilities. Instead, use **GitHub Private Vulnerability Reporting** under the repository's *Security* tab (or contact the maintainer directly).

Expected initial response time: within 72 hours.

### Threat Model & Protections in Remo
Remo is designed for **local area networks (LAN)** with no cloud servers and no accounts:
- **Control (`TCP 48900`) and file (`TCP 48902`) transports:** strictly **TLS 1.3** with mutual authentication (**mTLS**) using Ed25519 self-signed certificates.
- **MITM protection on first pairing:** both devices independently derive a 6-digit **SAS PIN** from `export_keying_material` via `HKDF-SHA256`; once approved on the PC, **SHA-256** fingerprints are stored (`pinned`).
- **Media and game input (`UDP 48901`):** **ChaCha20-Poly1305 AEAD** encryption with the fixed 24-byte header as AAD, a 12-byte nonce containing direction and channel flags (preventing reflection and cross-channel collisions), and an independent sliding `ReplayWindow` (64 packets) per channel.
- **Filesystem safety:** file reception runs `sanitize_file_name()` (blocking `../`, absolute paths, and special characters), streaming **SHA-256** verification, and atomic `.part → final` rename.
- **Control safety:** power commands (`Lock / Display Off / Sleep`) are **disabled by default**; `InputWatchdog` forcibly releases all held keys/buttons/sticks after 500 ms of client silence.

### Out of Scope
- Physical attacker access to an unlocked PC or phone.
- Malware running with Administrator / SYSTEM privileges on either device.
- Use over the open internet without a VPN (e.g., WireGuard / Tailscale).

---

## Українська

### Повідомлення про вразливості
Будь ласка, **не** відкривайте публічні GitHub Issues для вразливостей безпеки. Натомість скористайтесь **GitHub Private Vulnerability Reporting** у розділі *Security* репозиторію (або зв'яжіться безпосередньо з мейнтейнером).

Очікуваний час першої відповіді — до 72 годин.

### Модель загроз та захист у Remo
Remo спроєктований для **локальної мережі (LAN)** без хмарних серверів і без облікових записів:
- **Транспорт контролю (`TCP 48900`) та файлів (`TCP 48902`):** виключно **TLS 1.3** із взаємною автентифікацією (**mTLS**) на базі Ed25519 self-signed сертифікатів.
- **Захист від MITM під час першого спарювання:** обидва пристрої незалежно виводять 6-значний **SAS PIN** із `export_keying_material` TLS-сесії через `HKDF-SHA256`; після підтвердження на ПК відбитки **SHA-256** зберігаються (`pinned`).
- **Медіа й ігровий ввід (`UDP 48901`):** шифрування **ChaCha20-Poly1305 AEAD** із фіксованим 24-байтним заголовком як AAD, 12-байтним nonce із прапорцем напрямку та каналу (захист від reflection і cross-channel колізій) та незалежним ковзним `ReplayWindow` (64 пакети) на кожному каналі.
- **Захист файлової системи:** прийом файлів виконує `sanitize_file_name()` (блокування `../`, абсолютних шляхів і спецсимволів), потокову перевірку **SHA-256** та атомарне перейменування `.part → final`.
- **Захист керування:** команди живлення (`Lock / Display Off / Sleep`) **вимкнені за замовчуванням**; `InputWatchdog` примусово відпускає всі затиснуті клавіші/кнопки/стіки через 500 мс тиші клієнта.

### Поза межами моделі загроз
- Фізичний доступ зловмисника до розблокованого ПК або смартфона.
- Шкідливе ПЗ з правами адміністратора / SYSTEM на одному з пристроїв.
- Використання поверх відкритого інтернету без VPN (наприклад, WireGuard/Tailscale).
