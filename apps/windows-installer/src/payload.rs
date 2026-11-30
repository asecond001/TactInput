//! Self-extracting single-EXE (`TACTSFX1`) archive format, packer, verifier, and stub stripper.
//!
//! Binary layout of a packed TactInput Windows installer (`TactInputSetup-<ver>-x64.exe`):
//!
//! ```text
//! [Stub EXE bytes]
//! [Deflate-compressed Payload bytes]
//! [EmbeddedManifest UTF-8 JSON bytes]
//! [Trailer (56 bytes):
//!    magic:           [u8; 8]  = *b"TACTSFX1"
//!    payload_len:     u64 LE
//!    manifest_len:    u64 LE
//!    manifest_sha256: [u8; 32] (SHA-256 of EmbeddedManifest JSON bytes)
//! ]
//! ```
//!
//! Integrity is enforced at three layers:
//! 1. Trailer magic, bounds, and `manifest_sha256` against the embedded JSON manifest.
//! 2. `manifest.payload_sha256` against the entire compressed payload block.
//! 3. Per-file `entry.sha256` and `entry.uncompressed_size` on every decompressed file.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// 8-byte trailer magic identifying an appended TactInput SFX archive.
pub const SFX_MAGIC: [u8; 8] = *b"TACTSFX1";

/// Fixed byte size of the appended trailer: 8 (magic) + 8 (payload_len) + 8 (manifest_len) + 32 (manifest_sha256).
pub const SFX_TRAILER_SIZE: u64 = 56;

/// Default GitHub Releases base URL prefix for TactInput release artifacts.
pub const DEFAULT_GITHUB_DOWNLOAD_PREFIX: &str =
    "https://github.com/asecond001/TactInput/releases/download";

/// Current embedded archive manifest format version.
pub const EMBEDDED_FORMAT_VERSION: u32 = 1;

/// Errors raised while packing, reading, verifying, or stripping SFX archives.
#[derive(Debug, Error)]
pub enum PayloadError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("executable contains no embedded TactInput SFX payload: {0}")]
    NoEmbeddedPayload(PathBuf),
    #[error("corrupted SFX trailer or bounds: {0}")]
    CorruptedTrailer(String),
    #[error("SHA-256 integrity mismatch for {item}: expected {expected}, got {actual}")]
    IntegrityMismatch {
        item: String,
        expected: String,
        actual: String,
    },
    #[error(
        "uncompressed size mismatch for {item}: expected {expected} bytes, got {actual} bytes"
    )]
    SizeMismatch {
        item: String,
        expected: u64,
        actual: u64,
    },
    #[error("invalid relative archive path '{0}'")]
    InvalidRelativePath(String),
    #[error("duplicate archive entry '{0}'")]
    DuplicateEntry(String),
    #[error("cannot pack an empty payload (at least one --file is required)")]
    EmptyPayload,
    #[error("failed to decompress '{name}': {source}")]
    DecompressionFailed {
        name: String,
        #[source]
        source: io::Error,
    },
}

/// Fixed 56-byte trailer appended at the end of a packed SFX executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SfxTrailer {
    pub payload_len: u64,
    pub manifest_len: u64,
    pub manifest_sha256: [u8; 32],
}

impl SfxTrailer {
    /// Serialize the trailer into its exact 56-byte little-endian binary representation.
    pub fn to_bytes(&self) -> [u8; SFX_TRAILER_SIZE as usize] {
        let mut out = [0u8; SFX_TRAILER_SIZE as usize];
        out[0..8].copy_from_slice(&SFX_MAGIC);
        out[8..16].copy_from_slice(&self.payload_len.to_le_bytes());
        out[16..24].copy_from_slice(&self.manifest_len.to_le_bytes());
        out[24..56].copy_from_slice(&self.manifest_sha256);
        out
    }

