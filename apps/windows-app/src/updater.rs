//! Native Win32 WinHTTP software updater with constant-time SHA-256 verification.
//!
//! Uses Windows built-in `winhttp.dll` (native SChannel TLS 1.2/1.3 and system proxy support)
//! with zero OpenSSL/curl bloat, supports both HTTPS GitHub Releases and local HTTP test
//! servers (`http://127.0.0.1:<port>`), follows HTTP 301/302/303/307/308 redirects safely,
//! streams downloads to `.part` files with on-the-fly SHA-256 hashing, deletes `.part` on any
//! integrity failure, and hands off verified installers with `--update --dir <dir> [--silent]`.

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const MAX_REDIRECTS: usize = 10;
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const USER_AGENT: &str = concat!("TactInput-Updater/", env!("CARGO_PKG_VERSION"));

/// Errors produced during update checking, downloading, verification, or installer launch.
#[derive(Debug, Error)]
pub enum UpdaterError {
    #[error("invalid URL '{0}': {1}")]
    InvalidUrl(String, String),
    #[error("refused insecure HTTPS-to-HTTP redirect from '{from}' to '{to}'")]
    InsecureRedirect { from: String, to: String },
    #[error("too many HTTP redirects (exceeded {MAX_REDIRECTS}) while fetching '{0}'")]
    TooManyRedirects(String),
    #[error("HTTP {status} while fetching '{url}'")]
    HttpStatus { status: u32, url: String },
    #[error("WinHTTP error during {op}: {source}")]
    WinHttp {
        op: &'static str,
        #[source]
        source: windows::core::Error,
    },
    #[error("metadata payload exceeded maximum allowed size ({MAX_METADATA_BYTES} bytes)")]
    MetadataTooLarge,
    #[error("invalid semantic version '{0}': {1}")]
    InvalidVersion(String, String),
    #[error("failed to parse update manifest or GitHub release JSON: {0}")]
    InvalidManifest(String),
    #[error("missing verified SHA-256 checksum for installer '{0}'")]
    MissingChecksum(String),
    #[error("invalid SHA-256 hex digest in manifest: '{0}'")]
    InvalidSha256(String),
    #[error("unsafe installer filename in manifest: '{0}'")]
    UnsafeFilename(String),
    #[error("downloaded size mismatch: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("SHA-256 verification FAILED: expected {expected}, actual {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to launch verified installer '{path}': {source}")]
    LaunchFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Shared update manifest JSON schema (`manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes: String,
    pub installer_name: String,
    pub installer_url: String,
    pub installer_sha256: String,
    #[serde(default)]
    pub installer_size: u64,
}

/// Source used to discover TactInput updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateSource {
    /// Direct URL to a `manifest.json` (also supports GitHub Releases API JSON payloads).
    ManifestUrl(String),
    /// GitHub repository `"owner/repo"` queried via `https://api.github.com/repos/<owner>/<repo>/releases/latest`.
    GitHubRepo(String),
    /// Explicit GitHub Releases API endpoint URL (useful for local HTTP tests).
    GitHubReleaseApiUrl(String),
}

impl UpdateSource {
    /// Resolve the preferred source from optional URL override and GitHub repo setting.
    pub fn from_settings(manifest_url: Option<&str>, github_repo: &str) -> Self {
        if let Some(url) = manifest_url.map(str::trim).filter(|u| !u.is_empty()) {
            Self::ManifestUrl(url.to_string())
        } else {
            let repo = github_repo.trim();
            Self::GitHubRepo(if repo.is_empty() {
                crate::config::DEFAULT_GITHUB_REPO.to_string()
            } else {
                repo.to_string()
            })
        }
    }
}

/// Result of comparing the current version against the remote release manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { current: String, latest: String },
    UpdateAvailable(ReleaseManifest),
}

/// Streaming download progress reported to UI or CLI callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

impl DownloadProgress {
    /// Percentage completion in `0..=100` when total size is known.
    pub fn percent(&self) -> Option<u32> {
        let total = self.total_bytes.filter(|&t| t > 0)?;
        let pct = self
            .downloaded_bytes
            .saturating_mul(100)
            .checked_div(total)
            .unwrap_or(0)
            .min(100);
        Some(pct as u32)
    }
}

