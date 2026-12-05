//! `TACTDICT v2` (`TACTDIC2`) zero-copy read-only `mmap` dictionary format & 4-layer dictionary stack.
//!
//! Layout (all little-endian, 4-byte aligned sections):
//! - Header (64 bytes):
//!   - `[0..8]`:   magic `*b"TACTDIC2"`
//!   - `[8..10]`:  version `u16 = 2`
//!   - `[10]`:     layer_kind `u8` (`0=BaseZh`, `1=BaseEn`, `2=TopicPack`)
//!   - `[11]`:     flags `u8` (`bit0=has_bigram`, `bit1=has_mixed_en`)
//!   - `[12..14]`: priority_bias `i16`
//!   - `[14..16]`: reserved `u16`
//!   - `[16..20]`: lexicon_count `u32`
//!   - `[20..24]`: key_count `u32`
//!   - `[24..28]`: bigram_count `u32`
//!   - `[28..32]`: reserved2 `u32`
//!   - `[32..40]`: key_index_off `u64`
//!   - `[40..48]`: postings_off `u64`
//!   - `[48..56]`: bigram_off `u64`
//!   - `[56..64]`: string_pool_off `u64`
//! - Section 1 (`key_index_off`):
//!   - `bucket_offsets: [u32; 677]` (2708 bytes; 676 two-letter prefix buckets + sentinel)
//!   - `KeyRecord[key_count]` (16 bytes each): `code_off: u32`, `code_len: u16`, `syllable_mask: u16`,
//!     `posting_start: u32`, `posting_cnt: u32`
//! - Section 2 (`postings_off`):
//!   - `PostingRecord[lexicon_count]` (16 bytes each): `word_id: u32`, `text_off: u32`,
//!     `text_len: u16`, `unigram_q16: i16`, `syl_boundary_mask: u32`
//! - Section 3 (`bigram_off`):
//!   - `BigramRecord[bigram_count]` (12 bytes each): `prev_id: u32`, `next_id: u32`,
//!     `cond_prob_q16: i16`, `pad: u16`
//! - Section 4 (`string_pool_off`):
//!   - Deduplicated UTF-8 string pool.

use memmap2::Mmap;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use super::compiler::is_cjk_char;
use super::config::ActiveDictManifest;
use super::ImeError;

/// Magic header for `TACTDICT v2` read-only memory-mapped dictionaries.
pub const BINARY_DICT_V2_MAGIC: [u8; 8] = *b"TACTDIC2";
/// Current `TACTDICT v2` format version.
pub const BINARY_DICT_V2_VERSION: u16 = 2;

pub const HEADER_V2_BYTES: usize = 64;
pub const BUCKET_COUNT: usize = 676;
pub const BUCKET_TABLE_BYTES: usize = (BUCKET_COUNT + 1) * 4;
pub const KEY_RECORD_BYTES: usize = 16;
pub const POSTING_RECORD_BYTES: usize = 16;
pub const BIGRAM_RECORD_BYTES: usize = 12;

pub const FLAG_HAS_BIGRAM: u8 = 0x01;
pub const FLAG_HAS_MIXED_EN: u8 = 0x02;

pub const KEY_MASK_PINYIN: u16 = 0x0001;
pub const KEY_MASK_INITIALS: u16 = 0x0002;
pub const KEY_MASK_ENGLISH: u16 = 0x0004;
pub const KEY_MASK_MIXED_EN: u16 = 0x0008;

/// Sentinel bit (`1 << 0`) stored in `PostingRecord::syl_boundary_mask` for multi-syllable
/// initials abbreviations (`KEY_MASK_INITIALS`). Real syllable boundaries only ever use bits `1..=31`.
pub const SYL_MASK_INITIALS: u32 = 1u32 << 0;

/// Logical layer classification stored in a `TACTDICT v2` file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DictLayerKind {
    BaseZh = 0,
    BaseEn = 1,
    TopicPack = 2,
}

impl DictLayerKind {
    pub fn from_u8(v: u8) -> Result<Self, ImeError> {
        match v {
            0 => Ok(Self::BaseZh),
            1 => Ok(Self::BaseEn),
            2 => Ok(Self::TopicPack),
            _ => Err(ImeError::CorruptedBinaryDict),
        }
    }
}

/// Parsed 64-byte `TACTDICT v2` file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DictV2Header {
    pub version: u16,
    pub layer_kind: DictLayerKind,
    pub flags: u8,
    pub priority_bias: i16,
    pub lexicon_count: u32,
    pub key_count: u32,
    pub bigram_count: u32,
    pub key_index_off: u64,
    pub postings_off: u64,
    pub bigram_off: u64,
    pub string_pool_off: u64,
}

/// Zero-copy borrowed posting view returned from [`MmapDictV2`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PostingView<'a> {
    pub word_id: u32,
    pub text: &'a str,
    pub unigram_q16: i16,
    pub syl_boundary_mask: u32,
    pub key_mask: u16,
}

#[derive(Debug)]
enum MappingBacking {
    Mmap(Mmap),
    Owned(Arc<[u8]>),
}

impl MappingBacking {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Mmap(m) => m,
            Self::Owned(b) => b,
        }
    }
}

/// Read-only `TACTDICT v2` binary dictionary supporting zero-allocation lookups over `mmap` or bytes.
#[derive(Debug)]
pub struct MmapDictV2 {
    backing: MappingBacking,
    header: DictV2Header,
    key_records_off: usize,
    postings_off: usize,
    bigram_off: usize,
    string_pool_off: usize,
    buckets_aligned: bool,
    bigram_prev_index: OnceLock<Vec<(u32, u16, u32)>>,
    surface_index: OnceLock<Vec<(u32, u16)>>,
    single_syl_keys_by_letter: OnceLock<[Vec<u32>; 26]>,
}

