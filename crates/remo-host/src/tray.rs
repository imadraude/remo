//! Легкий системний трей Win32 (Shell_NotifyIconW) без Chromium/Electron/WebView2.
//! Показує LAN IP, fingerprint пристрою, дає змогу відкрити конфіг або увімкнути/вимкнути команди живлення.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::Notify;

#[cfg_attr(not(windows), allow(dead_code))]
pub struct TrayContext {
    pub shutdown_flag: Arc<AtomicBool>,
    pub shutdown: Arc<Notify>,
    pub device_name: String,
    pub fingerprint_short: String,
    pub control_port: u16,
    pub data_dir: PathBuf,
    pub power_enabled: Arc<AtomicBool>,
    pub on_toggle_power: Arc<dyn Fn(bool) + Send + Sync>,
}

/// Повертає локальні IPv4 адреси через легкий UDP-connect хак (без важких WMI-запитів).
/// В ізольованій LAN без шлюзу інтернету перевіряє типові приватні підмережі.
pub fn local_lan_ipv4_hint() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        for probe in ["8.8.8.8:80", "192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80"] {
            if sock.connect(probe).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    let ip = addr.ip();
                    if !ip.is_unspecified() && !ip.is_loopback() {
                        return ip.to_string();
                    }
                }
            }
        }
    }
    "не визначено (перевірте ipconfig)".to_string()
}

