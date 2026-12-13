//! Non-intrusive GitHub Release update checker, streaming installer downloader,
//! and SHA-256 integrity verifier using native Windows WinHTTP.

use crate::config::user_data_dir;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const GITHUB_LATEST_API_URL: &str =
    "https://api.github.com/repos/lumia1998/easy-rvc/releases/latest";
const GITHUB_REPO_WEB_BASE: &str = "https://github.com/lumia1998/easy-rvc";
const GITHUB_LATEST_WEB_URL: &str = "https://github.com/lumia1998/easy-rvc/releases/latest";
const GITHUB_RELEASES_FALLBACK: &str = "https://github.com/lumia1998/easy-rvc/releases";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseUpdate {
    pub version: String,
    pub url: String,
    pub installer_name: Option<String>,
    pub installer_url: Option<String>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateErrorStage {
    Check,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseUpdate),
    Downloading {
        version: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying {
        version: String,
    },
    ReadyToInstall {
        version: String,
        installer_path: PathBuf,
    },
    Error {
        stage: UpdateErrorStage,
        message: String,
        fallback_url: String,
    },
}

pub struct UpdateManager {
    status: Arc<Mutex<UpdateStatus>>,
}

impl UpdateManager {
    pub fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(UpdateStatus::Idle)),
        }
    }

    pub fn snapshot(&self) -> UpdateStatus {
        self.status
            .lock()
            .map(|g| g.clone())
            .unwrap_or(UpdateStatus::Idle)
    }

    fn set_status(slot: &Arc<Mutex<UpdateStatus>>, next: UpdateStatus) {
        if let Ok(mut guard) = slot.lock() {
            *guard = next;
        }
    }

    /// Quiet startup check after a 3-second delay. Never surfaces offline/network errors.
    pub fn start_background_check(&self, current_version: &'static str) {
        let slot = Arc::clone(&self.status);
        std::thread::Builder::new()
            .name("easy-rvc-update-check".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                if let Ok(Some(update)) = fetch_latest_release(current_version) {
                    if let Ok(mut guard) = slot.lock() {
                        if matches!(*guard, UpdateStatus::Idle | UpdateStatus::UpToDate) {
                            *guard = UpdateStatus::Available(update);
                        }
                    }
                }
            })
            .ok();
    }

    /// Explicit user-triggered update check from Settings. Reports UpToDate or Error clearly.
    pub fn check_now(&self, current_version: &'static str) {
        {
            let Ok(mut guard) = self.status.lock() else {
                return;
            };
            if matches!(
                *guard,
                UpdateStatus::Checking
                    | UpdateStatus::Downloading { .. }
                    | UpdateStatus::Verifying { .. }
            ) {
                return;
            }
            *guard = UpdateStatus::Checking;
        }
        let slot = Arc::clone(&self.status);
        std::thread::Builder::new()
            .name("easy-rvc-update-manual".into())
            .spawn(move || match fetch_latest_release(current_version) {
                Ok(Some(update)) => Self::set_status(&slot, UpdateStatus::Available(update)),
                Ok(None) => Self::set_status(&slot, UpdateStatus::UpToDate),
                Err(err) => Self::set_status(
                    &slot,
                    UpdateStatus::Error {
                        stage: UpdateErrorStage::Check,
                        message: err,
                        fallback_url: GITHUB_RELEASES_FALLBACK.to_string(),
                    },
                ),
            })
            .ok();
    }

    /// Streams the installer `.exe`, verifies against `SHA256SUMS.txt` when present,
    /// and transitions to `ReadyToInstall` on success.
    pub fn start_download(&self, update: ReleaseUpdate, current_version: &'static str) {
        let Some(installer_url) = update.installer_url.clone() else {
            Self::set_status(
                &self.status,
                UpdateStatus::Error {
                    stage: UpdateErrorStage::Update,
                    message: "Release has no Windows installer asset.".into(),
                    fallback_url: update.url,
                },
            );
            return;
        };
        let file_name = update
            .installer_name
            .clone()
            .unwrap_or_else(|| format!("Easy-RVC-Setup-{}.exe", update.version));
        {
            let Ok(mut guard) = self.status.lock() else {
                return;
            };
            if matches!(
                *guard,
                UpdateStatus::Downloading { .. } | UpdateStatus::Verifying { .. }
            ) {
                return;
            }
            *guard = UpdateStatus::Downloading {
                version: update.version.clone(),
                downloaded_bytes: 0,
                total_bytes: None,
            };
        }

        let slot = Arc::clone(&self.status);
        std::thread::Builder::new()
            .name("easy-rvc-update-download".into())
            .spawn(move || {
                let result = download_and_verify_installer(
                    &update,
                    &installer_url,
                    &file_name,
                    current_version,
                    &slot,
                );
                match result {
                    Ok(installer_path) => Self::set_status(
                        &slot,
                        UpdateStatus::ReadyToInstall {
                            version: update.version,
                            installer_path,
                        },
                    ),
                    Err(err) => Self::set_status(
                        &slot,
                        UpdateStatus::Error {
                            stage: UpdateErrorStage::Update,
                            message: err,
                            fallback_url: update.url,
                        },
                    ),
                }
            })
            .ok();
    }

    pub fn clear_ready(&self) {
        if let Ok(mut guard) = self.status.lock() {
            if matches!(*guard, UpdateStatus::ReadyToInstall { .. }) {
                *guard = UpdateStatus::Idle;
            }
        }
    }

    pub fn dismiss_notice(&self) {
        if let Ok(mut guard) = self.status.lock() {
            if matches!(*guard, UpdateStatus::Error { .. } | UpdateStatus::UpToDate) {
                *guard = UpdateStatus::Idle;
            }
        }
    }
}