impl MmapDictV2 {
    /// Open and validate a `TACTDICT v2` file using OS read-only `mmap`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ImeError> {
        let file = File::open(path)?;
        // SAFETY: File is opened read-only for an immutable compiled dictionary artifact.
        let mmap = unsafe { Mmap::map(&file)? };
        Self::validate(MappingBacking::Mmap(mmap))
    }

    /// Wrap an in-memory `TACTDICT v2` byte buffer (used by unit tests & builtin fallback).
    pub fn from_bytes(bytes: Arc<[u8]>) -> Result<Self, ImeError> {
        Self::validate(MappingBacking::Owned(bytes))
    }

    fn validate(backing: MappingBacking) -> Result<Self, ImeError> {
        let bytes = backing.as_bytes();
        if bytes.len() < HEADER_V2_BYTES {
            return Err(ImeError::CorruptedBinaryDict);
        }
        if bytes[0..8] != BINARY_DICT_V2_MAGIC {
            return Err(ImeError::InvalidBinaryMagic);
        }
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if version != BINARY_DICT_V2_VERSION {
            return Err(ImeError::UnsupportedBinaryVersion(version));
        }
        let layer_kind = DictLayerKind::from_u8(bytes[10])?;
        let flags = bytes[11];
        let priority_bias = i16::from_le_bytes([bytes[12], bytes[13]]);
        let lexicon_count = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        let key_count = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        let bigram_count = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        let key_index_off = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
        let postings_off = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
        let bigram_off = u64::from_le_bytes(bytes[48..56].try_into().unwrap());
        let string_pool_off = u64::from_le_bytes(bytes[56..64].try_into().unwrap());

        let key_idx_usize =
            usize::try_from(key_index_off).map_err(|_| ImeError::CorruptedBinaryDict)?;
        let postings_usize =
            usize::try_from(postings_off).map_err(|_| ImeError::CorruptedBinaryDict)?;
        let bigram_usize =
            usize::try_from(bigram_off).map_err(|_| ImeError::CorruptedBinaryDict)?;
        let pool_usize =
            usize::try_from(string_pool_off).map_err(|_| ImeError::CorruptedBinaryDict)?;

        let key_records_off = key_idx_usize
            .checked_add(BUCKET_TABLE_BYTES)
            .ok_or(ImeError::CorruptedBinaryDict)?;
        let key_table_bytes = (key_count as usize)
            .checked_mul(KEY_RECORD_BYTES)
            .ok_or(ImeError::CorruptedBinaryDict)?;
        let post_table_bytes = (lexicon_count as usize)
            .checked_mul(POSTING_RECORD_BYTES)
            .ok_or(ImeError::CorruptedBinaryDict)?;
        let bg_table_bytes = (bigram_count as usize)
            .checked_mul(BIGRAM_RECORD_BYTES)
            .ok_or(ImeError::CorruptedBinaryDict)?;

        if key_idx_usize < HEADER_V2_BYTES
            || key_records_off.checked_add(key_table_bytes) > Some(postings_usize)
            || postings_usize.checked_add(post_table_bytes) > Some(bigram_usize)
            || bigram_usize.checked_add(bg_table_bytes) > Some(pool_usize)
            || pool_usize > bytes.len()
        {
            return Err(ImeError::CorruptedBinaryDict);
        }

        // Verify bucket table monotonicity & bounds.
        let mut prev_b = 0u32;
        for slot in 0..=BUCKET_COUNT {
            let off = key_idx_usize + slot * 4;
            let val = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            if val < prev_b || val > key_count {
                return Err(ImeError::CorruptedBinaryDict);
            }
            prev_b = val;
        }
        if prev_b != key_count {
            return Err(ImeError::CorruptedBinaryDict);
        }

        let mut dict = Self {
            backing,
            header: DictV2Header {
                version,
                layer_kind,
                flags,
                priority_bias,
                lexicon_count,
                key_count,
                bigram_count,
                key_index_off,
                postings_off,
                bigram_off,
                string_pool_off,
            },
            key_records_off,
            postings_off: postings_usize,
            bigram_off: bigram_usize,
            string_pool_off: pool_usize,
            buckets_aligned: true,
            bigram_prev_index: OnceLock::new(),
            surface_index: OnceLock::new(),
            single_syl_keys_by_letter: OnceLock::new(),
        };
        for b in 0..BUCKET_COUNT {
            let start = dict.read_bucket(b);
            let end = dict.read_bucket(b + 1);
            if start < end {
                let first_ok = dict
                    .read_key_code(start)
                    .is_some_and(|(k, _)| prefix_bucket(k) == b);
                let last_ok = dict
                    .read_key_code(end - 1)
                    .is_some_and(|(k, _)| prefix_bucket(k) == b);
                if !first_ok || !last_ok {
                    dict.buckets_aligned = false;
                    break;
                }
            }
        }
        Ok(dict)
    }

    pub fn header(&self) -> DictV2Header {
        self.header
    }

    pub fn len(&self) -> usize {
        self.header.lexicon_count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.header.lexicon_count == 0
    }

    pub fn key_count(&self) -> usize {
        self.header.key_count as usize
    }

    /// Look up all postings matching `code` exactly via O(1) 676-bucket narrowing + binary search.
    pub fn lookup_exact<'a>(&'a self, code: &str) -> Vec<PostingView<'a>> {
        let Some((key_idx, key_mask)) = self.find_key_index(code) else {
            return Vec::new();
        };
        let Some((start, cnt)) = self.read_key_postings_range(key_idx) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(cnt.min(64) as usize);
        for i in 0..cnt {
            if let Some(pv) = self.read_posting(start + i, key_mask) {
                out.push(pv);
            }
        }
        out
    }

    /// Return `true` if any key in this dictionary strictly extends `prefix` (`key.starts_with(prefix) && key != prefix`).
    pub fn has_longer_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() || self.header.key_count == 0 {
            return false;
        }
        let key_count = self.header.key_count as usize;
        let (mut lo, mut hi) = if self.buckets_aligned
            && prefix.len() >= 2
            && prefix.as_bytes()[0].is_ascii_lowercase()
            && prefix.as_bytes()[1].is_ascii_lowercase()
        {
            let b = prefix_bucket(prefix);
            (
                self.read_bucket(b) as usize,
                (self.read_bucket(b + 1) as usize).min(key_count),
            )
        } else {
            (0usize, key_count)
        };
        let prefix_bytes = prefix.as_bytes();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.read_key_bytes(mid as u32) {
                Some((c, _)) if c < prefix_bytes => lo = mid + 1,
                _ => hi = mid,
            }
        }
        for check_idx in lo..(lo + 4).min(key_count) {
            if let Some((c, _)) = self.read_key_bytes(check_idx as u32) {
                if !c.starts_with(prefix_bytes) {
                    return false;
                }
                if c != prefix_bytes {
                    return true;
                }
            }
        }
        false
    }

    /// Look up the 1-based `word_id` of an exact `(code, text)` entry (skipping pure-initials
    /// postings and entries with `word_id == 0`) without allocating a vector.
    pub fn lookup_word_id(&self, code: &str, text: &str) -> Option<u32> {
        let (key_idx, key_mask) = self.find_key_index(code)?;
        let (start, cnt) = self.read_key_postings_range(key_idx)?;
        for i in 0..cnt {
            if let Some(pv) = self.read_posting(start + i, key_mask) {
                if pv.syl_boundary_mask != SYL_MASK_INITIALS && pv.word_id != 0 && pv.text == text {
                    return Some(pv.word_id);
                }
            }
        }
        None
    }

    /// Look up pure-English (`KEY_MASK_ENGLISH`) postings for exact `lowercase_code`.
    pub fn lookup_exact_en<'a>(
        &'a self,
        lowercase_code: &str,
        max_results: usize,
    ) -> Vec<PostingView<'a>> {
        let Some((key_idx, key_mask)) = self.find_key_index(lowercase_code) else {
            return Vec::new();
        };
        if (key_mask & KEY_MASK_ENGLISH) == 0 && self.header.layer_kind != DictLayerKind::BaseEn {
            return Vec::new();
        }
        let Some((start, cnt)) = self.read_key_postings_range(key_idx) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(cnt.min(max_results as u32) as usize);
        for i in 0..cnt {
            if let Some(pv) = self.read_posting(start + i, key_mask) {
                out.push(pv);
                if out.len() >= max_results {
                    break;
                }
            }
        }
        out
    }

    /// Prefix search over pure-English (`KEY_MASK_ENGLISH`) keys inside a TopicPack or BaseEn layer.
    pub fn lookup_prefix_en<'a>(
        &'a self,
        prefix: &str,
        include_exact: bool,
        max_results: usize,
    ) -> Vec<(&'a str, PostingView<'a>)> {
        if prefix.is_empty() || self.header.key_count == 0 || max_results == 0 {
            return Vec::new();
        }
        let key_count = self.header.key_count as usize;
        let (mut lo, upper_hi) = if self.buckets_aligned
            && prefix.len() >= 2
            && prefix.as_bytes()[0].is_ascii_lowercase()
            && prefix.as_bytes()[1].is_ascii_lowercase()
        {
            let b = prefix_bucket(prefix);
            (
                self.read_bucket(b) as usize,
                (self.read_bucket(b + 1) as usize).min(key_count),
            )
        } else {
            (0usize, key_count)
        };
        let mut hi = upper_hi;
        let prefix_bytes = prefix.as_bytes();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.read_key_bytes(mid as u32) {
                Some((c, _)) if c < prefix_bytes => lo = mid + 1,
                _ => hi = mid,
            }
        }
        let mut out = Vec::new();
        let mut idx = lo;
        while idx < upper_hi {
            let Some((code, key_mask)) = self.read_key_code(idx as u32) else {
                break;
            };
            if !code.starts_with(prefix) {
                break;
            }
            if (!include_exact && code == prefix)
                || ((key_mask & KEY_MASK_ENGLISH) == 0
                    && self.header.layer_kind != DictLayerKind::BaseEn)
            {
                idx += 1;
                continue;
            }
            if let Some((start, cnt)) = self.read_key_postings_range(idx as u32) {
                for j in 0..cnt.min(4) {
                    if let Some(pv) = self.read_posting(start + j, key_mask) {
                        out.push((code, pv));
                    }
                }
            }
            idx += 1;
        }
        out.sort_by(|a, b| {
            let sa =
                (b.1.unigram_q16 as i32) - (b.0.len().saturating_sub(prefix.len()) as i32 * 10);
            let sb =
                (a.1.unigram_q16 as i32) - (a.0.len().saturating_sub(prefix.len()) as i32 * 10);
            sa.cmp(&sb).then_with(|| a.1.text.cmp(b.1.text))
        });
        out.truncate(max_results);
        out
    }
    /// (`0` skips boundary enforcement, e.g. for single-syllable or abbreviation queries).
    pub fn lookup_exact_filtered<'a>(
        &'a self,
        code: &str,
        expected_boundary_mask: u32,
        require_boundary_match: bool,
        max_results: usize,
    ) -> Vec<PostingView<'a>> {
        let mut out = Vec::new();
        self.push_exact_filtered(
            code,
            expected_boundary_mask,
            require_boundary_match,
            max_results,
            |pv| out.push(pv),
        );
        out
    }

    /// Stream exact boundary-filtered postings for `code` into a caller-provided closure without
    /// intermediate vector allocation.
    pub fn push_exact_filtered<'a, F: FnMut(PostingView<'a>)>(
        &'a self,
        code: &str,
        expected_boundary_mask: u32,
        require_boundary_match: bool,
        max_results: usize,
        mut sink: F,
    ) {
        if code.is_empty() || max_results == 0 {
            return;
        }
        let Some((key_idx, key_mask)) = self.find_key_index(code) else {
            return;
        };
        let Some((start, cnt)) = self.read_key_postings_range(key_idx) else {
            return;
        };
        let mut pushed = 0usize;
        for i in 0..cnt {
            if require_boundary_match {
                let Some((_unigram_q16, bmask)) = self.read_posting_meta(start + i) else {
                    continue;
                };
                if bmask != expected_boundary_mask {
                    continue;
                }
            }
            if let Some(pv) = self.read_posting(start + i, key_mask) {
                sink(pv);
                pushed += 1;
                if pushed >= max_results {
                    break;
                }
            }
        }
    }

    /// Lookup pure abbreviated initials postings (`SYL_MASK_INITIALS` under `KEY_MASK_INITIALS`),
    /// skipping full-pinyin postings inside the posting bucket so hybrid collision keys (`fa`,
    /// `ba`, `oe`, `wan`) never starve multi-char initial compounds.
    pub fn lookup_initials_filtered<'a>(
        &'a self,
        code: &str,
        max_results: usize,
    ) -> Vec<PostingView<'a>> {
        if code.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let Some((key_idx, key_mask)) = self.find_key_index(code) else {
            return Vec::new();
        };
        if (key_mask & KEY_MASK_INITIALS) == 0 {
            return Vec::new();
        }
        let Some((start, cnt)) = self.read_key_postings_range(key_idx) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(cnt.min(max_results as u32) as usize);
        for i in 0..cnt {
            let Some((_unigram_q16, bmask)) = self.read_posting_meta(start + i) else {
                continue;
            };
            if bmask != SYL_MASK_INITIALS
                && !((key_mask & KEY_MASK_PINYIN) == 0
                    && bmask == 0
                    && (key_mask & KEY_MASK_MIXED_EN) == 0)
            {
                continue;
            }
            if let Some(pv) = self.read_posting(start + i, key_mask) {
                if pv.text.chars().count() < 2 {
                    continue;
                }
                out.push(pv);
                if out.len() >= max_results {
                    break;
                }
            }
        }
        out
    }

    fn single_syl_keys_for_letter(&self, letter_idx: usize) -> &[u32] {
        let table = self.single_syl_keys_by_letter.get_or_init(|| {
            let mut by_letter: [Vec<u32>; 26] = std::array::from_fn(|_| Vec::new());
            let allowed_mask = KEY_MASK_PINYIN | KEY_MASK_MIXED_EN;
            for idx in 0..self.header.key_count {
                let Some((code_bytes, key_mask)) = self.read_key_bytes(idx) else {
                    continue;
                };
                if code_bytes.is_empty()
                    || code_bytes.len() > 6
                    || !code_bytes[0].is_ascii_lowercase()
                    || (key_mask & allowed_mask) == 0
                {
                    continue;
                }
                let Some((start, cnt)) = self.read_key_postings_range(idx) else {
                    continue;
                };
                for j in 0..cnt {
                    if let Some((_, bmask)) = self.read_posting_meta(start + j) {
                        if bmask == 0 {
                            by_letter[(code_bytes[0] - b'a') as usize].push(idx);
                            break;
                        }
                    }
                }
            }
            by_letter
        });
        &table[letter_idx]
    }

    #[allow(clippy::too_many_arguments)]
    fn push_prefix_key_postings<'a>(
        &'a self,
        code: &'a str,
        key_mask: u16,
        start: u32,
        cnt: u32,
        extra_pen: i32,
        per_key_take: u32,
        max_results: usize,
        is_en_layer: bool,
        prefer_single_syl: bool,
        primary_heap: &mut BinaryHeap<std::cmp::Reverse<PrefixRankItem<'a>>>,
        fallback_heap: &mut BinaryHeap<std::cmp::Reverse<PrefixRankItem<'a>>>,
    ) {
        let mut taken = 0u32;
        for j in 0..cnt {
            let Some((q16, bmask)) = self.read_posting_meta(start + j) else {
                break;
            };
            if bmask == SYL_MASK_INITIALS {
                continue;
            }
            let adjusted = (q16 as i32) - extra_pen;
            let target_is_fallback = prefer_single_syl && bmask != 0;
            let target_heap = if target_is_fallback {
                if !primary_heap.is_empty() {
                    continue;
                }
                &mut *fallback_heap
            } else {
                &mut *primary_heap
            };

            if target_heap.len() >= max_results {
                if let Some(min_item) = target_heap.peek() {
                    if adjusted < min_item.0.adjusted_score {
                        break;
                    }
                }
            }

            let Some(pv) = self.read_posting(start + j, key_mask) else {
                break;
            };
            if !is_en_layer
                && (pv.key_mask & KEY_MASK_INITIALS) != 0
                && pv.syl_boundary_mask == 0
                && (pv.key_mask & KEY_MASK_MIXED_EN) == 0
                && pv.text.chars().count() > 1
            {
                continue;
            }

            push_prefix_heap(
                target_heap,
                max_results,
                PrefixRankItem {
                    adjusted_score: adjusted,
                    code,
                    posting: pv,
                },
            );
            taken += 1;
            if taken >= per_key_take {
                break;
            }
        }
    }

    /// Prefix search over keys starting with `prefix` (including or excluding exact match),
    /// returning `(key_code, PostingView)` pairs ranked by closeness-adjusted `unigram_q16`
    /// descending up to `max_results` without lexicographic bucket-scan truncation.
    pub fn lookup_prefix<'a>(
        &'a self,
        prefix: &str,
        include_exact: bool,
        max_results: usize,
    ) -> Vec<(&'a str, PostingView<'a>)> {
        if prefix.is_empty() || self.header.key_count == 0 || max_results == 0 {
            return Vec::new();
        }
        let pbytes = prefix.as_bytes();
        let key_count = self.header.key_count as usize;
        let (mut lo, upper_hi) = if !self.buckets_aligned {
            (0usize, key_count)
        } else if prefix.len() >= 2
            && pbytes[0].is_ascii_lowercase()
            && pbytes[1].is_ascii_lowercase()
        {
            let b = prefix_bucket(prefix);
            (
                self.read_bucket(b) as usize,
                (self.read_bucket(b + 1) as usize).min(key_count),
            )
        } else if pbytes[0].is_ascii_lowercase() {
            let b0 = (pbytes[0] - b'a') as usize;
            (
                self.read_bucket(b0 * 26) as usize,
                (self.read_bucket((b0 + 1) * 26) as usize).min(key_count),
            )
        } else {
            (0usize, key_count)
        };

        let mut hi = upper_hi;
        let prefix_bytes = prefix.as_bytes();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.read_key_bytes(mid as u32) {
                Some((c, _)) if c < prefix_bytes => lo = mid + 1,
                _ => hi = mid,
            }
        }

        let is_en_layer = self.header.layer_kind == DictLayerKind::BaseEn;
        let prefer_single_syl =
            prefix.len() == 1 && self.header.layer_kind == DictLayerKind::BaseZh;
        let extra_pen_per_byte: i32 = if is_en_layer {
            10
        } else if prefer_single_syl {
            75
        } else {
            150
        };
        let per_key_take: u32 = if prefix.len() >= 2 { 4 } else { 3 };
        let allowed_mask = KEY_MASK_PINYIN | KEY_MASK_MIXED_EN;

        let mut primary_heap: BinaryHeap<std::cmp::Reverse<PrefixRankItem<'a>>> =
            BinaryHeap::with_capacity(max_results + 1);
        let mut fallback_heap: BinaryHeap<std::cmp::Reverse<PrefixRankItem<'a>>> =
            BinaryHeap::with_capacity(if prefer_single_syl {
                max_results + 1
            } else {
                0
            });

        // Fast lossless path for 1-letter BaseZh prefix (`s`, `z`, `d`, ...): inspect only the
        // ~15-28 indexed single-syllable (`bmask == 0`) keys starting with that letter rather than
        // scanning all 20,000+ multi-syllable keys in the bucket.
        if prefer_single_syl && pbytes[0].is_ascii_lowercase() {
            let fast_keys = self.single_syl_keys_for_letter((pbytes[0] - b'a') as usize);
            for &kidx in fast_keys {
                let Some((code_bytes, key_mask)) = self.read_key_bytes(kidx) else {
                    continue;
                };
                if !include_exact && code_bytes == prefix_bytes {
                    continue;
                }
                let Some((start, cnt)) = self.read_key_postings_range(kidx) else {
                    continue;
                };
                if cnt == 0 {
                    continue;
                }
                let extra_pen = (code_bytes.len().saturating_sub(prefix.len()) as i32)
                    .saturating_mul(extra_pen_per_byte);
                if primary_heap.len() >= max_results {
                    if let Some((top_q16, _)) = self.read_posting_meta(start) {
                        let max_possible = (top_q16 as i32) - extra_pen;
                        let heap_floor = primary_heap
                            .peek()
                            .map(|r| r.0.adjusted_score)
                            .unwrap_or(i32::MIN);
                        if max_possible < heap_floor {
                            continue;
                        }
                    }
                }
                let Ok(code) = std::str::from_utf8(code_bytes) else {
                    continue;
                };
                self.push_prefix_key_postings(
                    code,
                    key_mask,
                    start,
                    cnt,
                    extra_pen,
                    per_key_take,
                    max_results,
                    is_en_layer,
                    prefer_single_syl,
                    &mut primary_heap,
                    &mut fallback_heap,
                );
            }
        }

        let mut idx = if prefer_single_syl && !primary_heap.is_empty() {
            upper_hi
        } else {
            lo
        };
        while idx < upper_hi {
            let Some((code_bytes, key_mask)) = self.read_key_bytes(idx as u32) else {
                break;
            };
            if !code_bytes.starts_with(prefix_bytes) {
                break;
            }
            if (!include_exact && code_bytes == prefix_bytes)
                || (!is_en_layer && (key_mask & allowed_mask) == 0)
            {
                idx += 1;
                continue;
            }
            let Some((start, cnt)) = self.read_key_postings_range(idx as u32) else {
                idx += 1;
                continue;
            };
            if cnt == 0 {
                idx += 1;
                continue;
            }

            let extra_pen = (code_bytes.len().saturating_sub(prefix.len()) as i32)
                .saturating_mul(extra_pen_per_byte);

            // Fast key-level cutoff: postings within each key are sorted by `unigram_q16` DESC,
            // so `start` provides an exact upper bound for every posting in this key.
            if primary_heap.len() >= max_results {
                if let Some((top_q16, top_bmask)) = self.read_posting_meta(start) {
                    let max_possible = (top_q16 as i32) - extra_pen;
                    let heap_floor = primary_heap
                        .peek()
                        .map(|r| r.0.adjusted_score)
                        .unwrap_or(i32::MIN);
                    if max_possible < heap_floor && (!prefer_single_syl || top_bmask == 0) {
                        idx += 1;
                        continue;
                    }
                }
            }

            let Ok(code) = std::str::from_utf8(code_bytes) else {
                idx += 1;
                continue;
            };
            self.push_prefix_key_postings(
                code,
                key_mask,
                start,
                cnt,
                extra_pen,
                per_key_take,
                max_results,
                is_en_layer,
                prefer_single_syl,
                &mut primary_heap,
                &mut fallback_heap,
            );
            idx += 1;
        }

        let chosen = if !primary_heap.is_empty() {
            primary_heap
        } else {
            fallback_heap
        };
        let mut items: Vec<PrefixRankItem<'a>> = chosen.into_iter().map(|r| r.0).collect();
        items.sort_by(|a, b| cmp_prefix_rank(b, a));
        items.into_iter().map(|it| (it.code, it.posting)).collect()
    }

    /// Look up multi-syllable entries matching apostrophe-segmented mixed queries (e.g.
    /// `["fan", "g"]` -> `"反感"` without colliding with `"方案"`/`"方"`, `["chuang", "z"]`,
    /// `["z", "g"]`, `["zhuan", "j", "s"]`).
    pub fn lookup_mixed_apostrophe<'a>(
        &'a self,
        segs: &[&str],
        max_results: usize,
    ) -> Vec<(&'a str, PostingView<'a>, usize)> {
        let Some(&prefix0) = segs.first() else {
            return Vec::new();
        };
        if segs.len() < 2 || prefix0.is_empty() || self.header.key_count == 0 || max_results == 0 {
            return Vec::new();
        }

        // Concatenate all leading complete syllables (segs[0..k]) plus segs[k] as an exact key prefix.
        // Because `match_code_against_apostrophe_segs` enforces exact equality on complete non-final
        // segments, every matching key must start with this tightened prefix (e.g. `xi'z` -> `xiz`).
        let mut exact_prefix = String::with_capacity(prefix0.len() + 8);
        for (idx, &seg) in segs.iter().enumerate() {
            exact_prefix.push_str(seg);
            let is_complete_syl = idx + 1 < segs.len()
                && seg.len() >= 2
                && super::syllable::is_valid_pinyin_syllable(seg);
            if !is_complete_syl {
                break;
            }
        }
        let search_prefix = exact_prefix.as_str();
        let pbytes = search_prefix.as_bytes();
        let key_count = self.header.key_count as usize;
        let mut heap: std::collections::BinaryHeap<ApostropheHeapItem<'a>> =
            std::collections::BinaryHeap::with_capacity(max_results.saturating_add(1));

        let mut scan_key_range = |mut idx: usize, hi: usize| {
            while idx < hi {
                let Some((code, key_mask)) = self.read_key_code(idx as u32) else {
                    break;
                };
                if !code.starts_with(search_prefix) {
                    if search_prefix.len() >= 2 || code.as_bytes().first() != Some(&pbytes[0]) {
                        break;
                    }
                    idx += 1;
                    continue;
                }
                if ((key_mask & KEY_MASK_PINYIN) != 0
                    || self.header.layer_kind != DictLayerKind::BaseZh)
                    && key_could_match_segs(code.as_bytes(), segs)
                {
                    if let Some((start, cnt)) = self.read_key_postings_range(idx as u32) {
                        for j in 0..cnt {
                            let Some((unigram_q16, bmask)) = self.read_posting_meta(start + j)
                            else {
                                continue;
                            };
                            let Some(match_quality) =
                                match_code_against_apostrophe_segs(code, bmask, segs)
                            else {
                                continue;
                            };
                            if heap.len() == max_results {
                                if let Some(worst) = heap.peek() {
                                    if (match_quality, unigram_q16, std::cmp::Reverse(code.len()))
                                        < (
                                            worst.quality,
                                            worst.unigram_q16,
                                            std::cmp::Reverse(worst.code.len()),
                                        )
                                    {
                                        continue;
                                    }
                                }
                            }
                            if let Some(pv) = self.read_posting(start + j, key_mask) {
                                heap.push(ApostropheHeapItem {
                                    code,
                                    pv,
                                    quality: match_quality,
                                    unigram_q16,
                                });
                                if heap.len() > max_results {
                                    heap.pop();
                                }
                            }
                        }
                    }
                }
                idx += 1;
            }
        };

        if search_prefix.len() == 1 && pbytes[0].is_ascii_lowercase() && self.buckets_aligned {
            // Walk all 26 second-letter sub-buckets losslessly so no bucket can starve another.
            let b0 = (pbytes[0] - b'a') as usize;
            let lo = self.read_bucket(b0 * 26) as usize;
            let hi = (self.read_bucket((b0 + 1) * 26) as usize).min(key_count);
            scan_key_range(lo, hi);
        } else {
            let (mut lo, upper_hi) = if !self.buckets_aligned {
                (0usize, key_count)
            } else if search_prefix.len() >= 2
                && pbytes[0].is_ascii_lowercase()
                && pbytes[1].is_ascii_lowercase()
            {
                let b = prefix_bucket(search_prefix);
                (
                    self.read_bucket(b) as usize,
                    (self.read_bucket(b + 1) as usize).min(key_count),
                )
            } else {
                (0usize, key_count)
            };
            let mut hi = upper_hi;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match self.read_key_code(mid as u32) {
                    Some((c, _)) if c < search_prefix => lo = mid + 1,
                    _ => hi = mid,
                }
            }
            scan_key_range(lo, upper_hi);
        }

        let mut results: Vec<(&'a str, PostingView<'a>, usize)> = heap
            .into_iter()
            .map(|it| (it.code, it.pv, it.quality))
            .collect();
        results.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.unigram_q16.cmp(&a.1.unigram_q16))
                .then_with(|| a.0.len().cmp(&b.0.len()))
                .then_with(|| a.1.text.cmp(b.1.text))
        });
        results
    }

    /// Binary-search a quantized bigram log-probability score `P(next | prev)` in Q16.
    pub fn lookup_bigram(&self, prev_word_id: u32, next_word_id: u32) -> Option<i16> {
        let count = self.header.bigram_count as usize;
        if count == 0 || prev_word_id == 0 || next_word_id == 0 {
            return None;
        }
        let target = ((prev_word_id as u64) << 32) | (next_word_id as u64);
        let bytes = self.backing.as_bytes();
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = self.bigram_off + mid * BIGRAM_RECORD_BYTES;
            let rec = &bytes[off..off + BIGRAM_RECORD_BYTES];
            let p = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            let n = u32::from_le_bytes(rec[4..8].try_into().unwrap());
            let key = ((p as u64) << 32) | (n as u64);
            match key.cmp(&target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    return Some(i16::from_le_bytes([rec[8], rec[9]]));
                }
            }
        }
        None
    }

    /// Resolve a surface `text` to a `word_id` that participates as a `prev_id` in the
    /// bigram table, using a lazy zero-copy reverse index over the string pool.
    pub fn lookup_bigram_prev_word_id(&self, text: &str) -> Option<u32> {
        if text.is_empty() || self.header.bigram_count == 0 {
            return None;
        }
        let index = self
            .bigram_prev_index
            .get_or_init(|| self.build_bigram_prev_index());
        index
            .binary_search_by(|&(off, len, _)| self.pool_str(off, len).unwrap_or("").cmp(text))
            .ok()
            .map(|pos| index[pos].2)
    }

    fn build_bigram_prev_index(&self) -> Vec<(u32, u16, u32)> {
        let bigram_count = self.header.bigram_count as usize;
        let lex_count = self.header.lexicon_count as usize;
        if bigram_count == 0 || lex_count == 0 {
            return Vec::new();
        }

        let bytes = self.backing.as_bytes();
        let mut prev_ids = Vec::with_capacity(bigram_count.min(16_384));
        for i in 0..bigram_count {
            let off = self.bigram_off + i * BIGRAM_RECORD_BYTES;
            let prev_id = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
            if prev_id != 0 && prev_ids.last().copied() != Some(prev_id) {
                prev_ids.push(prev_id);
            }
        }
        prev_ids.sort_unstable();
        prev_ids.dedup();
        if prev_ids.is_empty() {
            return Vec::new();
        }

        let mut seen = vec![false; prev_ids.len()];
        let mut found = 0usize;
        let mut entries: Vec<(u32, u16, u32)> = Vec::with_capacity(prev_ids.len());
        for i in 0..lex_count {
            let off = self.postings_off + i * POSTING_RECORD_BYTES;
            let rec = &bytes[off..off + POSTING_RECORD_BYTES];
            let word_id = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            if let Ok(pos) = prev_ids.binary_search(&word_id) {
                if !seen[pos] {
                    seen[pos] = true;
                    let text_off = u32::from_le_bytes(rec[4..8].try_into().unwrap());
                    let text_len = u16::from_le_bytes(rec[8..10].try_into().unwrap());
                    if text_len > 0 && self.pool_str(text_off, text_len).is_some() {
                        entries.push((text_off, text_len, word_id));
                    }
                    found += 1;
                    if found == prev_ids.len() {
                        break;
                    }
                }
            }
        }

        entries.sort_by(|a, b| {
            self.pool_str(a.0, a.1)
                .unwrap_or("")
                .cmp(self.pool_str(b.0, b.1).unwrap_or(""))
        });
        entries
    }

    /// Return `true` if `text` exists as any posting surface text in this dictionary.
    pub fn contains_surface_text(&self, text: &str) -> bool {
        if text.is_empty() || self.header.lexicon_count == 0 {
            return false;
        }
        let index = self
            .surface_index
            .get_or_init(|| self.build_surface_index());
        index
            .binary_search_by(|&(off, len)| self.pool_str(off, len).unwrap_or("").cmp(text))
            .is_ok()
    }

    fn build_surface_index(&self) -> Vec<(u32, u16)> {
        let lex_count = self.header.lexicon_count as usize;
        if lex_count == 0 {
            return Vec::new();
        }
        let bytes = self.backing.as_bytes();
        let mut entries: Vec<(u32, u16)> = Vec::with_capacity(lex_count);
        for i in 0..lex_count {
            let off = self.postings_off + i * POSTING_RECORD_BYTES;
            let rec = &bytes[off..off + POSTING_RECORD_BYTES];
            let text_off = u32::from_le_bytes(rec[4..8].try_into().unwrap());
            let text_len = u16::from_le_bytes(rec[8..10].try_into().unwrap());
            if text_len > 0 && self.pool_str(text_off, text_len).is_some() {
                entries.push((text_off, text_len));
            }
        }
        entries.sort_by(|a, b| {
            self.pool_str(a.0, a.1)
                .unwrap_or("")
                .cmp(self.pool_str(b.0, b.1).unwrap_or(""))
        });
        entries.dedup_by(|a, b| self.pool_str(a.0, a.1) == self.pool_str(b.0, b.1));
        entries
    }

    /// Visit every key starting with lowercase ASCII `first_letter` in bucket order without allocation,
    /// passing `(code, key_mask, top_unigram_q16)`.
    pub fn for_each_key_with_first_letter(
        &self,
        first_letter: u8,
        mut f: impl FnMut(&str, u16, i16),
    ) {
        if self.header.key_count == 0 {
            return;
        }
        let key_count = self.header.key_count as usize;
        let (start_idx, end_idx) = if self.buckets_aligned && first_letter.is_ascii_lowercase() {
            let b0 = (first_letter - b'a') as usize;
            (
                self.read_bucket(b0 * 26) as usize,
                (self.read_bucket((b0 + 1) * 26) as usize).min(key_count),
            )
        } else {
            (0usize, key_count)
        };
        for key_idx in start_idx..end_idx {
            let Some((code, key_mask)) = self.read_key_code(key_idx as u32) else {
                continue;
            };
            if code.as_bytes().first() != Some(&first_letter) {
                continue;
            }
            let top_unigram = self
                .read_key_postings_range(key_idx as u32)
                .filter(|&(_, cnt)| cnt > 0)
                .and_then(|(start, _)| self.read_posting_meta(start))
                .map(|(u, _)| u)
                .unwrap_or(-10_000);
            f(code, key_mask, top_unigram);
        }
    }

    /// Enumerate all `(code, text, unigram_q16)` entries (useful for inspection/testing).
    pub fn iter_all(&self) -> Vec<(String, String, i16)> {
        let mut out = Vec::with_capacity(self.len());
        for k in 0..self.header.key_count {
            if let (Some((code, mask)), Some((start, cnt))) =
                (self.read_key_code(k), self.read_key_postings_range(k))
            {
                for i in 0..cnt {
                    if let Some(pv) = self.read_posting(start + i, mask) {
                        out.push((code.to_string(), pv.text.to_string(), pv.unigram_q16));
                    }
                }
            }
        }
        out
    }

    fn read_bucket(&self, bucket: usize) -> u32 {
        let idx = bucket.min(BUCKET_COUNT);
        let off = self.header.key_index_off as usize + idx * 4;
        let bytes = self.backing.as_bytes();
        u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
    }

    fn find_key_index(&self, code: &str) -> Option<(u32, u16)> {
        if code.is_empty() || self.header.key_count == 0 {
            return None;
        }
        let (mut lo, mut hi) = if self.buckets_aligned && code.len() >= 2 {
            let b = prefix_bucket(code);
            (
                self.read_bucket(b) as usize,
                self.read_bucket(b + 1) as usize,
            )
        } else {
            (0usize, self.header.key_count as usize)
        };
        let code_bytes = code.as_bytes();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (mid_bytes, mask) = self.read_key_bytes(mid as u32)?;
            match mid_bytes.cmp(code_bytes) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some((mid as u32, mask)),
            }
        }
        None
    }

    fn read_key_bytes(&self, key_idx: u32) -> Option<(&[u8], u16)> {
        if key_idx >= self.header.key_count {
            return None;
        }
        let off = self.key_records_off + (key_idx as usize) * KEY_RECORD_BYTES;
        let rec = self.backing.as_bytes().get(off..off + KEY_RECORD_BYTES)?;
        let code_off = u32::from_le_bytes(rec[0..4].try_into().unwrap());
        let code_len = u16::from_le_bytes(rec[4..6].try_into().unwrap());
        let mask = u16::from_le_bytes(rec[6..8].try_into().unwrap());
        let bytes = self.pool_bytes(code_off, code_len)?;
        Some((bytes, mask))
    }

    fn read_key_code(&self, key_idx: u32) -> Option<(&str, u16)> {
        if key_idx >= self.header.key_count {
            return None;
        }
        let off = self.key_records_off + (key_idx as usize) * KEY_RECORD_BYTES;
        let rec = self.backing.as_bytes().get(off..off + KEY_RECORD_BYTES)?;
        let code_off = u32::from_le_bytes(rec[0..4].try_into().unwrap());
        let code_len = u16::from_le_bytes(rec[4..6].try_into().unwrap());
        let mask = u16::from_le_bytes(rec[6..8].try_into().unwrap());
        let code = self.pool_str(code_off, code_len)?;
        Some((code, mask))
    }

    fn read_key_postings_range(&self, key_idx: u32) -> Option<(u32, u32)> {
        if key_idx >= self.header.key_count {
            return None;
        }
        let off = self.key_records_off + (key_idx as usize) * KEY_RECORD_BYTES;
        let rec = self.backing.as_bytes().get(off..off + KEY_RECORD_BYTES)?;
        let start = u32::from_le_bytes(rec[8..12].try_into().unwrap());
        let cnt = u32::from_le_bytes(rec[12..16].try_into().unwrap());
        if start.checked_add(cnt)? > self.header.lexicon_count {
            return None;
        }
        Some((start, cnt))
    }

    fn read_posting_meta(&self, posting_idx: u32) -> Option<(i16, u32)> {
        if posting_idx >= self.header.lexicon_count {
            return None;
        }
        let off = self.postings_off + (posting_idx as usize) * POSTING_RECORD_BYTES;
        let rec = self
            .backing
            .as_bytes()
            .get(off..off + POSTING_RECORD_BYTES)?;
        let unigram_q16 = i16::from_le_bytes(rec[10..12].try_into().unwrap());
        let syl_boundary_mask = u32::from_le_bytes(rec[12..16].try_into().unwrap());
        Some((unigram_q16, syl_boundary_mask))
    }

    fn read_posting(&self, posting_idx: u32, key_mask: u16) -> Option<PostingView<'_>> {
        if posting_idx >= self.header.lexicon_count {
            return None;
        }
        let off = self.postings_off + (posting_idx as usize) * POSTING_RECORD_BYTES;
        let rec = self
            .backing
            .as_bytes()
            .get(off..off + POSTING_RECORD_BYTES)?;
        let word_id = u32::from_le_bytes(rec[0..4].try_into().unwrap());
        let text_off = u32::from_le_bytes(rec[4..8].try_into().unwrap());
        let text_len = u16::from_le_bytes(rec[8..10].try_into().unwrap());
        let unigram_q16 = i16::from_le_bytes(rec[10..12].try_into().unwrap());
        let syl_boundary_mask = u32::from_le_bytes(rec[12..16].try_into().unwrap());
        let text = self.pool_str(text_off, text_len)?;
        Some(PostingView {
            word_id,
            text,
            unigram_q16,
            syl_boundary_mask,
            key_mask,
        })
    }

    fn pool_bytes(&self, off: u32, len: u16) -> Option<&[u8]> {
        let start = self.string_pool_off.checked_add(off as usize)?;
        let end = start.checked_add(len as usize)?;
        self.backing.as_bytes().get(start..end)
    }

    fn pool_str(&self, off: u32, len: u16) -> Option<&str> {
        let slice = self.pool_bytes(off, len)?;
        std::str::from_utf8(slice).ok()
    }
}