    /// Parse a 56-byte buffer into an [`SfxTrailer`], returning `None` if the magic does not match.
    pub fn from_bytes(buf: &[u8; SFX_TRAILER_SIZE as usize]) -> Option<Self> {
        if buf[0..8] != SFX_MAGIC {
            return None;
        }
        let payload_len = u64::from_le_bytes(buf[8..16].try_into().ok()?);
        let manifest_len = u64::from_le_bytes(buf[16..24].try_into().ok()?);
        let mut manifest_sha256 = [0u8; 32];
        manifest_sha256.copy_from_slice(&buf[24..56]);
        Some(Self {
            payload_len,
            manifest_len,
            manifest_sha256,
        })
    }
}

/// Metadata for one compressed file inside the appended SFX payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddedFileEntry {
    /// Relative destination path (normalized with forward slashes, e.g. `tactinput_tsf.dll`).
    pub name: String,
    /// Byte offset of this entry's compressed bytes relative to the start of the payload block.
    pub offset: u64,
    /// Compressed length in bytes inside the payload block.
    pub compressed_size: u64,
    /// Original uncompressed length in bytes.
    pub uncompressed_size: u64,
    /// 64-character lowercase hex SHA-256 of the uncompressed bytes.
    pub sha256: String,
}

/// Embedded JSON manifest describing all files stored in an SFX executable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddedManifest {
    pub format_version: u32,
    pub version: String,
    pub compression: String,
    /// 64-character lowercase hex SHA-256 of the entire compressed payload section.
    pub payload_sha256: String,
    pub files: Vec<EmbeddedFileEntry>,
}

/// Release update manifest emitted by `--pack --manifest-out` (shared contract with `windows-app`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub version: String,
    pub tag: String,
    pub published_at: String,
    pub notes: String,
    pub installer_name: String,
    pub installer_url: String,
    pub installer_sha256: String,
    pub installer_size: u64,
}

/// One input file specification passed to [`pack_installer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFileSpec {
    pub rel_name: String,
    pub src_path: PathBuf,
}

/// Parameters controlling [`pack_installer`].
#[derive(Debug, Clone)]
pub struct PackOptions {
    pub stub_exe: PathBuf,
    pub version: String,
    pub out_exe: PathBuf,
    pub manifest_out: Option<PathBuf>,
    pub sums_out: Option<PathBuf>,
    pub download_base_url: Option<String>,
    pub notes: Option<String>,
    pub files: Vec<PackFileSpec>,
}

/// Output summary returned by [`pack_installer`].
#[derive(Debug, Clone)]
pub struct PackReport {
    pub version: String,
    pub stub_size: u64,
    pub payload_size: u64,
    pub manifest_size: u64,
    pub total_size: u64,
    pub installer_sha256: String,
    pub out_exe: PathBuf,
    pub release_manifest: ReleaseManifest,
}

/// Result of verifying a single embedded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFile {
    pub name: String,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
    pub sha256: String,
}

/// Complete integrity report returned by [`verify_embedded_payload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationReport {
    pub version: String,
    pub stub_size: u64,
    pub payload_size: u64,
    pub manifest_size: u64,
    pub total_size: u64,
    pub installer_sha256: String,
    pub files: Vec<VerifiedFile>,
}

/// Parsed, manifest-verified handle to an SFX executable's appended payload.
#[derive(Debug, Clone)]
pub struct EmbeddedArchive {
    pub exe_path: PathBuf,
    pub stub_len: u64,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub manifest_offset: u64,
    pub manifest_len: u64,
    pub total_len: u64,
    pub manifest: EmbeddedManifest,
}

