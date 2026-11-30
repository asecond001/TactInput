//! RIME-compatible pure-Rust offline input engine and Pinyin dictionary stack.
//!
//! Provides:
//! - [`InputEngine`] trait implemented by [`PinyinEngine`] and optional [`LibrimeEngine`] FFI hook
//! - Built-in offline Chinese Pinyin phrase & character dictionary (`nihao` -> `你好`, etc.)
//! - RIME `.schema.yaml` and `.dict.yaml` parser
//! - Zero-copy read-only [`MmapDict`] binary dictionary loader (supports iOS `< 5MB` dirty memory)
//! - Candidate pagination, user frequency boost, and Chinese/English mode toggling

use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use thiserror::Error;

/// Magic header for TactInput mmap-friendly binary dictionaries.
pub const BINARY_DICT_MAGIC: [u8; 8] = *b"TACTDICT";
/// Current binary dictionary format version.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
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
    ShiftToggle,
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
            version: "0.1.0".to_string(),
            page_size: 5,
            dictionary: "tact_pinyin".to_string(),
        }
    }
}

impl RimeSchema {
    /// Parse a RIME-style `.schema.yaml` string (supports standard `schema:`, `menu:`,
    /// and `translator:` sections without external YAML parser dependencies).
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

/// Single dictionary entry mapping a Pinyin code (space-delimited syllables or concatenated)
/// to a Chinese word/character and base frequency weight.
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

/// In-memory Pinyin dictionary with RIME `.dict.yaml` loader and optional mmap backend.
#[derive(Debug, Default)]
pub struct Dictionary {
    by_code: HashMap<String, Vec<DictEntry>>,
    by_initials: HashMap<String, Vec<DictEntry>>,
    mmap_backend: Option<MmapDict>,
}

impl Dictionary {
    /// Construct an empty dictionary.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Construct the built-in pure-Rust offline Chinese Pinyin dictionary.
    pub fn builtin() -> Self {
        let mut dict = Self::empty();
        for &(text, syllables, weight) in BUILTIN_ENTRIES {
            dict.insert_raw(text, syllables, weight);
        }
        dict
    }

    /// Attach a read-only memory-mapped binary dictionary for zero-copy lookups.
    pub fn attach_mmap(&mut self, mmap_dict: MmapDict) {
        self.mmap_backend = Some(mmap_dict);
    }

    /// Insert a single entry (`syllables` like `"ni hao"` or `"nihao"`).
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

    /// Parse and merge entries from a standard RIME `.dict.yaml` string.
    ///
    /// Format: YAML header terminated by `...`, followed by tab-separated lines
    /// `text\tpinyin[\tweight]`.
    pub fn load_rime_dict_yaml(&mut self, content: &str) -> Result<usize, ImeError> {
        let mut in_body = !content.contains("\n...") && !content.starts_with("...");
        let mut loaded = 0usize;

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
            let parts: Vec<&str> = raw_line.split('\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let text = parts[0].trim();
            let code = parts[1].trim();
            if text.is_empty() || code.is_empty() {
                continue;
            }
            let weight = parts
                .get(2)
                .and_then(|w| w.trim().trim_end_matches('%').parse::<u32>().ok())
                .unwrap_or(100);
            self.insert_raw(text, code, weight);
            loaded += 1;
        }

        Ok(loaded)
    }

    /// Export all in-memory entries (sorted by code, weight descending) for binary compilation.
    pub fn all_entries(&self) -> Vec<DictEntry> {
        let mut entries: Vec<DictEntry> = self
            .by_code
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        entries.sort_by(|a, b| {
            a.code
                .cmp(&b.code)
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| a.text.cmp(&b.text))
        });
        entries
    }

    /// Lookup exact code matches across both in-memory entries and optional mmap binary dict.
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

    /// Lookup abbreviated initials matches (e.g. `nh` -> `你好`).
    pub fn lookup_initials(&self, initials: &str) -> Vec<DictEntry> {
        self.by_initials.get(initials).cloned().unwrap_or_default()
    }