/// Check for a newer TactInput release using native WinHTTP.
pub fn check_for_update(
    current_version: &str,
    source: &UpdateSource,
) -> Result<UpdateCheckResult, UpdaterError> {
    let current = parse_semver(current_version)?;
    let manifest = fetch_release_manifest(source)?;
    let latest = parse_semver(&manifest.version)?;

    if latest > current {
        Ok(UpdateCheckResult::UpdateAvailable(manifest))
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: current.to_string(),
            latest: latest.to_string(),
        })
    }
}

/// Fetch and resolve a [`ReleaseManifest`] from a direct manifest URL or GitHub Releases API.
pub fn fetch_release_manifest(source: &UpdateSource) -> Result<ReleaseManifest, UpdaterError> {
    match source {
        UpdateSource::ManifestUrl(url) => {
            let bytes = http_get_bytes(url, Some("application/json, */*"))?;
            if let Ok(manifest) = serde_json::from_slice::<ReleaseManifest>(&bytes) {
                validate_manifest(&manifest)?;
                return Ok(manifest);
            }
            // Also allow passing a GitHub Releases API endpoint as the override URL.
            if let Ok(gh_release) = serde_json::from_slice::<GitHubRelease>(&bytes) {
                return resolve_github_release(&gh_release);
            }
            Err(UpdaterError::InvalidManifest(
                "response was neither a valid ReleaseManifest nor a GitHub Release JSON".into(),
            ))
        }
        UpdateSource::GitHubRepo(repo) => {
            let trimmed = repo.trim().trim_matches('/');
            let url = format!("https://api.github.com/repos/{trimmed}/releases/latest");
            fetch_from_github_api_url(&url)
        }
        UpdateSource::GitHubReleaseApiUrl(url) => fetch_from_github_api_url(url),
    }
}

fn fetch_from_github_api_url(url: &str) -> Result<ReleaseManifest, UpdaterError> {
    let bytes = http_get_bytes(url, Some("application/vnd.github+json"))?;
    let gh_release: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|e| UpdaterError::InvalidManifest(format!("GitHub Releases API JSON: {e}")))?;
    resolve_github_release(&gh_release)
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn resolve_github_release(release: &GitHubRelease) -> Result<ReleaseManifest, UpdaterError> {
    // Priority 1: Official `manifest.json` release asset.
    if let Some(manifest_asset) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("manifest.json"))
    {
        let bytes = http_get_bytes(
            &manifest_asset.browser_download_url,
            Some("application/json"),
        )?;
        let manifest: ReleaseManifest = serde_json::from_slice(&bytes).map_err(|e| {
            UpdaterError::InvalidManifest(format!("manifest.json asset parse failed: {e}"))
        })?;
        validate_manifest(&manifest)?;
        return Ok(manifest);
    }

    // Priority 2: Pair `TactInputSetup-*-x64.exe` asset with `SHA256SUMS.txt` asset.
    let installer_asset = release
        .assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.starts_with("tactinputsetup-") && lower.ends_with("-x64.exe")
        })
        .or_else(|| {
            release.assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.contains("tactinputsetup") && lower.ends_with(".exe")
            })
        })
        .ok_or_else(|| {
            UpdaterError::InvalidManifest(
                "GitHub release contains no manifest.json or TactInputSetup-*-x64.exe asset".into(),
            )
        })?;

    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| UpdaterError::MissingChecksum(installer_asset.name.clone()))?;

    let sums_bytes = http_get_bytes(&sums_asset.browser_download_url, Some("text/plain, */*"))?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let sha256 = parse_sha256sums(&sums_text, &installer_asset.name)
        .ok_or_else(|| UpdaterError::MissingChecksum(installer_asset.name.clone()))?;

    let normalized_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let manifest = ReleaseManifest {
        version: normalized_version,
        tag: release.tag_name.clone(),
        published_at: release.published_at.clone(),
        notes: release.body.clone().unwrap_or_default(),
        installer_name: installer_asset.name.clone(),
        installer_url: installer_asset.browser_download_url.clone(),
        installer_sha256: sha256,
        installer_size: installer_asset.size,
    };
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Parse a `SHA256SUMS.txt` file and return the lowercase 64-char hex digest matching `target_filename`.
///
/// Supports standard `sha256sum` formats:
/// - `<64hex>  TactInputSetup-0.2.0-x64.exe`
/// - `<64hex> *TactInputSetup-0.2.0-x64.exe`
/// - `<64hex> dist/TactInputSetup-0.2.0-x64.exe`
pub fn parse_sha256sums(content: &str, target_filename: &str) -> Option<String> {
    let target_base = Path::new(target_filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(target_filename);

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hash_raw) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(candidate_name) = parts.next() else {
            continue;
        };
        let file_raw = candidate_name.trim().trim_start_matches('*').trim();
        if hash_raw.len() != 64 || !hash_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let candidate_base = Path::new(file_raw)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(file_raw);
        if candidate_base.eq_ignore_ascii_case(target_base) {
            return Some(hash_raw.to_ascii_lowercase());
        }
    }
    None
}

