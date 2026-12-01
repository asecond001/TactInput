//! Time-decayed personal user dictionary, context auto-word formation, and sync deltas.
//!
//! Pure offline in-memory model shared by `tact-core` (`PinyinEngineV2`), `windows-tsf`,
//! `windows-daemon` (`user_dict.db`), and `tact-sync` (Phase F E2EE user-dict sync).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// 14-day half-life in milliseconds (`14 * 24 * 3600 * 1000`).
pub const USER_DICT_HALF_LIFE_MS: f64 = 14.0 * 86_400.0 * 1000.0;

/// Maximum personal contextual bigrams retained in memory and persisted locally.
pub const MAX_USER_BIGRAMS: usize = 4_096;

/// Single user-learned or auto-formed dictionary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserWordEntry {
    /// Concatenated lowercase pinyin code (`"funingna"`).
    pub code: String,
    /// Space-delimited syllables (`"fu ning na"`).
    pub syllables: String,
    /// Candidate output text (`"芙宁娜"`).
    pub text: String,
    /// Cumulative selection / auto-formation hit count.
    pub hit_count: u32,
    /// Last selection timestamp in Unix milliseconds.
    pub last_used_ms: u64,
    /// Monotonic local/sync version assigned when inserted or updated.
    pub updated_version: u64,
    /// Originating device identifier (or `"local"`).
    #[serde(default)]
    pub source_device_id: String,
}

impl UserWordEntry {
    /// Compute the time-decayed Q16 boost score at `now_ms`.
    ///
    /// A recently selected or auto-formed word gets a decisive boost (`>= 4000` Q16),
    /// ensuring newly learned game character names (`"芙宁娜"`) immediately rank #1,
    /// while unused entries gradually decay with a 14-day half-life.
    pub fn effective_boost_q16(&self, now_ms: u64) -> i32 {
        let elapsed_ms = now_ms.saturating_sub(self.last_used_ms) as f64;
        let decay = 0.5_f64.powf(elapsed_ms / USER_DICT_HALF_LIFE_MS);
        let hits = (self.hit_count.max(1) as f64).min(500.0);
        // 1st commit acts as a modest tie-breaker; repeat selections ramp boost strongly.
        let base = 1_000.0 + (hits - 1.0).ln_1p() * 2_400.0;
        (base * decay).round().clamp(200.0, 14_000.0) as i32
    }

    /// Initials abbreviation for multi-syllable entries (e.g. `"fu ning na"` -> `"fnn"`).
    pub fn initials(&self) -> String {
        self.syllables
            .split(|c: char| c.is_whitespace() || c == '\'')
            .filter_map(|s| s.chars().next())
            .collect()
    }
}

/// Time-decayed personal contextual bigram transition (`prev_text -> next_text`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserBigramEntry {
    pub prev_text: String,
    pub next_text: String,
    pub hit_count: u32,
    pub last_used_ms: u64,
}

impl UserBigramEntry {
    /// Compute the time-decayed Q16 transition boost score at `now_ms`.
    pub fn effective_boost_q16(&self, now_ms: u64) -> i32 {
        let elapsed_ms = now_ms.saturating_sub(self.last_used_ms) as f64;
        let decay = 0.5_f64.powf(elapsed_ms / USER_DICT_HALF_LIFE_MS);
        let hits = (self.hit_count.max(1) as f64).min(200.0);
        let base = 900.0 + (hits - 1.0).ln_1p() * 1_150.0;
        (base * decay).round().clamp(150.0, 3_200.0) as i32
    }
}

/// Incremental delta payload exchanged over IPC (`QueryUserDictDelta`) and E2EE sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDictDelta {
    pub since_version: u64,
    pub current_version: u64,
    pub entries: Vec<UserWordEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bigrams: Vec<UserBigramEntry>,
}

/// In-memory personal dictionary store with fast exact & initials indexes.
#[derive(Debug, Default, Clone)]
pub struct UserDictStore {
    entries: HashMap<(String, String), UserWordEntry>,
    by_code: HashMap<String, Vec<(String, String)>>,
    by_initials: HashMap<String, Vec<(String, String)>>,
    bigrams: HashMap<(String, String), UserBigramEntry>,
    version: u64,
}

