//! Fast-update layered dictionary manager & importer for `TactInput.exe` (`ime-v2.md` Phase E).
//!
//! Safety guarantees:
//! - Active `.tactdict` files mapped by host apps via `tactinput_tsf.dll` are NEVER overwritten in
//!   place. Every install/update/import writes an immutable `<id>_<sha256_8>.tactdict`, validates
//!   `TACTDIC2` magic/header + SHA-256, atomically swaps `dicts_active.json` (`generation += 1`),
//!   and runs delayed garbage collection ignoring locked files.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};
use tact_core::ime::{
    parse_plain_txt, parse_rime_dict_yaml, parse_sogou_scel, ActiveDictManifest, ActivePackRecord,
    BinaryDictV2Builder, DictLayerKind, DictSubscriptionManifest, DictSubscriptionPack, ImeError,
    MmapDictV2,
};
use thiserror::Error;

use crate::config::{
    dict_packs_dir_in, dicts_active_path_in, load_active_dict_manifest, save_active_dict_manifest,
    ConfigError, DEFAULT_GITHUB_REPO,
};
use crate::updater::{download_file_verified_anonymous, http_get_bytes_anonymous, UpdaterError};

/// Recommended static dictionary source entry shown in `DictManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecommendedDictSource {
    pub name: &'static str,
    pub description: &'static str,
    pub url: String,
}

/// Official static GitHub Releases dictionary manifest URL (zero tracking, static CDN).
pub fn default_dict_manifest_url() -> String {
    format!("https://github.com/{DEFAULT_GITHUB_REPO}/releases/latest/download/dict-manifest.json")
}

/// Built-in list of safe, permissive static dictionary subscription sources.
pub fn recommended_dict_sources() -> Vec<RecommendedDictSource> {
    vec![RecommendedDictSource {
        name: "TactInput 官方开源精选词库",
        description: "GitHub Releases 静态加速（ACG/游戏、IT编程、成语诗词、医学/地理等，MIT/CC0）",
        url: default_dict_manifest_url(),
    }]
}

#[derive(Debug, Error)]
pub enum DictError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("network/verification error: {0}")]
    Updater(#[from] UpdaterError),
    #[error("IME dictionary format error: {0}")]
    Ime(#[from] ImeError),
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid dictionary subscription manifest: {0}")]
    InvalidManifest(String),
    #[error("dictionary file contains zero valid entries")]
    EmptyDictionary,
    #[error("dictionary pack '{0}' not found in active manifest")]
    PackNotFound(String),
}

/// Sanitize a pack identifier into `[a-z0-9_-]`.
pub fn sanitize_pack_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['-', '_']);
    if trimmed.is_empty() {
        "custom-pack".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Compute the immutable content-addressed filename `<pack_id>_<sha256_8>.tactdict`.
pub fn immutable_pack_filename(pack_id: &str, sha256_hex: &str) -> String {
    let safe_id = sanitize_pack_id(pack_id);
    let prefix: String = sha256_hex
        .trim()
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    let hash8 = if prefix.len() == 8 {
        prefix
    } else {
        "00000000".to_string()
    };
    format!("{safe_id}_{hash8}.tactdict")
}

/// Fetch and parse a remote static `dict-manifest.json` over anonymous WinHTTP.
pub fn fetch_dict_manifest(url: &str) -> Result<DictSubscriptionManifest, DictError> {
    let bytes = http_get_bytes_anonymous(url.trim(), Some("application/json, */*"))?;
    let manifest: DictSubscriptionManifest = serde_json::from_slice(&bytes)
        .map_err(|e| DictError::InvalidManifest(format!("JSON parse error: {e}")))?;
    if manifest.schema_version == 0 {
        return Err(DictError::InvalidManifest(
            "schema_version must be >= 1".to_string(),
        ));
    }
    Ok(manifest)
}

/// Download (into `.part`), verify SHA-256 & `TACTDIC2` header, write immutable `.tactdict`,
/// atomically flip `dicts_active.json`, and run best-effort delayed GC.
pub fn install_or_update_pack_from_manifest(
    data_dir: &Path,
    pack: &DictSubscriptionPack,
) -> Result<ActivePackRecord, DictError> {
    let pack_id = sanitize_pack_id(&pack.id);
    let expected_sha = pack.sha256.trim().to_ascii_lowercase();
    if expected_sha.len() != 64 || !expected_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DictError::Updater(UpdaterError::InvalidSha256(
            pack.sha256.clone(),
        )));
    }

    let packs_dir = dict_packs_dir_in(data_dir);
    fs::create_dir_all(&packs_dir)?;

    let filename = immutable_pack_filename(&pack_id, &expected_sha);
    let final_path = packs_dir.join(&filename);

    let already_valid = if final_path.is_file() {
        sha256_file_hex(&final_path)
            .map(|h| h == expected_sha)
            .unwrap_or(false)
    } else {
        false
    };

    if !already_valid {
        download_file_verified_anonymous(&pack.download_url, &final_path, &expected_sha, |_| {})?;
    }

    let verified_entries = {
        let mmap = MmapDictV2::open(&final_path)?;
        mmap.header().lexicon_count
    };

    let active_path = dicts_active_path_in(data_dir);
    let mut active = load_active_dict_manifest(&active_path)?;
    let prev = active.packs.iter().find(|p| p.id == pack_id).cloned();

    let record = ActivePackRecord {
        id: pack_id.clone(),
        name: if pack.name.trim().is_empty() {
            pack_id.clone()
        } else {
            pack.name.trim().to_string()
        },
        category: if pack.category.trim().is_empty() {
            "topic".to_string()
        } else {
            pack.category.trim().to_string()
        },
        version: pack.version.clone(),
        updated_at: pack.updated_at.clone(),
        filename,
        sha256: expected_sha,
        entry_count: verified_entries.max(pack.entry_count),
        enabled: prev.as_ref().map(|p| p.enabled).unwrap_or(true),
        priority_bias: prev.as_ref().map(|p| p.priority_bias).unwrap_or(-1500),
        license: pack.license.clone(),
        source_url: Some(pack.download_url.clone()),
    };

    active.packs.retain(|p| p.id != pack_id);
    active.packs.push(record.clone());
    active.generation = active.generation.saturating_add(1);
    save_active_dict_manifest(&active_path, &active)?;

    let _ = gc_unused_packs(data_dir);
    Ok(record)
}

