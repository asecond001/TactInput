//! Pure-Rust offline lexicon parsers (RIME `.dict.yaml`, Sogou `.scel`, UTF-8 `.txt`)
//! and `TACTDICT v2` (`TACTDIC2`) compiler.
//!
//! 100% pure offline: zero networking dependencies.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::dict_v2::{
    compute_syllable_boundary_mask, prefix_bucket, DictLayerKind, BINARY_DICT_V2_MAGIC,
    BINARY_DICT_V2_VERSION, BUCKET_COUNT, BUCKET_TABLE_BYTES, FLAG_HAS_BIGRAM, FLAG_HAS_MIXED_EN,
    HEADER_V2_BYTES, KEY_MASK_ENGLISH, KEY_MASK_INITIALS, KEY_MASK_MIXED_EN, KEY_MASK_PINYIN,
    KEY_RECORD_BYTES, POSTING_RECORD_BYTES, SYL_MASK_INITIALS,
};
use super::ImeError;

/// Raw parsed dictionary entry prior to `TACTDICT v2` binary compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLexiconEntry {
    pub text: String,
    pub syllables: Vec<String>,
    pub weight: u32,
    pub is_english: bool,
    pub is_mixed_en: bool,
}

/// Raw Bigram co-occurrence edge `(prev_text, next_text, count)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBigramEntry {
    pub prev_text: String,
    pub next_text: String,
    pub count: u32,
}

/// Metadata extracted from a Sogou `.scel` cell dictionary header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScelInfo {
    pub name: String,
    pub category: String,
    pub description: String,
    pub example: String,
}

/// Normalize a single Pinyin syllable (lowercase, strip tone digits `1..=5`, map `u:`/`ü` -> `v`,
/// normalize `j/q/x/y + v` -> `ju/qu/xu/yu`).
pub fn normalize_pinyin_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.trim().chars().peekable();
    while let Some(c) = chars.next() {
        let mapped = match c {
            'ā' | 'á' | 'ǎ' | 'à' | 'Ā' | 'Á' | 'Ǎ' | 'À' => 'a',
            'ē' | 'é' | 'ě' | 'è' | 'Ē' | 'É' | 'Ě' | 'È' => 'e',
            'ī' | 'í' | 'ǐ' | 'ì' | 'Ī' | 'Í' | 'Ǐ' | 'Ì' => 'i',
            'ō' | 'ó' | 'ǒ' | 'ò' | 'Ō' | 'Ó' | 'Ǒ' | 'Ò' => 'o',
            'ū' | 'ú' | 'ǔ' | 'ù' | 'Ū' | 'Ú' | 'Ǔ' | 'Ù' => 'u',
            'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' | 'ü' | 'Ü' => 'v',
            'ń' | 'ň' | 'ǹ' | 'Ń' | 'Ň' | 'Ǹ' => 'n',
            'ḿ' | 'Ḿ' => 'm',
            'u' | 'U' if chars.peek() == Some(&':') => {
                chars.next();
                'v'
            }
            '1'..='5' => continue,
            ch if ch.is_ascii_alphabetic() => ch.to_ascii_lowercase(),
            _ => continue,
        };
        out.push(mapped);
    }

    if out.starts_with("jv")
        || out.starts_with("qv")
        || out.starts_with("xv")
        || out.starts_with("yv")
    {
        out = format!("{}u{}", &out[..1], &out[2..]);
    }
    out
}

