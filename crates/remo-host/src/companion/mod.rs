//! Компаньйон-функції у стилі KDE Connect на Windows:
//! буфер обміну, медіаклавіші/гучність, Toast-сповіщення та живлення.

use remo_proto::control::{MediaCommand, NotificationEvent, PowerCommand};

pub fn apply_clipboard_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        win::set_clipboard_utf16(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

pub fn handle_media_command(cmd: MediaCommand) {
    #[cfg(windows)]
    win::execute_media_command(cmd);
    #[cfg(not(windows))]
    let _ = cmd;
}

pub fn show_notification(ev: &NotificationEvent) {
    #[cfg(windows)]
    win::show_windows_toast(ev);
    #[cfg(not(windows))]
    let _ = ev;
}

/// Створює або оновлює ярлик у меню «Пуск» з COM-властивістю `System.AppUserModel.ID = "Remo.Host"`,
/// необхідною для показу Windows Toast-сповіщень непакованими Win32-застосунками.
pub fn ensure_toast_shortcut() -> Result<(), String> {
    #[cfg(windows)]
    {
        win::ensure_start_menu_aumid_shortcut()
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

pub fn handle_power_command(cmd: PowerCommand, enabled: bool) -> Result<(), &'static str> {
    if !enabled {
        return Err("power control is disabled in host settings");
    }
    #[cfg(windows)]
    {
        win::execute_power_command(cmd)
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
        Err("power commands only supported on Windows")
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::Once;
    use tracing::warn;
    use windows::core::{Interface, GUID, HSTRING, PCWSTR, PWSTR};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, LPARAM, PROPERTYKEY, WPARAM};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::StructuredStorage::{
        PropVariantClear, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize,
        IPersistFile, CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Power::SetSuspendState;
    use windows::Win32::System::Shutdown::LockWorkStation;
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
        VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
        VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Programs, IShellLinkW, SHGetKnownFolderPath, ShellLink,
        KF_FLAG_DEFAULT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, PostMessageW, HWND_BROADCAST, SC_MONITORPOWER, WM_SYSCOMMAND,
    };

    const CF_UNICODETEXT: u32 = 13;
    const APP_USER_MODEL_ID: &str = "Remo.Host";
    // PKEY_AppUserModel_ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5
    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };
    static SHORTCUT_ONCE: Once = Once::new();

    struct ComGuard(bool);
    impl ComGuard {
        fn init_mta() -> Self {
            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                // S_OK (0) або S_FALSE (1) вимагають парного CoUninitialize.
                Self(hr.0 == 0 || hr.0 == 1)
            }
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    pub fn set_clipboard_utf16(text: &str) -> bool {
        // CF_UNICODETEXT обрізається на вбудованому '\0', тому прибираємо його завчасно.
        let cleaned = text.replace('\0', "");
        let wide: Vec<u16> = OsStr::new(&cleaned).encode_wide().chain(Some(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            let mut opened = false;
            for _ in 0..3 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !opened {
                return false;
            }
            let _ = EmptyClipboard();
            let Ok(mem): Result<HGLOBAL, _> = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                let _ = CloseClipboard();
                return false;
            };
            let ptr = GlobalLock(mem) as *mut u16;
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                let _ = CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(mem);
            let ok = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_ok();
            // За контрактом Win32, якщо SetClipboardData не вдався, пам'ять лишається у нашій власності.
            if !ok {
                let _ = GlobalFree(Some(mem));
            }
            let _ = CloseClipboard();
            ok
        }
    }

    fn tap_vk(vk: VIRTUAL_KEY) {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn execute_media_command(cmd: MediaCommand) {
        match cmd {
            MediaCommand::PlayPause => tap_vk(VK_MEDIA_PLAY_PAUSE),
            MediaCommand::Next => tap_vk(VK_MEDIA_NEXT_TRACK),
            MediaCommand::Previous => tap_vk(VK_MEDIA_PREV_TRACK),
            MediaCommand::Stop => tap_vk(VK_MEDIA_STOP),
            MediaCommand::VolumeUp => tap_vk(VK_VOLUME_UP),
            MediaCommand::VolumeDown => tap_vk(VK_VOLUME_DOWN),
            MediaCommand::ToggleMute => tap_vk(VK_VOLUME_MUTE),
            MediaCommand::SetVolumePercent(pct) => {
                let scalar = (pct.min(100) as f32) / 100.0;
                unsafe {
                    let _com = ComGuard::init_mta();
                    if let Ok(enumerator) =
                        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    {
                        if let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
                            if let Ok(vol) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                            {
                                let _ = vol.SetMasterVolumeLevelScalar(scalar, std::ptr::null());
                            }
                        }
                    }
                }
            }
        }
    }

    fn xml_escape(s: &str) -> String {
        // Фільтруємо недозволені в XML 1.0 керуючі символи, які ламають LoadXml.
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                c if matches!(c as u32, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F) => {}
                c => out.push(c),
            }
        }
        out
    }

    unsafe fn known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let mut len = 0usize;
        while *raw.0.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(raw.0, len));
        CoTaskMemFree(Some(raw.0 as *const std::ffi::c_void));
        Some(PathBuf::from(s))
    }

    unsafe fn write_aumid_shortcut(lnk_path: &std::path::Path, exe_path: &std::path::Path) -> windows::core::Result<()> {
        let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let exe_w = wide(exe_path.as_os_str());
        link.SetPath(PCWSTR(exe_w.as_ptr()))?;
        if let Some(parent) = exe_path.parent() {
            let dir_w = wide(parent.as_os_str());
            link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))?;
            let ico = parent.join("remo.ico");
            if ico.exists() {
                let ico_w = wide(ico.as_os_str());
                link.SetIconLocation(PCWSTR(ico_w.as_ptr()), 0)?;
            }
        }
        let props: IPropertyStore = link.cast()?;
        let aumid_w = wide(OsStr::new(APP_USER_MODEL_ID));
        let byte_len = aumid_w.len() * std::mem::size_of::<u16>();
        let mem = CoTaskMemAlloc(byte_len) as *mut u16;
        if mem.is_null() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_OUTOFMEMORY,
                "CoTaskMemAlloc failed for AppUserModelID",
            ));
        }
        std::ptr::copy_nonoverlapping(aumid_w.as_ptr(), mem, aumid_w.len());
        let mut propvar = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        pwszVal: PWSTR(mem),
                    },
                }),
            },
        };
        let set_res = props
            .SetValue(&PKEY_APP_USER_MODEL_ID, &propvar)
            .and_then(|()| props.Commit());
        let _ = PropVariantClear(&mut propvar);
        set_res?;

        let persist: IPersistFile = link.cast()?;
        let lnk_w = wide(lnk_path.as_os_str());
        persist.Save(PCWSTR(lnk_w.as_ptr()), true)
    }

    unsafe fn shortcut_matches_aumid(
        lnk_path: &std::path::Path,
        exe_path: &std::path::Path,
    ) -> bool {
        if !lnk_path.exists() {
            return false;
        }
        let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let Ok(persist) = link.cast::<IPersistFile>() else {
            return false;
        };
        let lnk_w = wide(lnk_path.as_os_str());
        if persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).is_err() {
            return false;
        }
        let mut target_buf = vec![0u16; 1024];
        if link
            .GetPath(&mut target_buf, std::ptr::null_mut(), 0)
            .is_err()
        {
            return false;
        }
        let len = target_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(target_buf.len());
        let existing_target = String::from_utf16_lossy(&target_buf[..len]);
        let expected_target = exe_path.to_string_lossy();
        if !existing_target.eq_ignore_ascii_case(&expected_target) {
            return false;
        }
        let Ok(props) = link.cast::<IPropertyStore>() else {
            return false;
        };
        let Ok(mut propvar) = props.GetValue(&PKEY_APP_USER_MODEL_ID) else {
            return false;
        };
        let matched = {
            let inner = &*propvar.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.0.is_null() {
                let mut n = 0usize;
                while *inner.Anonymous.pwszVal.0.add(n) != 0 {
                    n += 1;
                }
                let got = String::from_utf16_lossy(std::slice::from_raw_parts(
                    inner.Anonymous.pwszVal.0,
                    n,
                ));
                got == APP_USER_MODEL_ID
            } else {
                false
            }
        };
        let _ = PropVariantClear(&mut propvar);
        matched
    }

    pub fn ensure_start_menu_aumid_shortcut() -> Result<(), String> {
        let _com = ComGuard::init_mta();
        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        // Якщо загальносистемний або користувацький ярлик уже коректний — не дублюємо його (і не падаємо на E_ACCESSDENIED без адмін-прав).
        let candidates = [FOLDERID_CommonPrograms, FOLDERID_Programs];
        for fid in candidates {
            if let Some(base) = unsafe { known_folder_path(&fid) } {
                let lnk = base.join("Remo").join("Remo Host.lnk");
                if unsafe { shortcut_matches_aumid(&lnk, &exe) } {
                    return Ok(());
                }
            }
        }
        let mut last_err = String::from("could not resolve Start Menu Programs folder");
        // Try all-users Start Menu first (matches NSIS installer), then fall back to current user.
        for fid in candidates {
            let Some(base) = (unsafe { known_folder_path(&fid) }) else {
                continue;
            };
            let dir = base.join("Remo");
            if let Err(e) = std::fs::create_dir_all(&dir) {
                last_err = format!("create_dir_all {}: {e}", dir.display());
                continue;
            }
            let lnk = dir.join("Remo Host.lnk");
            match unsafe { write_aumid_shortcut(&lnk, &exe) } {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = format!("failed to write {}: {e}", lnk.display());
                }
            }
        }
        Err(last_err)
    }

    pub fn show_windows_toast(ev: &NotificationEvent) {
        let _com = ComGuard::init_mta();
        SHORTCUT_ONCE.call_once(|| {
            if let Err(err) = ensure_start_menu_aumid_shortcut() {
                warn!(error = %err, "could not ensure Start Menu AUMID shortcut for Toasts");
            }
        });
        let app = xml_escape(&ev.app_name);
        let title = xml_escape(&ev.title);
        let body = xml_escape(&ev.body);
        let xml = format!(
            "<toast><visual><binding template=\"ToastGeneric\">\
             <text>{app}: {title}</text>\
             <text>{body}</text>\
             </binding></visual></toast>"
        );
        let Ok(doc) = XmlDocument::new() else {
            return;
        };
        if doc.LoadXml(&HSTRING::from(xml)).is_err() {
            return;
        }
        if let Ok(toast) = ToastNotification::CreateToastNotification(&doc) {
            if let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(
                &HSTRING::from(APP_USER_MODEL_ID),
            ) {
                if let Err(err) = notifier.Show(&toast) {
                    warn!(error = %err, "failed to show Windows toast");
                }
            }
        }
    }

    pub fn execute_power_command(cmd: PowerCommand) -> Result<(), &'static str> {
        unsafe {
            match cmd {
                PowerCommand::LockWorkstation => LockWorkStation().map_err(|_| "LockWorkStation failed"),
                PowerCommand::TurnOffDisplay => {
                    let hwnd = GetForegroundWindow();
                    if !hwnd.0.is_null()
                        && PostMessageW(
                            Some(hwnd),
                            WM_SYSCOMMAND,
                            WPARAM(SC_MONITORPOWER as usize),
                            LPARAM(2),
                        )
                        .is_ok()
                    {
                        Ok(())
                    } else {
                        PostMessageW(
                            Some(HWND_BROADCAST),
                            WM_SYSCOMMAND,
                            WPARAM(SC_MONITORPOWER as usize),
                            LPARAM(2),
                        )
                        .map_err(|_| "Monitor power off failed")
                    }
                }
                PowerCommand::Sleep => {
                    if SetSuspendState(false, false, false) {
                        Ok(())
                    } else {
                        Err("SetSuspendState failed")
                    }
                }
            }
        }
    }
}
