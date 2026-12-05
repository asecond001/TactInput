//! Pure-Rust offline Pinyin input engine (V2) & backward-compatible RIME/mmap stack.
//!
//! 100% pure offline: zero networking dependencies.

pub mod compiler;
pub mod config;
pub mod context;
pub mod decoder;
pub mod dict_v2;
pub mod engine;
pub mod fuzzy;
pub mod glide;
pub mod mixed_en;
pub mod punctuation;
pub mod script_conv;
mod script_tables;
pub mod syllable;
pub mod user_dict;

use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use thiserror::Error;

pub use compiler::{
    build_sogou_scel_for_test, normalize_pinyin_token, parse_bigram_tsv, parse_plain_txt,
    parse_rime_dict_yaml, parse_sogou_scel, BinaryDictV2Builder, RawBigramEntry, RawLexiconEntry,
    ScelInfo,
};
pub use config::{
    compare_pack_versions, ActiveDictManifest, ActivePackRecord, BuiltinDictManifest,
    CandidateOrientation, CandidateTheme, CandidateUiConfig, ChineseScriptMode,
    DictSubscriptionManifest, DictSubscriptionPack, FuzzyPinyinConfig, ImeConfig, MixedEnConfig,
    PunctuationConfig, ShiftToggleMode, BUILTIN_MANIFEST_FILENAME,
};
pub use context::{
    SessionContextTracker, MAX_CACHE_BOOST_Q16, MAX_TOPIC_AFFINITY_BOOST_Q16, SESSION_CACHE_TTL_MS,
    SESSION_RECENT_CAP,
};
pub use decoder::{DecodeContext, DecodedCandidate, SentenceDecoder};
pub use dict_v2::{
    compute_syllable_boundary_mask, DictLayer, DictLayerKind, DictV2Header, LayeredDictionary,
    MmapDictV2, PostingView, BINARY_DICT_V2_MAGIC, BINARY_DICT_V2_VERSION,
};
pub use engine::{
    load_layered_dict_or_builtin, CandidateCommitOutcome, CommittedSegment, ImeCommitRecord,
    PinyinEngineV2,
};
pub use fuzzy::expand_fuzzy_syllables;
pub use glide::{decode_glide_trajectory, GlideDecodeOutcome};
pub use mixed_en::{apply_zh_en_spacing, InlineEnglishState, MixedEnResolver};
pub use punctuation::{PunctuationMapper, QuotePairState};
pub use script_conv::{
    contains_traditional_only_char, is_traditional_only_char, simplified_to_traditional,
    traditional_to_simplified,
};
pub use syllable::{has_complete_pinyin_parse, is_valid_pinyin_syllable, SyllableLattice};
pub use user_dict::{UserBigramEntry, UserDictDelta, UserDictStore, UserWordEntry};

/// Backward-compatible alias: `PinyinEngine` now points directly to `PinyinEngineV2`.
pub type PinyinEngine = PinyinEngineV2;

/// Magic header for legacy TactInput mmap-friendly binary dictionaries (`v1`).
pub const BINARY_DICT_MAGIC: [u8; 8] = *b"TACTDICT";
/// Legacy binary dictionary format version.
pub const BINARY_DICT_VERSION: u16 = 1;

/// Errors returned by dictionary loaders and IME operations.
#[derive(Debug, Error)]
pub enum ImeError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid binary dictionary magic header")]
    InvalidBinaryMagic,
    #[error("unsupported binary dictionary version: {0}")]
    UnsupportedBinaryVersion(u16),
    #[error("corrupted binary dictionary data")]
    CorruptedBinaryDict,
    #[error("invalid RIME YAML schema or dictionary: {0}")]
    InvalidYaml(String),
}

/// Active input mode (Chinese Pinyin composition vs English pass-through).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

/// Logical keyboard key code processed by an [`InputEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum KeyCode {
    Char(char),
    Backspace,
    Space,
    Enter,
    Escape,
    PageUp,
    PageDown,
    Left,
    Right,
    Home,
    End,
    Delete,
    ShiftToggle,
    TogglePunctuation,
}

/// Key press input delivered by a platform IME shell (Windows TSF, iOS, Android, macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl KeyEvent {
    pub fn char_key(ch: char) -> Self {
        Self {
            code: KeyCode::Char(ch),
            shift: ch.is_ascii_uppercase(),
            ctrl: false,
            alt: false,
        }
    }

    pub fn simple(code: KeyCode) -> Self {
        Self {
            code,
            shift: false,
            ctrl: false,
            alt: false,
        }
    }
}

/// A single candidate presented to the user in the candidate bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub text: String,
    pub pinyin: String,
    pub comment: Option<String>,
    pub weight: u32,
}

/// Snapshot of the current IME composition state for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputContext {
    pub mode: InputMode,
    pub preedit: String,
    pub segmented_preedit: String,
    /// Caret offset expressed as a UTF-8 byte index inside `preedit`.
    pub caret_pos: usize,
    pub candidates: Vec<Candidate>,
    pub page_index: usize,
    pub total_pages: usize,
    pub has_next_page: bool,
    pub has_prev_page: bool,
}

/// Result of feeding a [`KeyEvent`] into an [`InputEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessResult {
    /// Whether the IME consumed the key (if `false`, the host app should process it).
    pub handled: bool,
    /// Text ready to be committed directly to the host editor (e.g. via TSF `ITfInsertAtSelection`).
    pub committed: Option<String>,
    /// Whether preedit or candidate UI should be re-rendered.
    pub context_changed: bool,
}