/// Stream-download the installer into `dest_dir`, verify exact SHA-256 (constant-time) and
/// size, delete the `.part` file immediately on ANY error, and atomically rename on pass.
pub fn download_and_verify<F>(
    manifest: &ReleaseManifest,
    dest_dir: &Path,
    mut progress_cb: F,
) -> Result<PathBuf, UpdaterError>
where
    F: FnMut(DownloadProgress),
{
    validate_manifest(manifest)?;
    let expected_digest = decode_sha256_32(&manifest.installer_sha256)?;
    let safe_name = sanitize_installer_filename(&manifest.installer_name)?;

    fs::create_dir_all(dest_dir)?;
    let part_path = dest_dir.join(format!("{safe_name}.part"));
    let final_path = dest_dir.join(safe_name);

    // Clean any stale partial download first.
    if part_path.exists() {
        let _ = fs::remove_file(&part_path);
    }

    let mut part_guard = PartFileGuard::new(part_path.clone());

    let (actual_size, actual_digest) = {
        let conn = open_http_get(
            &manifest.installer_url,
            Some("application/octet-stream, */*"),
        )?;
        let expected_total = if manifest.installer_size > 0 {
            Some(manifest.installer_size)
        } else {
            conn.content_length
        };

        let file = File::create(&part_path)?;
        let mut writer = BufWriter::with_capacity(DOWNLOAD_CHUNK_BYTES, file);
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
        let mut downloaded: u64 = 0;

        progress_cb(DownloadProgress {
            downloaded_bytes: 0,
            total_bytes: expected_total,
        });

        loop {
            let read_len = conn.read_chunk(&mut buf)?;
            if read_len == 0 {
                break;
            }
            let slice = &buf[..read_len];
            writer.write_all(slice)?;
            hasher.update(slice);
            downloaded = downloaded.saturating_add(read_len as u64);

            progress_cb(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: expected_total,
            });
        }

        writer.flush()?;
        let inner_file = writer.into_inner().map_err(|e| e.into_error())?;
        inner_file.sync_all()?;
        drop(inner_file);

        let digest_bytes: [u8; 32] = hasher.finalize().into();
        (downloaded, digest_bytes)
    };

    if manifest.installer_size > 0 && actual_size != manifest.installer_size {
        return Err(UpdaterError::SizeMismatch {
            expected: manifest.installer_size,
            actual: actual_size,
        });
    }

    if !constant_time_eq_32(&expected_digest, &actual_digest) {
        return Err(UpdaterError::ChecksumMismatch {
            expected: manifest.installer_sha256.to_ascii_lowercase(),
            actual: hex::encode(actual_digest),
        });
    }

    atomic_replace_file(&part_path, &final_path)?;
    part_guard.disarm();

    Ok(final_path)
}

/// Fetch raw bytes anonymously over WinHTTP (zero user telemetry headers, HTTPS redirects enforced,
/// localhost HTTP allowed for isolated tests).
pub fn http_get_bytes_anonymous(url: &str, accept: Option<&str>) -> Result<Vec<u8>, UpdaterError> {
    http_get_bytes(url, accept)
}