/// Converts raw WinHTTP / HTTP failure strings into clear, localized user-facing messages.
pub fn localize_update_error(raw: &str, s: crate::i18n::Strings) -> String {
    let upper = raw.to_ascii_uppercase();
    if upper.contains("0X80072EFD") || upper.contains("12029") {
        return s
            .t(
                "无法连接到 GitHub 服务器，请检查网络或代理设置后重试。",
                "Could not connect to GitHub. Check your network or proxy settings and try again.",
            )
            .to_string();
    }
    if upper.contains("0X80072EE7") || upper.contains("12007") {
        return s
            .t(
                "无法解析 GitHub 域名，请检查网络连接或 DNS 设置。",
                "Could not resolve GitHub host name. Check your network or DNS settings.",
            )
            .to_string();
    }
    if upper.contains("0X80072EE2") || upper.contains("12002") {
        return s
            .t(
                "连接 GitHub 超时，请稍后重试或检查代理设置。",
                "Connection to GitHub timed out. Try again later or check your proxy settings.",
            )
            .to_string();
    }
    if upper.contains("0X80072EFE") || upper.contains("12030") {
        return s
            .t(
                "与 GitHub 的网络连接被中断，请稍后重试。",
                "Network connection to GitHub was interrupted. Please try again.",
            )
            .to_string();
    }
    if upper.contains("0X80072F8F")
        || upper.contains("0X80072F06")
        || upper.contains("0X80072F0D")
        || upper.contains("12175")
    {
        return s
            .t(
                "与 GitHub 的安全连接（TLS）失败，请检查代理或系统时间后重试。",
                "Secure TLS connection to GitHub failed. Check your proxy or system clock and try again.",
            )
            .to_string();
    }
    if upper.contains("HTTP 403") || upper.contains("HTTP 429") {
        return s
            .t(
                "GitHub 访问频率受限，请稍后重试或前往发布页查看。",
                "GitHub rate limit reached. Try again later or open the Releases page.",
            )
            .to_string();
    }
    raw.to_string()
}

