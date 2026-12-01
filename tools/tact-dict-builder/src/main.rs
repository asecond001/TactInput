//! Pure-offline CLI tool for compiling RIME `.dict.yaml`, Sogou `.scel`, and UTF-8
//! lexicons into `TACTDICT v2` (`*.tactdict`) mmap dictionaries and `dict-manifest.json`.

use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tact_core::ime::compiler::{
    parse_bigram_tsv, parse_plain_txt, parse_rime_dict_yaml, parse_sogou_scel, BinaryDictV2Builder,
    RawLexiconEntry,
};
use tact_core::ime::config::{
    ActivePackRecord, BuiltinDictManifest, DictSubscriptionManifest, DictSubscriptionPack,
};
use tact_core::ime::dict_v2::{DictLayerKind, MmapDictV2};

#[derive(Debug, Parser)]
#[command(
    name = "tact-dict-builder",
    version,
    about = "TactInput offline TACTDICT v2 dictionary compiler & manifest generator"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum KindArg {
    BaseZh,
    BaseEn,
    Topic,
}

impl From<KindArg> for DictLayerKind {
    fn from(v: KindArg) -> Self {
        match v {
            KindArg::BaseZh => Self::BaseZh,
            KindArg::BaseEn => Self::BaseEn,
            KindArg::Topic => Self::TopicPack,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Compile one or more .dict.yaml / .scel / .txt inputs into a TACTDICT v2 file.
    Compile {
        /// Input lexicon files (.dict.yaml, .scel, or .txt).
        #[arg(long = "input", required = true)]
        inputs: Vec<PathBuf>,
        /// Optional bigram TSV file (`prev\tnext\tcount`).
        #[arg(long)]
        bigram: Option<PathBuf>,
        /// Optional character-to-pinyin TSV/txt map for annotating pinyin-less word lists.
        #[arg(long)]
        char_map: Option<PathBuf>,
        /// Dictionary layer kind.
        #[arg(long, value_enum, default_value_t = KindArg::Topic)]
        kind: KindArg,
        /// Default Q16 priority bias (defaults to `0` for base, `-1500` for topic packs).
        #[arg(long, allow_hyphen_values = true)]
        bias: Option<i16>,
        /// Output `.tactdict` file path.
        #[arg(long)]
        output: PathBuf,
    },
    /// Generate `dict-manifest.json` for a directory of `.tactdict` packs.
    BuildManifest {
        /// Directory containing compiled `*.tactdict` packs.
        #[arg(long)]
        dir: PathBuf,
        /// Base download URL prefix (e.g. `https://github.com/owner/repo/releases/download/dicts-2026`).
        #[arg(long)]
        base_url: String,
        /// Output JSON manifest file path.
        #[arg(long)]
        out: PathBuf,
        /// Optional metadata overrides JSON array (`[{"id": "...", "name": "...", "category": "...", "license": "..."}]`).
        #[arg(long)]
        meta: Option<PathBuf>,
        /// Optional pack version string (defaults to YYYY.MM.DD).
        #[arg(long)]
        pack_version: Option<String>,
        /// Optional output path for bundled `builtin_manifest.json` (`BuiltinDictManifest`).
        #[arg(long)]
        builtin_out: Option<PathBuf>,
    },
    /// Inspect header statistics and optionally run a test query on a `.tactdict` file.
    Inspect {
        path: PathBuf,
        #[arg(long)]
        query: Option<String>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
struct PackMetaOverride {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    priority_bias: Option<i16>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.cmd {
        Commands::Compile {
            inputs,
            bigram,
            char_map,
            kind,
            bias,
            output,
        } => {
            let effective_bias = bias.unwrap_or(match kind {
                KindArg::Topic => -1500,
                KindArg::BaseZh | KindArg::BaseEn => 0,
            });
            cmd_compile(
                &inputs,
                bigram.as_deref(),
                char_map.as_deref(),
                kind,
                effective_bias,
                &output,
            )?
        }
        Commands::BuildManifest {
            dir,
            base_url,
            out,
            meta,
            pack_version,
            builtin_out,
        } => cmd_build_manifest(
            &dir,
            &base_url,
            &out,
            meta.as_deref(),
            pack_version.as_deref(),
            builtin_out.as_deref(),
        )?,
        Commands::Inspect { path, query } => cmd_inspect(&path, query.as_deref())?,
    }
    Ok(())
}

fn cmd_compile(
    inputs: &[PathBuf],
    bigram: Option<&Path>,
    char_map_path: Option<&Path>,
    kind: KindArg,
    bias: i16,
    output: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let layer_kind: DictLayerKind = kind.into();
    let char_map = if let Some(path) = char_map_path {
        Some(load_char_map(path)?)
    } else {
        None
    };

    let mut builder = BinaryDictV2Builder::new(layer_kind, bias);
    if layer_kind == DictLayerKind::BaseZh {
        builder = builder.with_initials_min_weight(300);
    }
    let mut total_raw = 0usize;

    for input in inputs {
        let lower_name = input
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let parsed: Vec<RawLexiconEntry> = if lower_name.ends_with(".scel") {
            let bytes = fs::read(input)?;
            let (_info, entries) = parse_sogou_scel(&bytes)?;
            entries
        } else if lower_name.ends_with(".yaml") || lower_name.ends_with(".yml") {
            let text = fs::read_to_string(input)?;
            parse_rime_dict_yaml(&text)?
        } else {
            let text = fs::read_to_string(input)?;
            parse_plain_txt(&text, char_map.as_ref(), matches!(kind, KindArg::BaseEn))?
        };
        total_raw += parsed.len();
        builder.add_entries(parsed);
    }

    if let Some(bg_path) = bigram {
        let text = fs::read_to_string(bg_path)?;
        let bgs = parse_bigram_tsv(&text)?;
        builder.add_bigrams(bgs);
    }

    builder.write_to_file(output)?;
    let mapped = MmapDictV2::open(output)?;
    let hdr = mapped.header();
    println!(
        "COMPILED {} | raw={} lexicon={} keys={} bigrams={} bytes={}",
        output.display(),
        total_raw,
        hdr.lexicon_count,
        hdr.key_count,
        hdr.bigram_count,
        fs::metadata(output)?.len()
    );
    Ok(())
}

fn cmd_build_manifest(
    dir: &Path,
    base_url: &str,
    out: &Path,
    meta_path: Option<&Path>,
    pack_version: Option<&str>,
    builtin_out: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut overrides: HashMap<String, PackMetaOverride> = HashMap::new();
    if let Some(mp) = meta_path {
        let raw = fs::read_to_string(mp)?;
        let list: Vec<PackMetaOverride> = serde_json::from_str(&raw)?;
        for item in list {
            overrides.insert(item.id.clone(), item);
        }
    }

    let now_iso = format_utc_rfc3339(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    );
    let ver = pack_version
        .map(|s| s.to_string())
        .unwrap_or_else(|| now_iso[..10].replace('-', "."));
    let base_trimmed = base_url.trim_end_matches('/');

    let mut packs = Vec::new();
    let mut builtin_packs = Vec::new();
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("tactdict"))
        })
        .collect();
    files.sort();

    for path in files {
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("pack.tactdict")
            .to_string();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("pack")
            .to_string();
        let id = stem.split('_').next().unwrap_or(&stem).to_string();
        let bytes = fs::read(&path)?;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let dict = MmapDictV2::open(&path)?;
        let hdr = dict.header();
        let ov = overrides.get(&id);
        let name = ov
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| id.clone());
        let category = ov
            .and_then(|o| o.category.clone())
            .unwrap_or_else(|| "community".to_string());
        let license = ov
            .and_then(|o| o.license.clone())
            .unwrap_or_else(|| "CC-BY-SA-4.0".to_string());
        let download_url = format!("{base_trimmed}/{filename}");
        let priority_bias = ov
            .and_then(|o| o.priority_bias)
            .unwrap_or(hdr.priority_bias);

        packs.push(DictSubscriptionPack {
            id: id.clone(),
            name: name.clone(),
            category: category.clone(),
            version: ver.clone(),
            updated_at: now_iso.clone(),
            download_url: download_url.clone(),
            sha256: sha256.clone(),
            size_bytes: bytes.len() as u64,
            entry_count: hdr.lexicon_count,
            license: license.clone(),
        });

        builtin_packs.push(ActivePackRecord {
            id,
            name,
            category,
            version: ver.clone(),
            updated_at: now_iso.clone(),
            filename,
            sha256,
            entry_count: hdr.lexicon_count,
            enabled: true,
            priority_bias,
            license,
            source_url: Some(download_url),
        });
    }