/// Compute the monotonic `[0..676)` bucket index from the first two bytes of a key
/// so lexicographic key order `a <= b` always implies `prefix_bucket(a) <= prefix_bucket(b)`.
pub fn prefix_bucket(code: &str) -> usize {
    let bytes = code.as_bytes();
    let Some(&raw0) = bytes.first() else {
        return 0;
    };
    if raw0 < b'a' {
        return 0;
    }
    if raw0 > b'z' {
        return BUCKET_COUNT - 1;
    }
    let b0 = raw0 - b'a';
    let b1 = bytes.get(1).copied().unwrap_or(b'a').clamp(b'a', b'z') - b'a';
    (b0 as usize) * 26 + (b1 as usize)
}

/// One loaded layer inside [`LayeredDictionary`].
#[derive(Debug)]
pub struct DictLayer {
    pub id: String,
    pub kind: DictLayerKind,
    pub priority_bias: i32,
    pub dict: MmapDictV2,
}

/// A hit retrieved across layers with its effective layer bias applied.
#[derive(Debug, Clone)]
pub struct LayeredHit<'a> {
    pub layer_index: usize,
    pub layer_kind: DictLayerKind,
    pub posting: PostingView<'a>,
    pub effective_unigram_q16: i32,
    /// `BaseZh` `word_id` associated with this entry (`0` if absent in `BaseZh` or non-Chinese).
    pub base_zh_word_id: u32,
}

