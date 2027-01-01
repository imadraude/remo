//! Перевірка, перевірка SHA-256 і встановлення оновлень Remo Host із GitHub Releases.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/imadraude/remo/releases/latest";
const WINDOWS_ASSET_NAME: &str = "Remo-Setup-x64.exe";
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub download_url: String,
    pub expected_sha256: String,
    pub size_bytes: u64,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    // Ignore pre-release versions for stable auto-updates.
    if trimmed.contains('-') {
        return None;
    }
    let core = trimmed.split('+').next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

pub fn is_allowed_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

pub fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let hex_part = digest?.trim().strip_prefix("sha256:")?;
    if hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_release_update(rel: &GithubRelease, current_version: &str) -> Result<Option<UpdateInfo>, String> {
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    if !is_newer(&rel.tag_name, current_version) {
        return Ok(None);
    }
    let Some(asset) = rel.assets.iter().find(|a| a.name == WINDOWS_ASSET_NAME) else {
        return Err(format!(
            "release {} does not contain {WINDOWS_ASSET_NAME}",
            rel.tag_name
        ));
    };
    if !is_allowed_download_url(&asset.browser_download_url) {
        return Err(format!(
            "refusing unexpected download URL: {}",
            asset.browser_download_url
        ));
    }
    let expected_sha256 = parse_sha256_digest(asset.digest.as_deref())
        .ok_or_else(|| format!("release {} asset lacks a valid sha256 digest", rel.tag_name))?;
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    Ok(Some(UpdateInfo {
        version,
        tag_name: rel.tag_name.clone(),
        html_url: rel.html_url.clone(),
        download_url: asset.browser_download_url.clone(),
        expected_sha256,
        size_bytes: asset.size,
    }))
}

fn build_agent(timeout: Duration) -> ureq::Agent {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .user_agent(format!("remo-host/{CURRENT_VERSION}"))
        .build();
    config.into()
}

pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    let agent = build_agent(Duration::from_secs(15));
    let mut resp = agent
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| format!("GitHub API request failed: {e}"))?;
    let rel: GithubRelease = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("failed to parse release JSON: {e}"))?;
    parse_release_update(&rel, CURRENT_VERSION)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn download_and_verify(info: &UpdateInfo) -> Result<PathBuf, String> {
    if !is_allowed_download_url(&info.download_url) {
        return Err("refusing non-GitHub HTTPS download URL".into());
    }
    let agent = build_agent(Duration::from_secs(180));
    let resp = agent
        .get(&info.download_url)
        .call()
        .map_err(|e| format!("installer download failed: {e}"))?;

    let safe_ver: String = info
        .version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let final_path = std::env::temp_dir().join(format!("Remo-Setup-{safe_ver}.exe"));
    let part_path = std::env::temp_dir().join(format!("Remo-Setup-{safe_ver}.exe.part"));

    let mut file =
        std::fs::File::create(&part_path).map_err(|e| format!("cannot create temp file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut reader = resp.into_body().into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;

    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            let _ = std::fs::remove_file(&part_path);
            format!("download stream error: {e}")
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_INSTALLER_BYTES {
            let _ = std::fs::remove_file(&part_path);
            return Err("downloaded installer exceeds size limit".into());
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("temp file write failed: {e}"));
        }
        hasher.update(&buf[..n]);
    }
    file.flush().map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("temp file flush failed: {e}")
    })?;
    drop(file);

    let actual_sha = hex::encode(hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(&info.expected_sha256) {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 mismatch: expected {}, got {actual_sha}",
            info.expected_sha256
        ));
    }

    std::fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("failed to finalize installer path: {e}")
    })?;
    Ok(final_path)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn launch_installer_silent(installer_path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
        let verb = wide(OsStr::new("runas"));
        let file = wide(installer_path.as_os_str());
        let params = wide(OsStr::new("/S"));
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(params.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(format!("ShellExecuteW failed with code {}", res.0 as isize));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = installer_path;
        Err("installer execution is only supported on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering() {
        assert_eq!(parse_semver("v0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver("1.12.3"), Some((1, 12, 3)));
        assert_eq!(parse_semver("v0.2.0-rc1"), None);
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("v0.1.10", "0.1.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
    }

    #[test]
    fn download_url_allowlist() {
        assert!(is_allowed_download_url(
            "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe"
        ));
        assert!(is_allowed_download_url(
            "https://objects.githubusercontent.com/abc/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "http://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url("https://evilgithub.com/x.exe"));
        assert!(!is_allowed_download_url("https://example.com/Remo-Setup-x64.exe"));
    }

    #[test]
    fn parses_release_json_and_digest() {
        let raw = r#"{
            "tag_name": "v0.2.0",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/imadraude/remo/releases/tag/v0.2.0",
            "assets": [{
                "name": "Remo-Setup-x64.exe",
                "browser_download_url": "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe",
                "size": 1805762,
                "digest": "sha256:f0c90f6f4f1f8ce8f4fb139be7e8120217653d9675c5af0944ad8fa2cf2f7159"
            }]
        }"#;
        let rel: GithubRelease = serde_json::from_str(raw).unwrap();
        let info = parse_release_update(&rel, "0.1.0").unwrap().unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(
            info.expected_sha256,
            "f0c90f6f4f1f8ce8f4fb139be7e8120217653d9675c5af0944ad8fa2cf2f7159"
        );
        assert!(parse_release_update(&rel, "0.2.0").unwrap().is_none());
    }

    #[test]
    fn rejects_missing_digest() {
        let rel = GithubRelease {
            tag_name: "v0.2.0".into(),
            draft: false,
            prerelease: false,
            html_url: String::new(),
            assets: vec![GithubAsset {
                name: WINDOWS_ASSET_NAME.into(),
                browser_download_url:
                    "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe"
                        .into(),
                size: 100,
                digest: None,
            }],
        };
        assert!(parse_release_update(&rel, "0.1.0").is_err());
    }
}
