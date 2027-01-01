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
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use clap::Parser;
use remo_crypto::{DeviceIdentity, PeerStore};
use tokio::sync::{mpsc, Notify};
use tracing::{info, warn};

use crate::config::HostConfig;
use crate::discovery::DiscoveryAdvertiser;
use crate::encode::probe_hw_encoders;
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
}

fn manage_elevated_autostart(enable: bool) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let status = if enable {
            std::process::Command::new("schtasks")
                .args([
                    "/Create",
                    "/F",
                    "/SC",
                    "ONLOGON",
                    "/RL",
                    "HIGHEST",
                    "/TN",
                    "RemoHost",
                    "/TR",
                    &format!("\"{}\"", exe.display()),
                ])
                .status()?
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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    if args.enable_elevated_autostart {
        return manage_elevated_autostart(true);
    }
    if args.disable_elevated_autostart {
        return manage_elevated_autostart(false);
    }
    if args.check_update {
        match updater::check_for_update() {
            Ok(Some(info)) => {
                println!(
                    "Update available: v{} (current: v{})\nDownload: {}\nSHA-256: {}",
                    info.version,
                    updater::CURRENT_VERSION,
                    info.download_url,
                    info.expected_sha256
                );
            }
            Ok(None) => {
                println!("Remo Host v{} is up to date.", updater::CURRENT_VERSION);
            }
            Err(err) => {
                eprintln!("Update check failed: {err}");
                return Err(err.into());
            }
        }
        return Ok(());
    }

    let _instance_guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => {
            tray::show_already_running_notice();
            return Ok(());
        }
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
    let hw_encoders = probe_hw_encoders();

    let (probe_tx, _probe_rx) = mpsc::channel(1);
    let has_gamepad_driver = vigem::GamepadBackend::new(probe_tx).is_available();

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
        shutdown.clone(),
    ));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    if args.headless || !cfg!(windows) {
        rt.block_on(async move {
            let st = state.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    st.shutdown.notify_waiters();
                }
            });
            run_server(state).await
        })?;
    } else {
        let rt_handle = rt.handle().clone();
        let st_toggle = state.clone();
        let power_flag = Arc::new(AtomicBool::new(power_initial));
        let tray_ctx = Arc::new(TrayContext {
            shutdown: shutdown.clone(),
            device_name,
            fingerprint_short: fp_short,
            control_port,
            data_dir,
            power_enabled: power_flag,
            on_toggle_power: Arc::new(move |enabled| {
                let st = st_toggle.clone();
                rt_handle.spawn(async move {
                    let mut cfg = st.config.write().await;
                    cfg.power_control_enabled = enabled;
                    let _ = cfg.save();
                });
            }),
        });

        let srv_state = state.clone();
        let srv_thread = std::thread::spawn(move || {
            let _ = rt.block_on(run_server(srv_state));
        });
        tray::run_tray_loop(tray_ctx);
        let _ = srv_thread.join();
    }

    Ok(())
}