/// 4-layer read-only dictionary stack (Layer 0 BaseZh + Layer 1 BaseEn + Layer 2..N TopicPacks).
#[derive(Debug, Default)]
pub struct LayeredDictionary {
    base_zh: Option<MmapDictV2>,
    base_en: Option<MmapDictV2>,
    topic_packs: Vec<DictLayer>,
}

impl LayeredDictionary {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_layers(
        base_zh: Option<MmapDictV2>,
        base_en: Option<MmapDictV2>,
        mut topic_packs: Vec<DictLayer>,
    ) -> Self {
        for layer in &mut topic_packs {
            layer.priority_bias = layer.priority_bias.clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
        }
        Self {
            base_zh,
            base_en,
            topic_packs,
        }
    }

    pub fn set_base_zh(&mut self, dict: MmapDictV2) {
        self.base_zh = Some(dict);
    }

    pub fn set_base_en(&mut self, dict: MmapDictV2) {
        self.base_en = Some(dict);
    }

    pub fn add_topic_pack(&mut self, mut layer: DictLayer) {
        layer.priority_bias = layer.priority_bias.clamp(
            super::config::MIN_LAYER_PRIORITY_BIAS,
            super::config::MAX_LAYER_PRIORITY_BIAS,
        );
        self.topic_packs.push(layer);
    }

    pub fn base_zh(&self) -> Option<&MmapDictV2> {
        self.base_zh.as_ref()
    }

    pub fn base_en(&self) -> Option<&MmapDictV2> {
        self.base_en.as_ref()
    }

    pub fn topic_packs(&self) -> &[DictLayer] {
        &self.topic_packs
    }