pub fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn parse_expected_sha256(sums_text: &str, target_filename: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let base = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && base.eq_ignore_ascii_case(target_filename)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_allowed_github_url(url: &str) -> bool {
    url.starts_with("https://github.com/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

fn download_and_verify_installer(
    update: &ReleaseUpdate,
    installer_url: &str,
    file_name: &str,
    current_version: &str,
    slot: &Arc<Mutex<UpdateStatus>>,
) -> Result<PathBuf, String> {
    if !is_allowed_github_url(installer_url) {
        return Err("Untrusted download URL.".into());
    }
    let safe_name: String = file_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if safe_name.is_empty() || !safe_name.to_ascii_lowercase().ends_with(".exe") {
        return Err("Invalid installer filename.".into());
    }
    let updates_dir = user_data_dir().join("updates");
    fs::create_dir_all(&updates_dir).map_err(|e| format!("Failed to create updates dir: {e}"))?;
    let final_path = updates_dir.join(&safe_name);
    let tmp_path = updates_dir.join(format!("{safe_name}.downloading"));

    let ver = update.version.clone();
    let dl_res = http_download_file(installer_url, current_version, &tmp_path, u64::MAX, |got, total| {
        UpdateManager::set_status(
            slot,
            UpdateStatus::Downloading {
                version: ver.clone(),
                downloaded_bytes: got,
                total_bytes: total,
            },
        );
    });
    if let Err(err) = dl_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    UpdateManager::set_status(
        slot,
        UpdateStatus::Verifying {
            version: update.version.clone(),
        },
    );

    if let Some(sums_url) = update.checksums_url.as_deref() {
        if is_allowed_github_url(sums_url) {
            let sums_text = http_get_text(sums_url, current_version, 64 * 1024)?;
            let expected = parse_expected_sha256(&sums_text, &safe_name)
                .ok_or_else(|| format!("Checksum entry for {safe_name} not found in SHA256SUMS.txt"))?;
            let actual = sha256_file(&tmp_path)
                .map_err(|e| format!("Failed to compute SHA-256: {e}"))?;
            if actual != expected {
                let _ = fs::remove_file(&tmp_path);
                return Err("SHA-256 verification failed. The downloaded installer may be corrupted.".into());
            }
        }
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to finalize installer file: {e}")
    })?;
    Ok(final_path)
}

/// Launches the downloaded Inno Setup installer cleanly with Windows UAC elevation if needed.
#[cfg(windows)]
pub fn launch_installer(installer_path: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }
    let verb = wide(OsStr::new("open"));
    let file = wide(installer_path.as_os_str());
    let params = wide(OsStr::new("/CLOSEAPPLICATIONS"));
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
        return Err(format!(
            "Failed to launch installer (code {})",
            res.0 as isize
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn launch_installer(_installer_path: &Path) -> Result<(), String> {
    Err("Installer launch is only supported on Windows.".into())
}

pub fn parse_installer_name_from_sums(sums_text: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let base = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        let lower = base.to_ascii_lowercase();
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && lower.starts_with("easy-rvc-setup-")
            && lower.ends_with(".exe")
        {
            return Some(base.to_string());
        }
    }
    None
}

pub fn parse_release_tag_from_location(location: &str) -> Option<String> {
    let trimmed = location.trim();
    let marker = "/releases/tag/";
    let idx = trimmed.find(marker)?;
    let rest = &trimmed[idx + marker.len()..];
    let tag = rest.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() || parse_semver(tag).is_none() {
        return None;
    }
    Some(tag.to_string())
}

fn fetch_latest_release(current_version: &str) -> Result<Option<ReleaseUpdate>, String> {
    // Primary path: follow GitHub's web /releases/latest 302 redirect.
    // Unlike api.github.com (60 req/hr per IP, frequently HTTP 403 behind shared proxies/NAT),
    // the web redirect has no REST API rate limit and transfers only response headers.
    match fetch_latest_release_via_redirect(current_version) {
        Ok(res) => Ok(res),
        Err(redirect_err) => fetch_latest_release_via_api(current_version).map_err(|api_err| {
            if api_err.contains("HTTP 403") {
                redirect_err
            } else {
                api_err
            }
        }),
    }
}

fn is_fast_retryable_winhttp_error(err: &str) -> bool {
    let upper = err.to_ascii_uppercase();
    upper.contains("0X80072EFD")
        || upper.contains("0X80072EFE")
        || upper.contains("0X80072F8F")
        || upper.contains("0X80072F78")
}

fn retry_once_on_fast_reset<T>(mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let started = std::time::Instant::now();
    match f() {
        Ok(val) => Ok(val),
        Err(err) if started.elapsed() < Duration::from_secs(4) && is_fast_retryable_winhttp_error(&err) => {
            std::thread::sleep(Duration::from_millis(350));
            f()
        }
        Err(err) => Err(err),
    }
}

fn fetch_latest_release_via_redirect(current_version: &str) -> Result<Option<ReleaseUpdate>, String> {
    let location = retry_once_on_fast_reset(|| {
        http_head_redirect_location(GITHUB_LATEST_WEB_URL, current_version)
    })?;
    let tag = parse_release_tag_from_location(&location)
        .ok_or_else(|| "No published release found.".to_string())?;
    if !is_newer_version(&tag, current_version) {
        return Ok(None);
    }

    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let url = format!("{GITHUB_REPO_WEB_BASE}/releases/tag/{tag}");
    let sums_url = format!("{GITHUB_REPO_WEB_BASE}/releases/download/{tag}/SHA256SUMS.txt");

    let (installer_name, checksums_url) = match http_get_text(&sums_url, current_version, 64 * 1024)
    {
        Ok(sums_text) => {
            let name = parse_installer_name_from_sums(&sums_text)
                .unwrap_or_else(|| format!("Easy-RVC-Setup-{version}.exe"));
            (name, Some(sums_url))
        }
        Err(_) => (format!("Easy-RVC-Setup-{version}.exe"), None),
    };
    let installer_url =
        format!("{GITHUB_REPO_WEB_BASE}/releases/download/{tag}/{installer_name}");

    Ok(Some(ReleaseUpdate {
        version,
        url,
        installer_name: Some(installer_name),
        installer_url: Some(installer_url),
        checksums_url,
    }))
}

fn fetch_latest_release_via_api(current_version: &str) -> Result<Option<ReleaseUpdate>, String> {
    let body = retry_once_on_fast_reset(|| {
        http_get_text(GITHUB_LATEST_API_URL, current_version, 256 * 1024)
    })?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub response: {e}"))?;
    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No published release found.".to_string())?;
    if !is_newer_version(tag, current_version) {
        return Ok(None);
    }
    let url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .filter(|u| u.starts_with("https://github.com/"))
        .unwrap_or(GITHUB_RELEASES_FALLBACK)
        .to_string();

    let mut installer_name = None;
    let mut installer_url = None;
    let mut checksums_url = None;
    if let Some(assets) = json.get("assets").and_then(|a| a.as_array()) {
        for asset in assets {
            let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let dl = asset
                .get("browser_download_url")
                .and_then(|u| u.as_str())
                .unwrap_or("");
            if !is_allowed_github_url(dl) {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("easy-rvc-setup-") && lower.ends_with(".exe") {
                installer_name = Some(name.to_string());
                installer_url = Some(dl.to_string());
            } else if lower == "sha256sums.txt" {
                checksums_url = Some(dl.to_string());
            }
        }
    }

    Ok(Some(ReleaseUpdate {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        url,
        installer_name,
        installer_url,
        checksums_url,
    }))
}

#[cfg(windows)]
fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Only HTTPS URLs are supported.".to_string())?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| "Invalid port".to_string())?,
        ),
        None => (host_port.to_string(), 443u16),
    };
    if host.is_empty() {
        return Err("Empty host.".into());
    }
    Ok((host, port, path.to_string()))
}

#[cfg(any(windows, test))]
fn parse_env_http_proxy(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("socks") {
        return None;
    }
    let stripped = if let Some(rest) = lower.strip_prefix("https://") {
        &trimmed[trimmed.len() - rest.len()..]
    } else if let Some(rest) = lower.strip_prefix("http://") {
        &trimmed[trimmed.len() - rest.len()..]
    } else {
        trimmed
    };
    let host_port = stripped.trim_end_matches('/');
    if host_port.is_empty() || host_port.contains('@') {
        return None;
    }
    Some(host_port.to_string())
}

#[cfg(windows)]
fn resolve_env_https_proxy() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(val) = std::env::var(key) {
            if let Some(proxy) = parse_env_http_proxy(&val) {
                return Some(proxy);
            }
        }
    }
    None
}