/// Import a local `.scel` (Sogou cell dict), `.dict.yaml`/`.yaml` (RIME), or `.txt`/`.tsv`
/// file into an immutable `TACTDICT v2` topic pack and activate it atomically.
pub fn import_local_dict_file(
    data_dir: &Path,
    source_path: &Path,
    custom_name: Option<&str>,
) -> Result<ActivePackRecord, DictError> {
    let raw_bytes = fs::read(source_path)?;
    let lower_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let (derived_name, entries) = if lower_name.ends_with(".scel") {
        let (info, entries) = parse_sogou_scel(&raw_bytes)?;
        let n = if info.name.trim().is_empty() {
            file_stem_or_default(source_path)
        } else {
            info.name
        };
        (n, entries)
    } else if lower_name.ends_with(".yaml") || lower_name.ends_with(".yml") {
        let text = String::from_utf8_lossy(&raw_bytes);
        (
            file_stem_or_default(source_path),
            parse_rime_dict_yaml(&text)?,
        )
    } else {
        let text = String::from_utf8_lossy(&raw_bytes);
        (
            file_stem_or_default(source_path),
            parse_plain_txt(&text, None, false)?,
        )
    };

    if entries.is_empty() {
        return Err(DictError::EmptyDictionary);
    }

    let display_name = custom_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&derived_name)
        .to_string();

    let mut builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1500);
    builder.add_entries(entries);
    let built_bytes = builder.build()?;

    let mut hasher = Sha256::new();
    hasher.update(&built_bytes);
    let sha_hex = hex::encode(hasher.finalize());

    let base_id = sanitize_pack_id(&file_stem_or_default(source_path));
    let pack_id = format!("local-{base_id}");
    let filename = immutable_pack_filename(&pack_id, &sha_hex);

    let packs_dir = dict_packs_dir_in(data_dir);
    fs::create_dir_all(&packs_dir)?;
    let final_path = packs_dir.join(&filename);
    if !final_path.is_file() {
        let tmp_path = packs_dir.join(format!("{filename}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, &built_bytes)?;
        fs::rename(&tmp_path, &final_path)?;
    }

    let entry_count = {
        let mmap = MmapDictV2::open(&final_path)?;
        mmap.header().lexicon_count
    };

    let active_path = dicts_active_path_in(data_dir);
    let mut active = load_active_dict_manifest(&active_path)?;
    let record = ActivePackRecord {
        id: pack_id.clone(),
        name: display_name,
        category: "local".to_string(),
        version: "local".to_string(),
        updated_at: String::new(),
        filename,
        sha256: sha_hex,
        entry_count,
        enabled: true,
        priority_bias: -1500,
        license: "Local Import".to_string(),
        source_url: None,
    };

    active.packs.retain(|p| p.id != pack_id);
    active.packs.push(record.clone());
    active.generation = active.generation.saturating_add(1);
    save_active_dict_manifest(&active_path, &active)?;

    let _ = gc_unused_packs(data_dir);
    Ok(record)
}

/// Enable or disable an installed topic pack and bump `dicts_active.json` generation atomically.
pub fn set_pack_enabled(
    data_dir: &Path,
    pack_id: &str,
    enabled: bool,
) -> Result<ActiveDictManifest, DictError> {
    let active_path = dicts_active_path_in(data_dir);
    let mut active = load_active_dict_manifest(&active_path)?;
    let target = active
        .packs
        .iter_mut()
        .find(|p| p.id == pack_id)
        .ok_or_else(|| DictError::PackNotFound(pack_id.to_string()))?;
    target.enabled = enabled;
    active.generation = active.generation.saturating_add(1);
    save_active_dict_manifest(&active_path, &active)?;
    Ok(active)
}

/// Adjust a topic pack's ranking bias (`-1500` low-interference vs `0` high-priority) atomically.
pub fn set_pack_priority_bias(
    data_dir: &Path,
    pack_id: &str,
    bias: i16,
) -> Result<ActiveDictManifest, DictError> {
    let active_path = dicts_active_path_in(data_dir);
    let mut active = load_active_dict_manifest(&active_path)?;
    let clamped = bias.clamp(
        tact_core::ime::config::MIN_LAYER_PRIORITY_BIAS as i16,
        tact_core::ime::config::MAX_LAYER_PRIORITY_BIAS as i16,
    );
    let target = active
        .packs
        .iter_mut()
        .find(|p| p.id == pack_id)
        .ok_or_else(|| DictError::PackNotFound(pack_id.to_string()))?;
    target.priority_bias = clamped;
    active = active.normalized();
    active.generation = active.generation.saturating_add(1);
    save_active_dict_manifest(&active_path, &active)?;
    Ok(active)
}

/// Remove a pack from `dicts_active.json` first and then best-effort delete any unreferenced files.
pub fn remove_pack(data_dir: &Path, pack_id: &str) -> Result<ActiveDictManifest, DictError> {
    let active_path = dicts_active_path_in(data_dir);
    let mut active = load_active_dict_manifest(&active_path)?;
    let before = active.packs.len();
    active.packs.retain(|p| p.id != pack_id);
    if active.packs.len() == before {
        return Err(DictError::PackNotFound(pack_id.to_string()));
    }
    active.generation = active.generation.saturating_add(1);
    save_active_dict_manifest(&active_path, &active)?;
    let _ = gc_unused_packs(data_dir);
    Ok(active)
}

/// Delete unreferenced `.tactdict` (or stale `.part`/`.tmp`) files in `dicts/packs/`,
/// silently ignoring any files currently locked by host processes holding read-only `mmap` handles.
pub fn gc_unused_packs(data_dir: &Path) -> usize {
    let packs_dir = dict_packs_dir_in(data_dir);
    if !packs_dir.is_dir() {
        return 0;
    }
    let active_path = dicts_active_path_in(data_dir);
    let keep: HashSet<String> = match load_active_dict_manifest(&active_path) {
        Ok(m) => m.packs.into_iter().map(|p| p.filename).collect(),
        Err(_) => return 0,
    };

    let Ok(entries) = fs::read_dir(&packs_dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !keep.contains(&name) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    let mut h = Sha256::new();
    h.update(&bytes);
    Ok(hex::encode(h.finalize()))
}

fn file_stem_or_default(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("custom-dict");
    name.strip_suffix(".dict.yaml")
        .or_else(|| path.file_stem().and_then(|s| s.to_str()))
        .unwrap_or("custom-dict")
        .to_string()
}