pub fn sanitize_pairing_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = trimmed.chars().take(64).collect();
    if truncated.is_empty() {
        "Android-пристрій".to_string()
    } else {
        truncated
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
        WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
    use windows::Win32::UI::Shell::{
        ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CallNextHookEx, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadIconW, LoadImageW,
        MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowsHookExW, TrackPopupMenu,
        TranslateMessage, UnhookWindowsHookEx, GWLP_USERDATA, HCBT_ACTIVATE, HHOOK, HICON,
        IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MB_DEFBUTTON2, MB_ICONINFORMATION,
        MB_ICONQUESTION, MB_ICONSTOP, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
        MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MSGFLT_ALLOW, SM_CXSMICON,
        SM_CYSMICON, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WH_CBT, WM_APP, WM_CLOSE,
        WM_COMMAND, WM_DESTROY, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
    };

    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const CMD_INFO: usize = 1001;
    const CMD_OPEN_DATA: usize = 1002;
    const CMD_TOGGLE_POWER: usize = 1003;
    const CMD_CHECK_UPDATE: usize = 1005;
    const CMD_EXIT: usize = 1004;
    const IDNO_CMD: usize = 7;
    const TIMER_TRAY_RETRY: usize = 1;
    const TRAY_RETRY_INTERVAL_MS: u32 = 1000;
    const TRAY_RETRY_MAX_ATTEMPTS: u32 = 30;

    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static OWNED_TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
    static TRAY_CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);
    static TRAY_ICON_ADDED: AtomicBool = AtomicBool::new(false);
    static TRAY_RETRY_ATTEMPTS: AtomicU32 = AtomicU32::new(0);
    static UPDATE_CHECK_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        static ACTIVE_PAIRING_CANCEL: std::cell::RefCell<Option<Arc<PairingPromptCancel>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub struct PairingPromptCancel {
        cancelled: AtomicBool,
        hwnd: AtomicIsize,
    }

    impl PairingPromptCancel {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                cancelled: AtomicBool::new(false),
                hwnd: AtomicIsize::new(0),
            })
        }

        #[cfg(test)]
        pub fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }

        pub fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
            let raw = self.hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut std::ffi::c_void)),
                        WM_COMMAND,
                        WPARAM(IDNO_CMD),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn write_tip_utf16(dst: &mut [u16], text: &str) {
        if dst.is_empty() {
            return;
        }
        let max_units = dst.len() - 1;
        let mut idx = 0usize;
        for ch in text.chars() {
            let need = ch.len_utf16();
            if idx + need > max_units {
                break;
            }
            let mut tmp = [0u16; 2];
            for u in ch.encode_utf16(&mut tmp) {
                dst[idx] = *u;
                idx += 1;
            }
        }
        dst[idx] = 0;
    }

    fn signal_shutdown(ctx: &TrayContext) {
        ctx.shutdown_flag.store(true, Ordering::SeqCst);
        ctx.shutdown.notify_waiters();
    }

    /// Тримач single-instance Win32 mutex, щоб не запускати два конфліктуючі екземпляри `remo-host.exe`.
    pub struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    impl SingleInstanceGuard {
        pub fn acquire() -> Option<Self> {
            let name = wide("Local\\RemoHostSingleInstance_v1");
            unsafe {
                let handle = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    return None;
                }
                Some(Self(handle))
            }
        }
    }

    pub fn request_tray_close() {
        TRAY_CLOSE_REQUESTED.store(true, Ordering::SeqCst);
        let raw = TRAY_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut std::ffi::c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn show_fatal_error(msg: &str) {
        let title = wide("Remo Host — Помилка");
        let text = wide(msg);
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONSTOP | MB_SETFOREGROUND | MB_TOPMOST,
            );
        }
    }

    pub fn show_info_notice(title: &str, msg: &str) {
        let t = wide(title);
        let text = wide(msg);
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(t.as_ptr()),
                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        }
    }

    pub fn show_already_running_notice() {
        show_info_notice("Remo Host", "Remo Host уже запущено у системному треї.");
    }

    unsafe extern "system" fn pairing_cbt_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 {
            let hwnd = HWND(wparam.0 as *mut std::ffi::c_void);
            ACTIVE_PAIRING_CANCEL.with(|slot| {
                if let Some(cancel) = slot.borrow().as_ref() {
                    cancel.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
                    if cancel.cancelled.load(Ordering::SeqCst) {
                        let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(IDNO_CMD), LPARAM(0));
                    }
                }
            });
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    pub fn prompt_pairing_pin_cancellable(
        device_name: &str,
        sas_pin: &str,
        cancel: &Arc<PairingPromptCancel>,
    ) -> bool {
        if cancel.cancelled.load(Ordering::SeqCst) {
            return false;
        }
        let safe_name = sanitize_pairing_display_name(device_name);
        let title = wide("Remo — Спарювання нового пристрою");
        let text = wide(&format!(
            "Пристрій «{safe_name}» хоче підключитися.\n\n\
             Звірте 6-значний PIN-код на телефоні:\n\n        {sas_pin}\n\n\
             Дозволити спарювання? (Також натисніть «Прийняти» на телефоні.)"
        ));
        unsafe {
            let tid = GetCurrentThreadId();
            ACTIVE_PAIRING_CANCEL.with(|slot| {
                *slot.borrow_mut() = Some(cancel.clone());
            });
            let hook = SetWindowsHookExW(WH_CBT, Some(pairing_cbt_hook), None, tid).ok();
            struct HookGuard {
                hook: Option<HHOOK>,
                cancel: Arc<PairingPromptCancel>,
            }
            impl Drop for HookGuard {
                fn drop(&mut self) {
                    self.cancel.hwnd.store(0, Ordering::SeqCst);
                    if let Some(h) = self.hook.take() {
                        unsafe {
                            let _ = UnhookWindowsHookEx(h);
                        }
                    }
                    ACTIVE_PAIRING_CANCEL.with(|slot| {
                        *slot.borrow_mut() = None;
                    });
                }
            }
            let _guard = HookGuard {
                hook,
                cancel: cancel.clone(),
            };
            if cancel.cancelled.load(Ordering::SeqCst) {
                return false;
            }
            // MB_DEFBUTTON2 захищає від випадкового підтвердження клавішею Enter/Space.
            let res = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
            );
            res.0 == 6 && !cancel.cancelled.load(Ordering::SeqCst) // IDYES
        }
    }

    #[allow(dead_code)]
    pub fn prompt_pairing_pin(device_name: &str, sas_pin: &str) -> bool {
        prompt_pairing_pin_cancellable(device_name, sas_pin, &PairingPromptCancel::new())
    }

    unsafe fn ctx_from_hwnd(hwnd: HWND) -> Option<&'static TrayContext> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
        if ptr.is_null() {
            None
        } else {
            Some(&*ptr)
        }
    }

    unsafe fn build_nid(hwnd: HWND, icon: HICON, ctx: &TrayContext) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        let tip = format!("Remo Host — {} ({})", ctx.device_name, local_lan_ipv4_hint());
        write_tip_utf16(&mut nid.szTip, &tip);
        nid
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            if let Some(ctx) = ctx_from_hwnd(hwnd) {
                let hmod = GetModuleHandleW(None).unwrap_or_default();
                let (icon, owned) = load_tray_icon(HINSTANCE(hmod.0));
                let nid = build_nid(hwnd, icon, ctx);
                let prev = OWNED_TRAY_ICON.swap(
                    if owned { icon.0 as isize } else { 0 },
                    Ordering::SeqCst,
                );
                if prev != 0 {
                    let _ = DestroyIcon(HICON(prev as *mut std::ffi::c_void));
                }
                if Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
                    || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
                {
                    TRAY_ICON_ADDED.store(true, Ordering::SeqCst);
                    TRAY_RETRY_ATTEMPTS.store(0, Ordering::SeqCst);
                    let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                } else {
                    TRAY_ICON_ADDED.store(false, Ordering::SeqCst);
                    TRAY_RETRY_ATTEMPTS.store(0, Ordering::SeqCst);
                    let _ = SetTimer(Some(hwnd), TIMER_TRAY_RETRY, TRAY_RETRY_INTERVAL_MS, None);
                }
            }
            return LRESULT(0);
        }

        match msg {
            WM_TIMER if wparam.0 == TIMER_TRAY_RETRY => {
                if TRAY_ICON_ADDED.load(Ordering::SeqCst) {
                    let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                    return LRESULT(0);
                }
                if let Some(ctx) = ctx_from_hwnd(hwnd) {
                    let owned_raw = OWNED_TRAY_ICON.load(Ordering::SeqCst);
                    let icon = if owned_raw != 0 {
                        HICON(owned_raw as *mut std::ffi::c_void)
                    } else {
                        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
                    };
                    let nid = build_nid(hwnd, icon, ctx);
                    if Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
                        || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
                    {
                        TRAY_ICON_ADDED.store(true, Ordering::SeqCst);
                        TRAY_RETRY_ATTEMPTS.store(0, Ordering::SeqCst);
                        let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                    } else {
                        let attempts = TRAY_RETRY_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
                        if attempts >= TRAY_RETRY_MAX_ATTEMPTS {
                            let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_TRAY_CALLBACK if lparam.0 as u32 == WM_RBUTTONUP => {
                if let (Ok(menu), Some(ctx)) = (CreatePopupMenu(), ctx_from_hwnd(hwnd)) {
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
                    let _ = TrackPopupMenu(
                        menu,
                        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                        pt.x,
                        pt.y,
                        Some(0),
                        hwnd,
                        None,
                    );
                    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    let _ = DestroyMenu(menu);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(ctx) = ctx_from_hwnd(hwnd) {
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
                            ctx.power_enabled.store(next, Ordering::SeqCst);
                            (ctx.on_toggle_power)(next);
                        }
                        CMD_CHECK_UPDATE => {
                            if UPDATE_CHECK_IN_FLIGHT
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_err()
                            {
                                return LRESULT(0);
                            }
                            let shutdown_flag = ctx.shutdown_flag.clone();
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
                                                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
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
                                                MB_YESNO
                                                    | MB_ICONQUESTION
                                                    | MB_DEFBUTTON2
                                                    | MB_SETFOREGROUND,
                                            )
                                        };
                                        if ans.0 == 6 {
                                            match crate::updater::download_and_verify(&info)
                                                .and_then(|p| {
                                                    crate::updater::launch_installer_silent(
                                                        &p,
                                                        &info.expected_sha256,
                                                    )
                                                })
                                            {
                                                Ok(()) => {
                                                    shutdown_flag.store(true, Ordering::SeqCst);
                                                    shutdown.notify_waiters();
                                                    request_tray_close();
                                                }
                                                Err(err) => {
                                                    let emsg = wide(&format!(
                                                        "Не вдалося оновити Remo Host:\n{err}"
                                                    ));
                                                    unsafe {
                                                        let _ = MessageBoxW(
                                                            None,
                                                            PCWSTR(emsg.as_ptr()),
                                                            PCWSTR(title.as_ptr()),
                                                            MB_OK | MB_ICONSTOP | MB_SETFOREGROUND,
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
                                                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
                                            );
                                        }
                                    }
                                }
                                UPDATE_CHECK_IN_FLIGHT.store(false, Ordering::SeqCst);
                            });
                        }
                        CMD_EXIT => {
                            signal_shutdown(ctx);
                            let _ = DestroyWindow(hwnd);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if let Some(ctx) = ctx_from_hwnd(hwnd) {
                    signal_shutdown(ctx);
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), TIMER_TRAY_RETRY);
                if let Some(ctx) = ctx_from_hwnd(hwnd) {
                    signal_shutdown(ctx);
                }
                TRAY_HWND.store(0, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn load_tray_icon(hinst: HINSTANCE) -> (HICON, bool) {
        // Win32 MAKEINTRESOURCEW(1): завантажуємо іконку ресурсу ID 1 за системним розміром трею (HiDPI) з remo.rc.
        let cx = GetSystemMetrics(SM_CXSMICON);
        let cy = GetSystemMetrics(SM_CYSMICON);
        let w = if cx > 0 { cx } else { 16 };
        let h = if cy > 0 { cy } else { 16 };
        #[allow(clippy::manual_dangling_ptr)]
        let icon_res = PCWSTR(1usize as *const u16);
        if let Ok(handle) = LoadImageW(Some(hinst), icon_res, IMAGE_ICON, w, h, LR_DEFAULTCOLOR) {
            if !handle.0.is_null() {
                return (HICON(handle.0), true);
            }
        }
        let fallback = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        (fallback, false)
    }

    pub fn run_tray_loop(ctx: Arc<TrayContext>) {
        unsafe {
            let hmod = GetModuleHandleW(None).unwrap_or_default();
            let tb_name = wide("TaskbarCreated");
            let tb_msg = RegisterWindowMessageW(PCWSTR(tb_name.as_ptr()));
            TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);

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
                signal_shutdown(&ctx);
                return;
            };

            if tb_msg != 0 {
                // Дозволяємо broadcast TaskbarCreated від medium-integrity explorer.exe до elevated-процесу (UIPI).
                let _ = ChangeWindowMessageFilterEx(hwnd, tb_msg, MSGFLT_ALLOW, None);
            }

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::as_ptr(&ctx) as isize);
            TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            if TRAY_CLOSE_REQUESTED.load(Ordering::SeqCst) || ctx.shutdown_flag.load(Ordering::SeqCst) {
                signal_shutdown(&ctx);
                let _ = DestroyWindow(hwnd);
                return;
            }

            TRAY_ICON_ADDED.store(false, Ordering::SeqCst);
            TRAY_RETRY_ATTEMPTS.store(0, Ordering::SeqCst);

            let (icon, icon_owned) = load_tray_icon(HINSTANCE(hmod.0));
            OWNED_TRAY_ICON.store(
                if icon_owned { icon.0 as isize } else { 0 },
                Ordering::SeqCst,
            );
            let nid = build_nid(hwnd, icon, &ctx);
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                TRAY_ICON_ADDED.store(true, Ordering::SeqCst);
            } else {
                let _ = SetTimer(Some(hwnd), TIMER_TRAY_RETRY, TRAY_RETRY_INTERVAL_MS, None);
            }

            let mut msg = MSG::default();
            loop {
                let ret = GetMessageW(&mut msg, None, 0, 0);
                if ret.0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            TRAY_ICON_ADDED.store(false, Ordering::SeqCst);
            let remaining_icon = OWNED_TRAY_ICON.swap(0, Ordering::SeqCst);
            if remaining_icon != 0 {
                let _ = DestroyIcon(HICON(remaining_icon as *mut std::ffi::c_void));
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            TRAY_HWND.store(0, Ordering::SeqCst);
        }
    }
}

#[cfg(windows)]
pub use imp::{
    prompt_pairing_pin_cancellable, request_tray_close, run_tray_loop, show_already_running_notice,
    show_fatal_error, show_info_notice, PairingPromptCancel, SingleInstanceGuard,
};

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        Some(Self)
    }
}

#[cfg(not(windows))]
pub struct PairingPromptCancel(AtomicBool);

#[cfg(not(windows))]
impl PairingPromptCancel {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(AtomicBool::new(false)))
    }
    #[cfg(test)]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(not(windows))]
pub fn show_already_running_notice() {}

#[cfg(not(windows))]
pub fn show_info_notice(title: &str, msg: &str) {
    tracing::info!(title, msg);
}

#[cfg(not(windows))]
pub fn request_tray_close() {}

#[cfg(not(windows))]
pub fn show_fatal_error(msg: &str) {
    tracing::error!(error = msg, "fatal host error");
}

#[cfg(not(windows))]
pub fn prompt_pairing_pin_cancellable(
    device_name: &str,
    sas_pin: &str,
    _cancel: &Arc<PairingPromptCancel>,
) -> bool {
    tracing::info!(
        device = %sanitize_pairing_display_name(device_name),
        pin = sas_pin,
        "non-Windows pairing auto-rejected"
    );
    false
}

#[cfg(not(windows))]
pub fn run_tray_loop(_ctx: Arc<TrayContext>) {}