#[cfg(windows)]
unsafe fn open_winhttp_session(current_version: &str, receive_timeout_ms: i32) -> Result<*mut core::ffi::c_void, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY, WinHttpOpen,
        WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    let ua = wide(&format!("Easy-RVC/{current_version}"));
    let session = if let Some(proxy) = resolve_env_https_proxy() {
        let proxy_w = wide(&proxy);
        let bypass_w = wide("<local>");
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_NAMED_PROXY,
            PCWSTR(proxy_w.as_ptr()),
            PCWSTR(bypass_w.as_ptr()),
            0,
        )
    } else {
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHTTP initialization failed.".into());
    }
    // Allow sufficient headroom for international TCP/TLS handshakes (8–10s is common on high-jitter links).
    let _ = WinHttpSetTimeouts(session, 8000, 12000, 10000, receive_timeout_ms);
    Ok(session)
}

#[cfg(windows)]
fn winhttp_stream<F>(
    url: &str,
    current_version: &str,
    extra_headers: &str,
    timeout_ms: i32,
    mut on_chunk: F,
) -> Result<Option<u64>, String>
where
    F: FnMut(&[u8], Option<u64>) -> Result<(), String>,
{
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    struct HandleGuard(*mut core::ffi::c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let (host, port, path) = parse_https_url(url)?;
    unsafe {
        let session = open_winhttp_session(current_version, timeout_ms)?;
        let _session_guard = HandleGuard(session);
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(session),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_ne_bytes()),
        );

        let host_w = wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            return Err(format!("Could not connect to {host}."));
        }
        let _connect_guard = HandleGuard(connect);

        let verb_w = wide("GET");
        let path_w = wide(&path);
        let request = WinHttpOpenRequest(
            connect,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            return Err("Could not open HTTP request.".into());
        }
        let _req_guard = HandleGuard(request);

        let headers_w = wide(extra_headers);
        let headers_slice = if extra_headers.is_empty() {
            None
        } else {
            Some(&headers_w[..headers_w.len() - 1])
        };
        WinHttpSendRequest(request, headers_slice, None, 0, 0, 0)
            .map_err(|e| format!("Network request failed: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("No response from server: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_ok()
            && !(200..300).contains(&status_code)
        {
            return Err(format!("{host} returned HTTP {status_code}"));
        }

        let mut content_len: u32 = 0;
        let mut cl_size: u32 = std::mem::size_of::<u32>() as u32;
        let total_bytes = if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut core::ffi::c_void),
            &mut cl_size,
            std::ptr::null_mut(),
        )
        .is_ok()
            && content_len > 0
        {
            Some(content_len as u64)
        } else {
            None
        };

        let mut chunk_buf = vec![0u8; 65536];
        loop {
            let mut avail: u32 = 0;
            WinHttpQueryDataAvailable(request, &mut avail)
                .map_err(|e| format!("Download interrupted: {e}"))?;
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(chunk_buf.len()) as u32;
            let mut read: u32 = 0;
            WinHttpReadData(
                request,
                chunk_buf.as_mut_ptr() as *mut core::ffi::c_void,
                to_read,
                &mut read,
            )
            .map_err(|e| format!("Read failed: {e}"))?;
            if read == 0 {
                break;
            }
            on_chunk(&chunk_buf[..read as usize], total_bytes)?;
        }
        Ok(total_bytes)
    }
}