/// Parse a standard RIME `.dict.yaml` string into [`RawLexiconEntry`] items.
pub fn parse_rime_dict_yaml(content: &str) -> Result<Vec<RawLexiconEntry>, ImeError> {
    let mut in_body = !content.contains("\n...") && !content.starts_with("...");
    let mut out = Vec::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if !in_body {
            if trimmed == "..." {
                in_body = true;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = raw_line.split('\t');
        let Some(text) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(code_raw) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let weight = parts
            .next()
            .and_then(|w| w.trim().trim_end_matches('%').parse::<u32>().ok())
            .unwrap_or(100);

        let syllables: Vec<String> = code_raw
            .split(|c: char| c.is_whitespace() || c == '\'' || c == '-')
            .map(normalize_pinyin_token)
            .filter(|s| !s.is_empty())
            .collect();
        if syllables.is_empty() {
            continue;
        }

        let has_ascii = text.chars().any(|c| c.is_ascii_alphabetic());
        let has_cjk = text.chars().any(is_cjk_char);
        let is_english = has_ascii && !has_cjk;
        let is_mixed_en = has_ascii && has_cjk;

        out.push(RawLexiconEntry {
            text: text.to_string(),
            syllables,
            weight,
            is_english,
            is_mixed_en,
        });
    }

    Ok(out)
}

/// Parse UTF-8 plain text word lists (`word\tpinyin\tweight`, `word\tpinyin`, `word pinyin weight`,
/// or pure Chinese word list annotated automatically via `char_pinyin_map`).
pub fn parse_plain_txt(
    content: &str,
    char_pinyin_map: Option<&HashMap<char, String>>,
    is_english_source: bool,
) -> Result<Vec<RawLexiconEntry>, ImeError> {
    let mut out = Vec::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if is_english_source {
            // Formats: `Word` or `Word\tweight` or `Word\tpinyin_key\tweight`
            let parts: Vec<&str> = trimmed.split('\t').collect();
            let (text, key, weight) = match parts.as_slice() {
                [w] => {
                    let key = ascii_alnum_key(w);
                    (*w, key, 500u32)
                }
                [w, second] => {
                    if let Ok(wt) = second.trim().parse::<u32>() {
                        (*w, ascii_alnum_key(w), wt)
                    } else {
                        (*w, ascii_alnum_key(second), 500u32)
                    }
                }
                [w, second, third, ..] => {
                    let wt = third.trim().parse::<u32>().unwrap_or(500);
                    let key = if second.trim().is_empty() {
                        ascii_alnum_key(w)
                    } else {
                        ascii_alnum_key(second)
                    };
                    (*w, key, wt)
                }
                _ => continue,
            };
            if text.is_empty() || key.is_empty() {
                continue;
            }
            let has_cjk = text.chars().any(is_cjk_char);
            out.push(RawLexiconEntry {
                text: text.to_string(),
                syllables: vec![key],
                weight,
                is_english: !has_cjk,
                is_mixed_en: has_cjk,
            });
            continue;
        }

        // Chinese / Mixed source: tab-separated or whitespace-separated
        if trimmed.contains('\t') {
            let parts: Vec<&str> = trimmed.split('\t').collect();
            let text = parts[0].trim();
            if text.is_empty() {
                continue;
            }
            let (syllables, weight) = if parts.len() >= 2 {
                let col1 = parts[1].trim();
                if let Ok(wt) = col1.parse::<u32>() {
                    // `text\tweight` without pinyin -> auto annotate
                    let Some(syls) = annotate_text_pinyin(text, char_pinyin_map) else {
                        continue;
                    };
                    (syls, wt)
                } else {
                    let has_ascii = text.chars().any(|c| c.is_ascii_alphabetic());
                    let has_cjk = text.chars().any(is_cjk_char);
                    let is_single_token_en = has_ascii
                        && !has_cjk
                        && !col1
                            .chars()
                            .any(|c| c.is_whitespace() || c == '\'' || c == '-');
                    let syls: Vec<String> = if is_single_token_en {
                        let key = ascii_alnum_key(col1);
                        if key.is_empty() {
                            Vec::new()
                        } else {
                            vec![key]
                        }
                    } else {
                        col1.split(|c: char| c.is_whitespace() || c == '\'' || c == '-')
                            .map(normalize_pinyin_token)
                            .filter(|s| !s.is_empty())
                            .collect()
                    };
                    let wt = parts
                        .get(2)
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .unwrap_or(200);
                    (syls, wt)
                }
            } else {
                let Some(syls) = annotate_text_pinyin(text, char_pinyin_map) else {
                    continue;
                };
                (syls, 200)
            };

            if syllables.is_empty() {
                continue;
            }
            let has_ascii = text.chars().any(|c| c.is_ascii_alphabetic());
            let has_cjk = text.chars().any(is_cjk_char);
            let multi_token = syllables.len() > 1;
            out.push(RawLexiconEntry {
                text: text.to_string(),
                syllables,
                weight,
                is_english: has_ascii && !has_cjk && !multi_token,
                is_mixed_en: has_ascii && (has_cjk || multi_token),
            });
        } else {
            // Single token or `word freq` without pinyin
            let mut ws = trimmed.split_whitespace();
            let Some(text) = ws.next() else { continue };
            let weight = ws.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(200);
            let Some(syllables) = annotate_text_pinyin(text, char_pinyin_map) else {
                continue;
            };
            let has_ascii = text.chars().any(|c| c.is_ascii_alphabetic());
            let has_cjk = text.chars().any(is_cjk_char);
            let multi_token = syllables.len() > 1;
            out.push(RawLexiconEntry {
                text: text.to_string(),
                syllables,
                weight,
                is_english: has_ascii && !has_cjk && !multi_token,
                is_mixed_en: has_ascii && (has_cjk || multi_token),
            });
        }
    }

    Ok(out)
}

