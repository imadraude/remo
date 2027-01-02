use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use remo_proto::{DEFAULT_CONTROL_PORT, DEFAULT_FILE_PORT, DEFAULT_MEDIA_PORT};
use uuid::Uuid;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    fn default_data_dir() -> PathBuf {
        #[cfg(windows)]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                return PathBuf::from(local).join("Remo").join("Remo").join("data");
            }
        }
        ProjectDirs::from("dev", "Remo", "Remo")
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".remo"))
    }

    fn default_downloads_dir(data_dir: &Path) -> PathBuf {
        directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("Remo")))
            .unwrap_or_else(|| data_dir.join("Downloads"))
    }

    #[allow(dead_code)]
    pub fn default_paths() -> (PathBuf, PathBuf) {
        let data_dir = Self::default_data_dir();
        let downloads_dir = Self::default_downloads_dir(&data_dir);
        (data_dir, downloads_dir)
    }

    pub fn load_or_create(custom_dir: Option<&Path>) -> Self {
        let data_dir = custom_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(Self::default_data_dir);
        let _ = std::fs::create_dir_all(&data_dir);

        let hostname = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Remo-PC".to_string());

        let mut cfg = Self {
            data_dir: data_dir.clone(),
            downloads_dir: PathBuf::new(),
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
        let mut had_config = false;
        let mut has_downloads_dir = false;
        if let Ok(text) = std::fs::read_to_string(&cfg_path) {
            had_config = true;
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
                        "power_control_enabled" => {
                            cfg.power_control_enabled =
                                v.eq_ignore_ascii_case("true") || v == "1"
                        }
                        "auto_accept_files_from_trusted" => {
                            cfg.auto_accept_files_from_trusted =
                                v.eq_ignore_ascii_case("true") || v == "1"
                        }
                        "check_updates" => {
                            cfg.check_updates = v.eq_ignore_ascii_case("true") || v == "1"
                        }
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
                        "downloads_dir" if !v.is_empty() => {
                            cfg.downloads_dir = PathBuf::from(v);
                            has_downloads_dir = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        // Не викликаємо SHGetKnownFolderPath (windows.storage.dll, ~9 МБ), коли шлях уже заданий у host.conf.
        if !has_downloads_dir {
            cfg.downloads_dir = Self::default_downloads_dir(&data_dir);
        }
        if !had_config {
            let _ = cfg.save();
        }
        if cfg.control_port == 0 {
            cfg.control_port = DEFAULT_CONTROL_PORT;
        }
        if cfg.media_port == 0 || cfg.media_port == cfg.control_port {
            cfg.media_port = first_free_port(DEFAULT_MEDIA_PORT, &[cfg.control_port]);
        }
        if cfg.file_port == 0
            || cfg.file_port == cfg.control_port
            || cfg.file_port == cfg.media_port
        {
            cfg.file_port =
                first_free_port(DEFAULT_FILE_PORT, &[cfg.control_port, cfg.media_port]);
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        let clean = |s: &str| s.replace(['\r', '\n'], " ");
        let downloads = self.downloads_dir.display().to_string();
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
            clean(&self.device_id),
            clean(&self.device_name),
            self.control_port,
            self.media_port,
            self.file_port,
            self.power_control_enabled,
            self.auto_accept_files_from_trusted,
            self.check_updates,
            self.capture_fps,
            self.default_bitrate_kbps,
            clean(&downloads)
        );
        let target = self.data_dir.join("host.conf");
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .data_dir
            .join(format!("host.conf.{}.{seq}.tmp", std::process::id()));
        std::fs::write(&tmp, content)?;
        std::fs::rename(&tmp, target).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    pub fn peers_path(&self) -> PathBuf {
        self.data_dir.join("peers.tsv")
    }
}

fn first_free_port(preferred: u16, used: &[u16]) -> u16 {
    if !used.contains(&preferred) {
        return preferred;
    }
    let mut cand = preferred.saturating_add(1);
    while used.contains(&cand) || cand == 0 {
        cand = cand.wrapping_add(1);
    }
    cand
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_saves_use_unique_temp_files() {
        let dir = std::env::temp_dir().join(format!("remo_cfg_save_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let base = HostConfig::load_or_create(Some(&dir));
        let mut handles = Vec::new();
        for i in 0..8u32 {
            let mut cfg = base.clone();
            cfg.capture_fps = 30 + i * 10;
            handles.push(std::thread::spawn(move || {
                for _ in 0..10 {
                    cfg.save().unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(dir.join("host.conf").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_data_dir_matches_project_dirs_and_honors_downloads_dir() {
        let proj = ProjectDirs::from("dev", "Remo", "Remo").unwrap();
        assert_eq!(HostConfig::default_data_dir(), proj.data_local_dir());

        let dir = std::env::temp_dir().join(format!("remo_cfg_dl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let custom_dl = dir.join("CustomDownloads");
        std::fs::write(
            dir.join("host.conf"),
            format!("device_id=abc\ndownloads_dir={}\n", custom_dl.display()),
        )
        .unwrap();
        let cfg = HostConfig::load_or_create(Some(&dir));
        assert_eq!(cfg.device_id, "abc");
        assert_eq!(cfg.downloads_dir, custom_dl);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