    /// Load `base_zh.tactdict`, `base_en.tactdict`, and enabled topic packs from disk directories.
    ///
    /// Search order for `base_zh`/`base_en`:
    /// 1. Explicit filenames in `active_manifest` inside `data_dicts_dir`
    /// 2. `<data_dicts_dir>/base_zh.tactdict`
    /// 3. `<install_dicts_dir>/base_zh.tactdict`
    pub fn load_from_dirs(
        data_dicts_dir: Option<&Path>,
        install_dicts_dir: Option<&Path>,
        active_manifest: &ActiveDictManifest,
    ) -> Self {
        let resolve_base = |explicit: Option<&str>, default_name: &str| -> Option<MmapDictV2> {
            let mut candidates = Vec::new();
            if let (Some(dir), Some(file)) = (data_dicts_dir, explicit) {
                if !file.trim().is_empty() {
                    candidates.push(dir.join(file));
                }
            }
            if let Some(dir) = data_dicts_dir {
                candidates.push(dir.join(default_name));
            }
            if let Some(dir) = install_dicts_dir {
                candidates.push(dir.join(default_name));
            }
            for path in candidates {
                if path.is_file() {
                    if let Ok(m) = MmapDictV2::open(&path) {
                        return Some(m);
                    }
                }
            }
            None
        };

        let normalized_manifest = active_manifest.normalized();
        let base_zh = resolve_base(
            normalized_manifest.base_zh_file.as_deref(),
            "base_zh.tactdict",
        );
        let base_en = resolve_base(
            normalized_manifest.base_en_file.as_deref(),
            "base_en.tactdict",
        );

        let builtin_manifest = install_dicts_dir
            .map(|dir| {
                dir.join("packs")
                    .join(super::config::BUILTIN_MANIFEST_FILENAME)
            })
            .filter(|p| p.is_file())
            .and_then(|p| super::config::BuiltinDictManifest::load_or_default(&p).ok())
            .unwrap_or_default();
        let mut builtin_by_id: std::collections::HashMap<&str, &super::config::ActivePackRecord> =
            std::collections::HashMap::with_capacity(builtin_manifest.packs.len());
        for b in &builtin_manifest.packs {
            if !b.id.trim().is_empty() {
                builtin_by_id.insert(b.id.as_str(), b);
            }
        }

        let data_packs_dir = data_dicts_dir.map(|dir| dir.join("packs"));
        let install_packs_dir = install_dicts_dir.map(|dir| dir.join("packs"));
        let mut managed_ids: std::collections::HashSet<String> =
            std::collections::HashSet::with_capacity(normalized_manifest.packs.len());
        let mut topic_packs = Vec::new();

        for pack in &normalized_manifest.packs {
            if !pack.id.trim().is_empty() {
                managed_ids.insert(pack.id.clone());
            }
            if !pack.enabled || pack.filename.trim().is_empty() {
                continue;
            }
            let bias = (pack.priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );

            // If an upgraded bundled pack is strictly newer than the cached active record, prefer
            // the newer bundled copy while keeping the user's priority_bias override.
            let mut loaded_dict: Option<MmapDictV2> = None;
            if let (Some(builtin), Some(inst_packs)) = (
                builtin_by_id.get(pack.id.as_str()),
                install_packs_dir.as_ref(),
            ) {
                if builtin.enabled
                    && !builtin.filename.trim().is_empty()
                    && super::config::compare_pack_versions(&builtin.version, &pack.version)
                        == Ordering::Greater
                {
                    let bundled_path = inst_packs.join(&builtin.filename);
                    if bundled_path.is_file() {
                        if let Ok(d) = MmapDictV2::open(&bundled_path) {
                            loaded_dict = Some(d);
                        }
                    }
                }
            }

            if loaded_dict.is_none() {
                if let Some(ref d_packs) = data_packs_dir {
                    let p = d_packs.join(&pack.filename);
                    if p.is_file() {
                        if let Ok(d) = MmapDictV2::open(&p) {
                            loaded_dict = Some(d);
                        }
                    }
                }
            }
            if loaded_dict.is_none() {
                if let Some(ref i_packs) = install_packs_dir {
                    let p = i_packs.join(&pack.filename);
                    if p.is_file() {
                        if let Ok(d) = MmapDictV2::open(&p) {
                            loaded_dict = Some(d);
                        }
                    }
                }
            }

            if let Some(dict) = loaded_dict {
                topic_packs.push(DictLayer {
                    id: pack.id.clone(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: bias,
                    dict,
                });
            }
        }

        // Auto-load any bundled built-in topic packs not yet explicitly listed in dicts_active.json.
        if let Some(ref inst_packs) = install_packs_dir {
            for builtin in &builtin_manifest.packs {
                if !builtin.enabled
                    || builtin.id.trim().is_empty()
                    || builtin.filename.trim().is_empty()
                    || managed_ids.contains(&builtin.id)
                {
                    continue;
                }
                let pack_path = inst_packs.join(&builtin.filename);
                if pack_path.is_file() {
                    if let Ok(dict) = MmapDictV2::open(&pack_path) {
                        topic_packs.push(DictLayer {
                            id: builtin.id.clone(),
                            kind: DictLayerKind::TopicPack,
                            priority_bias: (builtin.priority_bias as i32).clamp(
                                super::config::MIN_LAYER_PRIORITY_BIAS,
                                super::config::MAX_LAYER_PRIORITY_BIAS,
                            ),
                            dict,
                        });
                    }
                }
            }
        }

        Self {
            base_zh,
            base_en,
            topic_packs,
        }
    }

    /// Query Chinese & topic layers for an exact pinyin key, enforcing syllable boundaries when requested.
    pub fn lookup_zh_exact<'a>(
        &'a self,
        code: &str,
        expected_boundary_mask: u32,
        require_boundary_match: bool,
        max_per_layer: usize,
    ) -> Vec<LayeredHit<'a>> {
        let mut hits = Vec::new();
        self.lookup_zh_exact_into(
            code,
            expected_boundary_mask,
            require_boundary_match,
            max_per_layer,
            &mut hits,
        );
        hits
    }

    /// Reusing `out` to avoid per-call heap allocations, query Chinese & topic layers for an
    /// exact pinyin key.
    pub fn lookup_zh_exact_into<'a>(
        &'a self,
        code: &str,
        expected_boundary_mask: u32,
        require_boundary_match: bool,
        max_per_layer: usize,
        out: &mut Vec<LayeredHit<'a>>,
    ) {
        out.clear();
        if let Some(base) = &self.base_zh {
            let base_bias = (base.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            base.push_exact_filtered(
                code,
                expected_boundary_mask,
                require_boundary_match,
                max_per_layer,
                |pv| {
                    out.push(LayeredHit {
                        layer_index: 0,
                        layer_kind: DictLayerKind::BaseZh,
                        effective_unigram_q16: pv.unigram_q16 as i32 + base_bias,
                        base_zh_word_id: pv.word_id,
                        posting: pv,
                    });
                },
            );
        }
        if self.topic_packs.is_empty() {
            // `compiler.rs` sorts each key's postings by `(unigram_q16 DESC, text ASC)` and
            // `base_bias` is uniform within layer 0, so `out` is already in canonical order.
            return;
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            layer.dict.push_exact_filtered(
                code,
                expected_boundary_mask,
                require_boundary_match,
                max_per_layer,
                |pv| {
                    out.push(LayeredHit {
                        layer_index: idx + 2,
                        layer_kind: DictLayerKind::TopicPack,
                        effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                        base_zh_word_id: 0,
                        posting: pv,
                    });
                },
            );
        }
        out.sort_by(|a, b| {
            b.effective_unigram_q16
                .cmp(&a.effective_unigram_q16)
                .then_with(|| a.layer_index.cmp(&b.layer_index))
                .then_with(|| a.posting.text.cmp(b.posting.text))
        });
    }

    /// Query pure abbreviated initials (`SYL_MASK_INITIALS`) across Chinese base + topic layers,
    /// sorted by `effective_unigram_q16` descending and deduplicated by `posting.text` before
    /// truncation (preserving any overlapping `BaseZh` `word_id`).
    pub fn lookup_zh_initials<'a>(&'a self, code: &str, max_results: usize) -> Vec<LayeredHit<'a>> {
        if code.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let mut hits = Vec::new();
        let max_per_layer = max_results.max(8);
        if let Some(base) = &self.base_zh {
            let base_bias = (base.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            for pv in base.lookup_initials_filtered(code, max_per_layer) {
                hits.push(LayeredHit {
                    layer_index: 0,
                    layer_kind: DictLayerKind::BaseZh,
                    effective_unigram_q16: pv.unigram_q16 as i32 + base_bias,
                    base_zh_word_id: pv.word_id,
                    posting: pv,
                });
            }
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            for pv in layer.dict.lookup_initials_filtered(code, max_per_layer) {
                hits.push(LayeredHit {
                    layer_index: idx + 2,
                    layer_kind: DictLayerKind::TopicPack,
                    effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                    base_zh_word_id: 0,
                    posting: pv,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.effective_unigram_q16
                .cmp(&a.effective_unigram_q16)
                .then_with(|| a.layer_index.cmp(&b.layer_index))
                .then_with(|| a.posting.text.cmp(b.posting.text))
        });
        let mut deduped: Vec<LayeredHit<'a>> = Vec::with_capacity(hits.len().min(max_results));
        for hit in hits {
            if let Some(existing) = deduped
                .iter_mut()
                .find(|d| d.posting.text == hit.posting.text)
            {
                if existing.base_zh_word_id == 0 && hit.base_zh_word_id != 0 {
                    existing.base_zh_word_id = hit.base_zh_word_id;
                }
            } else {
                deduped.push(hit);
            }
        }
        deduped.truncate(max_results);
        if !self.topic_packs.is_empty() && self.base_zh.is_some() {
            for hit in &mut deduped {
                if hit.base_zh_word_id == 0 {
                    hit.base_zh_word_id = self.lookup_base_zh_word_id(code, hit.posting.text);
                }
            }
        }
        deduped
    }

    /// Resolve the 1-based `BaseZh` `word_id` for `(code, text)` (`0` if absent or non-BaseZh).
    pub fn lookup_base_zh_word_id(&self, code: &str, text: &str) -> u32 {
        self.base_zh
            .as_ref()
            .and_then(|d| d.lookup_word_id(code, text))
            .unwrap_or(0)
    }

    /// Return `true` if `base_zh` or any loaded topic pack contains a key strictly extending `prefix`.
    pub fn has_zh_longer_prefix(&self, prefix: &str) -> bool {
        if self
            .base_zh
            .as_ref()
            .is_some_and(|b| b.has_longer_prefix(prefix))
        {
            return true;
        }
        self.topic_packs
            .iter()
            .any(|layer| layer.dict.has_longer_prefix(prefix))
    }

    /// Query Layer 1 (`base_en`) and any English entries (`KEY_MASK_ENGLISH`) in loaded topic packs.
    pub fn lookup_en_exact<'a>(
        &'a self,
        lowercase_code: &str,
        max_results: usize,
    ) -> Vec<LayeredHit<'a>> {
        let mut hits = Vec::new();
        if let Some(en) = &self.base_en {
            let en_bias = (en.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            for pv in en.lookup_exact_filtered(lowercase_code, 0, false, max_results) {
                hits.push(LayeredHit {
                    layer_index: 1,
                    layer_kind: DictLayerKind::BaseEn,
                    effective_unigram_q16: pv.unigram_q16 as i32 + en_bias,
                    base_zh_word_id: 0,
                    posting: pv,
                });
            }
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            for pv in layer.dict.lookup_exact_en(lowercase_code, max_results) {
                hits.push(LayeredHit {
                    layer_index: idx + 2,
                    layer_kind: DictLayerKind::TopicPack,
                    effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                    base_zh_word_id: 0,
                    posting: pv,
                });
            }
        }
        if !self.topic_packs.is_empty() {
            hits.sort_by(|a, b| {
                b.effective_unigram_q16
                    .cmp(&a.effective_unigram_q16)
                    .then_with(|| a.layer_index.cmp(&b.layer_index))
                    .then_with(|| a.posting.text.cmp(b.posting.text))
            });
            let mut seen = std::collections::HashSet::with_capacity(hits.len());
            hits.retain(|h| seen.insert(h.posting.text));
            hits.truncate(max_results);
        }
        hits
    }

    /// Visit every Chinese (`KEY_MASK_PINYIN`) key across `base_zh` and `topic_packs` starting with
    /// lowercase ASCII `first_letter`, passing `(code, effective_top_unigram_q16)`.
    pub fn for_each_zh_key_with_first_letter(
        &self,
        first_letter: u8,
        mut f: impl FnMut(&str, i32),
    ) {
        if let Some(base) = &self.base_zh {
            let base_bias = (base.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            base.for_each_key_with_first_letter(first_letter, |code, mask, unigram| {
                if (mask & KEY_MASK_PINYIN) != 0 {
                    f(code, unigram as i32 + base_bias);
                }
            });
        }
        for layer in &self.topic_packs {
            let bias = layer.priority_bias;
            layer
                .dict
                .for_each_key_with_first_letter(first_letter, |code, mask, unigram| {
                    if (mask & KEY_MASK_PINYIN) != 0 {
                        f(code, unigram as i32 + bias);
                    }
                });
        }
    }

    /// Visit every English (`BaseEn` or `KEY_MASK_ENGLISH` / `KEY_MASK_MIXED_EN`) key starting with
    /// lowercase ASCII `first_letter`, passing `(code, effective_top_unigram_q16)`.
    pub fn for_each_en_key_with_first_letter(
        &self,
        first_letter: u8,
        mut f: impl FnMut(&str, i32),
    ) {
        if let Some(en) = &self.base_en {
            let en_bias = (en.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            en.for_each_key_with_first_letter(first_letter, |code, mask, unigram| {
                if en.header().layer_kind == DictLayerKind::BaseEn
                    || (mask & (KEY_MASK_ENGLISH | KEY_MASK_MIXED_EN)) != 0
                {
                    f(code, unigram as i32 + en_bias);
                }
            });
        }
        for layer in &self.topic_packs {
            let bias = layer.priority_bias;
            layer
                .dict
                .for_each_key_with_first_letter(first_letter, |code, mask, unigram| {
                    if (mask & KEY_MASK_ENGLISH) != 0 {
                        f(code, unigram as i32 + bias);
                    }
                });
        }
    }

    /// Query prefix matches across English layer (`base_en`) and any English topic-pack entries.
    pub fn lookup_en_prefix<'a>(
        &'a self,
        lowercase_prefix: &str,
        include_exact: bool,
        max_results: usize,
    ) -> Vec<(&'a str, LayeredHit<'a>)> {
        let mut hits = Vec::new();
        if let Some(en) = &self.base_en {
            let en_bias = (en.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            for (code, pv) in en.lookup_prefix(lowercase_prefix, include_exact, max_results) {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: 1,
                        layer_kind: DictLayerKind::BaseEn,
                        effective_unigram_q16: pv.unigram_q16 as i32 + en_bias,
                        base_zh_word_id: 0,
                        posting: pv,
                    },
                ));
            }
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            for (code, pv) in
                layer
                    .dict
                    .lookup_prefix_en(lowercase_prefix, include_exact, max_results)
            {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: idx + 2,
                        layer_kind: DictLayerKind::TopicPack,
                        effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                        base_zh_word_id: 0,
                        posting: pv,
                    },
                ));
            }
        }
        if !self.topic_packs.is_empty() {
            let plen = lowercase_prefix.len();
            hits.sort_by(|a, b| {
                let adj_a =
                    a.1.effective_unigram_q16 - (a.0.len().saturating_sub(plen) as i32) * 10;
                let adj_b =
                    b.1.effective_unigram_q16 - (b.0.len().saturating_sub(plen) as i32) * 10;
                adj_b
                    .cmp(&adj_a)
                    .then_with(|| b.1.effective_unigram_q16.cmp(&a.1.effective_unigram_q16))
                    .then_with(|| a.0.len().cmp(&b.0.len()))
                    .then_with(|| a.1.layer_index.cmp(&b.1.layer_index))
                    .then_with(|| a.1.posting.text.cmp(b.1.posting.text))
            });
            let mut seen = std::collections::HashSet::with_capacity(hits.len());
            hits.retain(|(_, h)| seen.insert(h.posting.text));
            hits.truncate(max_results);
        }
        hits
    }

    /// Query prefix matches across Chinese base + topic layers.
    pub fn lookup_zh_prefix<'a>(
        &'a self,
        prefix: &str,
        include_exact: bool,
        max_results: usize,
    ) -> Vec<(&'a str, LayeredHit<'a>)> {
        let mut hits = Vec::new();
        if let Some(base) = &self.base_zh {
            let base_bias = (base.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            for (code, pv) in base.lookup_prefix(prefix, include_exact, max_results) {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: 0,
                        layer_kind: DictLayerKind::BaseZh,
                        effective_unigram_q16: pv.unigram_q16 as i32 + base_bias,
                        base_zh_word_id: pv.word_id,
                        posting: pv,
                    },
                ));
            }
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            for (code, pv) in layer
                .dict
                .lookup_prefix(prefix, include_exact, max_results / 2 + 4)
            {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: idx + 2,
                        layer_kind: DictLayerKind::TopicPack,
                        effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                        base_zh_word_id: 0,
                        posting: pv,
                    },
                ));
            }
        }
        let plen = prefix.len();
        let extra_pen_step = if plen == 1 { 75 } else { 150 };
        hits.sort_by(|a, b| {
            let adj_a = a.1.effective_unigram_q16
                - (a.0.len().saturating_sub(plen) as i32) * extra_pen_step;
            let adj_b = b.1.effective_unigram_q16
                - (b.0.len().saturating_sub(plen) as i32) * extra_pen_step;
            adj_b
                .cmp(&adj_a)
                .then_with(|| b.1.effective_unigram_q16.cmp(&a.1.effective_unigram_q16))
                .then_with(|| a.0.len().cmp(&b.0.len()))
                .then_with(|| a.1.layer_index.cmp(&b.1.layer_index))
                .then_with(|| a.1.posting.text.cmp(b.1.posting.text))
        });
        let mut deduped: Vec<(&'a str, LayeredHit<'a>)> =
            Vec::with_capacity(hits.len().min(max_results));
        for item in hits {
            if let Some(existing) = deduped
                .iter_mut()
                .find(|d| d.1.posting.text == item.1.posting.text)
            {
                if existing.1.base_zh_word_id == 0 && item.1.base_zh_word_id != 0 {
                    existing.1.base_zh_word_id = item.1.base_zh_word_id;
                }
            } else {
                deduped.push(item);
            }
        }
        deduped.truncate(max_results);
        if !self.topic_packs.is_empty() && self.base_zh.is_some() {
            for (code, hit) in &mut deduped {
                if hit.base_zh_word_id == 0 {
                    hit.base_zh_word_id = self.lookup_base_zh_word_id(code, hit.posting.text);
                }
            }
        }
        deduped
    }

    /// Query mixed apostrophe abbreviations (e.g. `fan'g`, `chuang'z`, `z'g`, `zhuan'j's`) across
    /// `base_zh` and active topic packs with strict syllable-boundary alignment.
    pub fn lookup_zh_mixed_apostrophe<'a>(
        &'a self,
        segs: &[&str],
        max_results: usize,
    ) -> Vec<(&'a str, LayeredHit<'a>, usize)> {
        let mut hits = Vec::new();
        if let Some(base) = &self.base_zh {
            let base_bias = (base.header().priority_bias as i32).clamp(
                super::config::MIN_LAYER_PRIORITY_BIAS,
                super::config::MAX_LAYER_PRIORITY_BIAS,
            );
            for (code, pv, quality) in base.lookup_mixed_apostrophe(segs, max_results) {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: 0,
                        layer_kind: DictLayerKind::BaseZh,
                        effective_unigram_q16: pv.unigram_q16 as i32 + base_bias,
                        base_zh_word_id: pv.word_id,
                        posting: pv,
                    },
                    quality,
                ));
            }
        }
        for (idx, layer) in self.topic_packs.iter().enumerate() {
            for (code, pv, quality) in layer
                .dict
                .lookup_mixed_apostrophe(segs, max_results / 2 + 4)
            {
                hits.push((
                    code,
                    LayeredHit {
                        layer_index: idx + 2,
                        layer_kind: DictLayerKind::TopicPack,
                        effective_unigram_q16: pv.unigram_q16 as i32 + layer.priority_bias,
                        base_zh_word_id: 0,
                        posting: pv,
                    },
                    quality,
                ));
            }
        }
        hits.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.effective_unigram_q16.cmp(&a.1.effective_unigram_q16))
                .then_with(|| a.0.len().cmp(&b.0.len()))
                .then_with(|| a.1.layer_index.cmp(&b.1.layer_index))
                .then_with(|| a.1.posting.text.cmp(b.1.posting.text))
        });
        let mut deduped: Vec<(&'a str, LayeredHit<'a>, usize)> =
            Vec::with_capacity(hits.len().min(max_results));
        for item in hits {
            if let Some(existing) = deduped
                .iter_mut()
                .find(|d| d.1.posting.text == item.1.posting.text)
            {
                if existing.1.base_zh_word_id == 0 && item.1.base_zh_word_id != 0 {
                    existing.1.base_zh_word_id = item.1.base_zh_word_id;
                }
            } else {
                deduped.push(item);
            }
        }
        deduped.truncate(max_results);
        if !self.topic_packs.is_empty() && self.base_zh.is_some() {
            for (code, hit, _) in &mut deduped {
                if hit.base_zh_word_id == 0 {
                    hit.base_zh_word_id = self.lookup_base_zh_word_id(code, hit.posting.text);
                }
            }
        }
        deduped
    }

    /// Query `base_zh` bigram table (`P(next_word | prev_word)`).
    pub fn lookup_bigram(&self, prev_word_id: u32, next_word_id: u32) -> Option<i16> {
        self.base_zh
            .as_ref()
            .and_then(|d| d.lookup_bigram(prev_word_id, next_word_id))
    }

    /// Resolve the trailing CJK word in host surrounding text before the caret into
    /// `(base_zh_bigram_prev_word_id, trailing_cjk_slice_up_to_4_chars)`.
    pub fn resolve_surrounding_prev_word<'a>(&self, preceding_text: &'a str) -> (u32, &'a str) {
        let (word_id, trailing, _) = self.resolve_surrounding_prev_word_with_match(preceding_text);
        (word_id, trailing)
    }

    /// Resolve trailing CJK host context into `(prev_word_id, trailing_up_to_4_chars, matched_slice)`.
    pub fn resolve_surrounding_prev_word_with_match<'a>(
        &self,
        preceding_text: &'a str,
    ) -> (u32, &'a str, &'a str) {
        let (primary, _alt, trailing, matched) =
            self.resolve_surrounding_prev_words(preceding_text);
        (primary, trailing, matched)
    }

    /// Resolve trailing CJK host context into `(primary_word_id, alt_shorter_word_id, trailing_up_to_4_chars, matched_slice)`.
    /// Keeping the next-shorter matching word ID (e.g. `"看"` alongside `"去看"`) prevents overly
    /// narrow trailing compounds from starving single-character bigram transitions.
    pub fn resolve_surrounding_prev_words<'a>(
        &self,
        preceding_text: &'a str,
    ) -> (u32, u32, &'a str, &'a str) {
        if preceding_text.is_empty() {
            return (0, 0, "", "");
        }
        let mut char_starts = [0usize; 4];
        let mut len = 0usize;
        for (idx, ch) in preceding_text.char_indices().rev() {
            if !is_cjk_char(ch) {
                break;
            }
            if len < char_starts.len() {
                char_starts[len] = idx;
                len += 1;
            }
            if len == char_starts.len() {
                break;
            }
        }
        if len == 0 {
            return (0, 0, "", "");
        }
        let trailing_cjk = &preceding_text[char_starts[len - 1]..];
        let mut primary_id = 0u32;
        let mut alt_id = 0u32;
        let mut matched_slice = "";
        if let Some(base) = &self.base_zh {
            for k in (1..=len).rev() {
                let suffix = &preceding_text[char_starts[k - 1]..];
                if let Some(word_id) = base.lookup_bigram_prev_word_id(suffix) {
                    if primary_id == 0 {
                        primary_id = word_id;
                        matched_slice = suffix;
                    } else {
                        alt_id = word_id;
                        break;
                    }
                }
            }
        }
        (primary_id, alt_id, trailing_cjk, matched_slice)
    }

    /// Scan trailing `max_cjk_chars` CJK characters in `text` for active TopicPack terms
    /// (`2..=6` chars), returning deduplicated `(term, matching_layer_ids)` pairs.
    pub fn scan_text_topic_terms(
        &self,
        text: &str,
        max_cjk_chars: usize,
    ) -> Vec<(String, Vec<String>)> {
        if text.is_empty() || self.topic_packs.is_empty() || max_cjk_chars < 2 {
            return Vec::new();
        }
        let all_chars: Vec<(usize, char)> = text.char_indices().collect();
        let start_char_idx = all_chars.len().saturating_sub(max_cjk_chars);
        let tail_chars = &all_chars[start_char_idx..];
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for i in 0..tail_chars.len() {
            if !is_cjk_char(tail_chars[i].1) {
                continue;
            }
            let max_end = (i + 6).min(tail_chars.len());
            for j in (i + 2)..=max_end {
                if !is_cjk_char(tail_chars[j - 1].1) {
                    break;
                }
                let start_byte = tail_chars[i].0;
                let end_byte = if j < tail_chars.len() {
                    tail_chars[j].0
                } else {
                    text.len()
                };
                let span = &text[start_byte..end_byte];
                let mut matched_layers = Vec::new();
                for layer in &self.topic_packs {
                    if layer.dict.contains_surface_text(span) {
                        matched_layers.push(layer.id.clone());
                    }
                }
                if !matched_layers.is_empty() && !out.iter().any(|(t, _)| t == span) {
                    out.push((span.to_string(), matched_layers));
                }
            }
        }
        out
    }

    pub fn has_topic_packs(&self) -> bool {
        !self.topic_packs.is_empty()
    }

    /// Return active topic pack layer IDs containing `(code, text)` for session affinity tracking.
    pub fn matching_topic_layer_ids(&self, code: &str, text: &str) -> Vec<String> {
        if text.is_empty() || code.is_empty() || self.topic_packs.is_empty() {
            return Vec::new();
        }
        let mut matched = Vec::new();
        for layer in &self.topic_packs {
            let hits = layer.dict.lookup_exact_filtered(code, 0, false, 16);
            if hits.iter().any(|pv| pv.text == text) {
                matched.push(layer.id.clone());
            }
        }
        matched
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrefixRankItem<'a> {
    adjusted_score: i32,
    code: &'a str,
    posting: PostingView<'a>,
}