impl EmbeddedArchive {
    /// Decompress and SHA-256-verify a single entry from this archive.
    pub fn extract_file_bytes(&self, entry: &EmbeddedFileEntry) -> Result<Vec<u8>, PayloadError> {
        let end = entry
            .offset
            .checked_add(entry.compressed_size)
            .ok_or_else(|| {
                PayloadError::CorruptedTrailer(format!("entry '{}' offset overflow", entry.name))
            })?;
        if end > self.payload_len {
            return Err(PayloadError::CorruptedTrailer(format!(
                "entry '{}' exceeds payload bounds ({end} > {})",
                entry.name, self.payload_len
            )));
        }

        let mut file = File::open(&self.exe_path)?;
        file.seek(SeekFrom::Start(self.payload_offset + entry.offset))?;

        let mut compressed = vec![0u8; entry.compressed_size as usize];
        file.read_exact(&mut compressed)?;

        let mut decoder = DeflateDecoder::new(compressed.as_slice());
        let mut out = Vec::with_capacity(entry.uncompressed_size.min(64 * 1024 * 1024) as usize);
        decoder
            .read_to_end(&mut out)
            .map_err(|source| PayloadError::DecompressionFailed {
                name: entry.name.clone(),
                source,
            })?;

        if out.len() as u64 != entry.uncompressed_size {
            return Err(PayloadError::SizeMismatch {
                item: entry.name.clone(),
                expected: entry.uncompressed_size,
                actual: out.len() as u64,
            });
        }

        let actual_sha = sha256_hex(&out);
        if !constant_time_eq(actual_sha.as_bytes(), entry.sha256.as_bytes()) {
            return Err(PayloadError::IntegrityMismatch {
                item: entry.name.clone(),
                expected: entry.sha256.clone(),
                actual: actual_sha,
            });
        }

        Ok(out)
    }

    /// Verify the entire payload block hash and every embedded file's decompressed SHA-256.
    pub fn verify_all_files(&self) -> Result<Vec<VerifiedFile>, PayloadError> {
        let mut file = File::open(&self.exe_path)?;
        file.seek(SeekFrom::Start(self.payload_offset))?;

        let mut hasher = Sha256::new();
        let mut remaining = self.payload_len;
        let mut buf = [0u8; 64 * 1024];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            file.read_exact(&mut buf[..to_read])?;
            hasher.update(&buf[..to_read]);
            remaining -= to_read as u64;
        }
        let actual_payload_sha = hex::encode(hasher.finalize());
        if !constant_time_eq(
            actual_payload_sha.as_bytes(),
            self.manifest.payload_sha256.as_bytes(),
        ) {
            return Err(PayloadError::IntegrityMismatch {
                item: "compressed payload block".to_string(),
                expected: self.manifest.payload_sha256.clone(),
                actual: actual_payload_sha,
            });
        }

        let mut verified = Vec::with_capacity(self.manifest.files.len());
        for entry in &self.manifest.files {
            let bytes = self.extract_file_bytes(entry)?;
            verified.push(VerifiedFile {
                name: entry.name.clone(),
                uncompressed_size: bytes.len() as u64,
                compressed_size: entry.compressed_size,
                sha256: entry.sha256.clone(),
            });
        }
        Ok(verified)
    }
}

/// Sanitize and normalize a relative archive entry name, blocking path traversal and invalid characters.
pub fn sanitize_rel_name(raw: &str) -> Result<String, PayloadError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PayloadError::InvalidRelativePath(raw.to_string()));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(PayloadError::InvalidRelativePath(raw.to_string()));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err(PayloadError::InvalidRelativePath(raw.to_string()));
    }

    let normalized = trimmed.replace('\\', "/");
    let mut parts = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    return Err(PayloadError::InvalidRelativePath(raw.to_string()));
                }
                parts.push(s.into_owned());
            }
            _ => return Err(PayloadError::InvalidRelativePath(raw.to_string())),
        }
    }

    if parts.is_empty() {
        return Err(PayloadError::InvalidRelativePath(raw.to_string()));
    }

    Ok(parts.join("/"))
}

/// Parse a CLI `--file <rel_name>=<src_path>` argument.
pub fn parse_file_spec(arg: &str) -> Result<PackFileSpec, PayloadError> {
    let (rel_raw, src_raw) = arg.split_once('=').ok_or_else(|| {
        PayloadError::InvalidRelativePath(format!("expected <rel_name>=<src_path>, got '{arg}'"))
    })?;
    let rel_name = sanitize_rel_name(rel_raw)?;
    let src_path = PathBuf::from(src_raw.trim());
    if src_path.as_os_str().is_empty() {
        return Err(PayloadError::InvalidRelativePath(format!(
            "missing source path in '{arg}'"
        )));
    }
    Ok(PackFileSpec { rel_name, src_path })
}