    /// Lookup prefix matches where `entry.code` starts with `prefix` (capped for low latency).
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

/// Builder for compact, read-only, mmap-friendly binary dictionaries (`TACTDICT` v1).
///
/// Binary layout (little-endian):
/// - `[0..8]`: Magic `b"TACTDICT"`
/// - `[8..10]`: Version `u16` (`1`)
/// - `[10..12]`: Reserved `u16` (`0`)
/// - `[12..16]`: `entry_count: u32`
/// - `[16..16 + entry_count * 20]`: Sorted index table; each 20-byte record is:
///   - `code_off: u32`, `code_len: u16`, `text_off: u32`, `text_len: u16`,
///     `syllables_off: u32`, `syllables_len: u16`, `weight: u32` (actually 22 bytes; padded cleanly to 24 bytes!)
/// - `[table_end..]`: Contiguous UTF-8 string pool.
pub struct BinaryDict;

const INDEX_RECORD_BYTES: usize = 24;
const HEADER_BYTES: usize = 16;

impl BinaryDict {
    /// Compile sorted dictionary entries into a compact byte buffer suitable for `mmap`.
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
            records.extend_from_slice(&0u16.to_le_bytes()); // alignment padding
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

    /// Compile entries and write them directly to a file on disk.
    pub fn write_to_file(path: impl AsRef<Path>, entries: &[DictEntry]) -> Result<(), ImeError> {
        let data = Self::build(entries);
        std::fs::write(path, data)?;
        Ok(())
    }
}

/// Read-only memory-mapped binary dictionary enabling binary-search lookups
/// directly over OS-paged read-only memory without loading entries onto the heap.
#[derive(Debug)]
pub struct MmapDict {
    mmap: Mmap,
    entry_count: usize,
    pool_offset: usize,
}

impl MmapDict {
    /// Open and validate a `TACTDICT` binary dictionary file via read-only `mmap`.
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

    /// Number of entries indexed in the mapped dictionary.
    pub fn len(&self) -> usize {
        self.entry_count
    }

    /// Whether the mapped dictionary has zero entries.
    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    /// Binary search all entries whose code matches `code` exactly.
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

    /// Binary search entries whose code starts with `prefix` (excluding exact match).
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

