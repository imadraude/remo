#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod capture;
mod companion;
mod config;
mod discovery;
mod encode;
mod input;
mod server;
mod tray;
mod updater;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clap::Parser;
use remo_crypto::{DeviceIdentity, PeerStore};
use tokio::sync::Notify;
use tracing::{info, warn};

use crate::config::HostConfig;
use crate::discovery::DiscoveryAdvertiser;
use crate::encode::probe_hw_encoders_cached;
use crate::input::vigem;
use crate::server::{run_server, HostState};
use crate::tray::{SingleInstanceGuard, TrayContext};

#[derive(Parser)]
#[command(name = "remo-host", version, about = "Remo Windows 10/11 Host Daemon")]
struct Args {
    /// Користувацька директорія конфігурації (за замовчуванням %LOCALAPPDATA%\Remo).
    #[arg(long)]
    config_dir: Option<PathBuf>,
    /// Запуск без іконки системного трею (для дебагу/автоматизації).
    #[arg(long)]
    headless: bool,
    /// Зареєструвати автозапуск із підвищеними правами (Task Scheduler) для роботи поверх вікон UAC/адмін-ігор.
    #[arg(long)]
    enable_elevated_autostart: bool,
    /// Видалити задачу підвищеного автозапуску з Task Scheduler.
    #[arg(long)]
    disable_elevated_autostart: bool,
    /// Перевірити наявність новішого релізу на GitHub Releases і вийти.
    #[arg(long)]
    check_update: bool,
    /// Створити/оновити ярлик у меню «Пуск» з AppUserModelID для Windows Toast-сповіщень і вийти.
    #[arg(long)]
    register_aumid: bool,
    /// Запуск із автозапуску Windows (тихий вихід без діалогу, якщо екземпляр уже запущено).
    #[arg(long)]
    autostart: bool,
    /// Шлях до файлу логу (за замовчуванням %LOCALAPPDATA%\Remo\Remo\data\remo-host.log без консолі).
    #[arg(long)]
    log_file: Option<PathBuf>,
}

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_ROTATE_RETRY_BYTES: u64 = 64 * 1024;

struct RotatingLogState {
    path: PathBuf,
    file: Option<std::fs::File>,
    len: u64,
    next_rotate_at: u64,
    open_failed: bool,
}

impl RotatingLogState {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            len: 0,
            next_rotate_at: MAX_LOG_BYTES,
            open_failed: false,
        }
    }

    fn rotated_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(".old");
        PathBuf::from(name)
    }

    fn rotate(&mut self) -> bool {
        self.file = None;
        let old = self.rotated_path();
        if std::fs::rename(&self.path, &old).is_ok() {
            self.len = 0;
            self.next_rotate_at = MAX_LOG_BYTES;
            true
        } else {
            self.next_rotate_at = self.len.saturating_add(LOG_ROTATE_RETRY_BYTES);
            false
        }
    }

    fn ensure_file(&mut self) -> Option<&mut std::fs::File> {
        if self.open_failed {
            return None;
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
                if std::fs::create_dir_all(parent).is_err() {
                    self.open_failed = true;
                    return None;
                }
            }
            if let Ok(meta) = std::fs::metadata(&self.path) {
                self.len = meta.len();
                if self.len >= MAX_LOG_BYTES {
                    let _ = self.rotate();
                }
            }
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                Ok(f) => {
                    if let Ok(meta) = f.metadata() {
                        self.len = meta.len();
                        if self.len >= MAX_LOG_BYTES {
                            self.next_rotate_at = self.len.saturating_add(LOG_ROTATE_RETRY_BYTES);
                        } else {
                            self.next_rotate_at = MAX_LOG_BYTES;
                        }
                    }
                    self.file = Some(f);
                }
                Err(_) => {
                    self.open_failed = true;
                    return None;
                }
            }
        }
        self.file.as_mut()
    }
}

#[derive(Clone)]
struct RotatingLogWriter {
    inner: Arc<std::sync::Mutex<RotatingLogState>>,
}

impl RotatingLogWriter {
    fn new(path: PathBuf) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(RotatingLogState::new(path))),
        }
    }
}

struct RotatingLogHandle(Arc<std::sync::Mutex<RotatingLogState>>);