/// Common trait for TactInput offline input method engines (pure-Rust Pinyin or `librime` FFI).
pub trait InputEngine: Send {
    fn schema_id(&self) -> &str;
    fn mode(&self) -> InputMode;
    fn set_mode(&mut self, mode: InputMode);
    fn toggle_mode(&mut self) -> InputMode {
        let next = match self.mode() {
            InputMode::Chinese => InputMode::English,
            InputMode::English => InputMode::Chinese,
        };
        self.set_mode(next);
        next
    }
    fn process_key(&mut self, key: KeyEvent) -> ProcessResult;
    fn context(&self) -> InputContext;
    fn commit_candidate(&mut self, index_on_page: usize) -> Option<String>;
    fn next_page(&mut self) -> bool;
    fn prev_page(&mut self) -> bool;
    fn reset(&mut self);
}

/// Optional FFI backend trait allowing native `librime` C libraries to plug in cleanly
/// without introducing any compile-time C dependency into the pure-Rust core.
pub trait RimeFfiBackend: Send {
    fn schema_id(&self) -> &str;
    fn process_raw_key(&mut self, key: KeyEvent) -> ProcessResult;
    fn current_context(&self) -> InputContext;
    fn select_candidate_on_page(&mut self, index: usize) -> Option<String>;
    fn flip_page(&mut self, backward: bool) -> bool;
    fn clear_composition(&mut self);
    fn get_ascii_mode(&self) -> bool;
    fn set_ascii_mode(&mut self, ascii: bool);
}

/// Adapter wrapping any native [`RimeFfiBackend`] behind TactInput's [`InputEngine`] trait.
pub struct LibrimeEngine<B: RimeFfiBackend> {
    backend: B,
}

impl<B: RimeFfiBackend> LibrimeEngine<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }
}

impl<B: RimeFfiBackend> InputEngine for LibrimeEngine<B> {
    fn schema_id(&self) -> &str {
        self.backend.schema_id()
    }

    fn mode(&self) -> InputMode {
        if self.backend.get_ascii_mode() {
            InputMode::English
        } else {
            InputMode::Chinese
        }
    }

    fn set_mode(&mut self, mode: InputMode) {
        self.backend.set_ascii_mode(mode == InputMode::English);
    }

    fn process_key(&mut self, key: KeyEvent) -> ProcessResult {
        self.backend.process_raw_key(key)
    }

    fn context(&self) -> InputContext {
        self.backend.current_context()
    }

    fn commit_candidate(&mut self, index_on_page: usize) -> Option<String> {
        self.backend.select_candidate_on_page(index_on_page)
    }

    fn next_page(&mut self) -> bool {
        self.backend.flip_page(false)
    }

    fn prev_page(&mut self) -> bool {
        self.backend.flip_page(true)
    }

    fn reset(&mut self) {
        self.backend.clear_composition();
    }
}

/// Parsed RIME-compatible `.schema.yaml` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RimeSchema {
    pub schema_id: String,
    pub name: String,
    pub version: String,
    pub page_size: usize,
    pub dictionary: String,
}

impl Default for RimeSchema {
    fn default() -> Self {
        Self {
            schema_id: "tact_pinyin".to_string(),
            name: "TactInput 拼音".to_string(),
            version: "0.8.2".to_string(),
            page_size: 5,
            dictionary: "tact_pinyin".to_string(),
        }
    }
}

impl RimeSchema {
    /// Parse a RIME-style `.schema.yaml` string.
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ImeError> {
        let mut schema = Self::default();
        let mut section = String::new();
        let mut saw_any_key = false;

        for raw_line in yaml.lines() {
            let line = strip_yaml_comment(raw_line);
            if line.trim().is_empty() || line.trim() == "---" || line.trim() == "..." {
                continue;
            }
            let indent = line.chars().take_while(|c| *c == ' ').count();
            let trimmed = line.trim();
            let Some((k, v)) = trimmed.split_once(':') else {
                continue;
            };
            let key = k.trim();
            let val = unquote_yaml(v.trim());
            saw_any_key = true;

            if indent == 0 && val.is_empty() {
                section = key.to_string();
                continue;
            }

            match (section.as_str(), key) {
                ("schema" | "", "schema_id") if !val.is_empty() => schema.schema_id = val,
                ("schema" | "", "name") if !val.is_empty() => schema.name = val,
                ("schema" | "", "version") if !val.is_empty() => schema.version = val,
                ("menu" | "", "page_size") if !val.is_empty() => {
                    schema.page_size = val
                        .parse::<usize>()
                        .map_err(|_| ImeError::InvalidYaml(format!("invalid page_size: {val}")))?
                        .clamp(1, 9);
                }
                ("translator" | "", "dictionary") if !val.is_empty() => schema.dictionary = val,
                _ => {}
            }
        }

        if !saw_any_key {
            return Err(ImeError::InvalidYaml("empty schema YAML".to_string()));
        }
        Ok(schema)
    }
}

/// Single dictionary entry mapping a Pinyin code to a Chinese word/character and base weight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictEntry {
    /// Concatenated lowercase ASCII pinyin key (e.g. `"nihao"`).
    pub code: String,
    /// Space-delimited syllable display (e.g. `"ni hao"`).
    pub syllables: String,
    /// Candidate output text (e.g. `"你好"`).
    pub text: String,
    /// Base frequency weight (higher ranks first).
    pub weight: u32,
}

