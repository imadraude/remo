; Remo Windows 10/11 Host — Повноцінний Unicode NSIS інсталятор
; Збирається напряму з Linux (`makensis`) або Windows.

Unicode true
SetCompressor /SOLID lzma

!define APP_NAME "Remo"
!define APP_DISPLAY_NAME "Remo Host"
!define APP_VERSION "0.1.0"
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

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Remo Host потребує 64-бітної версії Windows 10 або Windows 11."
    Abort
  ${EndIf}
  ; Закриваємо попередній запущений процес перед оновленням.
  nsExec::ExecToLog 'taskkill /F /IM ${APP_EXE}'
FunctionEnd

Section "Remo Host (основний сервіс)" SecCore
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "/oname=${APP_EXE}" "${HOST_EXE_PATH}"
  File "remo.ico"
  File "LICENSE.txt"

  WriteRegStr HKLM "Software\${APP_NAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\${APP_NAME}" "Version" "${APP_VERSION}"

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

  ; Ярлики у меню «Пуск»
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_DISPLAY_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\remo.ico"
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
  WriteRegStr HKLM "${RUN_KEY}" "RemoHost" '"$INSTDIR\${APP_EXE}"'
SectionEnd

Section /o "Підвищений автозапуск (для вікон UAC / адмін-ігор)" SecElevatedAutostart
  DetailPrint "Реєстрація задачі Task Scheduler (RL HIGHEST)..."
  nsExec::ExecToLog 'schtasks /Create /F /SC ONLOGON /RL HIGHEST /TN "RemoHost" /TR "\"$INSTDIR\${APP_EXE}\""'
SectionEnd

Section /o "Ярлик на робочому столі" SecDesktop
  CreateShortcut "$DESKTOP\${APP_DISPLAY_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\remo.ico"
SectionEnd

Section "Перевірка драйвера віртуального геймпада (ViGEmBus)" SecGamepad
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  ${If} $0 == ""
    IfFileExists "$EXEDIR\ViGEmBus_1.22.0_x64_x86_arm64.exe" 0 +3
      DetailPrint "Встановлення ViGEmBus..."
      ExecWait '"$EXEDIR\ViGEmBus_1.22.0_x64_x86_arm64.exe" /quiet /norestart'
      Goto done_vigem
    MessageBox MB_ICONINFORMATION "Для емуляції геймпада Xbox 360 в іграх потрібен підписаний драйвер ViGEmBus v1.22.0.$\r$\nВи можете встановити його пізніше з github.com/nefarius/ViGEmBus/releases."
    done_vigem:
  ${Else}
    DetailPrint "Драйвер ViGEmBus уже встановлено."
  ${EndIf}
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
  DetailPrint "Зупинка ${APP_DISPLAY_NAME}..."
  nsExec::ExecToLog 'taskkill /F /IM ${APP_EXE}'
  nsExec::ExecToLog 'schtasks /Delete /F /TN "RemoHost"'
  Sleep 300

  ; Прибираємо правила Firewall
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Control (TCP 48900)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Media (UDP 48901)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo Files (TCP 48902)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="Remo mDNS (UDP 5353)"'

  ; Прибираємо автозапуск, реєстр та ярлики
  DeleteRegValue HKLM "${RUN_KEY}" "RemoHost"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  DeleteRegKey HKLM "Software\${APP_NAME}"

  Delete "$DESKTOP\${APP_DISPLAY_NAME}.lnk"
  RMDir /r "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\remo.ico"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  ; Пропонуємо видалити ключі спарювання та налаштування користувача.
  MessageBox MB_YESNO|MB_ICONQUESTION "Видалити також збережені сертифікати спарювання та налаштування у $LOCALAPPDATA\Remo?" IDYES remove_data IDNO keep_data
  remove_data:
    RMDir /r "$LOCALAPPDATA\Remo"
  keep_data:
SectionEnd
