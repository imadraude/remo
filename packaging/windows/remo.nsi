; Remo Windows 10/11 Host — Повноцінний Unicode NSIS інсталятор
; Збирається напряму з Linux (`makensis`) або Windows.

Unicode true
SetCompressor /SOLID lzma

!define APP_NAME "Remo"
!define APP_DISPLAY_NAME "Remo Host"
!define APP_VERSION "0.1.1"
!define APP_PUBLISHER "Remo Contributors"
!define APP_EXE "remo-host.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\RemoHost"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

!ifndef HOST_EXE_PATH
  !define HOST_EXE_PATH "..\..\target\x86_64-pc-windows-msvc\release\remo-host.exe"
!endif

!ifndef OUT_FILE
  !define OUT_FILE "..\..\dist\Remo-Setup-x64.exe"
!endif

Name "${APP_DISPLAY_NAME} ${APP_VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$PROGRAMFILES64\${APP_NAME}"
InstallDirRegKey HKLM "Software\${APP_NAME}" "InstallDir"
RequestExecutionLevel admin

!include "MUI2.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"

!define MUI_ICON "remo.ico"
!define MUI_UNICON "remo.ico"
!define MUI_ABORTWARNING

; --- Сторінки майстра ---
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "LICENSE.txt"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Запустити ${APP_DISPLAY_NAME} у системному треї"
!insertmacro MUI_PAGE_FINISH

; --- Деінсталятор ---
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

; --- Мови (українська за замовчуванням + англійська) ---
!insertmacro MUI_LANGUAGE "Ukrainian"
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey /LANG=${LANG_UKRAINIAN} "ProductName" "${APP_DISPLAY_NAME}"
VIAddVersionKey /LANG=${LANG_UKRAINIAN} "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=${LANG_UKRAINIAN} "FileDescription" "Інсталятор ${APP_DISPLAY_NAME}"
VIAddVersionKey /LANG=${LANG_UKRAINIAN} "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_UKRAINIAN} "LegalCopyright" "MIT OR Apache-2.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APP_DISPLAY_NAME}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "${APP_DISPLAY_NAME} Installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "MIT OR Apache-2.0"

Var IsUpgrade

Function .onInit
  SetShellVarContext all
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Remo Host потребує 64-бітної версії Windows 10 або Windows 11."
    Abort
  ${EndIf}
  SetRegView 64
  ReadRegStr $0 HKLM "Software\${APP_NAME}" "Version"
  ${If} $0 == ""
    ; Підтримка міграції зі старих інсталяцій без SetRegView 64 (WOW6432Node).
    SetRegView 32
    ReadRegStr $0 HKLM "Software\${APP_NAME}" "Version"
    SetRegView 64
  ${EndIf}
  StrCpy $IsUpgrade $0
  ; InstallDirRegKey читає 32-бітну гілку до .onInit; читаємо 64-бітний InstallDir (з fallback на 32-bit),
  ; не перетираючи явний параметр /D=...
  ${If} $INSTDIR == "$PROGRAMFILES64\${APP_NAME}"
    ReadRegStr $1 HKLM "Software\${APP_NAME}" "InstallDir"
    ${If} $1 == ""
      SetRegView 32
      ReadRegStr $1 HKLM "Software\${APP_NAME}" "InstallDir"
      SetRegView 64
    ${EndIf}
    ${If} $1 != ""
      StrCpy $INSTDIR $1
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Remo Host (основний сервіс)" SecCore
  SectionIn RO
  SetShellVarContext all
  SetRegView 64
  ; Спочатку коректне закриття процесу, потім примусове завершення за потреби.
  nsExec::ExecToLog 'taskkill /IM ${APP_EXE}'
  Sleep 400
  nsExec::ExecToLog 'taskkill /F /IM ${APP_EXE}'
  Sleep 300

  SetOutPath "$INSTDIR"
  File "/oname=${APP_EXE}" "${HOST_EXE_PATH}"
  File "remo.ico"
  File "LICENSE.txt"

  ; Прибираємо застарілі записи з WOW6432Node (Run чиститься у SecAutostart/SecElevatedAutostart).
  SetRegView 32
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  DeleteRegKey HKLM "Software\${APP_NAME}"
  DeleteRegKey HKLM "Software\Classes\AppUserModelId\Remo.Host"
  SetRegView 64

  WriteRegStr HKLM "Software\${APP_NAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\${APP_NAME}" "Version" "${APP_VERSION}"

  ; Реєструємо AppUserModelId для коректної роботи Windows Toast-сповіщень.
  WriteRegStr HKLM "Software\Classes\AppUserModelId\Remo.Host" "DisplayName" "${APP_DISPLAY_NAME}"
  WriteRegStr HKLM "Software\Classes\AppUserModelId\Remo.Host" "IconUri" "$INSTDIR\remo.ico"

  ; Запис у «Параметри -> Програми -> Встановлені програми»
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "${APP_DISPLAY_NAME}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\remo.ico"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "EstimatedSize" "$0"

  ; Ярлики у меню «Пуск» (+ COM-властивість System.AppUserModel.ID для Windows Toast)
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_DISPLAY_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\remo.ico"
  nsExec::ExecToLog '"$INSTDIR\${APP_EXE}" --register-aumid'
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\Видалити ${APP_DISPLAY_NAME}.lnk" "$INSTDIR\Uninstall.exe"
SectionEnd