fn cmp_prefix_rank(a: &PrefixRankItem<'_>, b: &PrefixRankItem<'_>) -> Ordering {
    a.adjusted_score
        .cmp(&b.adjusted_score)
        .then_with(|| a.posting.unigram_q16.cmp(&b.posting.unigram_q16))
        .then_with(|| b.code.len().cmp(&a.code.len()))
        .then_with(|| b.code.cmp(a.code))
        .then_with(|| b.posting.text.cmp(a.posting.text))
}

impl Ord for PrefixRankItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_prefix_rank(self, other)
    }
}

impl PartialOrd for PrefixRankItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn push_prefix_heap<'a>(
    heap: &mut BinaryHeap<std::cmp::Reverse<PrefixRankItem<'a>>>,
    max_results: usize,
    item: PrefixRankItem<'a>,
) {
    if heap.len() < max_results {
        heap.push(std::cmp::Reverse(item));
    } else if let Some(mut min_slot) = heap.peek_mut() {
        if item > min_slot.0 {
            min_slot.0 = item;
        }
    }
}

/// Match a dictionary entry `(code, syl_boundary_mask)` against apostrophe-delimited
/// segments `segs` (e.g. `["fan", "g"]` -> `"反感"` without colliding with `"方案"` or `"方"`).
pub(crate) fn match_code_against_apostrophe_segs(
    code: &str,
    syl_boundary_mask: u32,
    segs: &[&str],
) -> Option<usize> {
    if segs.len() < 2 || syl_boundary_mask == 0 || syl_boundary_mask == SYL_MASK_INITIALS {
        return None;
    }
    let len = code.len();
    let mut boundaries = [0usize; 32];
    let mut seg_count = 0usize;
    let mut prev = 0usize;
    let mut bits = syl_boundary_mask & !1u32;
    while bits != 0 {
        let b = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        if b > prev && b < len && seg_count < 31 {
            boundaries[seg_count] = b;
            seg_count += 1;
            prev = b;
        }
    }
    boundaries[seg_count] = len;
    let syl_total = seg_count + 1;
    if syl_total < segs.len() {
        return None;
    }

    let mut start = 0usize;
    let mut exact_matches = 0usize;
    for (idx, &seg) in segs.iter().enumerate() {
        let end = boundaries[idx];
        let syl = code.get(start..end)?;
        let is_last = idx + 1 == segs.len();
        if is_last {
            if !syl.starts_with(seg) {
                return None;
            }
            if syl == seg {
                exact_matches += 1;
            }
        } else {
            let is_complete_syl = seg.len() >= 2 && super::syllable::is_valid_pinyin_syllable(seg);
            if is_complete_syl {
                if syl != seg {
                    return None;
                }
                exact_matches += 1;
            } else if !syl.starts_with(seg) {
                return None;
            }
        }
        start = end;
    }
    Some(exact_matches + usize::from(syl_total == segs.len()) * 2)
}