impl UserDictStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Record a committed word/phrase (or newly auto-formed phrase) and advance `version`.
    pub fn record_commit(
        &mut self,
        code: &str,
        syllables: &str,
        text: &str,
        _is_auto_formed: bool,
        timestamp_ms: u64,
        source_device_id: &str,
    ) -> UserWordEntry {
        let clean_code = code
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>();
        let clean_syls = normalize_syllables_display(syllables, &clean_code);
        if !is_valid_user_entry(&clean_code, text) {
            return UserWordEntry {
                code: clean_code,
                syllables: clean_syls,
                text: text.to_string(),
                hit_count: 0,
                last_used_ms: timestamp_ms,
                updated_version: self.version,
                source_device_id: source_device_id.to_string(),
            };
        }
        let bump = 1;

        self.version = self.version.saturating_add(1);
        let key = (clean_code.clone(), text.to_string());
        let entry = match self.entries.get_mut(&key) {
            Some(existing) => {
                existing.hit_count = existing.hit_count.saturating_add(bump);
                existing.last_used_ms = existing.last_used_ms.max(timestamp_ms);
                existing.updated_version = self.version;
                if !clean_syls.is_empty() {
                    existing.syllables = clean_syls;
                }
                if !source_device_id.is_empty() {
                    existing.source_device_id = source_device_id.to_string();
                }
                existing.clone()
            }
            None => {
                let new_entry = UserWordEntry {
                    code: clean_code.clone(),
                    syllables: clean_syls,
                    text: text.to_string(),
                    hit_count: bump,
                    last_used_ms: timestamp_ms,
                    updated_version: self.version,
                    source_device_id: source_device_id.to_string(),
                };
                self.insert_indexes(&key, &new_entry);
                self.entries.insert(key, new_entry.clone());
                new_entry
            }
        };
        entry
    }

    /// Merge an incremental delta (from Daemon IPC or E2EE peer) idempotently.
    ///
    /// Returns the number of entries inserted or updated.
    pub fn merge_delta(&mut self, delta: &UserDictDelta) -> usize {
        let mut applied = 0usize;
        for incoming in &delta.entries {
            if !is_valid_user_entry(&incoming.code, &incoming.text) {
                continue;
            }
            let key = (incoming.code.clone(), incoming.text.clone());
            self.version = self.version.max(incoming.updated_version).saturating_add(1);
            match self.entries.get_mut(&key) {
                Some(existing) => {
                    let changed = incoming.hit_count > existing.hit_count
                        || incoming.last_used_ms > existing.last_used_ms
                        || incoming.updated_version > existing.updated_version;
                    if changed {
                        existing.hit_count = existing.hit_count.max(incoming.hit_count);
                        existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
                        existing.updated_version =
                            existing.updated_version.max(incoming.updated_version);
                        if !incoming.syllables.is_empty() {
                            existing.syllables = incoming.syllables.clone();
                        }
                        if !incoming.source_device_id.is_empty() {
                            existing.source_device_id = incoming.source_device_id.clone();
                        }
                        applied += 1;
                    }
                }
                None => {
                    let stored = incoming.clone();
                    self.insert_indexes(&key, &stored);
                    self.entries.insert(key, stored);
                    applied += 1;
                }
            }
        }
        for bg in &delta.bigrams {
            if self.merge_bigram(bg) {
                applied += 1;
            }
        }
        self.version = self.version.max(delta.current_version);
        applied
    }

    /// Export entries updated strictly after `since_version`, ordered ascending by version.
    pub fn export_delta(&self, since_version: u64, limit: usize) -> UserDictDelta {
        let mut list: Vec<UserWordEntry> = self
            .entries
            .values()
            .filter(|e| e.updated_version > since_version)
            .cloned()
            .collect();
        list.sort_by_key(|e| e.updated_version);
        if limit > 0 && list.len() > limit {
            list.truncate(limit);
        }
        UserDictDelta {
            since_version,
            current_version: self.version,
            entries: list,
            bigrams: Vec::new(),
        }
    }

    /// Export the complete in-memory store (word entries + personal context bigrams) to seed new sessions.
    pub fn export_full_seed(&self) -> UserDictDelta {
        let mut delta = self.export_delta(0, 0);
        delta.bigrams = self.export_bigrams();
        delta
    }

    /// Number of stored personal contextual bigrams.
    pub fn bigram_count(&self) -> usize {
        self.bigrams.len()
    }

    /// Record a personal contextual transition `prev_text -> next_text` with bounded capacity.
    pub fn record_bigram(
        &mut self,
        prev_text: &str,
        next_text: &str,
        timestamp_ms: u64,
    ) -> Option<UserBigramEntry> {
        let prev = prev_text.trim();
        let next = next_text.trim();
        if !is_valid_bigram_token(prev) || !is_valid_bigram_token(next) {
            return None;
        }
        self.version = self.version.saturating_add(1);
        let key = (prev.to_string(), next.to_string());
        let entry = match self.bigrams.get_mut(&key) {
            Some(existing) => {
                existing.hit_count = existing.hit_count.saturating_add(1);
                existing.last_used_ms = existing.last_used_ms.max(timestamp_ms);
                existing.clone()
            }
            None => {
                let inserted = UserBigramEntry {
                    prev_text: key.0.clone(),
                    next_text: key.1.clone(),
                    hit_count: 1,
                    last_used_ms: timestamp_ms,
                };
                self.bigrams.insert(key, inserted.clone());
                inserted
            }
        };
        if self.bigrams.len() > MAX_USER_BIGRAMS + 128 {
            self.prune_bigrams(timestamp_ms);
        }
        Some(entry)
    }

    /// Idempotently merge a personal bigram entry from another session or persisted disk cache.
    pub fn merge_bigram(&mut self, incoming: &UserBigramEntry) -> bool {
        let prev = incoming.prev_text.trim();
        let next = incoming.next_text.trim();
        if !is_valid_bigram_token(prev) || !is_valid_bigram_token(next) || incoming.hit_count == 0 {
            return false;
        }
        let key = (prev.to_string(), next.to_string());
        let changed = match self.bigrams.get_mut(&key) {
            Some(existing) => {
                if incoming.hit_count > existing.hit_count
                    || incoming.last_used_ms > existing.last_used_ms
                {
                    existing.hit_count = existing.hit_count.max(incoming.hit_count);
                    existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
                    true
                } else {
                    false
                }
            }
            None => {
                self.bigrams.insert(
                    key,
                    UserBigramEntry {
                        prev_text: prev.to_string(),
                        next_text: next.to_string(),
                        hit_count: incoming.hit_count,
                        last_used_ms: incoming.last_used_ms,
                    },
                );
                true
            }
        };
        if self.bigrams.len() > MAX_USER_BIGRAMS + 128 {
            self.prune_bigrams(incoming.last_used_ms);
        }
        changed
    }

    /// Export all stored personal contextual bigrams.
    pub fn export_bigrams(&self) -> Vec<UserBigramEntry> {
        let mut out: Vec<UserBigramEntry> = self.bigrams.values().cloned().collect();
        out.sort_by(|a, b| {
            b.last_used_ms
                .cmp(&a.last_used_ms)
                .then_with(|| a.prev_text.cmp(&b.prev_text))
                .then_with(|| a.next_text.cmp(&b.next_text))
        });
        out
    }

    /// Look up the time-decayed Q16 boost for exact `(prev_text, next_text)`.
    pub fn bigram_boost(&self, prev_text: &str, next_text: &str, now_ms: u64) -> i32 {
        if prev_text.is_empty() || next_text.is_empty() || self.bigrams.is_empty() {
            return 0;
        }
        // Lookup without allocating String if we iterate? Key is (String, String), allocate small key.
        let key = (prev_text.to_string(), next_text.to_string());
        self.bigrams
            .get(&key)
            .map(|e| e.effective_boost_q16(now_ms))
            .unwrap_or(0)
    }

    /// Look up personal bigram boost across trailing `4, 3, 2, 1`-char CJK suffixes of `preceding_cjk`.
    pub fn bigram_boost_for_context(
        &self,
        preceding_cjk: &str,
        next_text: &str,
        now_ms: u64,
    ) -> i32 {
        if preceding_cjk.is_empty() || next_text.is_empty() || self.bigrams.is_empty() {
            return 0;
        }
        let mut char_starts = [0usize; 4];
        let mut len = 0usize;
        for (idx, _) in preceding_cjk.char_indices().rev() {
            if len < char_starts.len() {
                char_starts[len] = idx;
                len += 1;
            }
            if len == char_starts.len() {
                break;
            }
        }
        if len == 0 {
            return 0;
        }
        let mut best = 0i32;
        for k in (1..=len).rev() {
            let suffix = &preceding_cjk[char_starts[k - 1]..];
            let boost = self.bigram_boost(suffix, next_text, now_ms);
            if boost > 0 {
                // Slight preference for longer exact preceding context match.
                let weighted = boost + ((k as i32 - 1) * 120);
                if weighted > best {
                    best = weighted;
                }
            }
        }
        best.min(3_400)
    }

    /// Load persisted personal context bigrams from disk JSON, ignoring missing or corrupt files.
    pub fn load_bigrams_from_file(&mut self, path: &Path) -> usize {
        let Ok(raw) = fs::read_to_string(path) else {
            return 0;
        };
        let Ok(list) = serde_json::from_str::<Vec<UserBigramEntry>>(&raw) else {
            return 0;
        };
        let mut loaded = 0usize;
        for item in list {
            if self.merge_bigram(&item) {
                loaded += 1;
            }
        }
        loaded
    }

    /// Atomically persist all personal context bigrams to disk JSON via a sibling temp file.
    pub fn save_bigrams_atomic(&self, path: &Path) -> Result<(), super::ImeError> {
        let exported = self.export_bigrams();
        let bytes = serde_json::to_vec(&exported)
            .map_err(|e| super::ImeError::InvalidYaml(e.to_string()))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &bytes)?;
        if let Err(err) = fs::rename(&tmp, path) {
            if path.exists() {
                let _ = fs::remove_file(path);
                fs::rename(&tmp, path)?;
            } else {
                let _ = fs::remove_file(&tmp);
                return Err(err.into());
            }
        }
        Ok(())
    }

    fn prune_bigrams(&mut self, now_ms: u64) {
        if self.bigrams.len() <= MAX_USER_BIGRAMS {
            return;
        }
        let mut scored: Vec<((String, String), i32, u64)> = self
            .bigrams
            .iter()
            .map(|(k, v)| (k.clone(), v.effective_boost_q16(now_ms), v.last_used_ms))
            .collect();
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
        for (k, _, _) in scored.into_iter().skip(MAX_USER_BIGRAMS) {
            self.bigrams.remove(&k);
        }
    }

    /// Look up user entries matching `code` exactly.
    pub fn lookup_exact(&self, code: &str) -> Vec<&UserWordEntry> {
        let Some(keys) = self.by_code.get(code) else {
            return Vec::new();
        };
        keys.iter().filter_map(|k| self.entries.get(k)).collect()
    }

    /// Look up user entries matching multi-syllable initials abbreviation (`fnn` -> `芙宁娜`).
    pub fn lookup_initials(&self, initials: &str, now_ms: u64) -> Vec<&UserWordEntry> {
        let Some(keys) = self.by_initials.get(initials) else {
            return Vec::new();
        };
        let mut out: Vec<&UserWordEntry> =
            keys.iter().filter_map(|k| self.entries.get(k)).collect();
        out.sort_by(|a, b| {
            b.effective_boost_q16(now_ms)
                .cmp(&a.effective_boost_q16(now_ms))
                .then_with(|| b.hit_count.cmp(&a.hit_count))
                .then_with(|| b.last_used_ms.cmp(&a.last_used_ms))
                .then_with(|| a.text.cmp(&b.text))
        });
        out
    }

    /// Look up user entries whose `code` starts with `prefix`, ranked by time-decayed
    /// frequency boost adjusted for suffix closeness (`effective_boost_q16 - extra_pen`).
    pub fn lookup_prefix(
        &self,
        prefix: &str,
        max_results: usize,
        now_ms: u64,
    ) -> Vec<&UserWordEntry> {
        if prefix.is_empty() || max_results == 0 {
            return Vec::new();
        }
        let plen = prefix.len();
        let mut out: Vec<(&UserWordEntry, i32)> = self
            .entries
            .values()
            .filter(|e| e.code.starts_with(prefix) && e.code != prefix)
            .map(|e| {
                let extra_pen = (e.code.len().saturating_sub(plen) as i32) * 150;
                (e, e.effective_boost_q16(now_ms) - extra_pen)
            })
            .collect();
        out.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.code.len().cmp(&b.0.code.len()))
                .then_with(|| a.0.text.cmp(&b.0.text))
        });
        out.into_iter().take(max_results).map(|(e, _)| e).collect()
    }

    /// Look up user-learned multi-syllable words matching apostrophe-segmented inputs such as
    /// `"chuang'z"` or `"zhuan'j's"`.
    pub fn lookup_mixed_prefix(
        &self,
        segs: &[&str],
        max_results: usize,
        now_ms: u64,
    ) -> Vec<&UserWordEntry> {
        if segs.len() < 2 || max_results == 0 {
            return Vec::new();
        }
        let mut out: Vec<(&UserWordEntry, usize)> = self
            .entries
            .values()
            .filter_map(|e| {
                let esyls: Vec<&str> = e
                    .syllables
                    .split(|c: char| c.is_whitespace() || c == '\'')
                    .filter(|s| !s.is_empty())
                    .collect();
                if esyls.len() < segs.len() {
                    return None;
                }
                let mut exact_matches = 0usize;
                for (idx, (&seg, &syl)) in segs.iter().zip(esyls.iter()).enumerate() {
                    let is_last = idx + 1 == segs.len();
                    if is_last {
                        if !syl.starts_with(seg) {
                            return None;
                        }
                        if syl == seg {
                            exact_matches += 1;
                        }
                    } else {
                        let is_complete_syl =
                            seg.len() >= 2 && super::syllable::is_valid_pinyin_syllable(seg);
                        if is_complete_syl {
                            if syl != seg {
                                return None;
                            }
                            exact_matches += 1;
                        } else if !syl.starts_with(seg) {
                            return None;
                        }
                    }
                }
                let quality = exact_matches + usize::from(esyls.len() == segs.len()) * 2;
                Some((e, quality))
            })
            .collect();
        out.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| {
                    b.0.effective_boost_q16(now_ms)
                        .cmp(&a.0.effective_boost_q16(now_ms))
                })
                .then_with(|| b.0.hit_count.cmp(&a.0.hit_count))
                .then_with(|| b.0.last_used_ms.cmp(&a.0.last_used_ms))
                .then_with(|| a.0.text.cmp(&b.0.text))
        });
        out.into_iter().take(max_results).map(|(e, _)| e).collect()
    }

    /// Compute the boost for a specific `(code, text)` pair if present in user history.
    pub fn boost_for(&self, code: &str, text: &str, now_ms: u64) -> i32 {
        let key = (code.to_string(), text.to_string());
        self.entries
            .get(&key)
            .map(|e| e.effective_boost_q16(now_ms))
            .unwrap_or(0)
    }

    fn insert_indexes(&mut self, key: &(String, String), entry: &UserWordEntry) {
        let code_vec = self.by_code.entry(entry.code.clone()).or_default();
        if !code_vec.contains(key) {
            code_vec.push(key.clone());
        }
        let syls: Vec<String> = entry
            .syllables
            .split(|c: char| c.is_whitespace() || c == '\'')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let codes = if syls.len() >= 2 {
            super::compiler::collect_initials_codes(&syls, syls.len() <= 4)
        } else {
            let init = entry.initials();
            if init.len() >= 2 {
                vec![init]
            } else {
                Vec::new()
            }
        };
        for init in codes {
            let init_vec = self.by_initials.entry(init).or_default();
            if !init_vec.contains(key) {
                init_vec.push(key.clone());
            }
        }
    }
}