Section "Правила Windows Firewall (рекомендовано)" SecFirewall
  DetailPrint "Налаштування правил Windows Firewall для LAN..."
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Control (TCP 48900)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Media (UDP 48901)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Files (TCP 48902)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo mDNS (UDP 5353)"'

  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Remo Control (TCP 48900)" dir=in action=allow protocol=TCP localport=48900 program="$INSTDIR\${APP_EXE}" profile=private,domain'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Remo Media (UDP 48901)" dir=in action=allow protocol=UDP localport=48901 program="$INSTDIR\${APP_EXE}" profile=private,domain'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Remo Files (TCP 48902)" dir=in action=allow protocol=TCP localport=48902 program="$INSTDIR\${APP_EXE}" profile=private,domain'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="Remo mDNS (UDP 5353)" dir=in action=allow protocol=UDP localport=5353 program="$INSTDIR\${APP_EXE}" profile=private,domain'
SectionEnd

Section "Автозапуск разом із Windows" SecAutostart
  SetRegView 64
  SectionGetFlags ${SecElevatedAutostart} $0
  IntOp $0 $0 & ${SF_SELECTED}
  ; Якщо вже налаштовано підвищений автозапуск через Task Scheduler — не додаємо дублікат і прибираємо старий Run-ключ.
  nsExec::Exec 'schtasks /Query /TN "RemoHost"'
  Pop $1
  ${If} $1 == 0
    DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 32
    DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 64
  ${ElseIf} $0 == 0
    ReadRegStr $3 HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 32
    ReadRegStr $4 HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 64
    ; На тихому оновленні (/S) не вмикаємо автозапуск примусово, якщо користувач раніше його вимкнув.
    StrCpy $5 "1"
    IfSilent 0 check_autostart_write
      ${If} $IsUpgrade != ""
      ${AndIf} $3 == ""
      ${AndIf} $4 == ""
        StrCpy $5 "0"
      ${EndIf}
    check_autostart_write:
    ${If} $5 == "1"
      WriteRegStr HKLM "${RUN_KEY}" "RemoHost" '"$INSTDIR\${APP_EXE}" --autostart'
      SetRegView 32
      DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
      SetRegView 64
    ${EndIf}
  ${EndIf}
SectionEnd

Section /o "Підвищений автозапуск (для вікон UAC / адмін-ігор)" SecElevatedAutostart
  DetailPrint "Реєстрація задачі Task Scheduler (RL HIGHEST)..."
  nsExec::ExecToLog '"$INSTDIR\${APP_EXE}" --enable-elevated-autostart'
  Pop $0
  ${If} $0 == 0
    ; Прибираємо звичайний автозапуск у 64- і 32-бітних гілках, щоб уникнути подвійного старту при вході.
    SetRegView 64
    DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 32
    DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
    SetRegView 64
  ${Else}
    DetailPrint "Не вдалося зареєструвати задачу Task Scheduler (код $0)."
  ${EndIf}
SectionEnd