    let manifest = DictSubscriptionManifest {
        schema_version: 1,
        generated_at: now_iso,
        packs,
    };
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(out, serde_json::to_string_pretty(&manifest)?)?;
    println!(
        "MANIFEST {} ({} packs)",
        out.display(),
        manifest.packs.len()
    );

    if let Some(builtin_path) = builtin_out {
        if let Some(parent) = builtin_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let builtin_manifest = BuiltinDictManifest {
            schema_version: 1,
            packs: builtin_packs,
        };
        fs::write(
            builtin_path,
            serde_json::to_string_pretty(&builtin_manifest)?,
        )?;
        println!(
            "BUILTIN_MANIFEST {} ({} packs)",
            builtin_path.display(),
            builtin_manifest.packs.len()
        );
    }
    Ok(())
}

fn cmd_inspect(path: &Path, query: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let dict = MmapDictV2::open(path)?;
    let hdr = dict.header();
    println!(
        "TACTDICT v{} | kind={:?} bias={} lexicon={} keys={} bigrams={}",
        hdr.version,
        hdr.layer_kind,
        hdr.priority_bias,
        hdr.lexicon_count,
        hdr.key_count,
        hdr.bigram_count
    );
    if let Some(q) = query {
        let hits = dict.lookup_exact(q);
        println!("Query '{q}': {} exact hit(s)", hits.len());
        for (idx, h) in hits.iter().take(15).enumerate() {
            println!(
                "  #{}: {} (id={}, q16={}, bmask={:#x})",
                idx + 1,
                h.text,
                h.word_id,
                h.unigram_q16,
                h.syl_boundary_mask
            );
        }
    }
    Ok(())
}