/// Parse Bigram TSV/whitespace file (`prev_text\tnext_text\tcount`).
pub fn parse_bigram_tsv(content: &str) -> Result<Vec<RawBigramEntry>, ImeError> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let prev = parts[0].trim();
        let next = parts[1].trim();
        let Ok(count) = parts[2].trim().parse::<u32>() else {
            continue;
        };
        if !prev.is_empty() && !next.is_empty() && count > 0 {
            out.push(RawBigramEntry {
                prev_text: prev.to_string(),
                next_text: next.to_string(),
                count,
            });
        }
    }
    Ok(out)
}

/// Parse a Sogou Cell Dictionary (`.scel`) binary file purely in Rust (`ime-v2.md` §5 Phase E).
pub fn parse_sogou_scel(bytes: &[u8]) -> Result<(ScelInfo, Vec<RawLexiconEntry>), ImeError> {
    const SCEL_HEADER_MIN: usize = 0x2628;
    const PINYIN_TABLE_START: usize = 0x1540;
    const MAGIC_PREFIX: [u8; 4] = [0x40, 0x15, 0x00, 0x00];

    if bytes.len() < SCEL_HEADER_MIN || bytes[0..4] != MAGIC_PREFIX {
        return Err(ImeError::InvalidYaml(
            "invalid Sogou .scel binary header".to_string(),
        ));
    }

    let info = ScelInfo {
        name: decode_utf16le_nul(&bytes[0x0130..0x0338]),
        category: decode_utf16le_nul(&bytes[0x0338..0x0540]),
        description: decode_utf16le_nul(&bytes[0x0540..0x0D40]),
        example: decode_utf16le_nul(&bytes[0x0D40..0x1540]),
    };

    // Pinyin table section `[0x1540 .. 0x2628]`
    let mut pos = PINYIN_TABLE_START;
    // Skip optional 4-byte pinyin header marker `\x9D\x01\x00\x00` if present.
    if pos + 4 <= SCEL_HEADER_MIN && bytes[pos..pos + 4] == [0x9D, 0x01, 0x00, 0x00] {
        pos += 4;
    }

    let mut py_table: HashMap<u16, String> = HashMap::new();
    while pos + 4 <= SCEL_HEADER_MIN {
        let idx = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        let len = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        pos += 4;
        if len == 0 || pos + len > SCEL_HEADER_MIN {
            break;
        }
        let syl = decode_utf16le(&bytes[pos..pos + len]);
        let norm = normalize_pinyin_token(&syl);
        if !norm.is_empty() {
            py_table.insert(idx, norm);
        }
        pos += len;
    }

    // Word entries section `[0x2628 ..]`
    let mut entries = Vec::new();
    pos = SCEL_HEADER_MIN;
    while pos + 4 <= bytes.len() {
        let same_count = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        let py_idx_bytes_len = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        pos += 4;

        if same_count == 0
            || py_idx_bytes_len == 0
            || !py_idx_bytes_len.is_multiple_of(2)
            || pos + py_idx_bytes_len > bytes.len()
        {
            break;
        }

        let mut syllables = Vec::with_capacity(py_idx_bytes_len / 2);
        let mut valid_py = true;
        for chunk in bytes[pos..pos + py_idx_bytes_len].as_chunks::<2>().0 {
            let pid = u16::from_le_bytes([chunk[0], chunk[1]]);
            if let Some(syl) = py_table.get(&pid) {
                syllables.push(syl.clone());
            } else {
                valid_py = false;
                break;
            }
        }
        pos += py_idx_bytes_len;

        for _ in 0..same_count {
            if pos + 2 > bytes.len() {
                break;
            }
            let word_bytes_len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            pos += 2;
            if word_bytes_len == 0 || pos + word_bytes_len + 2 > bytes.len() {
                pos = bytes.len();
                break;
            }
            let word = decode_utf16le(&bytes[pos..pos + word_bytes_len]);
            pos += word_bytes_len;

            if pos + 2 > bytes.len() {
                break;
            }
            let ext_len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            pos += 2;
            if pos + ext_len > bytes.len() {
                break;
            }
            let freq = if ext_len >= 2 {
                u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as u32
            } else {
                100
            };
            pos += ext_len;

            let clean_word = word.trim();
            if valid_py && !clean_word.is_empty() && !syllables.is_empty() {
                let has_ascii = clean_word.chars().any(|c| c.is_ascii_alphabetic());
                let has_cjk = clean_word.chars().any(is_cjk_char);
                entries.push(RawLexiconEntry {
                    text: clean_word.to_string(),
                    syllables: syllables.clone(),
                    weight: freq.max(10),
                    is_english: has_ascii && !has_cjk,
                    is_mixed_en: has_ascii && has_cjk,
                });
            }
        }
    }

    if entries.is_empty() {
        return Err(ImeError::InvalidYaml(
            "Sogou .scel contained zero valid entries".to_string(),
        ));
    }

    Ok((info, entries))
}