#[derive(Eq, PartialEq)]
struct ApostropheHeapItem<'a> {
    code: &'a str,
    pv: PostingView<'a>,
    quality: usize,
    unigram_q16: i16,
}

impl Ord for ApostropheHeapItem<'_> {
    // Reversed ordering turns `BinaryHeap` into a min-heap holding the worst item at `peek()`.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .quality
            .cmp(&self.quality)
            .then_with(|| other.unigram_q16.cmp(&self.unigram_q16))
            .then_with(|| self.code.len().cmp(&other.code.len()))
            .then_with(|| self.pv.text.cmp(other.pv.text))
    }
}

impl PartialOrd for ApostropheHeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn key_could_match_segs(code: &[u8], segs: &[&str]) -> bool {
    let Some(first) = segs.first() else {
        return false;
    };
    let min_len: usize = segs.iter().map(|s| s.len()).sum();
    if code.len() < min_len {
        return false;
    }
    let mut pos = first.len();
    for &seg in &segs[1..] {
        let sb = seg.as_bytes();
        if sb.len() == 1 {
            let Some(off) = code[pos..].iter().position(|&b| b == sb[0]) else {
                return false;
            };
            pos += off + 1;
        } else {
            let Some(off) = code[pos..].windows(sb.len()).position(|w| w == sb) else {
                return false;
            };
            pos += off + sb.len();
        }
    }
    true
}

