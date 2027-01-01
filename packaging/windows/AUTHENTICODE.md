# Windows Authenticode Code Signing

**English** | [Українська](#українська)

## English

`build_installer.sh` automatically signs **both** `dist/remo-host.exe` (before packing it into NSIS) and `dist/Remo-Setup-x64.exe` (after NSIS finishes) whenever `CERT_PFX` and `CERT_PASS` are set.

### Recommended Certificate Options
1. **SignPath.io (Free for open-source projects):** integrates with GitHub Actions using an OSS code-signing certificate with no hardware token required.
2. **Azure Trusted Signing:** low-cost cloud HSM signing (available in supported regions).
3. **Traditional OV/EV `.pfx` certificate** (DigiCert, Sectigo, SSL.com, GlobalSign): note that newer CA/B Forum rules store private keys on hardware/cloud HSMs rather than exportable `.pfx` files.

### GitHub Actions Secrets Setup (`.pfx`)
In **Settings → Secrets and variables → Actions**, add:
- `WINDOWS_CERT_PFX_BASE64` — base64-encoded `.pfx` file (`base64 -w0 cert.pfx`)
- `WINDOWS_CERT_PASSWORD` — password for the `.pfx`

Optional overrides in `sign_windows.sh`:
- `TSA_URL` (default: `http://timestamp.digicert.com`)
- `VERIFY_SIGNATURE` (`1` by default; set `0` only when testing with a self-signed certificate)

---

## Українська

Скрипт `build_installer.sh` автоматично підписує **обидва** файли — `dist/remo-host.exe` (до пакування в NSIS) і `dist/Remo-Setup-x64.exe` (після збірки NSIS) — щойно задані змінні `CERT_PFX` та `CERT_PASS`.

### Варіанти сертифіката
1. **SignPath.io (безплатно для open-source проєктів):** інтегрується з GitHub Actions і надає довірений OSS-сертифікат без фізичного USB-токена.
2. **Azure Trusted Signing:** недорогий хмарний HSM-підпис (у підтримуваних регіонах).
3. **Класичний OV/EV сертифікат `.pfx`** (DigiCert, Sectigo, SSL.com, GlobalSign): за сучасними правилами CA/B Forum приватні ключі часто зберігаються на HSM/хмарі, а не у файлі `.pfx`.

### Налаштування секретів GitHub Actions (`.pfx`)
У **Settings → Secrets and variables → Actions** додайте:
- `WINDOWS_CERT_PFX_BASE64` — `.pfx` у base64 (`base64 -w0 cert.pfx`)
- `WINDOWS_CERT_PASSWORD` — пароль від `.pfx`

Опційні змінні для `sign_windows.sh`:
- `TSA_URL` (за замовчуванням: `http://timestamp.digicert.com`)
- `VERIFY_SIGNATURE` (`1` за замовчуванням; `0` лише для тестування self-signed сертифіката)