/// Build a synthetic valid Sogou `.scel` binary file in memory (for unit/integration tests).
pub fn build_sogou_scel_for_test(name: &str, entries: &[(&str, &[&str], u16)]) -> Vec<u8> {
    let mut buf = vec![0u8; 0x2628];
    buf[0..12].copy_from_slice(&[
        0x40, 0x15, 0x00, 0x00, 0x44, 0x43, 0x53, 0x01, 0x01, 0x00, 0x00, 0x00,
    ]);
    write_utf16le_into(&mut buf[0x0130..0x0338], name);

    // Collect unique syllables into pinyin table.
    let mut py_map: HashMap<String, u16> = HashMap::new();
    let mut py_list: Vec<String> = Vec::new();
    for &(_, syls, _) in entries {
        for &s in syls {
            let norm = normalize_pinyin_token(s);
            if !py_map.contains_key(&norm) {
                let id = py_list.len() as u16;
                py_map.insert(norm.clone(), id);
                py_list.push(norm);
            }
        }
    }

    let mut pos = 0x1540;
    buf[pos..pos + 4].copy_from_slice(&[0x9D, 0x01, 0x00, 0x00]);
    pos += 4;
    for (idx, syl) in py_list.iter().enumerate() {
        let u16_bytes = encode_utf16le(syl);
        if pos + 4 + u16_bytes.len() > 0x2628 {
            break;
        }
        buf[pos..pos + 2].copy_from_slice(&(idx as u16).to_le_bytes());
        buf[pos + 2..pos + 4].copy_from_slice(&(u16_bytes.len() as u16).to_le_bytes());
        pos += 4;
        buf[pos..pos + u16_bytes.len()].copy_from_slice(&u16_bytes);
        pos += u16_bytes.len();
    }

    for &(word, syls, freq) in entries {
        buf.extend_from_slice(&1u16.to_le_bytes()); // same_count = 1
        buf.extend_from_slice(&((syls.len() * 2) as u16).to_le_bytes());
        for &s in syls {
            let id = py_map[&normalize_pinyin_token(s)];
            buf.extend_from_slice(&id.to_le_bytes());
        }
        let w_bytes = encode_utf16le(word);
        buf.extend_from_slice(&(w_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&w_bytes);
        buf.extend_from_slice(&12u16.to_le_bytes()); // ext_len = 12
        buf.extend_from_slice(&freq.to_le_bytes());
        buf.extend_from_slice(&[0u8; 10]);
    }

    buf
}

/// High-speed `TACTDICT v2` binary compiler (`RawLexiconEntry` + `RawBigramEntry` -> `Vec<u8>`).
pub struct BinaryDictV2Builder {
    layer_kind: DictLayerKind,
    priority_bias: i16,
    index_initials: bool,
    initials_min_weight: u32,
    entries: Vec<RawLexiconEntry>,
    bigrams: Vec<RawBigramEntry>,
}

impl BinaryDictV2Builder {
    pub fn new(layer_kind: DictLayerKind, priority_bias: i16) -> Self {
        Self {
            layer_kind,
            priority_bias,
            index_initials: layer_kind != DictLayerKind::BaseEn,
            initials_min_weight: 0,
            entries: Vec::new(),
            bigrams: Vec::new(),
        }
    }

    pub fn with_index_initials(mut self, enabled: bool) -> Self {
        self.index_initials = enabled;
        self
    }

    pub fn with_initials_min_weight(mut self, min_weight: u32) -> Self {
        self.initials_min_weight = min_weight;
        self
    }

    pub fn add_entries<I: IntoIterator<Item = RawLexiconEntry>>(&mut self, iter: I) {
        self.entries.extend(iter);
    }

    pub fn add_bigrams<I: IntoIterator<Item = RawBigramEntry>>(&mut self, iter: I) {
        self.bigrams.extend(iter);
    }

    /// Compile all added entries and bigrams into a `TACTDICT v2` byte buffer.
    pub fn build(&self) -> Result<Vec<u8>, ImeError> {
        #[derive(Clone)]
        struct PendingPosting {
            word_id: u32,
            text: String,
            unigram_q16: i16,
            syl_boundary_mask: u32,
        }

        // 1. Deduplicate primary (code, text, boundary_mask) keeping highest weight.
        let mut dedup_primary: HashMap<(String, String, u32), (u32, u16)> =
            HashMap::with_capacity(self.entries.len());
        let mut any_mixed_en = false;

        for e in &self.entries {
            if e.text.is_empty() || e.syllables.is_empty() {
                continue;
            }
            if e.is_mixed_en {
                any_mixed_en = true;
            }
            let code: String = if e.is_english {
                ascii_alnum_key(&e.syllables[0])
            } else {
                e.syllables.concat()
            };
            if code.is_empty() {
                continue;
            }
            let mask = if e.is_english {
                KEY_MASK_ENGLISH
            } else if e.is_mixed_en {
                KEY_MASK_PINYIN | KEY_MASK_MIXED_EN
            } else {
                KEY_MASK_PINYIN
            };
            let bmask = if e.is_english {
                0
            } else {
                compute_syllable_boundary_mask(&e.syllables)
            };
            let key = (code, e.text.clone(), bmask);
            match dedup_primary.get_mut(&key) {
                Some((w, m)) => {
                    if e.weight > *w {
                        *w = e.weight;
                    }
                    *m |= mask;
                }
                None => {
                    dedup_primary.insert(key, (e.weight, mask));
                }
            }
        }

        // Group postings by key code and assign stable word_ids (1-based) per unique text.
        let mut text_to_word_id: HashMap<String, u32> = HashMap::with_capacity(dedup_primary.len());
        let mut next_word_id = 1u32;

        let mut key_map: HashMap<String, (u16, Vec<PendingPosting>)> =
            HashMap::with_capacity(dedup_primary.len() / 2 + 16);

        for ((code, text, bmask), (weight, key_mask)) in dedup_primary {
            let word_id = *text_to_word_id.entry(text.clone()).or_insert_with(|| {
                let id = next_word_id;
                next_word_id = next_word_id.saturating_add(1);
                id
            });
            let unigram_q16 = quantize_unigram(weight);
            let entry = key_map
                .entry(code)
                .or_insert_with(|| (0, Vec::with_capacity(4)));
            entry.0 |= key_mask;
            entry.1.push(PendingPosting {
                word_id,
                text,
                unigram_q16,
                syl_boundary_mask: bmask,
            });
        }

        if self.index_initials {
            let mut dedup_initials: HashMap<String, HashMap<String, (u32, i16)>> = HashMap::new();
            for e in &self.entries {
                if e.is_english
                    || e.is_mixed_en
                    || e.weight < self.initials_min_weight
                    || e.syllables.len() < 2
                    || e.syllables.len() > 6
                {
                    continue;
                }
                let Some(&word_id) = text_to_word_id.get(&e.text) else {
                    continue;
                };
                let unigram_q16 = quantize_unigram(e.weight);
                let include_digraphs = e.weight >= 5_000 && e.syllables.len() <= 4;
                for init_code in collect_initials_codes(&e.syllables, include_digraphs) {
                    let text_map = dedup_initials.entry(init_code).or_default();
                    text_map
                        .entry(e.text.clone())
                        .and_modify(|(existing_id, existing_q16)| {
                            if unigram_q16 > *existing_q16 {
                                *existing_q16 = unigram_q16;
                                *existing_id = word_id;
                            }
                        })
                        .or_insert((word_id, unigram_q16));
                }
            }
            for (init_code, text_map) in dedup_initials {
                let mut items: Vec<(String, u32, i16)> = text_map
                    .into_iter()
                    .map(|(text, (word_id, q16))| (text, word_id, q16))
                    .collect();
                items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
                items.truncate(24);
                let entry = key_map
                    .entry(init_code)
                    .or_insert_with(|| (0, Vec::with_capacity(items.len())));
                entry.0 |= KEY_MASK_INITIALS;
                for (text, word_id, unigram_q16) in items {
                    if !entry.1.iter().any(|p| p.text == text) {
                        // Slightly discount pure abbreviation postings vs exact pinyin.
                        let disc_q16 = unigram_q16.saturating_sub(450);
                        entry.1.push(PendingPosting {
                            word_id,
                            text,
                            unigram_q16: disc_q16,
                            syl_boundary_mask: SYL_MASK_INITIALS,
                        });
                    }
                }
            }
        }

        // 2. Sort keys lexicographically & postings by unigram_q16 descending.
        let mut sorted_keys: Vec<(String, u16, Vec<PendingPosting>)> = key_map
            .into_iter()
            .map(|(code, (mask, mut postings))| {
                postings.sort_by(|a, b| {
                    b.unigram_q16
                        .cmp(&a.unigram_q16)
                        .then_with(|| a.text.cmp(&b.text))
                });
                (code, mask, postings)
            })
            .collect();
        sorted_keys.sort_by(|a, b| a.0.cmp(&b.0));

        // 3. Deduplicate & resolve Bigram edges.
        let mut bigram_dedup: HashMap<(u32, u32), i16> = HashMap::with_capacity(self.bigrams.len());
        for bg in &self.bigrams {
            let (Some(&prev_id), Some(&next_id)) = (
                text_to_word_id.get(&bg.prev_text),
                text_to_word_id.get(&bg.next_text),
            ) else {
                continue;
            };
            let score = quantize_bigram(bg.count);
            bigram_dedup
                .entry((prev_id, next_id))
                .and_modify(|s| {
                    if score > *s {
                        *s = score;
                    }
                })
                .or_insert(score);
        }
        let mut sorted_bigrams: Vec<(u32, u32, i16)> = bigram_dedup
            .into_iter()
            .map(|((p, n), s)| (p, n, s))
            .collect();
        sorted_bigrams.sort_by_key(|&(p, n, _)| (p, n));

        // 4. Build deduplicated UTF-8 string pool + section byte arrays.
        let mut pool = StringPoolBuilder::default();
        let mut bucket_counts = [0u32; BUCKET_COUNT];
        for (code, _, _) in &sorted_keys {
            bucket_counts[prefix_bucket(code)] += 1;
        }
        let mut bucket_offsets = [0u32; BUCKET_COUNT + 1];
        let mut acc = 0u32;
        for i in 0..BUCKET_COUNT {
            bucket_offsets[i] = acc;
            acc += bucket_counts[i];
        }
        bucket_offsets[BUCKET_COUNT] = acc;

        let mut key_records_bytes = Vec::with_capacity(sorted_keys.len() * KEY_RECORD_BYTES);
        let mut postings_bytes = Vec::with_capacity(sorted_keys.len() * 2 * POSTING_RECORD_BYTES);
        let mut total_postings = 0u32;

        for (code, key_mask, postings) in &sorted_keys {
            let (code_off, code_len) = pool.intern(code)?;
            let posting_start = total_postings;
            let posting_cnt = postings.len() as u32;
            total_postings = total_postings
                .checked_add(posting_cnt)
                .ok_or(ImeError::CorruptedBinaryDict)?;

            key_records_bytes.extend_from_slice(&code_off.to_le_bytes());
            key_records_bytes.extend_from_slice(&code_len.to_le_bytes());
            key_records_bytes.extend_from_slice(&key_mask.to_le_bytes());
            key_records_bytes.extend_from_slice(&posting_start.to_le_bytes());
            key_records_bytes.extend_from_slice(&posting_cnt.to_le_bytes());

            for p in postings {
                let (text_off, text_len) = pool.intern(&p.text)?;
                postings_bytes.extend_from_slice(&p.word_id.to_le_bytes());
                postings_bytes.extend_from_slice(&text_off.to_le_bytes());
                postings_bytes.extend_from_slice(&text_len.to_le_bytes());
                postings_bytes.extend_from_slice(&p.unigram_q16.to_le_bytes());
                postings_bytes.extend_from_slice(&p.syl_boundary_mask.to_le_bytes());
            }
        }

        let mut bigram_bytes = Vec::with_capacity(sorted_bigrams.len() * 12);
        for (prev_id, next_id, cond_prob_q16) in &sorted_bigrams {
            bigram_bytes.extend_from_slice(&prev_id.to_le_bytes());
            bigram_bytes.extend_from_slice(&next_id.to_le_bytes());
            bigram_bytes.extend_from_slice(&cond_prob_q16.to_le_bytes());
            bigram_bytes.extend_from_slice(&0u16.to_le_bytes());
        }

        let key_index_off = HEADER_V2_BYTES as u64;
        let postings_off =
            key_index_off + BUCKET_TABLE_BYTES as u64 + key_records_bytes.len() as u64;
        let bigram_off = postings_off + postings_bytes.len() as u64;
        let string_pool_off = bigram_off + bigram_bytes.len() as u64;

        let mut flags = 0u8;
        if !sorted_bigrams.is_empty() {
            flags |= FLAG_HAS_BIGRAM;
        }
        if any_mixed_en || self.layer_kind == DictLayerKind::BaseEn {
            flags |= FLAG_HAS_MIXED_EN;
        }

        let mut out = Vec::with_capacity(string_pool_off as usize + pool.bytes.len());
        out.extend_from_slice(&BINARY_DICT_V2_MAGIC);
        out.extend_from_slice(&BINARY_DICT_V2_VERSION.to_le_bytes());
        out.push(self.layer_kind as u8);
        out.push(flags);
        out.extend_from_slice(&self.priority_bias.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&total_postings.to_le_bytes());
        out.extend_from_slice(&(sorted_keys.len() as u32).to_le_bytes());
        out.extend_from_slice(&(sorted_bigrams.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&key_index_off.to_le_bytes());
        out.extend_from_slice(&postings_off.to_le_bytes());
        out.extend_from_slice(&bigram_off.to_le_bytes());
        out.extend_from_slice(&string_pool_off.to_le_bytes());

        for off in bucket_offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&key_records_bytes);
        out.extend_from_slice(&postings_bytes);
        out.extend_from_slice(&bigram_bytes);
        out.extend_from_slice(&pool.bytes);

        Ok(out)
    }

    pub fn write_to_file(&self, path: impl AsRef<Path>) -> Result<(), ImeError> {
        let bytes = self.build()?;
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(path, bytes)?;
        Ok(())
    }
}

#[derive(Default)]
struct StringPoolBuilder {
    bytes: Vec<u8>,
    interned: HashMap<String, (u32, u16)>,
}

impl StringPoolBuilder {
    fn intern(&mut self, s: &str) -> Result<(u32, u16), ImeError> {
        if let Some(&pair) = self.interned.get(s) {
            return Ok(pair);
        }
        let off = u32::try_from(self.bytes.len()).map_err(|_| ImeError::CorruptedBinaryDict)?;
        let len = u16::try_from(s.len()).map_err(|_| ImeError::CorruptedBinaryDict)?;
        self.bytes.extend_from_slice(s.as_bytes());
        self.interned.insert(s.to_string(), (off, len));
        Ok((off, len))
    }
}

fn quantize_unigram(weight: u32) -> i16 {
    let w = (weight as f64).max(1.0);
    let q = (w.ln() * 512.0).round() as i32;
    q.clamp(-28_000, 28_000) as i16
}

fn quantize_bigram(count: u32) -> i16 {
    let c = (count as f64).max(1.0);
    let q = (c.ln() * 340.0).round() as i32;
    q.clamp(1, 5_000) as i16
}

/// Extract lowercase ASCII alphanumeric key (`"Wi-Fi"` -> `"wifi"`, `"VS Code"` -> `"vscode"`).
pub fn ascii_alnum_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Collect single-letter initials and optional `zh`/`ch`/`sh` digraph initial variants
/// (for 1..=2 digraph syllables, keeping total code length `<= 6`).
pub(crate) fn collect_initials_codes(syllables: &[String], include_digraphs: bool) -> Vec<String> {
    if syllables.len() < 2 {
        return Vec::new();
    }
    let single: String = syllables.iter().filter_map(|s| s.chars().next()).collect();
    if single.len() < 2 {
        return Vec::new();
    }
    let mut codes = vec![single];
    if !include_digraphs {
        return codes;
    }

    let digraph_count = syllables
        .iter()
        .filter(|s| s.starts_with("zh") || s.starts_with("ch") || s.starts_with("sh"))
        .count();
    if digraph_count == 0 || digraph_count > 2 {
        return codes;
    }

    let mut variants: Vec<String> = vec![String::new()];
    for syl in syllables {
        let first = match syl.get(..1) {
            Some(c) => c,
            None => continue,
        };
        let has_digraph = syl.starts_with("zh") || syl.starts_with("ch") || syl.starts_with("sh");
        if has_digraph {
            let dig = &syl[..2];
            let mut next = Vec::with_capacity(variants.len() * 2);
            for v in &variants {
                if v.len() + first.len() <= 6 {
                    next.push(format!("{v}{first}"));
                }
                if v.len() + dig.len() <= 6 {
                    next.push(format!("{v}{dig}"));
                }
            }
            variants = next;
        } else {
            for v in &mut variants {
                v.push_str(first);
            }
            variants.retain(|v| v.len() <= 6);
        }
    }
    for v in variants {
        if v.len() >= 2 && !codes.contains(&v) {
            codes.push(v);
        }
    }
    codes
}

pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0xF900..=0xFAFF
    )
}

