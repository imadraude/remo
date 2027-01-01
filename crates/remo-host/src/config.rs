use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use remo_proto::{DEFAULT_CONTROL_PORT, DEFAULT_FILE_PORT, DEFAULT_MEDIA_PORT};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub data_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub device_id: String,
    pub device_name: String,
    pub control_port: u16,
    pub media_port: u16,
    pub file_port: u16,
    pub power_control_enabled: bool,
    pub auto_accept_files_from_trusted: bool,
    pub capture_fps: u32,
    pub default_bitrate_kbps: u32,
    pub check_updates: bool,
}

impl HostConfig {
    pub fn default_paths() -> (PathBuf, PathBuf) {
        let proj = ProjectDirs::from("dev", "Remo", "Remo");
        let data_dir = proj
            .as_ref()
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".remo"));

        let downloads_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("Remo")))
            .unwrap_or_else(|| data_dir.join("Downloads"));

        (data_dir, downloads_dir)
    }

    pub fn load_or_create(custom_dir: Option<&Path>) -> Self {
        let (default_data, default_dl) = Self::default_paths();
        let data_dir = custom_dir.map(Path::to_path_buf).unwrap_or(default_data);
        let _ = std::fs::create_dir_all(&data_dir);

        let hostname = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Remo-PC".to_string());

        let mut cfg = Self {
            data_dir: data_dir.clone(),
            downloads_dir: default_dl,
            device_id: Uuid::new_v4().to_string(),
            device_name: hostname,
            control_port: DEFAULT_CONTROL_PORT,
            media_port: DEFAULT_MEDIA_PORT,
            file_port: DEFAULT_FILE_PORT,
            power_control_enabled: false,
            auto_accept_files_from_trusted: true,
            capture_fps: 60,
            default_bitrate_kbps: 25_000,
            check_updates: true,
        };

        let cfg_path = data_dir.join("host.conf");
        if let Ok(text) = std::fs::read_to_string(&cfg_path) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    match k {
                        "device_id" if !v.is_empty() => cfg.device_id = v.to_string(),
                        "device_name" if !v.is_empty() => cfg.device_name = v.to_string(),
                        "control_port" => {
                            if let Ok(p) = v.parse() {
                                cfg.control_port = p;
                            }
                        }
                        "media_port" => {
                            if let Ok(p) = v.parse() {
                                cfg.media_port = p;
                            }
                        }
                        "file_port" => {
                            if let Ok(p) = v.parse() {
                                cfg.file_port = p;
                            }
                        }
                        "power_control_enabled" => cfg.power_control_enabled = v == "true" || v == "1",
                        "auto_accept_files_from_trusted" => {
                            cfg.auto_accept_files_from_trusted = v == "true" || v == "1"
                        }
                        "check_updates" => cfg.check_updates = v == "true" || v == "1",
                        "capture_fps" => {
                            if let Ok(f) = v.parse::<u32>() {
                                cfg.capture_fps = f.clamp(30, 240);
                            }
                        }
                        "default_bitrate_kbps" => {
                            if let Ok(b) = v.parse::<u32>() {
                                cfg.default_bitrate_kbps = b.clamp(2_000, 150_000);
                            }
                        }
                        "downloads_dir" if !v.is_empty() => cfg.downloads_dir = PathBuf::from(v),
                        _ => {}
                    }
                }
            }
        } else {
            let _ = cfg.save();
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        let content = format!(
            "# Remo Host Configuration\n\
             device_id={}\n\
             device_name={}\n\
             control_port={}\n\
             media_port={}\n\
             file_port={}\n\
             power_control_enabled={}\n\
             auto_accept_files_from_trusted={}\n\
             check_updates={}\n\
             capture_fps={}\n\
             default_bitrate_kbps={}\n\
             downloads_dir={}\n",
            self.device_id,
            self.device_name,
            self.control_port,
            self.media_port,
            self.file_port,
            self.power_control_enabled,
            self.auto_accept_files_from_trusted,
            self.check_updates,
            self.capture_fps,
            self.default_bitrate_kbps,
            self.downloads_dir.display()
        );
        std::fs::write(self.data_dir.join("host.conf"), content)
    }

    pub fn peers_path(&self) -> PathBuf {
        self.data_dir.join("peers.tsv")
    }
}
