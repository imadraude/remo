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

pub fn read_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        win::get_clipboard_utf16()
    }
    #[cfg(not(windows))]
    {
        None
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
    use tracing::warn;
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, LPARAM, WPARAM};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Power::SetSuspendState;
    use windows::Win32::System::Shutdown::LockWorkStation;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
        VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
        VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, PostMessageW, HWND_BROADCAST, SC_MONITORPOWER, WM_SYSCOMMAND,
    };

    const CF_UNICODETEXT: u32 = 13;

    pub fn set_clipboard_utf16(text: &str) -> bool {
        let wide: Vec<u16> = OsStr::new(text).encode_wide().chain(Some(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            if OpenClipboard(None).is_err() {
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
            let _ = CloseClipboard();
            ok
        }
    }

    pub fn get_clipboard_utf16() -> Option<String> {
        unsafe {
            if OpenClipboard(None).is_err() {
                return None;
            }
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let mem = HGLOBAL(handle.0);
            let ptr = GlobalLock(mem) as *const u16;
            if ptr.is_null() {
                let _ = CloseClipboard();
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 256 * 1024 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(mem);
            let _ = CloseClipboard();
            Some(text)
        }
    }

    fn tap_vk(vk: VIRTUAL_KEY) {
        let mut inputs = [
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
            let _ = SendInput(&mut inputs, std::mem::size_of::<INPUT>() as i32);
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
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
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
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    pub fn show_windows_toast(ev: &NotificationEvent) {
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
            if let Ok(notifier) =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("Remo.Host"))
            {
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
                    let target = if hwnd.0.is_null() {
                        HWND_BROADCAST
                    } else {
                        hwnd
                    };
                    PostMessageW(Some(target), WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(2))
                        .map_err(|_| "Monitor power off failed")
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