/// Stream a URL to a `.part` temporary file, verify its SHA-256 digest in constant time, and rename
/// into `dest_path` (which callers should choose immutably, never overwriting live mmap files).
pub fn download_file_verified_anonymous<F>(
    url: &str,
    dest_path: &Path,
    expected_sha256_hex: &str,
    mut progress_cb: F,
) -> Result<u64, UpdaterError>
where
    F: FnMut(DownloadProgress),
{
    let expected_digest = decode_sha256_32(expected_sha256_hex)?;
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let part_path = dest_path.with_extension("tactdict.part");
    if part_path.exists() {
        let _ = fs::remove_file(&part_path);
    }

    let stream = open_http_get(url, Some("application/octet-stream, */*"))?;
    let total_bytes = stream.content_length;
    let mut downloaded = 0u64;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];

    let write_res: Result<(), UpdaterError> = (|| {
        let mut out = fs::File::create(&part_path)?;
        loop {
            let n = stream.read_chunk(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            downloaded += n as u64;
            progress_cb(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes,
            });
        }
        out.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    let actual: [u8; 32] = hasher.finalize().into();
    if !constant_time_eq_32(&actual, &expected_digest) {
        let _ = fs::remove_file(&part_path);
        return Err(UpdaterError::ChecksumMismatch {
            expected: expected_sha256_hex.to_ascii_lowercase(),
            actual: hex::encode(actual),
        });
    }

    atomic_replace_file(&part_path, dest_path)?;
    Ok(downloaded)
}

/// Build the canonical CLI arguments passed to the verified installer executable:
/// `--update --dir <install_dir> [--silent | --auto-start]`.
pub fn build_installer_update_args_with_auto_start(
    install_dir: &Path,
    silent: bool,
    auto_start: bool,
) -> Vec<std::ffi::OsString> {
    let mut args = vec![
        std::ffi::OsString::from("--update"),
        std::ffi::OsString::from("--dir"),
        install_dir.as_os_str().to_os_string(),
    ];
    if silent {
        args.push(std::ffi::OsString::from("--silent"));
    } else if auto_start {
        args.push(std::ffi::OsString::from("--auto-start"));
    }
    args
}

/// Build the canonical CLI arguments passed to the verified installer executable:
/// `--update --dir <install_dir> [--silent]`.
pub fn build_installer_update_args(install_dir: &Path, silent: bool) -> Vec<std::ffi::OsString> {
    build_installer_update_args_with_auto_start(install_dir, silent, false)
}

/// Launch a verified TactInput installer executable with the shared update CLI contract:
/// `<installer_exe> --update --dir "<install_dir>" [--silent | --auto-start]` and `CREATE_NO_WINDOW`
/// so no transient console terminal flashes on screen.
pub fn launch_installer_update_ex(
    installer_path: &Path,
    install_dir: &Path,
    silent: bool,
    auto_start: bool,
) -> Result<u32, UpdaterError> {
    if !installer_path.is_file() {
        return Err(UpdaterError::LaunchFailed {
            path: installer_path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "verified installer file does not exist",
            ),
        });
    }

    let mut cmd = Command::new(installer_path);
    cmd.args(build_installer_update_args_with_auto_start(
        install_dir,
        silent,
        auto_start,
    ));
    cmd.creation_flags(CREATE_NO_WINDOW.0);

    let child = cmd.spawn().map_err(|source| UpdaterError::LaunchFailed {
        path: installer_path.to_path_buf(),
        source,
    })?;
    Ok(child.id())
}

/// Launch a verified TactInput installer executable with the shared update CLI contract:
/// `<installer_exe> --update --dir "<install_dir>" [--silent]`.
pub fn launch_installer_update(
    installer_path: &Path,
    install_dir: &Path,
    silent: bool,
) -> Result<u32, UpdaterError> {
    launch_installer_update_ex(installer_path, install_dir, silent, false)
}

/// Parse a SemVer version string, tolerating an optional leading `'v'` or `'V'`.
pub fn parse_semver(raw: &str) -> Result<Version, UpdaterError> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    Version::parse(trimmed)
        .map_err(|e| UpdaterError::InvalidVersion(raw.to_string(), e.to_string()))
}

fn validate_manifest(manifest: &ReleaseManifest) -> Result<(), UpdaterError> {
    let _ = parse_semver(&manifest.version)?;
    let _ = sanitize_installer_filename(&manifest.installer_name)?;
    let _ = ParsedUrl::parse(&manifest.installer_url)?;
    let _ = decode_sha256_32(&manifest.installer_sha256)?;
    Ok(())
}

fn sanitize_installer_filename(name: &str) -> Result<&str, UpdaterError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains(':')
        || !trimmed.to_ascii_lowercase().ends_with(".exe")
    {
        return Err(UpdaterError::UnsafeFilename(name.to_string()));
    }
    Ok(trimmed)
}