Section /o "Ярлик на робочому столі" SecDesktop
  CreateShortcut "$DESKTOP\${APP_DISPLAY_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\remo.ico"
SectionEnd

Section "Перевірка драйвера віртуального геймпада (ViGEmBus)" SecGamepad
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  ${If} $0 == ""
    ; Не запускаємо довільні exe з $EXEDIR із правами адміністратора (захист від DLL/binary hijack).
    ; /SD IDOK запобігає зависанню тихого автооновлення (/S).
    MessageBox MB_ICONINFORMATION "Для емуляції геймпада Xbox 360 в іграх потрібен підписаний драйвер ViGEmBus v1.22.0.$\r$\nВи можете встановити його окремо з github.com/nefarius/ViGEmBus/releases." /SD IDOK
  ${Else}
    DetailPrint "Драйвер ViGEmBus уже встановлено."
  ${EndIf}
SectionEnd

Section -PostSilentRestart
  ; Після тихого оновлення (/S) MUI_FINISHPAGE_RUN пропускається.
  ; Якщо є підвищена задача Task Scheduler — запускаємо її; інакше стартуємо через shell (explorer.exe),
  ; щоб процес не успадкував elevated admin-токен інсталятора.
  IfSilent 0 post_restart_done
    nsExec::Exec 'schtasks /Query /TN "RemoHost"'
    Pop $0
    ${If} $0 == 0
      nsExec::Exec 'schtasks /Run /TN "RemoHost"'
    ${Else}
      Exec '"$WINDIR\explorer.exe" "$INSTDIR\${APP_EXE}"'
    ${EndIf}
  post_restart_done:
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "Основний демон Remo Host, іконка трею та деінсталятор."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecFirewall} "Дозволяє вхідні LAN-з'єднання для контролю, відео/аудіо, файлів та mDNS у приватних мережах."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecAutostart} "Автоматично запускати Remo Host у системному треї при вході в Windows."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecElevatedAutostart} "Запуск через Task Scheduler з підвищеними правами для керування вікнами UAC та іграми від імені адміністратора."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Створити ярлик запуску на робочому столі."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecGamepad} "Перевірити наявність драйвера ViGEmBus (потрібен для віртуального Xbox 360 геймпада)."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetShellVarContext all
  SetRegView 64
  DetailPrint "Зупинка ${APP_DISPLAY_NAME}..."
  nsExec::ExecToLog 'taskkill /IM ${APP_EXE}'
  Sleep 400
  nsExec::ExecToLog 'taskkill /F /IM ${APP_EXE}'
  nsExec::ExecToLog 'schtasks /Delete /F /TN "RemoHost"'
  Sleep 300

  ; Прибираємо правила Firewall
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Control (TCP 48900)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Media (UDP 48901)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Files (TCP 48902)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo mDNS (UDP 5353)"'

  ; Прибираємо автозапуск, реєстр та ярлики (в обох гілках 64- і 32-bit для міграції старих інсталяцій).
  DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
  DeleteRegKey HKLM "Software\Classes\AppUserModelId\Remo.Host"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  DeleteRegKey HKLM "Software\${APP_NAME}"
  SetRegView 32
  DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
  DeleteRegKey HKLM "Software\Classes\AppUserModelId\Remo.Host"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  DeleteRegKey HKLM "Software\${APP_NAME}"
  SetRegView 64

  Delete "$DESKTOP\${APP_DISPLAY_NAME}.lnk"
  RMDir /r "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\remo.ico"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  ; Перемикаємо контекст на поточного користувача, щоб $LOCALAPPDATA не вказував на C:\ProgramData.
  SetShellVarContext current
  ; Пропонуємо видалити ключі спарювання та налаштування користувача (/SD IDNO для тихого видалення).
  MessageBox MB_YESNO|MB_ICONQUESTION "Видалити також збережені сертифікати спарювання та налаштування у $LOCALAPPDATA\Remo\Remo\data?" /SD IDNO IDYES remove_data IDNO keep_data
  remove_data:
    RMDir /r "$LOCALAPPDATA\Remo\Remo\data"
    RMDir "$LOCALAPPDATA\Remo\Remo"
    RMDir "$LOCALAPPDATA\Remo"
  keep_data:
SectionEnd