/// Determine the stub byte length of `exe_path` and whether it already carries an appended SFX payload.
pub fn find_stub_length(exe_path: &Path) -> Result<(u64, bool), PayloadError> {
    let mut file = File::open(exe_path)?;
    let total_len = file.metadata()?.len();
    if total_len < SFX_TRAILER_SIZE {
        return Ok((total_len, false));
    }

    file.seek(SeekFrom::Start(total_len - SFX_TRAILER_SIZE))?;
    let mut trailer_buf = [0u8; SFX_TRAILER_SIZE as usize];
    file.read_exact(&mut trailer_buf)?;

    let Some(trailer) = SfxTrailer::from_bytes(&trailer_buf) else {
        return Ok((total_len, false));
    };

    let appended_len = trailer
        .payload_len
        .checked_add(trailer.manifest_len)
        .and_then(|v| v.checked_add(SFX_TRAILER_SIZE))
        .ok_or_else(|| PayloadError::CorruptedTrailer("trailer section length overflow".into()))?;

    if appended_len >= total_len || trailer.manifest_len == 0 || trailer.payload_len == 0 {
        return Err(PayloadError::CorruptedTrailer(format!(
            "invalid section lengths (payload={}, manifest={}, total={})",
            trailer.payload_len, trailer.manifest_len, total_len
        )));
    }

    let stub_len = total_len - appended_len;
    Ok((stub_len, true))
}

/// Return `true` if `exe_path` ends with a well-bounded `TACTSFX1` trailer.
pub fn has_embedded_payload(exe_path: &Path) -> bool {
    matches!(find_stub_length(exe_path), Ok((_, true)))
}