fn annotate_text_pinyin(
    text: &str,
    char_map: Option<&HashMap<char, String>>,
) -> Option<Vec<String>> {
    let map = char_map?;
    let mut syls = Vec::new();
    let mut ascii_buf = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            ascii_buf.push(ch.to_ascii_lowercase());
        } else {
            if !ascii_buf.is_empty() {
                syls.push(std::mem::take(&mut ascii_buf));
            }
            let py = map.get(&ch)?;
            let norm = normalize_pinyin_token(py);
            if !norm.is_empty() {
                syls.push(norm);
            } else {
                return None;
            }
        }
    }
    if !ascii_buf.is_empty() {
        syls.push(ascii_buf);
    }
    if syls.is_empty() {
        None
    } else {
        Some(syls)
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16le_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for c in bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes([c[0], c[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units).trim().to_string()
}

fn encode_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn write_utf16le_into(dst: &mut [u8], s: &str) {
    let encoded = encode_utf16le(s);
    let n = encoded.len().min(dst.len());
    dst[..n].copy_from_slice(&encoded[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::dict_v2::MmapDictV2;
    use std::sync::Arc;

    #[test]
    fn english_keys_preserve_digits_and_skip_mixed_en_initials() {
        let en_raw = parse_plain_txt("K8s\tk8s\t200000\nB2B\tb2b\t190000\n", None, true).unwrap();
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries(en_raw);
        let en = MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap();
        assert_eq!(en.lookup_exact("k8s")[0].text, "K8s");
        assert!(en.lookup_exact("ks").is_empty());
        assert_eq!(en.lookup_exact("b2b")[0].text, "B2B");
        assert!(en.lookup_exact("bb").is_empty());

        let zh_raw =
            parse_plain_txt("5G\twu g\t250000\n我国\two guo\t40000\n", None, false).unwrap();
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries(zh_raw);
        let zh = MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap();
        let wg_hits = zh.lookup_initials_filtered("wg", 8);
        assert_eq!(wg_hits.len(), 1);
        assert_eq!(wg_hits[0].text, "我国");
    }

    #[test]
    fn initials_weight_floor_and_non_adjacent_dedup_with_digraphs() {
        let mut b =
            BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0).with_initials_min_weight(300);
        b.add_entries([
            RawLexiconEntry {
                text: "生僻".into(),
                syllables: vec!["sheng".into(), "pi".into()],
                weight: 100,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中国".into(),
                syllables: vec!["zhong".into(), "guo".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "什么".into(),
                syllables: vec!["shen".into(), "me".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世界".into(),
                syllables: vec!["shi".into(), "jie".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "测试".into(),
                syllables: vec!["ce".into(), "shi".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "城市".into(),
                syllables: vec!["cheng".into(), "shi".into()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "测试".into(),
                syllables: vec!["ce".into(), "shi".into()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        for i in 0..24u32 {
            b.add_entries([RawLexiconEntry {
                text: format!("词{i:02}"),
                syllables: vec!["ce".into(), "shi".into()],
                weight: 170_000 - i * 100,
                is_english: false,
                is_mixed_en: false,
            }]);
        }
        let dict = MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap();
        assert!(dict.lookup_initials_filtered("sp", 8).is_empty());
        assert_eq!(dict.lookup_initials_filtered("zhg", 4)[0].text, "中国");
        assert_eq!(dict.lookup_initials_filtered("shm", 4)[0].text, "什么");
        assert_eq!(dict.lookup_initials_filtered("shj", 4)[0].text, "世界");
        assert_eq!(dict.lookup_initials_filtered("csh", 4)[0].text, "城市");
        assert_eq!(dict.lookup_initials_filtered("chsh", 4)[0].text, "城市");
        let cs = dict.lookup_initials_filtered("cs", 30);
        assert_eq!(cs[0].text, "城市");
        assert_eq!(cs[1].text, "测试");
        assert_eq!(cs.iter().filter(|p| p.text == "测试").count(), 1);
    }

    #[test]
    fn topic_pack_txt_preserves_alnum_english_keys_alongside_chinese() {
        let content = "\
RTX4090\trtx4090\t200000
CS2\tcs2\t180000
雷电将军\tlei dian jiang jun\t30000
";
        let entries = parse_plain_txt(content, None, false).unwrap();
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        builder.add_entries(entries);
        let dict = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();

        assert_eq!(dict.lookup_exact_en("rtx4090", 4)[0].text, "RTX4090");
        assert_eq!(dict.lookup_exact_en("cs2", 4)[0].text, "CS2");
        assert_eq!(
            dict.lookup_exact_filtered("leidianjiangjun", 0, false, 4)[0].text,
            "雷电将军"
        );
    }
}