fn decode_sha256_32(hex_str: &str) -> Result<[u8; 32], UpdaterError> {
    let trimmed = hex_str.trim();
    if trimmed.len() != 64 {
        return Err(UpdaterError::InvalidSha256(hex_str.to_string()));
    }
    let decoded =
        hex::decode(trimmed).map_err(|_| UpdaterError::InvalidSha256(hex_str.to_string()))?;
    let arr: [u8; 32] = decoded
        .try_into()
        .map_err(|_| UpdaterError::InvalidSha256(hex_str.to_string()))?;
    Ok(arr)
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn atomic_replace_file(src: &Path, dst: &Path) -> Result<(), UpdaterError> {
    let src_w = to_wide_null(&src.to_string_lossy());
    let dst_w = to_wide_null(&dst.to_string_lossy());
    // SAFETY: Both paths are null-terminated UTF-16 strings valid for the call duration.
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
    Ok(())
}

/// RAII cleanup guard ensuring `.part` files are unconditionally deleted on any error path.
struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

// ============================================================================
// Native Win32 WinHTTP Client (HTTPS SChannel + local HTTP + Redirects)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
    raw: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Result<Self, UpdaterError> {
        let trimmed = raw.trim();
        let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(UpdaterError::InvalidUrl(
                raw.to_string(),
                "scheme must be http:// or https://".into(),
            ));
        };

        // Strip any URL fragment.
        let without_fragment = rest.split('#').next().unwrap_or(rest);
        let (authority, path_and_query) = match without_fragment.find('/') {
            Some(idx) => (&without_fragment[..idx], &without_fragment[idx..]),
            None => match without_fragment.find('?') {
                Some(idx) => (&without_fragment[..idx], &without_fragment[idx..]),
                None => (without_fragment, "/"),
            },
        };

        if authority.is_empty() {
            return Err(UpdaterError::InvalidUrl(
                raw.to_string(),
                "missing host".into(),
            ));
        }

        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
            let close_idx = after_open.find(']').ok_or_else(|| {
                UpdaterError::InvalidUrl(raw.to_string(), "unterminated IPv6 literal".into())
            })?;
            let ipv6_host = &after_open[..close_idx];
            let remainder = &after_open[close_idx + 1..];
            let port = if let Some(port_str) = remainder.strip_prefix(':') {
                port_str.parse::<u16>().map_err(|_| {
                    UpdaterError::InvalidUrl(raw.to_string(), "invalid port number".into())
                })?
            } else if remainder.is_empty() {
                default_port
            } else {
                return Err(UpdaterError::InvalidUrl(
                    raw.to_string(),
                    "unexpected characters after IPv6 host".into(),
                ));
            };
            (ipv6_host.to_string(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            let port = p.parse::<u16>().map_err(|_| {
                UpdaterError::InvalidUrl(raw.to_string(), "invalid port number".into())
            })?;
            (h.to_string(), port)
        } else {
            (authority.to_string(), default_port)
        };

        if host.is_empty() {
            return Err(UpdaterError::InvalidUrl(
                raw.to_string(),
                "empty host".into(),
            ));
        }

        let normalized_path = if path_and_query.starts_with('/') {
            path_and_query.to_string()
        } else {
            format!("/{path_and_query}")
        };

        Ok(Self {
            https,
            host,
            port,
            path_and_query: normalized_path,
            raw: trimmed.to_string(),
        })
    }

    fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self.host == "127.0.0.1"
            || self.host == "::1"
    }

    fn scheme(&self) -> &'static str {
        if self.https {
            "https"
        } else {
            "http"
        }
    }

    fn origin(&self) -> String {
        let host_fmt = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let is_default = (self.https && self.port == 443) || (!self.https && self.port == 80);
        if is_default {
            format!("{}://{}", self.scheme(), host_fmt)
        } else {
            format!("{}://{}:{}", self.scheme(), host_fmt, self.port)
        }
    }

    fn resolve_redirect(&self, location: &str) -> Result<Self, UpdaterError> {
        let loc = location.trim();
        let resolved_raw = if loc.starts_with("https://") || loc.starts_with("http://") {
            loc.to_string()
        } else if loc.starts_with("//") {
            format!("{}:{loc}", self.scheme())
        } else if loc.starts_with('/') {
            format!("{}{loc}", self.origin())
        } else {
            let path_only = self
                .path_and_query
                .split('?')
                .next()
                .unwrap_or(&self.path_and_query);
            let base_dir = match path_only.rfind('/') {
                Some(idx) => &path_only[..=idx],
                None => "/",
            };
            format!("{}{base_dir}{loc}", self.origin())
        };

        let next = Self::parse(&resolved_raw)?;
        if self.https && !next.https {
            return Err(UpdaterError::InsecureRedirect {
                from: self.raw.clone(),
                to: next.raw,
            });
        }
        Ok(next)
    }
}