/// In-memory Pinyin dictionary with RIME `.dict.yaml` loader and optional v1 mmap backend.
#[derive(Debug, Default)]
pub struct Dictionary {
    by_code: HashMap<String, Vec<DictEntry>>,
    by_initials: HashMap<String, Vec<DictEntry>>,
    mmap_backend: Option<MmapDict>,
}

impl Dictionary {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn builtin() -> Self {
        let mut dict = Self::empty();
        for &(text, syllables, weight) in BUILTIN_ENTRIES {
            dict.insert_raw(text, syllables, weight);
        }
        dict
    }

    pub fn attach_mmap(&mut self, mmap_dict: MmapDict) {
        self.mmap_backend = Some(mmap_dict);
    }

    pub fn insert_raw(&mut self, text: &str, syllables: &str, weight: u32) {
        let normalized_syllables = syllables
            .split(|c: char| c.is_whitespace() || c == '\'')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect::<Vec<_>>();
        if normalized_syllables.is_empty() {
            return;
        }
        let code = normalized_syllables.concat();
        let initials: String = normalized_syllables
            .iter()
            .filter_map(|s| s.chars().next())
            .collect();
        let entry = DictEntry {
            code: code.clone(),
            syllables: normalized_syllables.join(" "),
            text: text.to_string(),
            weight,
        };
        self.by_code.entry(code).or_default().push(entry.clone());
        if initials.len() >= 2 {
            self.by_initials.entry(initials).or_default().push(entry);
        }
    }

    pub fn load_rime_dict_yaml(&mut self, content: &str) -> Result<usize, ImeError> {
        let parsed = parse_rime_dict_yaml(content)?;
        let count = parsed.len();
        for e in parsed {
            self.insert_raw(&e.text, &e.syllables.join(" "), e.weight);
        }
        Ok(count)
    }

    /// Export all entries (both in-memory and attached v1 `MmapDict`) sorted deterministically.
    pub fn all_entries(&self) -> Vec<DictEntry> {
        let mut entries: Vec<DictEntry> = self
            .by_code
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        if let Some(mmap) = &self.mmap_backend {
            for idx in 0..mmap.len() {
                if let Some(e) = mmap.read_entry(idx) {
                    entries.push(e);
                }
            }
        }
        entries.sort_by(|a, b| {
            a.code
                .cmp(&b.code)
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| a.text.cmp(&b.text))
        });
        entries
    }

    pub fn lookup_exact(&self, code: &str) -> Vec<DictEntry> {
        let mut out = Vec::new();
        if let Some(list) = self.by_code.get(code) {
            out.extend(list.iter().cloned());
        }
        if let Some(mmap) = &self.mmap_backend {
            out.extend(mmap.lookup_exact(code));
        }
        out
    }

    pub fn lookup_initials(&self, initials: &str) -> Vec<DictEntry> {
        self.by_initials.get(initials).cloned().unwrap_or_default()
    }

    pub fn lookup_prefix(&self, prefix: &str, max_results: usize) -> Vec<DictEntry> {
        let mut matches = Vec::new();
        for (code, entries) in &self.by_code {
            if code.starts_with(prefix) && code != prefix {
                matches.extend(entries.iter().cloned());
            }
        }
        if let Some(mmap) = &self.mmap_backend {
            matches.extend(mmap.lookup_prefix(prefix, max_results));
        }
        matches.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| a.code.len().cmp(&b.code.len()))
        });
        matches.truncate(max_results);
        matches
    }
}

/// Legacy v1 binary dictionary builder (kept for compatibility with v1 tests).
pub struct BinaryDict;

const INDEX_RECORD_BYTES: usize = 24;
const HEADER_BYTES: usize = 16;

impl BinaryDict {
    pub fn build(entries: &[DictEntry]) -> Vec<u8> {
        let mut sorted = entries.to_vec();
        sorted.sort_by(|a, b| {
            a.code
                .cmp(&b.code)
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| a.text.cmp(&b.text))
        });

        let mut string_pool = Vec::new();
        let mut records = Vec::with_capacity(sorted.len() * INDEX_RECORD_BYTES);

        for entry in &sorted {
            let code_off = string_pool.len() as u32;
            let code_bytes = entry.code.as_bytes();
            string_pool.extend_from_slice(code_bytes);

            let text_off = string_pool.len() as u32;
            let text_bytes = entry.text.as_bytes();
            string_pool.extend_from_slice(text_bytes);

            let syl_off = string_pool.len() as u32;
            let syl_bytes = entry.syllables.as_bytes();
            string_pool.extend_from_slice(syl_bytes);

            records.extend_from_slice(&code_off.to_le_bytes());
            records.extend_from_slice(&(code_bytes.len() as u16).to_le_bytes());
            records.extend_from_slice(&0u16.to_le_bytes());
            records.extend_from_slice(&text_off.to_le_bytes());
            records.extend_from_slice(&(text_bytes.len() as u16).to_le_bytes());
            records.extend_from_slice(&(syl_bytes.len() as u16).to_le_bytes());
            records.extend_from_slice(&syl_off.to_le_bytes());
            records.extend_from_slice(&entry.weight.to_le_bytes());
        }

        let mut out = Vec::with_capacity(HEADER_BYTES + records.len() + string_pool.len());
        out.extend_from_slice(&BINARY_DICT_MAGIC);
        out.extend_from_slice(&BINARY_DICT_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
        out.extend_from_slice(&records);
        out.extend_from_slice(&string_pool);
        out
    }

