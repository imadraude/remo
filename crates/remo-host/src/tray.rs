//! Легкий системний трей Win32 (Shell_NotifyIconW) без Chromium/Electron/WebView2.
//! Показує LAN IP, fingerprint пристрою, дає змогу відкрити конфіг або увімкнути/вимкнути команди живлення.

use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Notify;

#[cfg_attr(not(windows), allow(dead_code))]
pub struct TrayContext {
    pub shutdown: Arc<Notify>,
    pub device_name: String,
    pub fingerprint_short: String,
    pub control_port: u16,
    pub data_dir: PathBuf,
    pub power_enabled: Arc<std::sync::atomic::AtomicBool>,
    pub on_toggle_power: Arc<dyn Fn(bool) + Send + Sync>,
}

/// Повертає локальні IPv4 адреси через легкий UDP-connect хак (без важких WMI-запитів).
pub fn local_lan_ipv4_hint() -> String {
    match std::net::UdpSocket::bind("0.0.0.0:0") {
        Ok(sock) => {
            if sock.connect("8.8.8.8:80").is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    return addr.ip().to_string();
                }
            }
            "не визначено (перевірте ipconfig)".to_string()
        }
        Err(_) => "не визначено (перевірте ipconfig)".to_string(),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, MessageBoxW,
        PostQuitMessage, RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage,
        IDI_APPLICATION, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONSTOP, MB_ICONWARNING, MB_OK,
        MB_YESNO, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SW_SHOWNORMAL,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_RBUTTONUP, WNDCLASSW,
    };

    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const CMD_INFO: usize = 1001;
    const CMD_OPEN_DATA: usize = 1002;
    const CMD_TOGGLE_POWER: usize = 1003;
    const CMD_CHECK_UPDATE: usize = 1005;
    const CMD_EXIT: usize = 1004;

    static mut TRAY_CTX: Option<*const TrayContext> = None;

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Тримач single-instance Win32 mutex, щоб не запускати два конфліктуючі екземпляри `remo-host.exe`.
    pub struct SingleInstanceGuard(#[allow(dead_code)] windows::Win32::Foundation::HANDLE);

    impl SingleInstanceGuard {
        pub fn acquire() -> Option<Self> {
            let name = wide("Local\\RemoHostSingleInstance_v1");
            unsafe {
                let handle = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    return None;
                }
                Some(Self(handle))
            }
        }
    }

    pub fn show_already_running_notice() {
        let title = wide("Remo Host");
        let text = wide("Remo Host уже запущено у системному треї.");
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    pub fn prompt_pairing_pin(device_name: &str, sas_pin: &str) -> bool {
        let title = wide("Remo — Спарювання нового пристрою");
        let text = wide(&format!(
            "Пристрій «{device_name}» хоче підключитися.\n\n\
             Звірте 6-значний PIN-код на телефоні:\n\n        {sas_pin}\n\n\
             Дозволити спарювання?"
        ));
        unsafe {
            let res = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            );
            res.0 == 6 // IDYES
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAY_CALLBACK if lparam.0 as u32 == WM_RBUTTONUP => {
                if let (Ok(menu), Some(ptr)) = (CreatePopupMenu(), TRAY_CTX) {
                    let ctx = &*ptr;
                    let info_lbl = wide("Статус та LAN IP...");
                    let dir_lbl = wide("Відкрити папку налаштувань");
                    let power_lbl = wide("Дозволити команди живлення (Lock / Сон)");
                    let upd_lbl = wide("Перевірити оновлення...");
                    let exit_lbl = wide("Вихід");
                    let pwr_flag = if ctx.power_enabled.load(Ordering::Relaxed) {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING | MF_UNCHECKED
                    };
                    let _ = AppendMenuW(menu, MF_STRING, CMD_INFO, PCWSTR(info_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_DATA, PCWSTR(dir_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, pwr_flag, CMD_TOGGLE_POWER, PCWSTR(power_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_CHECK_UPDATE, PCWSTR(upd_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, PCWSTR(exit_lbl.as_ptr()));
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
                    let _ = DestroyMenu(menu);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(ptr) = TRAY_CTX {
                    let ctx = &*ptr;
                    match wparam.0 & 0xFFFF {
                        CMD_INFO => {
                            let ip = local_lan_ipv4_hint();
                            let pwr = if ctx.power_enabled.load(Ordering::Relaxed) {
                                "увімкнено"
                            } else {
                                "вимкнено"
                            };
                            let title = wide("Remo Host — Статус");
                            let text = wide(&format!(
                                "ПК: {}\nВерсія: v{}\nLAN IP: {}:{}\nВідбиток (SHA-256): {}...\nКерування живленням: {}\n\nЯкщо автопошук mDNS заблоковано роутером, введіть IP вручну у застосунку Android.",
                                ctx.device_name,
                                crate::updater::CURRENT_VERSION,
                                ip,
                                ctx.control_port,
                                ctx.fingerprint_short,
                                pwr
                            ));
                            let _ = MessageBoxW(
                                Some(hwnd),
                                PCWSTR(text.as_ptr()),
                                PCWSTR(title.as_ptr()),
                                MB_OK | MB_ICONINFORMATION,
                            );
                        }
                        CMD_OPEN_DATA => {
                            let op = wide("open");
                            let dir = wide(&ctx.data_dir.to_string_lossy());
                            let _ = ShellExecuteW(
                                Some(hwnd),
                                PCWSTR(op.as_ptr()),
                                PCWSTR(dir.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOWNORMAL,
                            );
                        }
                        CMD_TOGGLE_POWER => {
                            let next = !ctx.power_enabled.load(Ordering::Relaxed);
                            ctx.power_enabled.store(next, Ordering::Relaxed);
                            (ctx.on_toggle_power)(next);
                        }
                        CMD_CHECK_UPDATE => {
                            let shutdown = ctx.shutdown.clone();
                            std::thread::spawn(move || {
                                let title = wide("Remo Host — Оновлення");
                                match crate::updater::check_for_update() {
                                    Ok(None) => {
                                        let msg = wide(&format!(
                                            "У вас встановлено останню версію Remo Host (v{}).",
                                            crate::updater::CURRENT_VERSION
                                        ));
                                        unsafe {
                                            let _ = MessageBoxW(
                                                None,
                                                PCWSTR(msg.as_ptr()),
                                                PCWSTR(title.as_ptr()),
                                                MB_OK | MB_ICONINFORMATION,
                                            );
                                        }
                                    }
                                    Ok(Some(info)) => {
                                        let msg = wide(&format!(
                                            "Доступна нова версія Remo Host v{} (поточна: v{}).\n\nЗавантажити, перевірити SHA-256 і встановити зараз?",
                                            info.version,
                                            crate::updater::CURRENT_VERSION
                                        ));
                                        let ans = unsafe {
                                            MessageBoxW(
                                                None,
                                                PCWSTR(msg.as_ptr()),
                                                PCWSTR(title.as_ptr()),
                                                MB_YESNO | MB_ICONQUESTION,
                                            )
                                        };
                                        if ans.0 == 6 {
                                            match crate::updater::download_and_verify(&info)
                                                .and_then(|p| crate::updater::launch_installer_silent(&p))
                                            {
                                                Ok(()) => shutdown.notify_waiters(),
                                                Err(err) => {
                                                    let emsg = wide(&format!(
                                                        "Не вдалося оновити Remo Host:\n{err}"
                                                    ));
                                                    unsafe {
                                                        let _ = MessageBoxW(
                                                            None,
                                                            PCWSTR(emsg.as_ptr()),
                                                            PCWSTR(title.as_ptr()),
                                                            MB_OK | MB_ICONSTOP,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        let msg = wide(&format!(
                                            "Помилка перевірки оновлень:\n{err}"
                                        ));
                                        unsafe {
                                            let _ = MessageBoxW(
                                                None,
                                                PCWSTR(msg.as_ptr()),
                                                PCWSTR(title.as_ptr()),
                                                MB_OK | MB_ICONWARNING,
                                            );
                                        }
                                    }
                                }
                            });
                        }
                        CMD_EXIT => {
                            ctx.shutdown.notify_waiters();
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn run_tray_loop(ctx: Arc<TrayContext>) {
        unsafe {
            TRAY_CTX = Some(Arc::as_ptr(&ctx));
            let hmod = GetModuleHandleW(None).unwrap_or_default();
            let class_name = wide("RemoHostTrayClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: HINSTANCE(hmod.0),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let Ok(hwnd) = CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(HINSTANCE(hmod.0)),
                None,
            ) else {
                TRAY_CTX = None;
                return;
            };

            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY_CALLBACK,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                ..Default::default()
            };
            let tip = wide(&format!("Remo Host — {} ({})", ctx.device_name, local_lan_ipv4_hint()));
            for (dst, src) in nid.szTip.iter_mut().zip(tip.iter()) {
                *dst = *src;
            }
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            TRAY_CTX = None;
        }
    }
}

#[cfg(windows)]
pub use imp::{prompt_pairing_pin, run_tray_loop, show_already_running_notice, SingleInstanceGuard};

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        Some(Self)
    }
}

#[cfg(not(windows))]
pub fn show_already_running_notice() {}

#[cfg(not(windows))]
pub fn prompt_pairing_pin(device_name: &str, sas_pin: &str) -> bool {
    tracing::info!(device = device_name, pin = sas_pin, "non-Windows pairing auto-rejected");
    false
}

#[cfg(not(windows))]
pub fn run_tray_loop(_ctx: Arc<TrayContext>) {}