fn load_char_map(path: &Path) -> Result<HashMap<char, String>, Box<dyn std::error::Error>> {
    let raw = fs::read_to_string(path)?;
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let Some(ch_str) = parts.next() else { continue };
        let Some(py) = parts.next() else { continue };
        let mut chars = ch_str.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            map.entry(ch).or_insert_with(|| py.trim().to_string());
        }
    }
    Ok(map)
}

fn format_utc_rfc3339(unix_secs: u64) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cli_compiles_yaml_and_builds_manifest() {
        let dir = tempdir().unwrap();
        let yaml_path = dir.path().join("sample.dict.yaml");
        fs::write(
            &yaml_path,
            "---\nname: test\n...\n你好\tni hao\t10000\n两个\tliang ge\t10000\n",
        )
        .unwrap();
        let out_dict = dir.path().join("sample_12345678.tactdict");
        cmd_compile(&[yaml_path], None, None, KindArg::Topic, -1500, &out_dict).unwrap();
        assert!(out_dict.is_file());

        let meta_path = dir.path().join("meta.json");
        fs::write(
            &meta_path,
            r#"[{"id": "sample", "name": "Sample Pack", "category": "test", "license": "MIT", "priority_bias": -1000}]"#,
        )
        .unwrap();
        let manifest_out = dir.path().join("dict-manifest.json");
        let builtin_out = dir.path().join("builtin_manifest.json");
        cmd_build_manifest(
            dir.path(),
            "https://example.invalid/dicts",
            &manifest_out,
            Some(&meta_path),
            Some("2026.11.30"),
            Some(&builtin_out),
        )
        .unwrap();
        let manifest: DictSubscriptionManifest =
            serde_json::from_str(&fs::read_to_string(&manifest_out).unwrap()).unwrap();
        assert_eq!(manifest.packs.len(), 1);
        assert_eq!(manifest.packs[0].id, "sample");
        assert_eq!(manifest.packs[0].entry_count, 4); // 2 exact + 2 initials

        let builtin: BuiltinDictManifest =
            serde_json::from_str(&fs::read_to_string(&builtin_out).unwrap()).unwrap();
        assert_eq!(builtin.packs.len(), 1);
        assert_eq!(builtin.packs[0].id, "sample");
        assert_eq!(builtin.packs[0].name, "Sample Pack");
        assert_eq!(builtin.packs[0].priority_bias, -1000);
        assert!(builtin.packs[0].enabled);
    }
}