/// RAII wrapper for WinHTTP `HINTERNET` (`*mut c_void`) handles.
struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(raw: *mut c_void, op: &'static str) -> Result<Self, UpdaterError> {
        if raw.is_null() {
            Err(UpdaterError::WinHttp {
                op,
                source: windows::core::Error::from_thread(),
            })
        } else {
            Ok(Self(raw))
        }
    }

    fn raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an exclusively owned valid WinHTTP HINTERNET handle.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Open WinHTTP response handle keeping parent session/connection handles alive in drop order.
struct HttpResponseStream {
    // Field declaration order defines drop order in Rust: request -> connect -> session.
    request: WinHttpHandle,
    _connect: WinHttpHandle,
    _session: WinHttpHandle,
    content_length: Option<u64>,
}

impl HttpResponseStream {
    fn read_chunk(&self, buf: &mut [u8]) -> Result<usize, UpdaterError> {
        let mut bytes_read = 0u32;
        // SAFETY: `self.request` is an open WinHTTP request handle after `WinHttpReceiveResponse`;
        // `buf` is valid writable memory of `buf.len()` bytes.
        unsafe {
            WinHttpReadData(
                self.request.raw(),
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
                &mut bytes_read,
            )
        }
        .map_err(|source| UpdaterError::WinHttp {
            op: "WinHttpReadData",
            source,
        })?;
        Ok(bytes_read as usize)
    }
}

fn http_get_bytes(url: &str, accept: Option<&str>) -> Result<Vec<u8>, UpdaterError> {
    let stream = open_http_get(url, accept)?;
    let mut out = Vec::with_capacity(
        stream
            .content_length
            .map(|n| (n as usize).min(MAX_METADATA_BYTES))
            .unwrap_or(4096),
    );
    let mut chunk = [0u8; 16 * 1024];

    loop {
        let n = stream.read_chunk(&mut chunk)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_METADATA_BYTES {
            return Err(UpdaterError::MetadataTooLarge);
        }
        out.extend_from_slice(&chunk[..n]);
    }

    Ok(out)
}

fn open_http_get(
    initial_url: &str,
    accept: Option<&str>,
) -> Result<HttpResponseStream, UpdaterError> {
    let mut current = ParsedUrl::parse(initial_url)?;
    let ua_w = to_wide_null(USER_AGENT);
    let verb_w = to_wide_null("GET");

    for _hop in 0..=MAX_REDIRECTS {
        let session = open_winhttp_session(&ua_w, current.is_loopback())?;

        // SAFETY: Setting standard connect/send/receive timeouts on a valid WinHTTP session.
        unsafe {
            let _ = WinHttpSetTimeouts(session.raw(), 15_000, 15_000, 30_000, 60_000);
        }

        let host_w = to_wide_null(&current.host);
        // SAFETY: `session` is valid and `host_w` is null-terminated UTF-16.
        let connect_raw =
            unsafe { WinHttpConnect(session.raw(), PCWSTR(host_w.as_ptr()), current.port, 0) };
        let connect = WinHttpHandle::new(connect_raw, "WinHttpConnect")?;

        let path_w = to_wide_null(&current.path_and_query);
        let flags = if current.https {
            WINHTTP_FLAG_SECURE
        } else {
            windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
        };

        // SAFETY: Opening a GET request on valid `connect` handle with null-terminated UTF-16 paths.
        let request_raw = unsafe {
            WinHttpOpenRequest(
                connect.raw(),
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        };
        let request = WinHttpHandle::new(request_raw, "WinHttpOpenRequest")?;

        // Disable automatic redirects so we explicitly validate HTTPS->HTTP downgrades and relative Locations.
        let disable_redirects = WINHTTP_DISABLE_REDIRECTS.to_le_bytes();
        // SAFETY: `request` is valid; option buffer holds a `u32` flag value.
        unsafe {
            WinHttpSetOption(
                Some(request.raw()),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&disable_redirects),
            )
        }
        .map_err(|source| UpdaterError::WinHttp {
            op: "WinHttpSetOption(DISABLE_REDIRECTS)",
            source,
        })?;

        let headers_w = accept.map(|a| to_wide_null(&format!("Accept: {a}\r\n")));
        let headers_slice = headers_w.as_ref().map(|v| &v[..v.len() - 1]);

        // SAFETY: `request` is valid; optional headers slice has exact UTF-16 length.
        unsafe { WinHttpSendRequest(request.raw(), headers_slice, None, 0, 0, 0) }.map_err(
            |source| UpdaterError::WinHttp {
                op: "WinHttpSendRequest",
                source,
            },
        )?;

        // SAFETY: `request` has sent the request and awaits HTTP response headers.
        unsafe { WinHttpReceiveResponse(request.raw(), std::ptr::null_mut()) }.map_err(
            |source| UpdaterError::WinHttp {
                op: "WinHttpReceiveResponse",
                source,
            },
        )?;

        let status = query_status_code(&request)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location =
                query_header_string(&request, WINHTTP_QUERY_LOCATION)?.ok_or_else(|| {
                    UpdaterError::HttpStatus {
                        status,
                        url: current.raw.clone(),
                    }
                })?;
            current = current.resolve_redirect(&location)?;
            continue;
        }

        if status != 200 {
            return Err(UpdaterError::HttpStatus {
                status,
                url: current.raw,
            });
        }

        let content_length = query_header_string(&request, WINHTTP_QUERY_CONTENT_LENGTH)?
            .and_then(|s| s.trim().parse::<u64>().ok());

        return Ok(HttpResponseStream {
            request,
            _connect: connect,
            _session: session,
            content_length,
        });
    }

    Err(UpdaterError::TooManyRedirects(initial_url.to_string()))
}