/// Read and manifest-verify the appended SFX payload inside `exe_path`.
pub fn read_embedded_payload(exe_path: &Path) -> Result<EmbeddedArchive, PayloadError> {
    let mut file = File::open(exe_path)?;
    let total_len = file.metadata()?.len();
    if total_len < SFX_TRAILER_SIZE {
        return Err(PayloadError::NoEmbeddedPayload(exe_path.to_path_buf()));
    }

    file.seek(SeekFrom::Start(total_len - SFX_TRAILER_SIZE))?;
    let mut trailer_buf = [0u8; SFX_TRAILER_SIZE as usize];
    file.read_exact(&mut trailer_buf)?;

    let trailer = SfxTrailer::from_bytes(&trailer_buf)
        .ok_or_else(|| PayloadError::NoEmbeddedPayload(exe_path.to_path_buf()))?;

    if trailer.payload_len == 0 || trailer.manifest_len == 0 {
        return Err(PayloadError::CorruptedTrailer(
            "payload_len and manifest_len must be non-zero".into(),
        ));
    }

    let appended_len = trailer
        .payload_len
        .checked_add(trailer.manifest_len)
        .and_then(|v| v.checked_add(SFX_TRAILER_SIZE))
        .ok_or_else(|| PayloadError::CorruptedTrailer("trailer section length overflow".into()))?;

    if appended_len >= total_len {
        return Err(PayloadError::CorruptedTrailer(format!(
            "appended payload ({appended_len}) >= file size ({total_len})"
        )));
    }

    // Bound manifest size sensibly (16 MiB) before allocating.
    if trailer.manifest_len > 16 * 1024 * 1024 {
        return Err(PayloadError::CorruptedTrailer(format!(
            "manifest_len {} exceeds 16 MiB limit",
            trailer.manifest_len
        )));
    }

    let stub_len = total_len - appended_len;
    let payload_offset = stub_len;
    let manifest_offset = payload_offset + trailer.payload_len;

    file.seek(SeekFrom::Start(manifest_offset))?;
    let mut manifest_bytes = vec![0u8; trailer.manifest_len as usize];
    file.read_exact(&mut manifest_bytes)?;

    let actual_manifest_hash = sha256_bytes(&manifest_bytes);
    if !constant_time_eq(&actual_manifest_hash, &trailer.manifest_sha256) {
        return Err(PayloadError::IntegrityMismatch {
            item: "embedded manifest".to_string(),
            expected: hex::encode(trailer.manifest_sha256),
            actual: hex::encode(actual_manifest_hash),
        });
    }

    let manifest: EmbeddedManifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.format_version != EMBEDDED_FORMAT_VERSION {
        return Err(PayloadError::CorruptedTrailer(format!(
            "unsupported embedded format_version {}",
            manifest.format_version
        )));
    }
    if manifest.compression != "deflate" {
        return Err(PayloadError::CorruptedTrailer(format!(
            "unsupported compression '{}'",
            manifest.compression
        )));
    }

    let mut seen = HashSet::new();
    for entry in &manifest.files {
        let clean = sanitize_rel_name(&entry.name)?;
        if clean != entry.name {
            return Err(PayloadError::InvalidRelativePath(entry.name.clone()));
        }
        if !seen.insert(clean.to_ascii_lowercase()) {
            return Err(PayloadError::DuplicateEntry(entry.name.clone()));
        }
        let end = entry
            .offset
            .checked_add(entry.compressed_size)
            .ok_or_else(|| {
                PayloadError::CorruptedTrailer(format!("entry '{}' offset overflow", entry.name))
            })?;
        if end > trailer.payload_len {
            return Err(PayloadError::CorruptedTrailer(format!(
                "entry '{}' exceeds payload_len ({end} > {})",
                entry.name, trailer.payload_len
            )));
        }
    }

    Ok(EmbeddedArchive {
        exe_path: exe_path.to_path_buf(),
        stub_len,
        payload_offset,
        payload_len: trailer.payload_len,
        manifest_offset,
        manifest_len: trailer.manifest_len,
        total_len,
        manifest,
    })
}

/// Verify the SFX trailer, embedded manifest hash, compressed payload hash, and every embedded file's SHA-256.
pub fn verify_embedded_payload(exe_path: &Path) -> Result<VerificationReport, PayloadError> {
    let archive = read_embedded_payload(exe_path)?;
    let verified_files = archive.verify_all_files()?;
    let installer_sha256 = sha256_file_hex(exe_path)?;

    Ok(VerificationReport {
        version: archive.manifest.version,
        stub_size: archive.stub_len,
        payload_size: archive.payload_len,
        manifest_size: archive.manifest_len,
        total_size: archive.total_len,
        installer_sha256,
        files: verified_files,
    })
}

/// Write a clean, payload-stripped copy of the stub executable to `dest_uninstall_exe`.
///
/// Returns the byte size of the written stub executable.
pub fn extract_stub_only(exe_path: &Path, dest_uninstall_exe: &Path) -> Result<u64, PayloadError> {
    let (stub_len, _has_payload) = find_stub_length(exe_path)?;
    if let Some(parent) = dest_uninstall_exe.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = dest_uninstall_exe.with_extension(format!("exe.tmp.{}", std::process::id()));
    {
        let mut src = File::open(exe_path)?;
        let mut dst = File::create(&tmp_path)?;
        copy_exact(&mut src, &mut dst, stub_len)?;
        dst.sync_all()?;
    }

    if dest_uninstall_exe.exists() {
        let _ = fs::remove_file(dest_uninstall_exe);
    }
    fs::rename(&tmp_path, dest_uninstall_exe)?;
    Ok(stub_len)
}