impl std::io::Write for RotatingLogHandle {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.file.is_some() && state.len >= state.next_rotate_at {
            let _ = state.rotate();
        }
        if let Some(file) = state.ensure_file() {
            if std::io::Write::write_all(file, buf).is_ok() {
                state.len = state.len.saturating_add(buf.len() as u64);
            } else {
                state.file = None;
                state.open_failed = true;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = state.file.as_mut() {
            let _ = std::io::Write::flush(file);
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for RotatingLogWriter {
    type Writer = RotatingLogHandle;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingLogHandle(Arc::clone(&self.inner))
    }
}

fn default_log_path(config_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    if let Some(dir) = config_dir {
        return Some(dir.join("remo-host.log"));
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(
                PathBuf::from(local)
                    .join("Remo")
                    .join("Remo")
                    .join("data")
                    .join("remo-host.log"),
            );
        }
    }
    None
}

fn init_tracing(args: &Args) {
    let has_stderr = has_stderr_output();
    let is_one_shot = args.register_aumid
        || args.enable_elevated_autostart
        || args.disable_elevated_autostart
        || args.check_update;
    let log_path = if args.log_file.is_some() {
        args.log_file.clone()
    } else if !has_stderr && !is_one_shot {
        default_log_path(args.config_dir.as_deref())
    } else {
        None
    };
    let default_filter = if log_path.is_some() || has_stderr {
        "info"
    } else {
        "off"
    };
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    if let Some(path) = log_path {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_ansi(false)
            .with_writer(RotatingLogWriter::new(path))
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .init();
    }
}

fn has_stderr_output() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
        let Ok(handle) = GetStdHandle(STD_ERROR_HANDLE) else {
            return false;
        };
        if handle.is_invalid() || handle.0.is_null() {
            return false;
        }
        GetFileType(handle) != FILE_TYPE_UNKNOWN
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
pub(crate) fn sleep_high_res(dur: std::time::Duration) {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{
        CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
    };

    struct TimerGuard(HANDLE);
    impl Drop for TimerGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    thread_local! {
        static TIMER: Option<TimerGuard> = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()
            .filter(|h| !h.is_invalid())
            .map(TimerGuard)
        };
    }

    if dur.is_zero() {
        return;
    }
    let waited = TIMER.with(|opt| {
        let Some(guard) = opt else {
            return false;
        };
        let ticks_100ns = (dur.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        unsafe {
            if SetWaitableTimer(guard.0, &due_time, 0, None, None, false).is_ok() {
                let timeout_ms = (dur.as_millis().min(u32::MAX as u128 - 1) as u32).saturating_add(50);
                let _ = WaitForSingleObject(guard.0, timeout_ms);
                return true;
            }
        }
        false
    });
    if !waited {
        if dur >= std::time::Duration::from_millis(1) {
            std::thread::sleep(dur);
        } else {
            std::thread::yield_now();
        }
    }
}

fn attach_parent_console_if_available() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        AttachConsole(ATTACH_PARENT_PROCESS).is_ok()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

#[cfg(windows)]
fn remove_run_autostart_entries() {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for args in [
        &[
            "delete",
            r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "RemoHost",
            "/f",
            "/reg:64",
        ][..],
        &[
            "delete",
            r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "RemoHost",
            "/f",
            "/reg:32",
        ][..],
        &[
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "RemoHost",
            "/f",
        ][..],
    ] {
        let _ = Command::new("reg")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

fn manage_elevated_autostart(enable: bool) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let status = if enable {
            // XML-профіль без PT72H-обмеження та без зупинки на батареї.
            let escaped = exe
                .display()
                .to_string()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;");
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
                 <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
                   <Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>\r\n\
                   <Principals><Principal id=\"Author\"><RunLevel>HighestAvailable</RunLevel></Principal></Principals>\r\n\
                   <Settings>\r\n\
                     <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
                     <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
                     <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
                     <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
                   </Settings>\r\n\
                   <Actions><Exec><Command>{escaped}</Command><Arguments>--autostart</Arguments></Exec></Actions>\r\n\
                 </Task>\r\n"
            );
            let xml_path = std::env::temp_dir().join(format!("remo-task-{}.xml", std::process::id()));
            let utf16: Vec<u8> = std::iter::once(0xFEFFu16)
                .chain(xml.encode_utf16())
                .flat_map(|u| u.to_le_bytes())
                .collect();
            std::fs::write(&xml_path, utf16)?;
            let st = std::process::Command::new("schtasks")
                .args(["/Create", "/F", "/TN", "RemoHost", "/XML"])
                .arg(&xml_path)
                .status();
            let _ = std::fs::remove_file(&xml_path);
            let st = st?;
            if st.success() {
                remove_run_autostart_entries();
            }
            st
        } else {
            std::process::Command::new("schtasks")
                .args(["/Delete", "/F", "/TN", "RemoHost"])
                .status()?
        };
        if !status.success() {
            return Err(format!("schtasks exited with status {status}").into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enable;
        Err("elevated autostart task is Windows-only".into())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    init_tracing(&args);
    if args.register_aumid {
        let _ = attach_parent_console_if_available();
        return companion::ensure_toast_shortcut().map_err(Into::into);
    }
    if args.enable_elevated_autostart {
        let _ = attach_parent_console_if_available();
        return manage_elevated_autostart(true);
    }
    if args.disable_elevated_autostart {
        let _ = attach_parent_console_if_available();
        return manage_elevated_autostart(false);
    }
    if args.check_update {
        let has_console = attach_parent_console_if_available();
        match updater::check_for_update() {
            Ok(Some(info)) => {
                let msg = format!(
                    "Update available: v{} (current: v{})\nDownload: {}\nSHA-256: {}",
                    info.version,
                    updater::CURRENT_VERSION,
                    info.download_url,
                    info.expected_sha256
                );
                if has_console {
                    println!("{msg}");
                } else {
                    tray::show_info_notice("Remo Host — Оновлення", &msg);
                }
            }
            Ok(None) => {
                let msg = format!("Remo Host v{} is up to date.", updater::CURRENT_VERSION);
                if has_console {
                    println!("{msg}");
                } else {
                    tray::show_info_notice("Remo Host — Оновлення", &msg);
                }
            }
            Err(err) => {
                let msg = format!("Update check failed: {err}");
                if has_console {
                    eprintln!("{msg}");
                } else {
                    tray::show_fatal_error(&msg);
                }
                return Err(err.into());
            }
        }
        return Ok(());
    }

    let _instance_guard = if !args.headless {
        match SingleInstanceGuard::acquire() {
            Some(g) => Some(g),
            None => {
                if args.autostart {
                    info!("Remo Host is already running; exiting autostart launch quietly");
                } else {
                    tray::show_already_running_notice();
                }
                return Ok(());
            }
        }
    } else {
        None
    };

    let cfg = HostConfig::load_or_create(args.config_dir.as_deref());
    let data_dir = cfg.data_dir.clone();
    let device_name = cfg.device_name.clone();
    let control_port = cfg.control_port;
    let power_initial = cfg.power_control_enabled;
    let check_updates_enabled = cfg.check_updates;

    let identity = DeviceIdentity::load_or_create(&cfg.data_dir, &cfg.device_name)?;
    let fp_short: String = identity.fingerprint_hex().chars().take(12).collect();
    let peers = PeerStore::load(&cfg.peers_path())?;
    let hw_encoders = probe_hw_encoders_cached(&cfg.data_dir);

    let has_gamepad_driver = vigem::is_driver_installed_fast();

    info!(
        name = %cfg.device_name,
        fp = %fp_short,
        lan_ip = %tray::local_lan_ipv4_hint(),
        encoders = ?hw_encoders,
        vigembus = has_gamepad_driver,
        "Remo Host starting"
    );

    let _mdns = match DiscoveryAdvertiser::start(&cfg, &hw_encoders, has_gamepad_driver) {
        Ok(adv) => Some(adv),
        Err(err) => {
            warn!(error = %err, "mDNS advertisement failed; manual IP connection still works");
            None
        }
    };

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::new(Notify::new());
    if check_updates_enabled && cfg!(windows) {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            loop {
                match updater::check_for_update() {
                    Ok(Some(info)) => {
                        info!(version = %info.version, "newer Remo Host release available");
                        companion::show_notification(&remo_proto::control::NotificationEvent {
                            id: format!("remo-update-{}", info.version),
                            app_name: "Remo Host".into(),
                            title: format!("Доступне оновлення v{}", info.version),
                            body: "Відкрийте меню трею Remo → «Перевірити оновлення...»".into(),
                            timestamp_unix_ms: 0,
                            silent: true,
                        });
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(error = %err, "background update check failed");
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(24 * 60 * 60));
            }
        });
    }

    let state = Arc::new(HostState::new(
        cfg,
        identity,
        peers,
        hw_encoders,
        has_gamepad_driver,
        shutdown_flag.clone(),
        shutdown.clone(),
    ));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    if args.headless || !cfg!(windows) {
        rt.block_on(async move {
            let st = state.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    st.request_shutdown();
                }
            });
            run_server(state).await
        })
        .map_err(|e| -> Box<dyn std::error::Error> { e })?;
    } else {
        let rt_handle = rt.handle().clone();
        let st_toggle = state.clone();
        let power_flag = Arc::new(AtomicBool::new(power_initial));
        let power_flag_cb = power_flag.clone();
        let cfg_save_lock = Arc::new(tokio::sync::Mutex::new(()));
        let tray_ctx = Arc::new(TrayContext {
            shutdown_flag,
            shutdown,
            device_name,
            fingerprint_short: fp_short,
            control_port,
            data_dir,
            power_enabled: power_flag,
            on_toggle_power: Arc::new(move |_enabled| {
                let st = st_toggle.clone();
                let flag = power_flag_cb.clone();
                let save_lock = cfg_save_lock.clone();
                rt_handle.spawn(async move {
                    let _save_guard = save_lock.lock().await;
                    let latest = flag.load(Ordering::SeqCst);
                    let cfg_clone = {
                        let mut cfg = st.config.write().await;
                        cfg.power_control_enabled = latest;
                        cfg.clone()
                    };
                    let _ = tokio::task::spawn_blocking(move || cfg_clone.save()).await;
                });
            }),
        });

        let srv_state = state.clone();
        let srv_thread = std::thread::spawn(move || {
            if let Err(err) = rt.block_on(run_server(srv_state)) {
                tracing::error!(error = %err, "Remo Host server failed");
                tray::show_fatal_error(&format!("Не вдалося запустити сервер Remo Host:\n{err}"));
                tray::request_tray_close();
            }
        });
        tray::run_tray_loop(tray_ctx);
        let _ = srv_thread.join();
    }

    Ok(())
}
