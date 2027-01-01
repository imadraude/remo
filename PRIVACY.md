# Privacy Policy / Політика конфіденційності

**English** | [Українська](#українська)

## English

**Last updated:** January 1, 2027

**Remo** is a fully local (peer-to-peer) application for controlling your own PC over a local area network (LAN).

### What data is collected by the developer?
**None.** Remo has **no** cloud servers, analytics, ads, telemetry, or third-party trackers.

### Optional Update Check (Windows)
By default, `remo-host.exe` makes a read-only HTTPS request to GitHub Releases (`api.github.com/repos/imadraude/remo/releases/latest`) once per day to check whether a newer version is available, sending no personal data or identifiers. You can disable this completely by setting `check_updates=false` in `%LOCALAPPDATA%\Remo\host.conf`.

### What data is processed locally between your devices?
Strictly directly between your Android device and your paired Windows PC over your LAN (encrypted with TLS 1.3 / ChaCha20-Poly1305):
- **PC screen video and system audio** — streamed in real time and not saved to disk.
- **Input events** (mouse, keyboard, gamepad) — sent to your PC for control.
- **Notifications (`NotificationListenerService`, optional):** only if you explicitly grant notification access in Android settings are notification titles and text forwarded to your paired PC.
- **Files and clipboard:** transferred only on explicit user action (file picker, Share menu, or send-clipboard button).
- **Local pairing keys:** Ed25519 certificates and SHA-256 fingerprints of trusted devices are stored exclusively locally (`filesDir` on Android, `%LOCALAPPDATA%\Remo` on Windows).

### Android Permissions Used
- `INTERNET`, `ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE`, `CHANGE_WIFI_MULTICAST_STATE` — LAN discovery and encrypted communication.
- `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_CONNECTED_DEVICE`, `POST_NOTIFICATIONS`, `WAKE_LOCK` — maintaining an active connection and audio stream.
- `VIBRATE` — rumble feedback from the virtual gamepad.
- `BIND_NOTIFICATION_LISTENER_SERVICE` — optional forwarding of notifications to your PC.
- `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` — optional, to prevent the OS from interrupting background connections.

You can delete all local data and keys at any time by clearing the Android app data or removing `%LOCALAPPDATA%\Remo` when uninstalling the Windows host.

---

## Українська

**Останнє оновлення:** 1 січня 2027 р.

**Remo** — це повністю локальний (peer-to-peer) застосунок для керування власним комп’ютером у локальній мережі (LAN).

### Які дані збираються розробником?
**Жодних.** Remo **не має** хмарних серверів, аналітики, реклами, телеметрії або сторонніх трекерів.

### Опційна перевірка оновлень (Windows)
За замовчуванням `remo-host.exe` раз на добу виконує read-only HTTPS-запит до GitHub Releases (`api.github.com/repos/imadraude/remo/releases/latest`), щоб перевірити наявність новішої версії, без передачі жодних персональних даних чи ідентифікаторів. Цю перевірку можна повністю вимкнути параметром `check_updates=false` у `%LOCALAPPDATA%\Remo\host.conf`.

### Які дані обробляються локально між вашими пристроями?
Виключно напряму між вашим Android-пристроєм та вашим спареним Windows-ПК у локальній мережі (зашифровано TLS 1.3 / ChaCha20-Poly1305):
- **Зображення екрана та системний звук ПК** — передаються в реальному часі без збереження на диск.
- **Події вводу** (миша, клавіатура, геймпад) — передаються на ПК для керування.
- **Сповіщення (`NotificationListenerService`, опційно):** лише якщо користувач явно надав доступ у налаштуваннях Android, текст і заголовок сповіщень пересилаються на ваш спарений ПК.
- **Файли та буфер обміну:** передаються лише за вашою дією (вибір файлу, меню «Поділитися» або кнопка відправки буфера).
- **Локальні ключі спарювання:** Ed25519-сертифікат та SHA-256 відбитки довірених пристроїв зберігаються виключно локально (`filesDir` на Android, `%LOCALAPPDATA%\Remo` на Windows).

### Використовувані дозволи Android
- `INTERNET`, `ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE`, `CHANGE_WIFI_MULTICAST_STATE` — автопошук і шифрований обмін у LAN.
- `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_CONNECTED_DEVICE`, `POST_NOTIFICATIONS`, `WAKE_LOCK` — утримання активного з’єднання й аудіо.
- `VIBRATE` — вібрація (rumble) від віртуального геймпада.
- `BIND_NOTIFICATION_LISTENER_SERVICE` — опційне пересилання сповіщень на ваш ПК.
- `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` — опційно, щоб система не обривала фонове з’єднання.

Ви можете видалити всі локальні дані та ключі в будь-який момент, очистивши дані застосунку Android або видаливши `%LOCALAPPDATA%\Remo` під час деінсталяції Windows-хоста.