/// Compute a 32-bit syllable boundary bitmask for concatenated lowercase `syllables`.
///
/// Bit `b` (0-indexed, modulo 32) is set when a syllable boundary occurs immediately before
/// byte index `b` (`b > 0`). For example:
/// - `"fang an"` -> boundary at byte 4 (`1 << 4`)
/// - `"fan gan"` -> boundary at byte 3 (`1 << 3`)
pub fn compute_syllable_boundary_mask(syllables: &[String]) -> u32 {
    if syllables.len() <= 1 {
        return 0;
    }
    let mut mask = 0u32;
    let mut offset = 0usize;
    for (idx, syl) in syllables.iter().enumerate() {
        if idx > 0 && offset > 0 {
            let bit = offset.min(31);
            mask |= 1u32 << bit;
        }
        offset += syl.len();
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};

    #[test]
    fn prefix_bucket_is_monotonic_across_digits_and_letters() {
        let mut keys = vec![
            "0", "2fa", "3d", "4k", "5g", "996", "a", "a3", "aa", "ab", "ad", "ag", "ai", "ak",
            "api", "apple", "z", "z9", "za", "zz", "~end",
        ];
        keys.sort();
        for win in keys.windows(2) {
            assert!(
                prefix_bucket(win[0]) <= prefix_bucket(win[1]),
                "prefix_bucket violated monotonicity: '{}' ({}) > '{}' ({})",
                win[0],
                prefix_bucket(win[0]),
                win[1],
                prefix_bucket(win[1])
            );
        }
    }

    #[test]
    fn digit_leading_en_keys_do_not_corrupt_bucket_index_and_legacy_tables_stay_readable() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        let words = [
            ("2FA", "2fa"),
            ("3D", "3d"),
            ("4K", "4k"),
            ("5G", "5g"),
            ("AA", "aa"),
            ("AD", "ad"),
            ("AI", "ai"),
            ("AK", "ak"),
            ("API", "api"),
            ("Apple", "apple"),
        ];
        builder.add_entries(words.iter().map(|(text, code)| RawLexiconEntry {
            text: (*text).to_string(),
            syllables: vec![(*code).to_string()],
            weight: 10_000,
            is_english: true,
            is_mixed_en: true,
        }));
        let bytes = builder.build().unwrap();
        let dict = MmapDictV2::from_bytes(Arc::from(bytes.clone())).unwrap();
        assert!(dict.buckets_aligned);

        for (text, code) in words {
            let exact = dict.lookup_exact(code);
            assert!(
                exact.iter().any(|p| p.text == text),
                "lookup_exact('{code}') missing '{text}': {exact:?}"
            );
            let pref = dict.lookup_prefix(code, true, 8);
            assert!(
                pref.iter().any(|(c, p)| *c == code && p.text == text),
                "lookup_prefix('{code}') missing '{text}': {pref:?}"
            );
        }

        // Simulate a legacy unaligned bucket table where `3d`/`4k`/`5g` shifted early `a*` buckets.
        let mut legacy = bytes;
        let off = dict.header.key_index_off as usize;
        // Shift bucket 1 (`ab`)..bucket 8 (`ai`) boundaries past true positions while preserving monotonicity.
        for b in 1..=8 {
            let slot = off + b * 4;
            legacy[slot..slot + 4].copy_from_slice(&0u32.to_le_bytes());
        }
        let legacy_dict = MmapDictV2::from_bytes(Arc::from(legacy)).unwrap();
        assert!(!legacy_dict.buckets_aligned);
        assert!(legacy_dict
            .lookup_exact("3d")
            .iter()
            .any(|p| p.text == "3D"));
        assert!(legacy_dict
            .lookup_exact("ai")
            .iter()
            .any(|p| p.text == "AI"));
        assert!(legacy_dict
            .lookup_prefix("ap", true, 8)
            .iter()
            .any(|(_, p)| p.text == "API"));
    }

    #[test]
    fn lookup_prefix_does_not_truncate_late_bucket_entries_or_admit_initials() {
        use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        // Flood the alphabetically early `sha*` range with >500 low-frequency entries and initials.
        let mut entries = Vec::with_capacity(560);
        for i in 0..500usize {
            let suffix = format!(
                "a{}{}",
                (b'a' + (i / 26) as u8) as char,
                (b'a' + (i % 26) as u8) as char
            );
            entries.push(RawLexiconEntry {
                text: format!("沙字{i}"),
                syllables: vec!["sha".to_string(), suffix],
                weight: 50,
                is_english: false,
                is_mixed_en: false,
            });
        }
        // High-frequency late-bucket entries (`shanghai`, `shijian`, `shijie`, `shuru`)
        entries.extend([
            RawLexiconEntry {
                text: "上海".to_string(),
                syllables: vec!["shang".to_string(), "hai".to_string()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世界".to_string(),
                syllables: vec!["shi".to_string(), "jie".to_string()],
                weight: 210_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "时间".to_string(),
                syllables: vec!["shi".to_string(), "jian".to_string()],
                weight: 205_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "输入".to_string(),
                syllables: vec!["shu".to_string(), "ru".to_string()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "神话传说故事".to_string(),
                syllables: vec![
                    "shen".to_string(),
                    "hua".to_string(),
                    "chuan".to_string(),
                    "shuo".to_string(),
                    "gu".to_string(),
                    "shi".to_string(),
                ],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        builder.add_entries(entries);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();

        let hits = mmap.lookup_prefix("sh", false, 8);
        let texts: Vec<&str> = hits.iter().map(|(_, p)| p.text).collect();
        for expected in ["上海", "世界", "时间", "输入"] {
            assert!(
                texts.contains(&expected),
                "lookup_prefix('sh') truncated or missed '{expected}': {texts:?}"
            );
        }
        assert!(
            hits.iter()
                .all(|(_, p)| p.syl_boundary_mask != SYL_MASK_INITIALS),
            "pure-initials entries must not leak into lookup_prefix: {hits:?}"
        );
    }

    #[test]
    fn base_en_and_layered_prefix_rank_accurately_and_truncate() {
        use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};

        let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        let mut en_entries = Vec::with_capacity(480);
        for i in 0..450usize {
            let suffix = format!(
                "{}{}",
                (b'a' + (i / 26) as u8) as char,
                (b'a' + (i % 26) as u8) as char
            );
            en_entries.push(RawLexiconEntry {
                text: format!("in{suffix}"),
                syllables: vec![format!("in{suffix}")],
                weight: 1_000,
                is_english: true,
                is_mixed_en: false,
            });
        }
        en_entries.extend([
            RawLexiconEntry {
                text: "into".to_string(),
                syllables: vec!["into".to_string()],
                weight: 79_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "company".to_string(),
                syllables: vec!["company".to_string()],
                weight: 79_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "compaq".to_string(),
                syllables: vec!["compaq".to_string()],
                weight: 60_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        en_builder.add_entries(en_entries);
        let en_mmap = MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap();

        let in_hits = en_mmap.lookup_prefix("in", false, 8);
        assert_eq!(in_hits.first().map(|(_, p)| p.text), Some("into"));
        let comp_hits = en_mmap.lookup_prefix("comp", false, 8);
        assert_eq!(comp_hits.first().map(|(_, p)| p.text), Some("company"));

        // Layered truncation & closeness check
        let mut zh_builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_builder.add_entries([RawLexiconEntry {
            text: "你好".to_string(),
            syllables: vec!["ni".to_string(), "hao".to_string()],
            weight: 100_000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let mut tp_builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        tp_builder.add_entries([
            RawLexiconEntry {
                text: "你好世界和平".to_string(),
                syllables: vec![
                    "ni".to_string(),
                    "hao".to_string(),
                    "shi".to_string(),
                    "jie".to_string(),
                    "he".to_string(),
                    "ping".to_string(),
                ],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你会".to_string(),
                syllables: vec!["ni".to_string(), "hui".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let zh = MmapDictV2::from_bytes(Arc::from(zh_builder.build().unwrap())).unwrap();
        let tp = MmapDictV2::from_bytes(Arc::from(tp_builder.build().unwrap())).unwrap();
        let layered = LayeredDictionary::from_layers(
            Some(zh),
            Some(en_mmap),
            vec![DictLayer {
                id: "tp".to_string(),
                kind: DictLayerKind::TopicPack,
                dict: tp,
                priority_bias: 0,
            }],
        );
        let layered_hits = layered.lookup_zh_prefix("nih", false, 2);
        assert_eq!(layered_hits.len(), 2);
        assert_eq!(layered_hits[0].1.posting.text, "你好");
    }

    #[test]
    fn lookup_mixed_apostrophe_does_not_starve_on_flooded_buckets() {
        let mut entries = Vec::new();
        // Flood `sh*` (>4,200) and `sha*` (>200) before `shijie`, `xia*` (>200) before `xianzai`/`xian`,
        // and `ka*` (>200) before `kaishi`.
        for i in 0..220 {
            entries.push(RawLexiconEntry {
                text: format!("沙词{i}"),
                syllables: vec!["sha".to_string(), format!("c{i}")],
                weight: 400,
                is_english: false,
                is_mixed_en: false,
            });
            entries.push(RawLexiconEntry {
                text: format!("夏词{i}"),
                syllables: vec!["xia".to_string(), format!("c{i}")],
                weight: 400,
                is_english: false,
                is_mixed_en: false,
            });
            entries.push(RawLexiconEntry {
                text: format!("卡词{i}"),
                syllables: vec!["ka".to_string(), format!("c{i}")],
                weight: 400,
                is_english: false,
                is_mixed_en: false,
            });
        }
        for i in 0..4_200 {
            entries.push(RawLexiconEntry {
                text: format!("申词{i}"),
                syllables: vec!["she".to_string(), format!("z{i}")],
                weight: 350,
                is_english: false,
                is_mixed_en: false,
            });
        }
        entries.extend([
            RawLexiconEntry {
                text: "世界".to_string(),
                syllables: vec!["shi".to_string(), "jie".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "西安".to_string(),
                syllables: vec!["xi".to_string(), "an".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries(entries);
        let dict = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();

        assert_eq!(
            dict.lookup_mixed_apostrophe(&["s", "j"], 8)
                .first()
                .map(|(_, pv, _)| pv.text),
            Some("世界")
        );
        assert_eq!(
            dict.lookup_mixed_apostrophe(&["sh", "j"], 8)
                .first()
                .map(|(_, pv, _)| pv.text),
            Some("世界")
        );
        assert_eq!(
            dict.lookup_mixed_apostrophe(&["x", "z"], 8)
                .first()
                .map(|(_, pv, _)| pv.text),
            Some("现在")
        );
        assert_eq!(
            dict.lookup_mixed_apostrophe(&["x", "a"], 8)
                .first()
                .map(|(_, pv, _)| pv.text),
            Some("西安")
        );
        assert_eq!(
            dict.lookup_mixed_apostrophe(&["k", "s"], 8)
                .first()
                .map(|(_, pv, _)| pv.text),
            Some("开始")
        );
    }

    #[test]
    fn layered_cross_layer_dedup_and_bias_clamping_before_truncate() {
        let mut base_zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        base_zh_b.add_entries([
            RawLexiconEntry {
                text: "我们".into(),
                syllables: vec!["wo".into(), "men".into()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "握持".into(),
                syllables: vec!["wo".into(), "chi".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut tp1_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        tp1_b.add_entries([
            RawLexiconEntry {
                text: "我们".into(),
                syllables: vec!["wo".into(), "men".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "API".into(),
                syllables: vec!["api".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let mut tp2_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        tp2_b.add_entries([
            RawLexiconEntry {
                text: "我们".into(),
                syllables: vec!["wo".into(), "men".into()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "API".into(),
                syllables: vec!["api".into()],
                weight: 180_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);

        let mut base_en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        base_en_b.add_entries([
            RawLexiconEntry {
                text: "API".into(),
                syllables: vec!["api".into()],
                weight: 200_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Apollo".into(),
                syllables: vec!["apollo".into()],
                weight: 80_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);

        let layered = LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(base_zh_b.build().unwrap())).unwrap()),
            Some(MmapDictV2::from_bytes(Arc::from(base_en_b.build().unwrap())).unwrap()),
            vec![
                DictLayer {
                    id: "tp1".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: 20_000,
                    dict: MmapDictV2::from_bytes(Arc::from(tp1_b.build().unwrap())).unwrap(),
                },
                DictLayer {
                    id: "tp2".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: -20_000,
                    dict: MmapDictV2::from_bytes(Arc::from(tp2_b.build().unwrap())).unwrap(),
                },
            ],
        );

        assert_eq!(
            layered.topic_packs()[0].priority_bias,
            super::super::config::MAX_LAYER_PRIORITY_BIAS
        );
        assert_eq!(
            layered.topic_packs()[1].priority_bias,
            super::super::config::MIN_LAYER_PRIORITY_BIAS
        );

        // Dedup must keep "我们" + unique "握持" under max_results=2, and preserve BaseZh word_id.
        let zh_mixed = layered.lookup_zh_mixed_apostrophe(&["wo", "m"], 2);
        let zh_texts: Vec<&str> = zh_mixed.iter().map(|(_, h, _)| h.posting.text).collect();
        assert_eq!(zh_texts.len(), 1);
        assert_eq!(zh_texts[0], "我们");
        assert_ne!(zh_mixed[0].1.base_zh_word_id, 0);

        // Two-segment query `wo`: lookup_en_exact & lookup_en_prefix deduplicate "API" across 3 layers.
        let en_prefix = layered.lookup_en_prefix("ap", true, 2);
        let en_texts: Vec<&str> = en_prefix.iter().map(|(_, h)| h.posting.text).collect();
        assert_eq!(en_texts, vec!["API", "Apollo"]);
    }

    #[test]
    fn lookup_exact_filtered_respects_zero_limit_and_boundary_mask() {
        let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        b.add_entries([
            RawLexiconEntry {
                text: "西安".into(),
                syllables: vec!["xi".into(), "an".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "先".into(),
                syllables: vec!["xian".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let dict = MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap();
        assert!(dict.lookup_exact_filtered("xian", 0, false, 0).is_empty());
        assert!(dict.lookup_exact_filtered("", 0, false, 8).is_empty());
        let two_syl = dict.lookup_exact_filtered("xian", 1 << 2, true, 8);
        assert_eq!(two_syl.len(), 1);
        assert_eq!(two_syl[0].text, "西安");
    }

    #[test]
    fn load_from_dirs_auto_loads_builtin_and_prefers_newer_versions() {
        use super::super::config::{
            ActiveDictManifest, ActivePackRecord, BuiltinDictManifest, BUILTIN_MANIFEST_FILENAME,
        };

        let tmp = tempfile::tempdir().unwrap();
        let data_dicts = tmp.path().join("data_dicts");
        let data_packs = data_dicts.join("packs");
        let install_dicts = tmp.path().join("install_dicts");
        let install_packs = install_dicts.join("packs");
        std::fs::create_dir_all(&data_packs).unwrap();
        std::fs::create_dir_all(&install_packs).unwrap();

        let make_pack = |text: &str, syls: &[&str], path: &Path| {
            let mut b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
            b.add_entries([RawLexiconEntry {
                text: text.into(),
                syllables: syls.iter().map(|s| (*s).to_string()).collect(),
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            }]);
            b.write_to_file(path).unwrap();
        };

        make_pack(
            "雷电将军",
            &["lei", "dian", "jiang", "jun"],
            &install_packs.join("builtin-games.tactdict"),
        );
        make_pack(
            "旧词条",
            &["jiu", "ci", "tiao"],
            &install_packs.join("builtin-tech-digital.tactdict"),
        );
        make_pack(
            "光刻机",
            &["guang", "ke", "ji"],
            &data_packs.join("builtin-tech-digital_11223344.tactdict"),
        );
        make_pack(
            "大语言模型",
            &["da", "yu", "yan", "mo", "xing"],
            &install_packs.join("builtin-ai-llm.tactdict"),
        );

        let builtin = BuiltinDictManifest {
            schema_version: 1,
            packs: vec![
                ActivePackRecord {
                    id: "builtin-games".into(),
                    name: "Games".into(),
                    version: "0.5.0".into(),
                    filename: "builtin-games.tactdict".into(),
                    enabled: true,
                    priority_bias: -1000,
                    ..ActivePackRecord::default()
                },
                ActivePackRecord {
                    id: "builtin-tech-digital".into(),
                    name: "Tech".into(),
                    version: "0.5.0".into(),
                    filename: "builtin-tech-digital.tactdict".into(),
                    enabled: true,
                    priority_bias: -1000,
                    ..ActivePackRecord::default()
                },
                ActivePackRecord {
                    id: "builtin-ai-llm".into(),
                    name: "AI".into(),
                    version: "0.5.0".into(),
                    filename: "builtin-ai-llm.tactdict".into(),
                    enabled: true,
                    priority_bias: -1000,
                    ..ActivePackRecord::default()
                },
            ],
        };
        builtin
            .save_atomic(&install_packs.join(BUILTIN_MANIFEST_FILENAME))
            .unwrap();

        // Case 1: Empty dicts_active.json auto-loads all 3 built-in packs cleanly.
        let loaded_empty = LayeredDictionary::load_from_dirs(
            Some(&data_dicts),
            Some(&install_dicts),
            &ActiveDictManifest::default(),
        );
        assert_eq!(loaded_empty.topic_packs().len(), 3);
        assert_eq!(
            loaded_empty.lookup_zh_exact("leidianjiangjun", 0, false, 4)[0]
                .posting
                .text,
            "雷电将军"
        );
        assert_eq!(
            loaded_empty.lookup_zh_exact("dayuyanmoxing", 0, false, 4)[0]
                .posting
                .text,
            "大语言模型"
        );

        // Case 2: User disables builtin-games & cloud-updates builtin-tech-digital (0.5.1 > 0.5.0),
        // while builtin-ai-llm has an older cached 0.4.0 entry that should lose to bundled 0.5.0.
        make_pack(
            "旧人工智能",
            &["jiu", "ren", "gong"],
            &data_packs.join("builtin-ai-llm_00000001.tactdict"),
        );
        let active = ActiveDictManifest {
            schema_version: 1,
            generation: 2,
            packs: vec![
                ActivePackRecord {
                    id: "builtin-games".into(),
                    filename: "builtin-games.tactdict".into(),
                    version: "0.5.0".into(),
                    enabled: false,
                    ..ActivePackRecord::default()
                },
                ActivePackRecord {
                    id: "builtin-tech-digital".into(),
                    filename: "builtin-tech-digital_11223344.tactdict".into(),
                    version: "0.5.1".into(),
                    enabled: true,
                    priority_bias: -500,
                    ..ActivePackRecord::default()
                },
                ActivePackRecord {
                    id: "builtin-ai-llm".into(),
                    filename: "builtin-ai-llm_00000001.tactdict".into(),
                    version: "0.4.0".into(),
                    enabled: true,
                    priority_bias: 200,
                    ..ActivePackRecord::default()
                },
            ],
            ..ActiveDictManifest::default()
        };
        let loaded_overrides =
            LayeredDictionary::load_from_dirs(Some(&data_dicts), Some(&install_dicts), &active);
        assert_eq!(loaded_overrides.topic_packs().len(), 2);
        assert!(loaded_overrides
            .lookup_zh_exact("leidianjiangjun", 0, false, 4)
            .is_empty());
        assert_eq!(
            loaded_overrides.lookup_zh_exact("guangkeji", 0, false, 4)[0]
                .posting
                .text,
            "光刻机"
        );
        assert_eq!(
            loaded_overrides.lookup_zh_exact("dayuyanmoxing", 0, false, 4)[0]
                .posting
                .text,
            "大语言模型"
        );
        assert_eq!(loaded_overrides.topic_packs()[1].priority_bias, 200);
    }

    #[test]
    fn reverse_bigram_lookup_and_surrounding_context_resolution_work() {
        use super::super::compiler::{BinaryDictV2Builder, RawBigramEntry, RawLexiconEntry};

        let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        b.add_entries([
            RawLexiconEntry {
                text: "慢慢".to_string(),
                syllables: vec!["man".into(), "man".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "地".to_string(),
                syllables: vec!["de".into()],
                weight: 20_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "走".to_string(),
                syllables: vec!["zou".into()],
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        b.add_bigrams([RawBigramEntry {
            prev_text: "慢慢".to_string(),
            next_text: "地".to_string(),
            count: 4500,
        }]);
        let dict = MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap();
        let layered = LayeredDictionary::from_layers(Some(dict), None, Vec::new());

        let (wid, tail) = layered.resolve_surrounding_prev_word("hello, 我们慢慢");
        assert_ne!(wid, 0);
        assert_eq!(tail, "我们慢慢");
        assert_eq!(layered.resolve_surrounding_prev_word("今天，"), (0, ""));
        assert_eq!(layered.resolve_surrounding_prev_word("abc "), (0, ""));

        let (wid2, tail2) = layered.resolve_surrounding_prev_word("没有见过");
        assert_eq!(wid2, 0);
        assert_eq!(tail2, "没有见过");
    }
}