fn is_valid_bigram_token(text: &str) -> bool {
    let char_count = text.chars().count();
    if !(1..=6).contains(&char_count) {
        return false;
    }
    let mut has_cjk = false;
    for c in text.chars() {
        if c.is_whitespace()
            || c.is_ascii_punctuation()
            || ('\u{3000}'..='\u{303F}').contains(&c)
            || ('\u{FF00}'..='\u{FFEF}').contains(&c)
        {
            return false;
        }
        if super::compiler::is_cjk_char(c) {
            has_cjk = true;
        }
    }
    has_cjk
}

fn is_valid_user_entry(code: &str, text: &str) -> bool {
    if code.is_empty() || text.is_empty() || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let mut has_cjk = false;
    for c in text.chars() {
        if c.is_whitespace()
            || c.is_ascii_punctuation()
            || ('\u{3000}'..='\u{303F}').contains(&c)
            || ('\u{FF00}'..='\u{FFEF}').contains(&c)
        {
            return false;
        }
        if ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c) {
            has_cjk = true;
        }
    }
    has_cjk
}

fn normalize_syllables_display(syllables: &str, fallback_code: &str) -> String {
    let parts: Vec<String> = syllables
        .split(|c: char| c.is_whitespace() || c == '\'')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if parts.is_empty() {
        fallback_code.to_string()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_prefix_ranks_by_time_decayed_boost_and_closeness() {
        let now_ms = 1_700_000_000_000u64;
        let stale_ms = now_ms.saturating_sub(180 * 86_400 * 1000);
        let mut store = UserDictStore::new();

        for idx in 0..8 {
            let code = format!("jiuxiang{idx}");
            let text = format!("旧词{idx}");
            for _ in 0..50 {
                store.record_commit(&code, "jiu xiang", &text, false, stale_ms, "local");
            }
        }
        store.record_commit("jiushi", "jiu shi", "就是", false, now_ms, "local");

        let hits = store.lookup_prefix("jiu", 4, now_ms);
        assert_eq!(
            hits.first().map(|e| e.text.as_str()),
            Some("就是"),
            "recent closer user entry must beat decayed high-hit old entries: {hits:?}"
        );
        assert!(store.lookup_prefix("jiu", 0, now_ms).is_empty());
    }

    #[test]
    fn lookup_mixed_prefix_and_initials_rank_by_time_decayed_boost() {
        let now_ms = 1_700_000_000_000u64;
        let stale_ms = now_ms.saturating_sub(180 * 86_400 * 1000);
        let mut store = UserDictStore::new();

        for _ in 0..10 {
            store.record_commit("kaishi", "kai shi", "旧词", false, stale_ms, "local");
        }
        store.record_commit("kaishi", "kai shi", "开始", false, now_ms, "local");
        store.record_commit("kaishi", "kai shi", "开始", false, now_ms + 1, "local");

        let init_hits = store.lookup_initials("ks", now_ms + 1);
        assert_eq!(
            init_hits.first().map(|e| e.text.as_str()),
            Some("开始"),
            "initials lookup must rank by time-decayed effective_boost_q16: {init_hits:?}"
        );

        let mixed_hits = store.lookup_mixed_prefix(&["kai", "s"], 4, now_ms + 1);
        assert_eq!(
            mixed_hits.first().map(|e| e.text.as_str()),
            Some("开始"),
            "mixed prefix lookup must rank by time-decayed effective_boost_q16: {mixed_hits:?}"
        );
    }

    #[test]
    fn invalid_user_entries_are_rejected_from_record_and_merge() {
        let mut store = UserDictStore::new();
        let bad_punct = store.record_commit("wo", "wo", "我，", false, 100, "local");
        assert_eq!(bad_punct.hit_count, 0);
        let bad_space = store.record_commit("wo", "wo", "我 们", false, 100, "local");
        assert_eq!(bad_space.hit_count, 0);
        let bad_ascii = store.record_commit("hello", "hello", "hello", false, 100, "local");
        assert_eq!(bad_ascii.hit_count, 0);
        assert!(store.is_empty());

        let delta = UserDictDelta {
            since_version: 0,
            current_version: 2,
            entries: vec![
                UserWordEntry {
                    code: "bad-code".to_string(),
                    syllables: "wo".to_string(),
                    text: "我".to_string(),
                    hit_count: 3,
                    last_used_ms: 100,
                    updated_version: 1,
                    source_device_id: "peer".to_string(),
                },
                UserWordEntry {
                    code: "wo".to_string(),
                    syllables: "wo".to_string(),
                    text: "我们".to_string(),
                    hit_count: 1,
                    last_used_ms: 100,
                    updated_version: 2,
                    source_device_id: "peer".to_string(),
                },
            ],
            bigrams: Vec::new(),
        };
        assert_eq!(store.merge_delta(&delta), 1);
        assert_eq!(store.lookup_exact("wo").len(), 1);
        assert_eq!(store.lookup_exact("wo")[0].text, "我们");
    }

    #[test]
    fn user_bigrams_decay_evict_match_suffix_and_persist_atomically() {
        let mut store = UserDictStore::new();
        let t0 = 1_700_000_000_000u64;
        assert!(store.record_bigram("看", "番剧", t0).is_some());
        assert!(store.record_bigram("看", "番剧", t0 + 10).is_some());
        assert!(store.record_bigram("今天天气", "真好", t0 + 20).is_some());
        assert!(store.record_bigram("bad。", "词", t0).is_none());

        let b_recent = store.bigram_boost_for_context("我今天看", "番剧", t0 + 1_000);
        let b_4char = store.bigram_boost_for_context("今天天气", "真好", t0 + 1_000);
        assert!(b_recent > 1_000);
        assert!(b_4char > 900);

        let decayed = store.bigram_boost_for_context("看", "番剧", t0 + 14 * 86_400 * 1000);
        assert!(decayed < b_recent && decayed >= 150);

        let tmp = std::env::temp_dir().join(format!(
            "tact_user_bigram_test_{}_{}.json",
            std::process::id(),
            t0
        ));
        store.save_bigrams_atomic(&tmp).unwrap();

        let mut reloaded = UserDictStore::new();
        assert_eq!(reloaded.load_bigrams_from_file(&tmp), 2);
        assert!(reloaded.bigram_boost_for_context("看", "番剧", t0 + 1_000) >= b_recent);
        let _ = std::fs::remove_file(&tmp);
    }
}