    pub fn write_to_file(path: impl AsRef<Path>, entries: &[DictEntry]) -> Result<(), ImeError> {
        let data = Self::build(entries);
        std::fs::write(path, data)?;
        Ok(())
    }
}

/// Legacy v1 read-only memory-mapped binary dictionary.
#[derive(Debug)]
pub struct MmapDict {
    mmap: Mmap,
    entry_count: usize,
    pool_offset: usize,
}

impl MmapDict {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ImeError> {
        let file = File::open(path)?;
        // SAFETY: File is opened read-only for an immutable compiled dictionary artifact.
        let mmap = unsafe { Mmap::map(&file)? };
        Self::validate_and_wrap(mmap)
    }

    fn validate_and_wrap(mmap: Mmap) -> Result<Self, ImeError> {
        let bytes: &[u8] = &mmap;
        if bytes.len() < HEADER_BYTES {
            return Err(ImeError::CorruptedBinaryDict);
        }
        if bytes[0..8] != BINARY_DICT_MAGIC {
            return Err(ImeError::InvalidBinaryMagic);
        }
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if version != BINARY_DICT_VERSION {
            return Err(ImeError::UnsupportedBinaryVersion(version));
        }
        let entry_count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let table_bytes = entry_count
            .checked_mul(INDEX_RECORD_BYTES)
            .ok_or(ImeError::CorruptedBinaryDict)?;
        let pool_offset = HEADER_BYTES
            .checked_add(table_bytes)
            .ok_or(ImeError::CorruptedBinaryDict)?;
        if pool_offset > bytes.len() {
            return Err(ImeError::CorruptedBinaryDict);
        }
        Ok(Self {
            mmap,
            entry_count,
            pool_offset,
        })
    }

    pub fn len(&self) -> usize {
        self.entry_count
    }

    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    pub fn lookup_exact(&self, code: &str) -> Vec<DictEntry> {
        let mut results = Vec::new();
        let start = self.partition_point(|c| c < code);
        let mut idx = start;
        while idx < self.entry_count {
            if let Some(entry_code) = self.read_code(idx) {
                if entry_code == code {
                    if let Some(entry) = self.read_entry(idx) {
                        results.push(entry);
                    }
                    idx += 1;
                    continue;
                }
            }
            break;
        }
        results
    }

    pub fn lookup_prefix(&self, prefix: &str, max_results: usize) -> Vec<DictEntry> {
        let mut results = Vec::new();
        let start = self.partition_point(|c| c < prefix);
        let mut idx = start;
        while idx < self.entry_count && results.len() < max_results {
            if let Some(entry_code) = self.read_code(idx) {
                if entry_code.starts_with(prefix) {
                    if entry_code != prefix {
                        if let Some(entry) = self.read_entry(idx) {
                            results.push(entry);
                        }
                    }
                    idx += 1;
                    continue;
                }
            }
            break;
        }
        results
    }

    fn partition_point<F: Fn(&str) -> bool>(&self, pred: F) -> usize {
        let mut lo = 0usize;
        let mut hi = self.entry_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.read_code(mid) {
                Some(c) if pred(c) => lo = mid + 1,
                _ => hi = mid,
            }
        }
        lo
    }

    fn record_slice(&self, idx: usize) -> Option<&[u8]> {
        let start = HEADER_BYTES + idx * INDEX_RECORD_BYTES;
        let end = start + INDEX_RECORD_BYTES;
        self.mmap.get(start..end)
    }

    fn pool_str(&self, off: u32, len: u16) -> Option<&str> {
        let start = self.pool_offset.checked_add(off as usize)?;
        let end = start.checked_add(len as usize)?;
        let slice = self.mmap.get(start..end)?;
        std::str::from_utf8(slice).ok()
    }

    fn read_code(&self, idx: usize) -> Option<&str> {
        let rec = self.record_slice(idx)?;
        let code_off = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let code_len = u16::from_le_bytes([rec[4], rec[5]]);
        self.pool_str(code_off, code_len)
    }

    pub(crate) fn read_entry(&self, idx: usize) -> Option<DictEntry> {
        let rec = self.record_slice(idx)?;
        let code_off = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let code_len = u16::from_le_bytes([rec[4], rec[5]]);
        let text_off = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let text_len = u16::from_le_bytes([rec[12], rec[13]]);
        let syl_len = u16::from_le_bytes([rec[14], rec[15]]);
        let syl_off = u32::from_le_bytes([rec[16], rec[17], rec[18], rec[19]]);
        let weight = u32::from_le_bytes([rec[20], rec[21], rec[22], rec[23]]);

        Some(DictEntry {
            code: self.pool_str(code_off, code_len)?.to_string(),
            text: self.pool_str(text_off, text_len)?.to_string(),
            syllables: self.pool_str(syl_off, syl_len)?.to_string(),
            weight,
        })
    }
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