/// Pack `opts.stub_exe` (with any prior SFX trailer stripped) and `opts.files` into a self-contained SFX `.exe`.
///
/// Optionally writes `manifest.json` (`--manifest-out`) and `SHA256SUMS.txt` (`--sums-out`).
pub fn pack_installer(opts: &PackOptions) -> Result<PackReport, PayloadError> {
    if opts.files.is_empty() {
        return Err(PayloadError::EmptyPayload);
    }

    let (stub_len, _) = find_stub_length(&opts.stub_exe)?;
    if stub_len == 0 {
        return Err(PayloadError::CorruptedTrailer(
            "stub executable is empty".into(),
        ));
    }

    // Compress all input files and compute per-file uncompressed SHA-256 digests.
    let mut seen_names = HashSet::new();
    let mut payload_bytes = Vec::new();
    let mut entries = Vec::with_capacity(opts.files.len());

    for spec in &opts.files {
        let rel_name = sanitize_rel_name(&spec.rel_name)?;
        if !seen_names.insert(rel_name.to_ascii_lowercase()) {
            return Err(PayloadError::DuplicateEntry(rel_name));
        }

        let raw = fs::read(&spec.src_path)?;
        let uncompressed_size = raw.len() as u64;
        let file_sha256 = sha256_hex(&raw);

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw)?;
        let compressed = encoder.finish()?;

        let offset = payload_bytes.len() as u64;
        let compressed_size = compressed.len() as u64;
        payload_bytes.extend_from_slice(&compressed);

        entries.push(EmbeddedFileEntry {
            name: rel_name,
            offset,
            compressed_size,
            uncompressed_size,
            sha256: file_sha256,
        });
    }

    let payload_sha256 = sha256_hex(&payload_bytes);
    let normalized_version = opts.version.trim().trim_start_matches('v').to_string();
    let tag = format!("v{normalized_version}");

    let embedded_manifest = EmbeddedManifest {
        format_version: EMBEDDED_FORMAT_VERSION,
        version: normalized_version.clone(),
        compression: "deflate".to_string(),
        payload_sha256,
        files: entries,
    };

    let manifest_bytes = serde_json::to_vec(&embedded_manifest)?;
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    let trailer = SfxTrailer {
        payload_len: payload_bytes.len() as u64,
        manifest_len: manifest_bytes.len() as u64,
        manifest_sha256,
    };
    let trailer_bytes = trailer.to_bytes();

    if let Some(parent) = opts.out_exe.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    // Write output atomically via temp file while computing overall installer SHA-256.
    let tmp_out = opts
        .out_exe
        .with_extension(format!("exe.packtmp.{}", std::process::id()));
    let mut total_hasher = Sha256::new();
    let total_size = {
        let mut src_stub = File::open(&opts.stub_exe)?;
        let mut dst = File::create(&tmp_out)?;

        copy_exact_hashing(&mut src_stub, &mut dst, stub_len, &mut total_hasher)?;
        dst.write_all(&payload_bytes)?;
        total_hasher.update(&payload_bytes);
        dst.write_all(&manifest_bytes)?;
        total_hasher.update(&manifest_bytes);
        dst.write_all(&trailer_bytes)?;
        total_hasher.update(trailer_bytes);
        dst.sync_all()?;

        stub_len + payload_bytes.len() as u64 + manifest_bytes.len() as u64 + SFX_TRAILER_SIZE
    };

    if opts.out_exe.exists() {
        fs::remove_file(&opts.out_exe)?;
    }
    fs::rename(&tmp_out, &opts.out_exe)?;

    let installer_sha256 = hex::encode(total_hasher.finalize());
    let installer_name = opts
        .out_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("TactInputSetup-{normalized_version}-x64.exe"));

    let base_url = opts
        .download_base_url
        .as_deref()
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| format!("{DEFAULT_GITHUB_DOWNLOAD_PREFIX}/{tag}"));
    let installer_url = format!("{base_url}/{installer_name}");

    let notes = opts
        .notes
        .clone()
        .unwrap_or_else(|| format!("TactInput Windows release {tag}"));

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let published_at = format_utc_rfc3339(now_secs);

    let release_manifest = ReleaseManifest {
        version: normalized_version.clone(),
        tag,
        published_at,
        notes,
        installer_name: installer_name.clone(),
        installer_url,
        installer_sha256: installer_sha256.clone(),
        installer_size: total_size,
    };

    if let Some(manifest_out) = &opts.manifest_out {
        if let Some(parent) = manifest_out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(&release_manifest)?;
        fs::write(manifest_out, format!("{json}\n"))?;
    }

    if let Some(sums_out) = &opts.sums_out {
        if let Some(parent) = sums_out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(sums_out, format!("{installer_sha256}  {installer_name}\n"))?;
    }

    Ok(PackReport {
        version: normalized_version,
        stub_size: stub_len,
        payload_size: payload_bytes.len() as u64,
        manifest_size: manifest_bytes.len() as u64,
        total_size,
        installer_sha256,
        out_exe: opts.out_exe.clone(),
        release_manifest,
    })
}