#[cfg(windows)]
fn http_head_redirect_location(url: &str, current_version: &str) -> Result<String, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpenRequest,
        WinHttpQueryHeaders, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    struct HandleGuard(*mut core::ffi::c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let (host, port, path) = parse_https_url(url)?;
    unsafe {
        let session = open_winhttp_session(current_version, 15000)?;
        let _session_guard = HandleGuard(session);
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        let _ = WinHttpSetOption(
            Some(session),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_ne_bytes()),
        );

        let host_w = wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            return Err("Could not connect to GitHub.".into());
        }
        let _connect_guard = HandleGuard(connect);

        let verb_w = wide("HEAD");
        let path_w = wide(&path);
        let request = WinHttpOpenRequest(
            connect,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            return Err("Could not open HTTP request.".into());
        }
        let _req_guard = HandleGuard(request);

        WinHttpSendRequest(request, None, None, 0, 0, 0)
            .map_err(|e| format!("Network request failed: {e}"))?;
        WinHttpReceiveResponse(request, std::ptr::null_mut())
            .map_err(|e| format!("No response from server: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut core::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_ok()
            && !(300..400).contains(&status_code)
        {
            return Err(format!("GitHub returned HTTP {status_code}"));
        }

        let mut loc_buf = vec![0u16; 1024];
        let mut loc_bytes = (loc_buf.len() * std::mem::size_of::<u16>()) as u32;
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(loc_buf.as_mut_ptr() as *mut core::ffi::c_void),
            &mut loc_bytes,
            std::ptr::null_mut(),
        )
        .map_err(|_| "GitHub redirect did not include a Location header.".to_string())?;
        let char_len = (loc_bytes as usize) / std::mem::size_of::<u16>();
        let location = String::from_utf16_lossy(&loc_buf[..char_len.min(loc_buf.len())])
            .trim_end_matches('\0')
            .to_string();
        if location.is_empty() {
            return Err("Empty redirect Location from GitHub.".into());
        }
        Ok(location)
    }
}

