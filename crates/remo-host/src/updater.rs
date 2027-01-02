//! Перевірка, перевірка SHA-256 і встановлення оновлень Remo Host із GitHub Releases.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/imadraude/remo/releases/latest";
const OFFICIAL_RELEASE_PATH_PREFIX: &str = "/imadraude/remo/releases/download/";
const ALLOWED_GITHUB_CDN_HOSTS: &[&str] = &[
    "objects.githubusercontent.com",
    "objects-origin.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];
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
    let core = trimmed.split('+').next()?;
    // Ignore pre-release versions for stable auto-updates.
    if core.contains('-') {
        return None;
    }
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

fn parse_https_host(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    if rest.contains('\\') || rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path_and_query = &rest[authority_end..];
    // Забороняємо userinfo (`user@host`) і нестандартні порти.
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return None;
    }
    Some((authority, path_and_query))
}

pub fn is_allowed_download_url(url: &str) -> bool {
    let Some((host, path_and_query)) = parse_https_host(url) else {
        return false;
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host == "github.com" {
        let path = path_and_query
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_query);
        let lower_path = path.to_ascii_lowercase();
        return path.starts_with(OFFICIAL_RELEASE_PATH_PREFIX)
            && !path.split('/').any(|seg| seg == "..")
            && !lower_path.contains("%2e%2e")
            && !lower_path.contains("%2f")
            && !lower_path.contains("%5c");
    }
    ALLOWED_GITHUB_CDN_HOSTS.contains(&lower_host.as_str())
}

fn resolve_redirect_url(base_url: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty()
        || loc.contains('\\')
        || loc.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    if loc
        .as_bytes()
        .get(..8)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
        || loc
            .as_bytes()
            .get(..7)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
    {
        return Some(loc.to_string());
    }
    if loc.starts_with("//") {
        return Some(format!("https:{loc}"));
    }
    if loc
        .split(['/', '?', '#'])
        .next()
        .is_some_and(|seg| seg.contains(':'))
    {
        return None;
    }
    let (host, base_path) = parse_https_host(base_url)?;
    if loc.starts_with('/') {
        return Some(format!("https://{host}{loc}"));
    }
    if loc.starts_with('?') {
        let path_only = base_path.split(['?', '#']).next().unwrap_or("");
        return Some(format!("https://{host}{path_only}{loc}"));
    }
    if loc.starts_with('#') {
        let no_frag = base_path.split('#').next().unwrap_or("");
        return Some(format!("https://{host}{no_frag}{loc}"));
    }
    let path_only = base_path.split(['?', '#']).next().unwrap_or("/");
    let dir = path_only.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    Some(format!("https://{host}{dir}/{loc}"))
}

pub fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let hex_part = digest?.trim().strip_prefix("sha256:")?;
    if hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_release_update(
    rel: &GithubRelease,
    current_version: &str,
) -> Result<Option<UpdateInfo>, String> {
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
    if asset.size > MAX_INSTALLER_BYTES {
        return Err(format!(
            "release {} asset exceeds max installer size ({} bytes)",
            rel.tag_name, asset.size
        ));
    }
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
    static PROVIDER_INIT: std::sync::Once = std::sync::Once::new();
    PROVIDER_INIT.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(format!("remo-host/{CURRENT_VERSION}"))
        .build();
    config.into()
}