    fn read_entry(&self, idx: usize) -> Option<DictEntry> {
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

/// Full pure-Rust offline Pinyin input engine implementing [`InputEngine`].
#[derive(Debug)]
pub struct PinyinEngine {
    schema: RimeSchema,
    dict: Dictionary,
    mode: InputMode,
    preedit: String,
    caret_pos: usize,
    page_index: usize,
    /// User-selected frequency boosts keyed by `(pinyin_code, text)`.
    user_freq: HashMap<(String, String), u32>,
    /// Cached full ranked candidates for the current preedit.
    all_candidates: Vec<(Candidate, usize)>, // (candidate, consumed_preedit_len)
}

impl Default for PinyinEngine {
    fn default() -> Self {
        Self::new_builtin()
    }
}

impl PinyinEngine {
    /// Construct a `PinyinEngine` preloaded with the built-in Chinese Pinyin dictionary.
    pub fn new_builtin() -> Self {
        Self::with_schema_and_dict(RimeSchema::default(), Dictionary::builtin())
    }

    /// Construct a `PinyinEngine` with a custom RIME schema and dictionary.
    pub fn with_schema_and_dict(schema: RimeSchema, dict: Dictionary) -> Self {
        Self {
            schema,
            dict,
            mode: InputMode::Chinese,
            preedit: String::new(),
            caret_pos: 0,
            page_index: 0,
            user_freq: HashMap::new(),
            all_candidates: Vec::new(),
        }
    }

    /// Access the underlying dictionary mutably (e.g. to load `.dict.yaml` or attach `MmapDict`).
    pub fn dictionary_mut(&mut self) -> &mut Dictionary {
        &mut self.dict
    }

    /// Access the active RIME schema.
    pub fn schema(&self) -> &RimeSchema {
        &self.schema
    }

    /// Directly set preedit text (useful when committing a glide-typed Pinyin sequence).
    pub fn set_preedit(&mut self, pinyin: &str) {
        self.preedit = pinyin
            .chars()
            .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        self.caret_pos = self.preedit.len();
        self.page_index = 0;
        self.recompute_candidates();
    }

    /// Segment raw Pinyin input into syllable tokens for display (e.g. `"nihao"` -> `["ni", "hao"]`).
    pub fn segment_pinyin(raw: &str) -> Vec<String> {
        let mut out = Vec::new();
        for chunk in raw.split('\'') {
            if chunk.is_empty() {
                continue;
            }
            let bytes = chunk.as_bytes();
            let mut pos = 0usize;
            while pos < bytes.len() {
                let remaining = &chunk[pos..];
                let mut matched_len = 0usize;
                let max_len = remaining.len().min(6);
                for len in (1..=max_len).rev() {
                    if is_valid_pinyin_syllable(&remaining[..len]) {
                        matched_len = len;
                        break;
                    }
                }
                if matched_len > 0 {
                    out.push(remaining[..matched_len].to_string());
                    pos += matched_len;
                } else {
                    // Preserve partial / unknown trailing prefix.
                    out.push(remaining.to_string());
                    break;
                }
            }
        }
        out
    }

    fn recompute_candidates(&mut self) {
        self.all_candidates.clear();
        if self.preedit.is_empty() {
            return;
        }

        let clean_code: String = self.preedit.chars().filter(|&c| c != '\'').collect();
        let clean_len = self.preedit.len();
        let mut seen = HashMap::<String, usize>::new();

        let mut push_candidate = |text: String,
                                  pinyin: String,
                                  base_weight: u32,
                                  consumed: usize,
                                  comment: Option<String>| {
            let boost = self
                .user_freq
                .get(&(pinyin.replace(' ', ""), text.clone()))
                .copied()
                .unwrap_or(0);
            let total_weight = base_weight.saturating_add(boost.saturating_mul(2_000));
            if let Some(&existing_idx) = seen.get(&text) {
                if total_weight > self.all_candidates[existing_idx].0.weight {
                    self.all_candidates[existing_idx].0.weight = total_weight;
                }
                return;
            }
            seen.insert(text.clone(), self.all_candidates.len());
            self.all_candidates.push((
                Candidate {
                    text,
                    pinyin,
                    comment,
                    weight: total_weight,
                },
                consumed,
            ));
        };

        // 1. Exact full-code matches (highest priority: bonus +50_000).
        for entry in self.dict.lookup_exact(&clean_code) {
            push_candidate(
                entry.text,
                entry.syllables,
                entry.weight.saturating_add(50_000),
                clean_len,
                None,
            );
        }

        // 2. Prefix matches for incomplete typing (e.g. "nih" -> "你好").
        for entry in self.dict.lookup_prefix(&clean_code, 16) {
            let comment = Some(entry.syllables.clone());
            push_candidate(
                entry.text,
                entry.syllables,
                entry.weight.saturating_add(20_000),
                clean_len,
                comment,
            );
        }

        // 3. Abbreviated initials matches (e.g. "nh" -> "你好", "srf" -> "输入法").
        if clean_code.len() >= 2 && clean_code.len() <= 6 {
            for entry in self.dict.lookup_initials(&clean_code) {
                let comment = Some(entry.syllables.clone());
                push_candidate(
                    entry.text,
                    entry.syllables,
                    entry.weight.saturating_add(15_000),
                    clean_len,
                    comment,
                );
            }
        }

        // 4. First-syllable / partial-prefix matches so users can compose arbitrary sentences
        //    syllable-by-syllable even if the whole phrase isn't in the static dictionary.
        let segments = Self::segment_pinyin(&self.preedit);
        if segments.len() >= 2 {
            // Try longest matching prefix of syllables down to 1 syllable.
            for take_n in (1..segments.len()).rev() {
                let partial_code = segments[..take_n].concat();
                let consumed_len = consume_len_in_preedit(&self.preedit, partial_code.len());
                for entry in self.dict.lookup_exact(&partial_code) {
                    push_candidate(
                        entry.text,
                        entry.syllables,
                        entry.weight.saturating_add((take_n as u32) * 1_000),
                        consumed_len,
                        None,
                    );
                }
            }
        }

        // Sort strictly by weight descending, then text for deterministic ordering.
        self.all_candidates.sort_by(|a, b| {
            b.0.weight
                .cmp(&a.0.weight)
                .then_with(|| a.0.text.cmp(&b.0.text))
        });

        let total_pages = self.total_pages();
        if total_pages == 0 {
            self.page_index = 0;
        } else if self.page_index >= total_pages {
            self.page_index = total_pages - 1;
        }
    }

    fn total_pages(&self) -> usize {
        if self.all_candidates.is_empty() {
            0
        } else {
            self.all_candidates.len().div_ceil(self.schema.page_size)
        }
    }
}

impl InputEngine for PinyinEngine {
    fn schema_id(&self) -> &str {
        &self.schema.schema_id
    }

    fn mode(&self) -> InputMode {
        self.mode
    }

    fn set_mode(&mut self, mode: InputMode) {
        if self.mode != mode {
            self.mode = mode;
            self.reset();
        }
    }

    fn process_key(&mut self, key: KeyEvent) -> ProcessResult {
        // Ignore Ctrl/Alt shortcuts so host applications keep standard shortcuts (Ctrl+C/V/S).
        if key.ctrl || key.alt {
            return ProcessResult {
                handled: false,
                committed: None,
                context_changed: false,
            };
        }

        if key.code == KeyCode::ShiftToggle {
            let committed = if !self.preedit.is_empty() {
                let raw = std::mem::take(&mut self.preedit);
                self.caret_pos = 0;
                self.all_candidates.clear();
                self.page_index = 0;
                Some(raw)
            } else {
                None
            };
            self.toggle_mode();
            return ProcessResult {
                handled: true,
                committed,
                context_changed: true,
            };
        }

        if self.mode == InputMode::English {
            return match key.code {
                KeyCode::Char(ch) => ProcessResult {
                    handled: true,
                    committed: Some(ch.to_string()),
                    context_changed: false,
                },
                KeyCode::Space => ProcessResult {
                    handled: true,
                    committed: Some(" ".to_string()),
                    context_changed: false,
                },
                _ => ProcessResult {
                    handled: false,
                    committed: None,
                    context_changed: false,
                },
            };
        }

        // Chinese mode
        match key.code {
            KeyCode::Char(ch) if ch.is_ascii_lowercase() => {
                self.preedit.insert(self.caret_pos, ch);
                self.caret_pos += 1;
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Char('\'') if !self.preedit.is_empty() => {
                self.preedit.insert(self.caret_pos, '\'');
                self.caret_pos += 1;
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Char(d) if ('1'..='9').contains(&d) && !self.preedit.is_empty() => {
                let idx = (d as u8 - b'1') as usize;
                if let Some(committed) = self.commit_candidate(idx) {
                    ProcessResult {
                        handled: true,
                        committed: Some(committed),
                        context_changed: true,
                    }
                } else {
                    ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: false,
                    }
                }
            }
            KeyCode::Char('=') if !self.preedit.is_empty() => {
                let changed = self.next_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Char('-') if !self.preedit.is_empty() => {
                let changed = self.prev_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::PageDown if !self.preedit.is_empty() => {
                let changed = self.next_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::PageUp if !self.preedit.is_empty() => {
                let changed = self.prev_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Space if !self.preedit.is_empty() => {
                let committed = self.commit_candidate(0).or_else(|| {
                    let raw = std::mem::take(&mut self.preedit);
                    self.caret_pos = 0;
                    self.all_candidates.clear();
                    self.page_index = 0;
                    Some(raw)
                });
                ProcessResult {
                    handled: true,
                    committed,
                    context_changed: true,
                }
            }
            KeyCode::Enter if !self.preedit.is_empty() => {
                let raw = std::mem::take(&mut self.preedit);
                self.caret_pos = 0;
                self.all_candidates.clear();
                self.page_index = 0;
                ProcessResult {
                    handled: true,
                    committed: Some(raw),
                    context_changed: true,
                }
            }
            KeyCode::Escape if !self.preedit.is_empty() => {
                self.reset();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Backspace if !self.preedit.is_empty() => {
                if self.caret_pos > 0 {
                    self.caret_pos -= 1;
                    self.preedit.remove(self.caret_pos);
                    self.page_index = 0;
                    self.recompute_candidates();
                }
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Left if !self.preedit.is_empty() => {
                let changed = if self.caret_pos > 0 {
                    self.caret_pos -= 1;
                    true
                } else {
                    false
                };
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Right if !self.preedit.is_empty() => {
                let changed = if self.caret_pos < self.preedit.len() {
                    self.caret_pos += 1;
                    true
                } else {
                    false
                };
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            _ => ProcessResult {
                handled: false,
                committed: None,
                context_changed: false,
            },
        }
    }

    fn context(&self) -> InputContext {
        let page_size = self.schema.page_size;
        let total_pages = self.total_pages();
        let start = self.page_index.saturating_mul(page_size);
        let end = (start + page_size).min(self.all_candidates.len());
        let candidates = if start < end {
            self.all_candidates[start..end]
                .iter()
                .map(|(c, _)| c.clone())
                .collect()
        } else {
            Vec::new()
        };
        let segmented_preedit = Self::segment_pinyin(&self.preedit).join("'");

        InputContext {
            mode: self.mode,
            preedit: self.preedit.clone(),
            segmented_preedit,
            caret_pos: self.caret_pos,
            candidates,
            page_index: self.page_index,
            total_pages,
            has_next_page: self.page_index + 1 < total_pages,
            has_prev_page: self.page_index > 0,
        }
    }

    fn commit_candidate(&mut self, index_on_page: usize) -> Option<String> {
        if index_on_page >= self.schema.page_size {
            return None;
        }
        let global_idx = self.page_index.checked_mul(self.schema.page_size)? + index_on_page;
        let (candidate, consumed) = self.all_candidates.get(global_idx)?.clone();

        // Boost user frequency so frequently selected candidates float upward.
        let key = (candidate.pinyin.replace(' ', ""), candidate.text.clone());
        *self.user_freq.entry(key).or_insert(0) += 1;

        if consumed >= self.preedit.len() {
            self.preedit.clear();
            self.caret_pos = 0;
        } else {
            self.preedit = self.preedit[consumed..]
                .trim_start_matches('\'')
                .to_string();
            self.caret_pos = self.preedit.len();
        }
        self.page_index = 0;
        self.recompute_candidates();

        Some(candidate.text)
    }

    fn next_page(&mut self) -> bool {
        let total = self.total_pages();
        if self.page_index + 1 < total {
            self.page_index += 1;
            true
        } else {
            false
        }
    }

    fn prev_page(&mut self) -> bool {
        if self.page_index > 0 {
            self.page_index -= 1;
            true
        } else {
            false
        }
    }

    fn reset(&mut self) {
        self.preedit.clear();
        self.caret_pos = 0;
        self.page_index = 0;
        self.all_candidates.clear();
    }
}

fn consume_len_in_preedit(preedit: &str, non_quote_chars: usize) -> usize {
    let mut seen = 0usize;
    for (idx, ch) in preedit.char_indices() {
        if ch != '\'' {
            seen += 1;
            if seen == non_quote_chars {
                return idx + ch.len_utf8();
            }
        }
    }
    preedit.len()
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

fn is_valid_pinyin_syllable(s: &str) -> bool {
    VALID_SYLLABLES.binary_search(&s).is_ok()
}

// Sorted table of standard Mandarin Pinyin syllables for accurate greedy segmentation.
const VALID_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong",
    "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou",
    "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de", "dei", "den",
    "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui",
    "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen", "feng", "fo",
    "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou",
    "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai", "han", "hang", "hao",
    "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun",
    "huo", "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju",
    "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao", "ke", "kei", "ken", "keng", "kong",
    "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun", "kuo", "la", "lai", "lan", "lang",
    "lao", "le", "lei", "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu",
    "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo", "lv", "ma", "mai", "man", "mang",
    "mao", "me", "mei", "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu", "mo",
    "mou", "mu", "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian",
    "niang", "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nue", "nuo", "nv",
    "o", "ou", "pa", "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao",
    "pie", "pin", "ping", "po", "pou", "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin",
    "qing", "qiong", "qiu", "qu", "quan", "que", "qun", "ran", "rang", "rao", "re", "ren", "reng",
    "ri", "rong", "rou", "ru", "rua", "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang",
    "sao", "se", "sen", "seng", "sha", "shai", "shan", "shang", "shao", "she", "shei", "shen",
    "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun", "shuo",
    "si", "song", "sou", "su", "suan", "sui", "sun", "suo", "ta", "tai", "tan", "tang", "tao",
    "te", "teng", "ti", "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun",
    "tuo", "wa", "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu", "xi", "xia", "xian",
    "xiang", "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan",
    "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun",
    "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang",
    "zhao", "zhe", "zhei", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai",
    "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun",
    "zuo",
];

// Built-in offline phrase & single-character Pinyin dictionary.
const BUILTIN_ENTRIES: &[(&str, &str, u32)] = &[
    // Core required verification phrases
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
    // Common phrases (product, tech, everyday conversation)
    ("你好世界", "ni hao shi jie", 9_500),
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
    ("中国", "zhong guo", 9_500),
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
    // High-frequency single characters (multiple per syllable to exercise pagination too!)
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
];

#[cfg(test)]
mod tests {
    use super::*;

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

        // Move to page 2 and select the first candidate on page 2 repeatedly.
        assert!(engine.next_page());
        let ctx1 = engine.context();
        assert_eq!(ctx1.page_index, 1);
        assert!(ctx1.has_prev_page);
        let chosen = ctx1.candidates[0].text.clone();
        assert_eq!(engine.commit_candidate(0), Some(chosen.clone()));

        // Select the same candidate several times so user frequency boosts it to #1.
        for _ in 0..4 {
            engine.set_preedit("shi");
            let idx = engine
                .all_candidates
                .iter()
                .position(|(c, _)| c.text == chosen)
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

        // Switch to English mode via ShiftToggle.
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
}