// Built-in minimal offline fallback dictionary (for tests without external `.tactdict` files).
const BUILTIN_ENTRIES: &[(&str, &str, u32)] = &[
    ("你好", "ni hao", 10_000),
    ("拟好", "ni hao", 1_500),
    ("霓豪", "ni hao", 500),
    ("中文", "zhong wen", 10_000),
    ("仲文", "zhong wen", 800),
    ("输入法", "shu ru fa", 10_000),
    ("测试", "ce shi", 10_000),
    ("侧室", "ce shi", 500),
    ("世界", "shi jie", 10_000),
    ("视界", "shi jie", 1_200),
    ("师姐", "shi jie", 1_000),
    ("你好世界", "ni hao shi jie", 9_500),
    ("两个", "liang ge", 12_000),
    ("方案", "fang an", 11_000),
    ("反感", "fan gan", 6_500),
    ("长安", "chang an", 10_000),
    ("南方", "nan fang", 10_000),
    ("剪贴板", "jian tie ban", 9_000),
    ("同步", "tong bu", 9_000),
    ("加密", "jia mi", 9_000),
    ("安全", "an quan", 9_000),
    ("隐私", "yin si", 8_500),
    ("密码", "mi ma", 8_800),
    ("键盘", "jian pan", 8_800),
    ("滑动", "hua dong", 8_500),
    ("手写", "shou xie", 8_500),
    ("拼音", "pin yin", 9_000),
    ("汉字", "han zi", 8_500),
    ("语言", "yu yan", 8_500),
    ("电脑", "dian nao", 8_800),
    ("手机", "shou ji", 8_800),
    ("中国", "zhong guo", 12_000),
    ("北京", "bei jing", 8_800),
    ("上海", "shang hai", 8_800),
    ("我们", "wo men", 9_500),
    ("你们", "ni men", 9_000),
    ("他们", "ta men", 9_000),
    ("谢谢", "xie xie", 9_500),
    ("再见", "zai jian", 9_000),
    ("今天", "jin tian", 9_000),
    ("明天", "ming tian", 8_800),
    ("昨天", "zuo tian", 8_500),
    ("晚上", "wan shang", 9_000),
    ("现在", "xian zai", 9_000),
    ("时间", "shi jian", 9_000),
    ("工作", "gong zuo", 9_000),
    ("学习", "xue xi", 9_000),
    ("开发", "kai fa", 8_800),
    ("程序", "cheng xu", 8_800),
    ("代码", "dai ma", 8_800),
    ("项目", "xiang mu", 8_800),
    ("任务", "ren wu", 8_500),
    ("完成", "wan cheng", 8_800),
    ("成功", "cheng gong", 8_800),
    ("失败", "shi bai", 8_000),
    ("系统", "xi tong", 8_800),
    ("软件", "ruan jian", 8_800),
    ("应用", "ying yong", 8_500),
    ("文件", "wen jian", 8_800),
    ("数据", "shu ju", 8_800),
    ("网络", "wang luo", 8_500),
    ("离线", "li xian", 8_800),
    ("本地", "ben di", 8_500),
    ("云端", "yun duan", 8_000),
    ("快速", "kuai su", 8_500),
    ("干净", "gan jing", 8_500),
    ("记事本", "ji shi ben", 8_800),
    ("窗口", "chuang kou", 8_500),
    ("光标", "guang biao", 8_500),
    ("符号", "fu hao", 8_500),
    ("候选词", "hou xuan ci", 8_500),
    ("词库", "ci ku", 8_500),
    ("保存", "bao cun", 8_500),
    ("删除", "shan chu", 8_500),
    ("复制", "fu zhi", 8_800),
    ("粘贴", "zhan tie", 8_800),
    ("搜索", "sou suo", 8_500),
    ("设置", "she zhi", 8_800),
    ("帮助", "bang zhu", 8_500),
    ("开始", "kai shi", 8_800),
    ("结束", "jie shu", 8_500),
    ("朋友", "peng you", 8_800),
    ("喜欢", "xi huan", 8_800),
    ("可以", "ke yi", 9_200),
    ("没有", "mei you", 9_200),
    ("什么", "shen me", 9_200),
    ("怎么", "zen me", 9_000),
    ("知道", "zhi dao", 9_000),
    ("地方", "di fang", 8_500),
    ("问题", "wen ti", 9_000),
    ("方法", "fang fa", 8_800),
    ("结果", "jie guo", 8_800),
    ("因为", "yin wei", 9_000),
    ("所以", "suo yi", 9_000),
    ("如果", "ru guo", 9_000),
    ("但是", "dan shi", 9_000),
    ("非常", "fei chang", 8_800),
    ("大家", "da jia", 8_800),
    ("开心", "kai xin", 8_500),
    ("快乐", "kuai le", 8_500),
    ("美好", "mei hao", 8_500),
    ("未来", "wei lai", 8_500),
    ("输入", "shu ru", 8_500),
    ("输出", "shu chu", 8_500),
    ("历史", "li shi", 8_500),
    ("记录", "ji lu", 8_500),
    ("设备", "she bei", 8_500),
    ("连接", "lian jie", 8_500),
    ("局域网", "ju yu wang", 8_500),
    ("中继", "zhong ji", 8_000),
    ("延迟", "yan chi", 8_200),
    ("内存", "nei cun", 8_500),
    ("性能", "xing neng", 8_500),
    ("界面", "jie mian", 8_500),
    ("原生", "yuan sheng", 8_500),
    ("平台", "ping tai", 8_500),
    ("全平台", "quan ping tai", 8_500),
    ("西安", "xi an", 8_500),
    ("先", "xian", 7_000),
    ("现", "xian", 6_500),
    ("你", "ni", 7_000),
    ("泥", "ni", 3_000),
    ("拟", "ni", 2_800),
    ("逆", "ni", 2_600),
    ("尼", "ni", 2_400),
    ("妮", "ni", 2_200),
    ("腻", "ni", 2_000),
    ("好", "hao", 7_000),
    ("号", "hao", 5_000),
    ("豪", "hao", 3_500),
    ("毫", "hao", 3_000),
    ("耗", "hao", 2_500),
    ("浩", "hao", 2_200),
    ("我", "wo", 8_000),
    ("握", "wo", 3_000),
    ("窝", "wo", 2_500),
    ("中", "zhong", 7_500),
    ("重", "zhong", 6_000),
    ("种", "zhong", 5_500),
    ("终", "zhong", 4_500),
    ("钟", "zhong", 4_000),
    ("忠", "zhong", 3_500),
    ("文", "wen", 7_000),
    ("问", "wen", 6_500),
    ("闻", "wen", 4_500),
    ("稳", "wen", 4_000),
    ("温", "wen", 3_800),
    ("输", "shu", 6_000),
    ("书", "shu", 6_500),
    ("数", "shu", 6_200),
    ("树", "shu", 5_000),
    ("属", "shu", 4_500),
    ("入", "ru", 6_500),
    ("如", "ru", 6_800),
    ("乳", "ru", 3_000),
    ("法", "fa", 7_000),
    ("发", "fa", 7_200),
    ("罚", "fa", 3_000),
    ("测", "ce", 6_000),
    ("策", "ce", 5_500),
    ("侧", "ce", 5_000),
    ("册", "ce", 4_500),
    ("是", "shi", 8_500),
    ("时", "shi", 7_000),
    ("事", "shi", 6_800),
    ("十", "shi", 6_500),
    ("试", "shi", 6_000),
    ("世", "shi", 5_800),
    ("实", "shi", 5_600),
    ("市", "shi", 5_400),
    ("师", "shi", 5_200),
    ("界", "jie", 6_000),
    ("接", "jie", 6_200),
    ("结", "jie", 6_500),
    ("解", "jie", 6_300),
    ("节", "jie", 5_800),
    ("姐", "jie", 5_500),
    ("的", "de", 9_500),
    ("得", "de", 6_000),
    ("地", "de", 5_500),
    ("了", "le", 9_000),
    ("乐", "le", 5_000),
    ("不", "bu", 8_800),
    ("步", "bu", 5_000),
    ("部", "bu", 5_500),
    ("人", "ren", 8_500),
    ("任", "ren", 5_500),
    ("认", "ren", 5_800),
    ("在", "zai", 8_500),
    ("再", "zai", 7_000),
    ("载", "zai", 4_000),
    ("有", "you", 8_500),
    ("又", "you", 6_000),
    ("友", "you", 5_500),
    ("右", "you", 5_000),
    ("这", "zhe", 8_500),
    ("着", "zhe", 6_000),
    ("个", "ge", 8_500),
    ("各", "ge", 5_000),
    ("哥", "ge", 4_500),
    ("两", "liang", 8_500),
    ("亮", "liang", 5_000),
    ("大", "da", 8_200),
    ("打", "da", 6_500),
    ("达", "da", 5_000),
    ("小", "xiao", 8_000),
    ("笑", "xiao", 6_000),
    ("校", "xiao", 5_500),
    ("一", "yi", 9_000),
    ("以", "yi", 7_500),
    ("已", "yi", 6_500),
    ("意", "yi", 6_000),
    ("二", "er", 7_000),
    ("而", "er", 6_500),
    ("三", "san", 7_500),
    ("四", "si", 7_000),
    ("五", "wu", 7_000),
    ("六", "liu", 7_000),
    ("七", "qi", 7_000),
    ("八", "ba", 7_000),
    ("九", "jiu", 7_000),
    ("就", "jiu", 8_000),
    ("他", "ta", 8_000),
    ("她", "ta", 7_800),
    ("它", "ta", 7_000),
    ("们", "men", 7_500),
    ("门", "men", 6_000),
    ("来", "lai", 7_800),
    ("去", "qu", 7_800),
    ("上", "shang", 8_000),
    ("下", "xia", 8_000),
    ("天", "tian", 7_800),
    ("年", "nian", 7_800),
    ("月", "yue", 7_500),
    ("日", "ri", 7_500),
    ("心", "xin", 7_500),
    ("新", "xin", 7_600),
    ("信", "xin", 7_000),
    ("芙", "fu", 4_000),
    ("宁", "ning", 5_000),
    ("娜", "na", 4_500),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn type_sequence(engine: &mut PinyinEngine, keys: &str) -> String {
        let mut committed = String::new();
        for ch in keys.chars() {
            let ev = match ch {
                ' ' => KeyEvent::simple(KeyCode::Space),
                c => KeyEvent::char_key(c),
            };
            let res = engine.process_key(ev);
            if let Some(text) = res.committed {
                committed.push_str(&text);
            }
        }
        committed
    }

    #[test]
    fn core_chinese_phrases_commit_cleanly() {
        let mut engine = PinyinEngine::new_builtin();
        assert_eq!(type_sequence(&mut engine, "nihao1"), "你好");
        assert_eq!(type_sequence(&mut engine, "zhongwen1"), "中文");
        assert_eq!(type_sequence(&mut engine, "shurufa1"), "输入法");
        assert_eq!(type_sequence(&mut engine, "ceshi1"), "测试");
        assert_eq!(type_sequence(&mut engine, "shijie1"), "世界");
        assert_eq!(type_sequence(&mut engine, "liangge1"), "两个");
    }

    #[test]
    fn pagination_and_user_frequency_boost_work() {
        let mut engine = PinyinEngine::new_builtin();
        for ch in "shi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let ctx0 = engine.context();
        assert_eq!(ctx0.page_index, 0);
        assert!(ctx0.has_next_page);
        assert_eq!(ctx0.candidates.len(), 5);

        assert!(engine.next_page());
        let ctx1 = engine.context();
        assert_eq!(ctx1.page_index, 1);
        assert!(ctx1.has_prev_page);
        let chosen = ctx1.candidates[0].text.clone();
        assert_eq!(engine.commit_candidate(0), Some(chosen.clone()));

        for _ in 0..4 {
            engine.set_preedit("shi");
            let idx = engine
                .all_candidates()
                .iter()
                .position(|c| c.text == chosen)
                .unwrap();
            let page = idx / engine.schema().page_size;
            for _ in 0..page {
                engine.next_page();
            }
            engine.commit_candidate(idx % engine.schema().page_size);
        }

        engine.set_preedit("shi");
        assert_eq!(engine.context().candidates[0].text, chosen);
    }

    #[test]
    fn english_chinese_mode_toggle_and_rime_yaml_loaders() {
        let schema_yaml = r#"
schema:
  schema_id: luna_pinyin_custom
  name: "Custom Pinyin"
  version: "1.2"
menu:
  page_size: 6
translator:
  dictionary: custom_dict
"#;
        let schema = RimeSchema::from_yaml_str(schema_yaml).unwrap();
        assert_eq!(schema.schema_id, "luna_pinyin_custom");
        assert_eq!(schema.page_size, 6);

        let dict_yaml = r#"
---
name: custom_dict
version: "1.0"
...
# comment line
太棒了	tai bang le	9999
加密同步	jia mi tong bu	8888
"#;
        let mut dict = Dictionary::builtin();
        let count = dict.load_rime_dict_yaml(dict_yaml).unwrap();
        assert_eq!(count, 2);

        let mut engine = PinyinEngine::with_schema_and_dict(schema, dict);
        assert_eq!(type_sequence(&mut engine, "taibangle1"), "太棒了");

        engine.process_key(KeyEvent::simple(KeyCode::ShiftToggle));
        assert_eq!(engine.mode(), InputMode::English);
        assert_eq!(type_sequence(&mut engine, "hello"), "hello");
    }

    #[test]
    fn mmap_binary_dictionary_roundtrip() {
        let dict = Dictionary::builtin();
        let entries = dict.all_entries();
        let tmp = tempfile::NamedTempFile::new().unwrap();
        BinaryDict::write_to_file(tmp.path(), &entries).unwrap();

        let mmap = MmapDict::open(tmp.path()).unwrap();
        assert_eq!(mmap.len(), entries.len());

        let hits = mmap.lookup_exact("nihao");
        assert!(hits.iter().any(|e| e.text == "你好"));

        let mut empty_mem = Dictionary::empty();
        empty_mem.attach_mmap(mmap);
        let mut engine = PinyinEngine::with_schema_and_dict(RimeSchema::default(), empty_mem);
        assert_eq!(type_sequence(&mut engine, "zhongwen1"), "中文");
    }

    #[test]
    fn librime_ffi_adapter_delegates_cleanly() {
        struct MockRimeBackend(PinyinEngine);
        impl RimeFfiBackend for MockRimeBackend {
            fn schema_id(&self) -> &str {
                self.0.schema_id()
            }
            fn process_raw_key(&mut self, key: KeyEvent) -> ProcessResult {
                self.0.process_key(key)
            }
            fn current_context(&self) -> InputContext {
                self.0.context()
            }
            fn select_candidate_on_page(&mut self, index: usize) -> Option<String> {
                self.0.commit_candidate(index)
            }
            fn flip_page(&mut self, backward: bool) -> bool {
                if backward {
                    self.0.prev_page()
                } else {
                    self.0.next_page()
                }
            }
            fn clear_composition(&mut self) {
                self.0.reset();
            }
            fn get_ascii_mode(&self) -> bool {
                self.0.mode() == InputMode::English
            }
            fn set_ascii_mode(&mut self, ascii: bool) {
                self.0.set_mode(if ascii {
                    InputMode::English
                } else {
                    InputMode::Chinese
                });
            }
        }

        let mut adapter = LibrimeEngine::new(MockRimeBackend(PinyinEngine::new_builtin()));
        assert_eq!(adapter.schema_id(), "tact_pinyin");
        assert_eq!(adapter.mode(), InputMode::Chinese);
        for ch in "nihao".chars() {
            adapter.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(adapter.commit_candidate(0).as_deref(), Some("你好"));
        adapter.set_mode(InputMode::English);
        assert_eq!(adapter.mode(), InputMode::English);
    }

    #[test]
    fn v2_segment_locking_backspace_rollback_and_auto_word_formation() {
        let mut dict = Dictionary::builtin();
        // Add competing high-weight homophones so "芙宁娜" does not win before user picks it!
        dict.insert_raw("福", "fu", 9_500);
        dict.insert_raw("凝", "ning", 9_500);
        dict.insert_raw("那", "na", 9_500);

        let mut engine = PinyinEngineV2::with_schema_and_dict(RimeSchema::default(), dict);
        for ch in "funingna".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }

        // Helper to select a specific candidate text across pages.
        let pick_text = |eng: &mut PinyinEngineV2, target: &str| -> Option<String> {
            let idx = eng
                .all_candidates()
                .iter()
                .position(|c| c.text == target)
                .expect("expected partial/target candidate");
            let page_size = eng.config().page_size;
            let page = idx / page_size;
            for _ in 0..page {
                eng.next_page();
            }
            eng.commit_candidate(idx % page_size)
        };

        // Pick "芙" -> locked preedit "芙|ning'na".
        assert_eq!(pick_text(&mut engine, "芙"), None);
        assert!(engine.context().segmented_preedit.starts_with("芙|"));

        // Pick "凝", then roll back with Backspace all the way to "芙|ning'na".
        assert_eq!(pick_text(&mut engine, "凝"), None);
        // Remaining raw_preedit is "na"; Backspace twice deletes "na", 3rd pops "凝" -> "芙|ning".
        engine.process_key(KeyEvent::simple(KeyCode::Backspace));
        engine.process_key(KeyEvent::simple(KeyCode::Backspace));
        engine.process_key(KeyEvent::simple(KeyCode::Backspace));
        assert_eq!(engine.context().segmented_preedit, "芙|ning");
        // Re-type "na" -> "芙|ning'na".
        engine.process_key(KeyEvent::char_key('n'));
        engine.process_key(KeyEvent::char_key('a'));
        assert!(engine.context().segmented_preedit.starts_with("芙|"));

        // Pick "宁", then "娜" to auto-form "芙宁娜".
        assert_eq!(pick_text(&mut engine, "宁"), None);
        let final_commit = pick_text(&mut engine, "娜");
        assert_eq!(final_commit.as_deref(), Some("芙宁娜"));
        assert!(engine.take_last_commit().is_some_and(|r| r.is_auto_formed));

        // Now typing `funingna` or `fnn` must surface "芙宁娜" at Rank #1 immediately!
        engine.set_preedit("funingna");
        assert_eq!(engine.context().candidates[0].text, "芙宁娜");
        engine.set_preedit("fnn");
        assert_eq!(engine.context().candidates[0].text, "芙宁娜");
    }

    #[test]
    fn v2_fuzzy_pinyin_exact_priority_and_correction() {
        let mut engine = PinyinEngineV2::new_builtin();
        engine.update_config(ImeConfig {
            fuzzy: FuzzyPinyinConfig::all_enabled(),
            ..ImeConfig::default()
        });

        // Exact spelling MUST stay #1.
        engine.set_preedit("liangge");
        assert_eq!(engine.context().candidates[0].text, "两个");
        engine.set_preedit("zhongguo");
        assert_eq!(engine.context().candidates[0].text, "中国");
        engine.set_preedit("nihao");
        assert_eq!(engine.context().candidates[0].text, "你好");

        // Misspelled fuzzy inputs must recover naturally.
        engine.set_preedit("zongguo");
        assert_eq!(engine.context().candidates[0].text, "中国");
        engine.set_preedit("niangge");
        assert_eq!(engine.context().candidates[0].text, "两个");
        engine.set_preedit("sijie");
        assert_eq!(engine.context().candidates[0].text, "世界");
        engine.set_preedit("lanfang");
        assert_eq!(engine.context().candidates[0].text, "南方");
    }

    #[test]
    fn v2_sogou_scel_compile_and_topic_pack_layering() {
        let scel_bytes =
            build_sogou_scel_for_test("Genshin Pack", &[("芙宁娜", &["fu", "ning", "na"], 8000)]);
        let (info, entries) = parse_sogou_scel(&scel_bytes).unwrap();
        assert_eq!(info.name, "Genshin Pack");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "芙宁娜");

        let mut pack_builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1500);
        pack_builder.add_entries(entries);
        let pack_bin = pack_builder.build().unwrap();
        let pack_mmap = MmapDictV2::from_bytes(Arc::from(pack_bin)).unwrap();

        let mut base_builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        base_builder.add_entries(vec![RawLexiconEntry {
            text: "你好".to_string(),
            syllables: vec!["ni".to_string(), "hao".to_string()],
            weight: 10_000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let base_mmap = MmapDictV2::from_bytes(Arc::from(base_builder.build().unwrap())).unwrap();

        let layered = LayeredDictionary::from_layers(
            Some(base_mmap),
            None,
            vec![DictLayer {
                id: "genshin".to_string(),
                kind: DictLayerKind::TopicPack,
                priority_bias: -1500,
                dict: pack_mmap,
            }],
        );
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), ImeConfig::default());
        engine.set_preedit("funingna");
        assert_eq!(engine.context().candidates[0].text, "芙宁娜");
    }

    #[test]
    fn v2_punctuation_quotes_and_digit_context() {
        let mut engine = PinyinEngineV2::new_builtin();
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(','))
                .committed
                .as_deref(),
            Some("，")
        );
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("“")
        );
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("”")
        );

        // Digit context: `3` -> `.` -> `1` -> `4` yields halfwidth `.`.
        let r3 = engine.process_key(KeyEvent::char_key('3'));
        assert!(!r3.handled);
        let rdot = engine.process_key(KeyEvent::char_key('.'));
        assert!(rdot.handled);
        assert_eq!(rdot.committed.as_deref(), Some("."));

        // Toggle punctuation off via Ctrl+.
        engine.process_key(KeyEvent::simple(KeyCode::TogglePunctuation));
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(','))
                .committed
                .as_deref(),
            Some(",")
        );
    }
}