fn get_with_checked_redirects(
    start_url: &str,
    total_timeout: Duration,
    api_headers: bool,
    enforce_download_allowlist: bool,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let deadline = Instant::now() + total_timeout;
    let agent = build_agent(total_timeout);
    let mut current = start_url.to_string();
    for _ in 0..=5 {
        let Some((host, _)) = parse_https_host(&current) else {
            return Err(format!("refusing non-HTTPS or malformed URL: {current}"));
        };
        if enforce_download_allowlist && !is_allowed_download_url(&current) {
            return Err(format!("refusing redirect to non-GitHub URL: {current}"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("request timed out".into());
        }
        let mut req = agent
            .get(&current)
            .config()
            .timeout_global(Some(remaining))
            .build();
        if api_headers && host.eq_ignore_ascii_case("api.github.com") {
            req = req
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
        }
        let resp = req.call().map_err(|e| format!("HTTP request failed: {e}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect response missing Location header".to_string())?;
            current = resolve_redirect_url(&current, loc)
                .ok_or_else(|| format!("malformed redirect Location: {loc}"))?;
            continue;
        }
        if status >= 400 {
            return Err(format!("HTTP error status {status}"));
        }
        return Ok(resp);
    }
    Err("too many redirects".into())
}

pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    let mut resp = get_with_checked_redirects(
        LATEST_RELEASE_URL,
        Duration::from_secs(15),
        true,
        false,
    )?;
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
    if info.size_bytes > MAX_INSTALLER_BYTES {
        return Err("installer size exceeds limit".into());
    }
    let resp = get_with_checked_redirects(
        &info.download_url,
        Duration::from_secs(180),
        false,
        true,
    )?;

    let safe_ver: String = info
        .version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    let nonce = uuid::Uuid::new_v4();
    let final_path = std::env::temp_dir().join(format!("Remo-Setup-{safe_ver}-{nonce}.exe"));
    let part_path = std::env::temp_dir().join(format!("Remo-Setup-{safe_ver}-{nonce}.exe.part"));

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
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
    if info.size_bytes > 0 && total != info.size_bytes {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!(
            "installer size mismatch: expected {}, got {total}",
            info.size_bytes
        ));
    }

    std::fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("failed to finalize installer path: {e}")
    })?;
    Ok(final_path)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn hash_reader_sha256<R: Read>(mut reader: R) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("failed to read installer for verification: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn launch_installer_silent(installer_path: &Path, expected_sha256: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // Утримуємо дескриптор із FILE_SHARE_READ (без WRITE/DELETE) і повторно перевіряємо SHA-256
        // перед запуском, щоб повністю виключити TOCTOU підміну у %TEMP%.
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        let pin_handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(installer_path)
            .map_err(|e| format!("failed to lock verified installer: {e}"))?;
        let actual_sha = hash_reader_sha256(&pin_handle)?;
        if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "installer SHA-256 changed before launch: expected {expected_sha256}, got {actual_sha}"
            ));
        }

        let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
        let verb = wide(OsStr::new("runas"));
        let file = wide(installer_path.as_os_str());
        let params = wide(OsStr::new("/S"));
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe {
            ShellExecuteExW(&mut sei).map_err(|e| format!("ShellExecuteExW failed: {e}"))?;
            // Після створення процесу Windows утримує блокування образу до завершення інсталятора.
            if !sei.hProcess.is_invalid() {
                let _ = CloseHandle(sei.hProcess);
            }
        }
        drop(pin_handle);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (installer_path, expected_sha256);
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
        assert_eq!(parse_semver("1.0.0+build-1"), Some((1, 0, 0)));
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
            "https://GitHub.COM/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe"
        ));
        assert!(is_allowed_download_url(
            "https://objects.githubusercontent.com/abc/Remo-Setup-x64.exe"
        ));
        assert!(is_allowed_download_url(
            "https://release-assets.githubusercontent.com/abc/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://raw.githubusercontent.com/evil/repo/main/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://attacker.githubusercontent.com/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/imadraude/remo/releases/download/../other/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/imadraude/remo/releases/download/%2e%2e/other/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/imadraude/remo/releases/download/v0.2.0%2fRemo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/evil/repo/releases/download/v0.2.0/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://evil.example@objects.githubusercontent.com/x.exe"
        ));
        assert!(!is_allowed_download_url(
            "http://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe"
        ));
        assert!(!is_allowed_download_url("https://evilgithub.com/x.exe"));
        assert!(!is_allowed_download_url(
            "https://example.com/Remo-Setup-x64.exe"
        ));
    }

    #[test]
    fn resolves_relative_and_scheme_relative_redirects() {
        let base = "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe";
        assert_eq!(
            resolve_redirect_url(base, "/imadraude/remo/releases/download/v0.2.1/Remo-Setup-x64.exe").as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.1/Remo-Setup-x64.exe")
        );
        assert_eq!(
            resolve_redirect_url(base, "//objects.githubusercontent.com/abc/file.exe").as_deref(),
            Some("https://objects.githubusercontent.com/abc/file.exe")
        );
        assert_eq!(
            resolve_redirect_url(base, "other.exe").as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.0/other.exe")
        );
        assert_eq!(
            resolve_redirect_url(base, "?token=abc").as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe?token=abc")
        );
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe?old=1#frag",
                "?token=new"
            )
            .as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe?token=new")
        );
        assert_eq!(
            resolve_redirect_url("https://github.com?old=1", "?token=abc").as_deref(),
            Some("https://github.com?token=abc")
        );
        assert_eq!(
            resolve_redirect_url("https://github.com/dir/?old=1", "?token=abc").as_deref(),
            Some("https://github.com/dir/?token=abc")
        );
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe?old=1#old",
                "#new"
            )
            .as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.0/Remo-Setup-x64.exe?old=1#new")
        );
        assert_eq!(
            resolve_redirect_url(base, "HTTPS://objects.githubusercontent.com/abc/file.exe")
                .as_deref(),
            Some("HTTPS://objects.githubusercontent.com/abc/file.exe")
        );
        assert_eq!(
            resolve_redirect_url(base, "HTTP://evil.example/file.exe").as_deref(),
            Some("HTTP://evil.example/file.exe")
        );
        assert!(resolve_redirect_url(base, "ftp://evil.example/file.exe").is_none());
        assert!(resolve_redirect_url(base, "javascript:alert(1)").is_none());
        assert_eq!(
            resolve_redirect_url(base, "./foo:bar").as_deref(),
            Some("https://github.com/imadraude/remo/releases/download/v0.2.0/./foo:bar")
        );
        assert!(resolve_redirect_url(base, "https://evil.example\\bad").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn launch_installer_rejects_sha_mismatch_without_executing() {
        let path = std::env::temp_dir().join(format!("remo_upd_tamper_{}.bin", std::process::id()));
        std::fs::write(&path, b"tampered bytes").unwrap();
        let err = launch_installer_silent(&path, &"0".repeat(64)).unwrap_err();
        assert!(err.contains("SHA-256 changed"), "unexpected err: {err}");
        let _ = std::fs::remove_file(&path);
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

    #[test]
    fn hoisted_agent_preserves_redirect_status_and_timeout_overrides() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            // 1: 302 redirect (must NOT be followed automatically).
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 512];
                let _ = s.read(&mut req);
                let _ = s.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
            // 2: 404 (must be returned as Ok response, not Err).
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 512];
                let _ = s.read(&mut req);
                let _ = s.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
            // 3: slow response (must hit shorter per-request timeout_global).
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 512];
                let _ = s.read(&mut req);
                std::thread::sleep(Duration::from_millis(600));
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });

        let agent = build_agent(Duration::from_secs(10));
        let url = format!("http://{addr}/test");

        let r302 = agent
            .get(&url)
            .config()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call()
            .expect("302 must be returned directly");
        assert_eq!(r302.status().as_u16(), 302);
        drop(r302);

        let r404 = agent
            .get(&url)
            .config()
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .call()
            .expect("404 must not be converted to error");
        assert_eq!(r404.status().as_u16(), 404);
        drop(r404);

        let start = Instant::now();
        let slow_res = agent
            .get(&url)
            .config()
            .timeout_global(Some(Duration::from_millis(150)))
            .build()
            .call();
        let elapsed = start.elapsed();
        assert!(slow_res.is_err(), "expected per-request timeout error");
        assert!(
            elapsed < Duration::from_millis(550),
            "per-request timeout did not override agent timeout: elapsed={elapsed:?}"
        );

        let _ = srv.join();
    }
}