#[cfg(windows)]
pub(crate) fn http_get_text(url: &str, current_version: &str, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::with_capacity(4096);
    let accept = if url.starts_with("https://api.github.com/") {
        "Accept: application/vnd.github+json\r\n"
    } else {
        "Accept: */*\r\n"
    };
    winhttp_stream(
        url,
        current_version,
        accept,
        15000,
        |chunk, _| {
            if buf.len() + chunk.len() > max_bytes {
                return Err("Response exceeded maximum allowed size.".into());
            }
            buf.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    String::from_utf8(buf).map_err(|_| "Invalid UTF-8 response.".to_string())
}

#[cfg(any(windows, test))]
fn next_download_size(
    downloaded: u64, chunk_len: usize, total: Option<u64>, max_bytes: u64,
) -> Result<u64, String> {
    let next = downloaded.checked_add(chunk_len as u64)
        .ok_or("Response size overflow.")?;
    if total.is_some_and(|size| size > max_bytes || next > size) || next > max_bytes {
        return Err("Response exceeded maximum allowed size.".into());
    }
    Ok(next)
}

#[cfg(any(windows, test))]
fn finish_download(
    downloaded: u64,
    total: Option<u64>,
    last_report: u64,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    if downloaded == 0 || total.is_some_and(|len| len != downloaded) {
        return Err(format!("Incomplete download ({downloaded} bytes)."));
    }
    if last_report != downloaded {
        on_progress(downloaded, total);
    }
    Ok(downloaded)
}

#[cfg(windows)]
pub(crate) fn http_download_file<F>(
    url: &str,
    current_version: &str,
    dst: &Path,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<u64, String>
where
    F: FnMut(u64, Option<u64>),
{
    let mut file = File::create(dst).map_err(|e| format!("Failed to create file: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut last_report: u64 = 0;
    let total = winhttp_stream(
        url,
        current_version,
        "Accept: application/octet-stream\r\n",
        30000,
        |chunk, total| {
            // Enforce the clip limit before writing, even without Content-Length.
            let next = next_download_size(downloaded, chunk.len(), total, max_bytes)?;
            file.write_all(chunk)
                .map_err(|e| format!("Failed to write file: {e}"))?;
            downloaded = next;
            if downloaded - last_report >= 65536 || total.is_some_and(|t| downloaded >= t) {
                last_report = downloaded;
                on_progress(downloaded, total);
            }
            Ok(())
        },
    )?;
    file.sync_all()
        .map_err(|e| format!("Failed to flush file: {e}"))?;
    finish_download(downloaded, total, last_report, on_progress)
}

#[cfg(not(windows))]
fn http_head_redirect_location(_url: &str, _current_version: &str) -> Result<String, String> {
    Err("Update check is only supported on Windows.".into())
}

#[cfg(not(windows))]
pub(crate) fn http_get_text(_url: &str, _current_version: &str, _max_bytes: usize) -> Result<String, String> {
    Err("Update check is only supported on Windows.".into())
}

#[cfg(not(windows))]
pub(crate) fn http_download_file<F>(
    _url: &str,
    _current_version: &str,
    _dst: &Path,
    _max_bytes: u64,
    _on_progress: F,
) -> Result<u64, String>
where
    F: FnMut(u64, Option<u64>),
{
    Err("Update download is only supported on Windows.".into())
}

// --- Pure-Rust FIPS 180-4 SHA-256 (zero external crypto crates) ---

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_length_clip_is_bounded_before_write() {
        assert_eq!(next_download_size(0, 480, None, 512), Ok(480));
        assert_eq!(next_download_size(480, 32, None, 512), Ok(512));
        assert!(next_download_size(480, 33, None, 512).is_err());
        assert!(next_download_size(0, 1, Some(513), 512).is_err());
        assert!(next_download_size(0, 4, Some(3), 512).is_err());
        assert!(next_download_size(u64::MAX, 1, None, u64::MAX).is_err());
    }

    #[test]
    fn download_counts_small_chunked_files_and_rejects_incomplete_bodies() {
        let mut progress = Vec::new();
        let mut record = |n, total| progress.push((n, total));
        assert_eq!(finish_download(12000, None, 0, &mut record), Ok(12000));
        assert_eq!(finish_download(80000, None, 65536, &mut record), Ok(80000));
        assert_eq!(finish_download(12000, Some(12000), 12000, &mut record), Ok(12000));
        assert!(finish_download(0, None, 0, &mut record).is_err());
        assert!(finish_download(70000, Some(96000), 65536, &mut record).is_err());
        assert_eq!(progress, vec![(12000, None), (80000, None)]);
    }

    #[test]
    fn localizes_common_winhttp_errors_and_parses_env_proxy() {
        use crate::i18n::{ActiveLang, Strings};

        let zh = Strings::new(ActiveLang::ZhCn);
        let en = Strings::new(ActiveLang::EnUs);
        let ja = Strings::new(ActiveLang::JaJp);
        assert!(localize_update_error("Network request failed: 0x80072EFD", zh).contains("无法连接"));
        assert!(localize_update_error("Network request failed: 0x80072EE2", en).contains("timed out"));
        assert!(localize_update_error("Network request failed: 0x80072F8F", ja).contains("TLS"));
        assert_eq!(localize_update_error("Custom detail", en), "Custom detail");

        assert_eq!(parse_env_http_proxy("http://127.0.0.1:7890/").as_deref(), Some("127.0.0.1:7890"));
        assert_eq!(parse_env_http_proxy("https://proxy.local:8080").as_deref(), Some("proxy.local:8080"));
        assert_eq!(parse_env_http_proxy("socks5://127.0.0.1:1080"), None);
        assert_eq!(parse_env_http_proxy("http://user:pass@127.0.0.1:7890"), None);
    }

    #[test]
    fn semver_comparison_handles_tags_and_prereleases() {
        assert_eq!(parse_semver("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("0.2.0-beta.1"), Some((0, 2, 0)));
        assert!(is_newer_version("v0.2.1", "0.2.0"));
        assert!(is_newer_version("0.3.0", "0.2.9"));
        assert!(!is_newer_version("v0.2.0", "0.2.0"));
        assert!(!is_newer_version("v0.1.9", "0.2.0"));
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        let mut h_empty = Sha256::new();
        h_empty.update(b"");
        assert_eq!(
            h_empty.finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_sha256sums_line_for_installer() {
        let text = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Easy-RVC-Setup-0.2.1.exe\n";
        assert_eq!(
            parse_expected_sha256(text, "Easy-RVC-Setup-0.2.1.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(parse_expected_sha256(text, "other.exe"), None);
        assert_eq!(
            parse_installer_name_from_sums(text).as_deref(),
            Some("Easy-RVC-Setup-0.2.1.exe")
        );
    }

    #[test]
    fn parses_release_tag_from_github_redirect_location() {
        assert_eq!(
            parse_release_tag_from_location(
                "https://github.com/lumia1998/easy-rvc/releases/tag/v0.2.1"
            )
            .as_deref(),
            Some("v0.2.1")
        );
        assert_eq!(
            parse_release_tag_from_location(
                "https://github.com/lumia1998/easy-rvc/releases/tag/v0.2.2?foo=1"
            )
            .as_deref(),
            Some("v0.2.2")
        );
        assert_eq!(
            parse_release_tag_from_location("https://github.com/lumia1998/easy-rvc/releases"),
            None
        );
    }

    #[test]
    #[ignore = "hits live GitHub releases/latest redirect over the network"]
    fn live_github_redirect_check_bypasses_api_rate_limit() {
        let update = fetch_latest_release("0.2.0")
            .expect("redirect check should succeed even if api.github.com returns 403")
            .expect("should detect v0.2.1 as newer than 0.2.0");
        assert!(is_newer_version(&update.version, "0.2.0"));
        assert!(update.installer_url.as_deref().is_some_and(|u| u.ends_with(".exe")));
        assert!(update.checksums_url.as_deref().is_some_and(|u| u.ends_with("SHA256SUMS.txt")));
    }
}