/// Compute raw 32-byte SHA-256 digest of a byte slice.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Compute lowercase hex SHA-256 digest of a byte slice.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

/// Compute lowercase hex SHA-256 digest of a file on disk using streaming I/O.
pub fn sha256_file_hex(path: &Path) -> Result<String, PayloadError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Constant-time byte slice equality check for cryptographic digests.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Convert UNIX epoch seconds into an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
///
/// Uses Howard Hinnant's civil-from-days algorithm with zero external date crate dependencies.
pub fn format_utc_rfc3339(unix_secs: u64) -> String {
    let secs_per_day = 86_400u64;
    let days = (unix_secs / secs_per_day) as i64;
    let rem = unix_secs % secs_per_day;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn copy_exact<R: Read, W: Write>(reader: &mut R, writer: &mut W, mut count: u64) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    while count > 0 {
        let to_read = (count as usize).min(buf.len());
        reader.read_exact(&mut buf[..to_read])?;
        writer.write_all(&buf[..to_read])?;
        count -= to_read as u64;
    }
    Ok(())
}

fn copy_exact_hashing<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    mut count: u64,
    hasher: &mut Sha256,
) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    while count > 0 {
        let to_read = (count as usize).min(buf.len());
        reader.read_exact(&mut buf[..to_read])?;
        writer.write_all(&buf[..to_read])?;
        hasher.update(&buf[..to_read]);
        count -= to_read as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailer_round_trip() {
        let trailer = SfxTrailer {
            payload_len: 123_456,
            manifest_len: 789,
            manifest_sha256: [0xAB; 32],
        };
        let bytes = trailer.to_bytes();
        assert_eq!(bytes.len(), SFX_TRAILER_SIZE as usize);
        assert_eq!(&bytes[0..8], b"TACTSFX1");
        let decoded = SfxTrailer::from_bytes(&bytes).expect("trailer should decode");
        assert_eq!(decoded, trailer);
    }

    #[test]
    fn sanitize_rel_name_blocks_traversal_and_invalid_chars() {
        assert_eq!(
            sanitize_rel_name("tactinput_tsf.dll").unwrap(),
            "tactinput_tsf.dll"
        );
        assert_eq!(sanitize_rel_name("sub\\file.bin").unwrap(), "sub/file.bin");
        assert!(sanitize_rel_name("../evil.dll").is_err());
        assert!(sanitize_rel_name("a/../../evil.dll").is_err());
        assert!(sanitize_rel_name("C:\\Windows\\system32\\x.dll").is_err());
        assert!(sanitize_rel_name("/abs/path").is_err());
        assert!(sanitize_rel_name("").is_err());
    }

    #[test]
    fn utc_rfc3339_formatting_matches_known_dates() {
        assert_eq!(format_utc_rfc3339(0), "1970-01-01T00:00:00Z");
        // 2026-11-30T00:00:00Z = 1795996800
        assert_eq!(format_utc_rfc3339(1_795_996_800), "2026-11-30T00:00:00Z");
        // 2024-02-29T23:59:59Z (leap day) = 1709251199
        assert_eq!(format_utc_rfc3339(1_709_251_199), "2024-02-29T23:59:59Z");
    }
}