/// Perform a synchronous HTTP/HTTPS API request (`GET`, `POST`, `PUT`) via native WinHTTP,
/// returning `(http_status_code, utf8_body)` without failing on non-200 HTTP statuses so
/// callers (e.g. Cloudflare API v4 client) can parse structured API error messages.
pub(crate) fn winhttp_api_request(
    method: &str,
    url: &str,
    bearer_token: Option<&str>,
    content_type: Option<&str>,
    body: Option<&[u8]>,
) -> Result<(u16, String), UpdaterError> {
    let parsed = ParsedUrl::parse(url)?;
    let ua_w = to_wide_null(USER_AGENT);
    let verb_w = to_wide_null(method);
    let session = open_winhttp_session(&ua_w, parsed.is_loopback())?;

    // SAFETY: Setting standard connect/send/receive timeouts on a valid WinHTTP session.
    unsafe {
        let _ = WinHttpSetTimeouts(session.raw(), 15_000, 15_000, 45_000, 60_000);
    }

    let host_w = to_wide_null(&parsed.host);
    // SAFETY: `session` is valid and `host_w` is null-terminated UTF-16.
    let connect_raw =
        unsafe { WinHttpConnect(session.raw(), PCWSTR(host_w.as_ptr()), parsed.port, 0) };
    let connect = WinHttpHandle::new(connect_raw, "WinHttpConnect")?;

    let path_w = to_wide_null(&parsed.path_and_query);
    let flags = if parsed.https {
        WINHTTP_FLAG_SECURE
    } else {
        windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: Opening an HTTP request on valid `connect` handle.
    let request_raw = unsafe {
        WinHttpOpenRequest(
            connect.raw(),
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    let request = WinHttpHandle::new(request_raw, "WinHttpOpenRequest")?;

    let mut hdr = String::from("Accept: application/json\r\n");
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        hdr.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(ct) = content_type.map(str::trim).filter(|s| !s.is_empty()) {
        hdr.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    let hdr_w = to_wide_null(&hdr);
    let hdr_slice = Some(&hdr_w[..hdr_w.len() - 1]);

    let (body_ptr, body_len) = match body {
        Some(bytes) if !bytes.is_empty() => {
            (Some(bytes.as_ptr().cast::<c_void>()), bytes.len() as u32)
        }
        _ => (None, 0u32),
    };

    // SAFETY: `request` is valid; header slice and optional body pointer live through this call.
    unsafe { WinHttpSendRequest(request.raw(), hdr_slice, body_ptr, body_len, body_len, 0) }
        .map_err(|source| UpdaterError::WinHttp {
            op: "WinHttpSendRequest",
            source,
        })?;

    // SAFETY: `request` has sent the request and awaits HTTP response headers.
    unsafe { WinHttpReceiveResponse(request.raw(), std::ptr::null_mut()) }.map_err(|source| {
        UpdaterError::WinHttp {
            op: "WinHttpReceiveResponse",
            source,
        }
    })?;

    let status = query_status_code(&request)? as u16;
    let stream = HttpResponseStream {
        request,
        _connect: connect,
        _session: session,
        content_length: None,
    };

    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read_chunk(&mut chunk)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > MAX_METADATA_BYTES {
            return Err(UpdaterError::MetadataTooLarge);
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

fn open_winhttp_session(ua_w: &[u16], loopback: bool) -> Result<WinHttpHandle, UpdaterError> {
    if loopback {
        // Bypass system proxies for loopback so local HTTP servers work even when a system proxy is set.
        // SAFETY: `ua_w` is null-terminated UTF-16.
        let raw = unsafe {
            WinHttpOpen(
                PCWSTR(ua_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        return WinHttpHandle::new(raw, "WinHttpOpen(NO_PROXY)");
    }

    for access_type in [
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
    ] {
        // SAFETY: `ua_w` is null-terminated UTF-16.
        let raw = unsafe {
            WinHttpOpen(
                PCWSTR(ua_w.as_ptr()),
                access_type,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if !raw.is_null() {
            return WinHttpHandle::new(raw, "WinHttpOpen");
        }
    }

    Err(UpdaterError::WinHttp {
        op: "WinHttpOpen",
        source: windows::core::Error::from_thread(),
    })
}

fn query_status_code(request: &WinHttpHandle) -> Result<u32, UpdaterError> {
    let mut status_code: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: Querying numeric HTTP status code into stack `u32`.
    unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast::<c_void>()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .map_err(|source| UpdaterError::WinHttp {
        op: "WinHttpQueryHeaders(STATUS_CODE)",
        source,
    })?;
    Ok(status_code)
}

fn query_header_string(
    request: &WinHttpHandle,
    info_level: u32,
) -> Result<Option<String>, UpdaterError> {
    let mut byte_len: u32 = 0;
    // SAFETY: Probing required buffer size with null output buffer per WinHTTP documentation.
    let probe = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            info_level,
            PCWSTR::null(),
            None,
            &mut byte_len,
            std::ptr::null_mut(),
        )
    };
    if probe.is_ok() {
        return Ok(None);
    }
    // SAFETY: Inspecting thread-local error immediately after size probe.
    let err = unsafe { GetLastError() };
    if err != ERROR_INSUFFICIENT_BUFFER || byte_len == 0 {
        return Ok(None);
    }

    let utf16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; utf16_len];
    let mut actual_bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` has sufficient capacity for the header reported by the size probe.
    unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            info_level,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast::<c_void>()),
            &mut actual_bytes,
            std::ptr::null_mut(),
        )
    }
    .map_err(|source| UpdaterError::WinHttp {
        op: "WinHttpQueryHeaders(STRING)",
        source,
    })?;

    let chars = (actual_bytes as usize) / 2;
    let trimmed = &buf[..chars.min(buf.len())];
    let without_nul = trimmed
        .iter()
        .position(|&c| c == 0)
        .map(|i| &trimmed[..i])
        .unwrap_or(trimmed);
    Ok(Some(String::from_utf16_lossy(without_nul)))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_and_resolves_redirects_safely() {
        let u = ParsedUrl::parse("https://github.com/asecond001/TactInput/releases/download/v0.2.0/TactInputSetup-0.2.0-x64.exe").unwrap();
        assert!(u.https);
        assert_eq!(u.host, "github.com");
        assert_eq!(u.port, 443);
        assert!(!u.is_loopback());

        let rel = u.resolve_redirect("/other/file.exe?sig=1").unwrap();
        assert_eq!(rel.raw, "https://github.com/other/file.exe?sig=1");

        let downgrade = u.resolve_redirect("http://evil.example/file.exe");
        assert!(matches!(
            downgrade,
            Err(UpdaterError::InsecureRedirect { .. })
        ));

        let local = ParsedUrl::parse("http://127.0.0.1:41234/manifest.json").unwrap();
        assert!(!local.https);
        assert!(local.is_loopback());
        assert_eq!(local.port, 41234);
    }

    #[test]
    fn parses_sha256sums_standard_and_binary_formats() {
        let hash = "a".repeat(64);
        let text = format!(
            "# comment\n{hash}  TactInputSetup-0.2.0-x64.exe\n{} *other.zip\n",
            "b".repeat(64)
        );
        assert_eq!(
            parse_sha256sums(&text, "TactInputSetup-0.2.0-x64.exe").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            parse_sha256sums(&text, "tactinputsetup-0.2.0-x64.exe").as_deref(),
            Some(hash.as_str())
        );
        assert!(parse_sha256sums(&text, "missing.exe").is_none());
    }

    #[test]
    fn rejects_unsafe_installer_filenames() {
        assert!(sanitize_installer_filename("TactInputSetup-0.2.0-x64.exe").is_ok());
        assert!(sanitize_installer_filename("../evil.exe").is_err());
        assert!(sanitize_installer_filename(r"foo\bar.exe").is_err());
        assert!(sanitize_installer_filename("not_exe.bat").is_err());
    }
}
