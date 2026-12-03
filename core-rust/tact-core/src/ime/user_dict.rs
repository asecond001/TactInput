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

/// Maximum personal dictionary words/phrases retained in memory.
pub const MAX_USER_ENTRIES: usize = 8_192;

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
    /// True when created speculatively from a single partial segment-lock (`auto_word_formation`)
    /// until confirmed on a second selection.
    #[serde(default)]
    pub unconfirmed: bool,
}

impl UserWordEntry {
    /// Compute the time-decayed Q16 boost score at `now_ms`.
    ///
    /// A recently selected word gets a clear boost while unused entries gradually decay
    /// toward `0` over multiple half-lives (`14` days each). Speculative `unconfirmed`
    /// auto-formations stay gentle until confirmed by a second selection.
    pub fn effective_boost_q16(&self, now_ms: u64) -> i32 {
        let elapsed_ms = now_ms.saturating_sub(self.last_used_ms) as f64;
        let decay = 0.5_f64.powf(elapsed_ms / USER_DICT_HALF_LIFE_MS);
        let hits = (self.hit_count.max(1) as f64).min(500.0);
        let base = 1_000.0 + (hits - 1.0).ln_1p() * 2_400.0;
        let mult = if self.unconfirmed && self.hit_count <= 1 {
            0.35
        } else {
            1.0
        };
        (base * mult * decay).round().clamp(0.0, 14_000.0) as i32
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

/// Versioned deletion marker for deleted user dictionary entries across E2EE deltas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserTombstone {
    pub code: String,
    pub text: String,
    pub deleted_version: u64,
    pub deleted_ms: u64,
}

/// Incremental delta payload exchanged over IPC (`QueryUserDictDelta`) and E2EE sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDictDelta {
    pub since_version: u64,
    pub current_version: u64,
    pub entries: Vec<UserWordEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bigrams: Vec<UserBigramEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tombstones: Vec<UserTombstone>,
}

/// In-memory personal dictionary store with fast exact & initials indexes.
#[derive(Debug, Default, Clone)]
pub struct UserDictStore {
    entries: HashMap<(String, String), UserWordEntry>,
    by_code: HashMap<String, Vec<(String, String)>>,
    by_initials: HashMap<String, Vec<(String, String)>>,
    tombstones: HashMap<(String, String), UserTombstone>,
    bigrams: HashMap<String, HashMap<String, UserBigramEntry>>,
    bigram_total: usize,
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
        is_auto_formed: bool,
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
                unconfirmed: false,
            };
        }
        let bump = 1;

        self.version = self.version.saturating_add(1);
        let key = (clean_code.clone(), text.to_string());
        self.tombstones.remove(&key);
        let entry = match self.entries.get_mut(&key) {
            Some(existing) => {
                existing.hit_count = existing.hit_count.saturating_add(bump);
                existing.last_used_ms = existing.last_used_ms.max(timestamp_ms);
                existing.updated_version = self.version;
                existing.unconfirmed = false;
                if !clean_syls.is_empty() {
                    existing.syllables = clean_syls;
                }
                if !source_device_id.is_empty() {
                    existing.source_device_id = source_device_id.to_string();
                }
                existing.clone()
            }
            None => {
                if self.entries.len() >= MAX_USER_ENTRIES {
                    self.prune_entries(timestamp_ms);
                }
                let new_entry = UserWordEntry {
                    code: clean_code.clone(),
                    syllables: clean_syls,
                    text: text.to_string(),
                    hit_count: bump,
                    last_used_ms: timestamp_ms,
                    updated_version: self.version,
                    source_device_id: source_device_id.to_string(),
                    unconfirmed: is_auto_formed,
                };
                self.insert_indexes(&key, &new_entry);
                self.entries.insert(key, new_entry.clone());
                new_entry
            }
        };
        entry
    }

    /// Demote an accidental/stale user entry (`hit_count` halved and timestamp backdated;
    /// removes it outright when already at a single hit).
    pub fn demote_entry(&mut self, code: &str, text: &str, timestamp_ms: u64) -> bool {
        let clean_code = code.to_ascii_lowercase();
        let key = (clean_code, text.to_string());
        let should_remove = self
            .entries
            .get(&key)
            .is_some_and(|e| e.hit_count <= 1 || e.unconfirmed);
        if should_remove {
            return self.remove_entry(&key.0, text, timestamp_ms);
        }
        let Some(existing) = self.entries.get_mut(&key) else {
            return false;
        };
        self.version = self.version.saturating_add(1);
        existing.hit_count = (existing.hit_count / 2).max(1);
        existing.last_used_ms = timestamp_ms.saturating_sub(28 * 86_400 * 1000);
        existing.updated_version = self.version;
        true
    }

    /// Remove a user word/phrase from in-memory indexes and record a sync deletion tombstone.
    pub fn remove_entry(&mut self, code: &str, text: &str, timestamp_ms: u64) -> bool {
        let clean_code = code.to_ascii_lowercase();
        let key = (clean_code, text.to_string());
        let Some(removed) = self.entries.remove(&key) else {
            return false;
        };
        self.remove_indexes(&key, &removed);
        self.version = self.version.saturating_add(1);
        self.tombstones.insert(
            key.clone(),
            UserTombstone {
                code: key.0,
                text: key.1,
                deleted_version: self.version,
                deleted_ms: timestamp_ms,
            },
        );
        if self.tombstones.len() > MAX_USER_ENTRIES {
            let mut oldest: Vec<_> = self
                .tombstones
                .iter()
                .map(|(k, v)| (v.deleted_version, k.clone()))
                .collect();
            oldest.sort_by_key(|(ver, _)| *ver);
            for (_, k) in oldest
                .into_iter()
                .take(self.tombstones.len() - MAX_USER_ENTRIES / 2)
            {
                self.tombstones.remove(&k);
            }
        }
        true
    }

    /// Return `true` when any user entry has `code` starting strictly longer than `prefix`.
    pub fn has_longer_prefix(&self, prefix: &str) -> bool {
        !prefix.is_empty()
            && self
                .by_code
                .keys()
                .any(|c| c.len() > prefix.len() && c.starts_with(prefix))
    }

    /// Visit each active learned entry (`hit_count > 0`) with its current time-decayed Q16 boost.
    pub fn for_each_active_code(&self, now_ms: u64, mut f: impl FnMut(&str, i32)) {
        for entry in self.entries.values() {
            if entry.hit_count > 0 {
                f(&entry.code, entry.effective_boost_q16(now_ms));
            }
        }
    }

    /// Merge an incremental delta (from Daemon IPC or E2EE peer) idempotently.
    ///
    /// Returns the number of entries inserted or updated.
    pub fn merge_delta(&mut self, delta: &UserDictDelta) -> usize {
        let mut applied = 0usize;
        for tomb in &delta.tombstones {
            if !is_valid_user_entry(&tomb.code, &tomb.text) {
                continue;
            }
            let clean_code = tomb.code.to_ascii_lowercase();
            let key = (clean_code.clone(), tomb.text.clone());
            let skip = self
                .entries
                .get(&key)
                .is_some_and(|e| e.last_used_ms > tomb.deleted_ms);
            if !skip {
                if let Some(removed) = self.entries.remove(&key) {
                    self.remove_indexes(&key, &removed);
                    applied += 1;
                }
                self.version = self.version.max(tomb.deleted_version).saturating_add(1);
                let deleted_version = self.version;
                let entry = self.tombstones.entry(key).or_insert_with(|| UserTombstone {
                    code: clean_code,
                    text: tomb.text.clone(),
                    deleted_version,
                    deleted_ms: tomb.deleted_ms,
                });
                entry.deleted_version = entry.deleted_version.max(deleted_version);
                entry.deleted_ms = entry.deleted_ms.max(tomb.deleted_ms);
            }
        }
        for incoming in &delta.entries {
            if incoming.hit_count == 0 || !is_valid_user_entry(&incoming.code, &incoming.text) {
                continue;
            }
            let clean_code = incoming.code.to_ascii_lowercase();
            let clean_syls = normalize_syllables_display(&incoming.syllables, &clean_code);
            let key = (clean_code.clone(), incoming.text.clone());
            if let Some(tomb) = self.tombstones.get(&key) {
                if tomb.deleted_ms >= incoming.last_used_ms {
                    continue;
                }
                self.tombstones.remove(&key);
            }
            match self.entries.get_mut(&key) {
                Some(existing) => {
                    let changed = incoming.hit_count > existing.hit_count
                        || incoming.last_used_ms > existing.last_used_ms
                        || (!incoming.unconfirmed
                            && existing.unconfirmed
                            && incoming.hit_count >= 2);
                    if changed {
                        self.version = self.version.max(incoming.updated_version).saturating_add(1);
                        existing.hit_count = existing.hit_count.max(incoming.hit_count);
                        existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
                        existing.updated_version = self.version;
                        if !incoming.unconfirmed {
                            existing.unconfirmed = false;
                        }
                        if !clean_syls.is_empty() {
                            existing.syllables = clean_syls;
                        }
                        if !incoming.source_device_id.is_empty() {
                            existing.source_device_id = incoming.source_device_id.clone();
                        }
                        applied += 1;
                    }
                }
                None => {
                    if self.entries.len() >= MAX_USER_ENTRIES {
                        self.prune_entries(incoming.last_used_ms);
                    }
                    self.version = self.version.max(incoming.updated_version).saturating_add(1);
                    let mut stored = incoming.clone();
                    stored.code = clean_code;
                    stored.syllables = clean_syls;
                    stored.updated_version = self.version;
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
        let truncated = limit > 0 && list.len() > limit;
        if truncated {
            list.truncate(limit);
        }
        let mut tombstones: Vec<UserTombstone> = if truncated {
            Vec::new()
        } else {
            self.tombstones
                .values()
                .filter(|t| t.deleted_version > since_version)
                .cloned()
                .collect()
        };
        tombstones.sort_by_key(|t| t.deleted_version);
        let exported_version = if truncated {
            list.last().map_or(since_version, |e| e.updated_version)
        } else {
            self.version
        };
        UserDictDelta {
            since_version,
            current_version: exported_version,
            entries: list,
            bigrams: Vec::new(),
            tombstones,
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
        self.bigram_total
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
        let entry = match self.bigrams.get_mut(prev).and_then(|m| m.get_mut(next)) {
            Some(existing) => {
                existing.hit_count = existing.hit_count.saturating_add(1);
                existing.last_used_ms = existing.last_used_ms.max(timestamp_ms);
                existing.clone()
            }
            None => {
                let inserted = UserBigramEntry {
                    prev_text: prev.to_string(),
                    next_text: next.to_string(),
                    hit_count: 1,
                    last_used_ms: timestamp_ms,
                };
                self.bigrams
                    .entry(prev.to_string())
                    .or_default()
                    .insert(next.to_string(), inserted.clone());
                self.bigram_total = self.bigram_total.saturating_add(1);
                inserted
            }
        };
        if self.bigram_total > MAX_USER_BIGRAMS + 128 {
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
        let changed = match self.bigrams.get_mut(prev).and_then(|m| m.get_mut(next)) {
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
                self.bigrams.entry(prev.to_string()).or_default().insert(
                    next.to_string(),
                    UserBigramEntry {
                        prev_text: prev.to_string(),
                        next_text: next.to_string(),
                        hit_count: incoming.hit_count,
                        last_used_ms: incoming.last_used_ms,
                    },
                );
                self.bigram_total = self.bigram_total.saturating_add(1);
                true
            }
        };
        if self.bigram_total > MAX_USER_BIGRAMS + 128 {
            self.prune_bigrams(incoming.last_used_ms);
        }
        changed
    }

    /// Export all stored personal contextual bigrams.
    pub fn export_bigrams(&self) -> Vec<UserBigramEntry> {
        let mut out: Vec<UserBigramEntry> = self
            .bigrams
            .values()
            .flat_map(|inner| inner.values().cloned())
            .collect();
        out.sort_by(|a, b| {
            b.last_used_ms
                .cmp(&a.last_used_ms)
                .then_with(|| a.prev_text.cmp(&b.prev_text))
                .then_with(|| a.next_text.cmp(&b.next_text))
        });
        out
    }

    /// Look up the time-decayed Q16 boost for exact `(prev_text, next_text)` with zero allocations.
    pub fn bigram_boost(&self, prev_text: &str, next_text: &str, now_ms: u64) -> i32 {
        if prev_text.is_empty() || next_text.is_empty() || self.bigram_total == 0 {
            return 0;
        }
        self.bigrams
            .get(prev_text)
            .and_then(|inner| inner.get(next_text))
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
        if self.bigram_total <= MAX_USER_BIGRAMS {
            return;
        }
        let mut scored: Vec<(String, String, i32, u64)> = self
            .bigrams
            .iter()
            .flat_map(|(prev, inner)| {
                inner.iter().map(move |(next, v)| {
                    (
                        prev.clone(),
                        next.clone(),
                        v.effective_boost_q16(now_ms),
                        v.last_used_ms,
                    )
                })
            })
            .collect();
        scored.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.3.cmp(&a.3)));
        for (prev, next, _, _) in scored.into_iter().skip(MAX_USER_BIGRAMS) {
            if let Some(inner) = self.bigrams.get_mut(&prev) {
                if inner.remove(&next).is_some() {
                    self.bigram_total = self.bigram_total.saturating_sub(1);
                }
                if inner.is_empty() {
                    self.bigrams.remove(&prev);
                }
            }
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

    fn remove_indexes(&mut self, key: &(String, String), entry: &UserWordEntry) {
        if let Some(vec) = self.by_code.get_mut(&entry.code) {
            vec.retain(|k| k != key);
            if vec.is_empty() {
                self.by_code.remove(&entry.code);
            }
        }
        for list in self.by_initials.values_mut() {
            list.retain(|k| k != key);
        }
        self.by_initials.retain(|_, v| !v.is_empty());
    }

    fn prune_entries(&mut self, now_ms: u64) {
        let target_remove = self
            .entries
            .len()
            .saturating_sub(MAX_USER_ENTRIES * 3 / 4)
            .max(1);
        let mut ranked: Vec<_> = self
            .entries
            .iter()
            .map(|(k, v)| (v.effective_boost_q16(now_ms), v.last_used_ms, k.clone()))
            .collect();
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, _, k) in ranked.into_iter().take(target_remove) {
            if let Some(removed) = self.entries.remove(&k) {
                self.remove_indexes(&k, &removed);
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
    let text_chars = text.chars().count();
    if code.is_empty()
        || code.len() > 32
        || text.is_empty()
        || text_chars > 8
        || !code.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return false;
    }
    let mut has_cjk = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            continue;
        }
        if super::compiler::is_cjk_char(c) {
            has_cjk = true;
            continue;
        }
        return false;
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
                    unconfirmed: false,
                },
                UserWordEntry {
                    code: "wo".to_string(),
                    syllables: "wo".to_string(),
                    text: "我们".to_string(),
                    hit_count: 1,
                    last_used_ms: 100,
                    updated_version: 2,
                    source_device_id: "peer".to_string(),
                    unconfirmed: false,
                },
            ],
            bigrams: Vec::new(),
            tombstones: Vec::new(),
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

    #[test]
    fn round7_user_dict_learning_sync_and_anti_poisoning() {
        let mut store = UserDictStore::new();
        let t0 = 1_700_000_000_000u64;

        // 1. Unconfirmed `auto_word_formation` starts gentle, climbs cleanly once confirmed,
        //    and unused entries decay all the way down to `0` after extended inactivity.
        let unconf = store.record_commit("xinci", "xin ci", "新词", true, t0, "local");
        assert!(unconf.unconfirmed);
        assert!(unconf.effective_boost_q16(t0) <= 500);
        let stale_future = t0 + 365 * 86_400 * 1000;
        assert_eq!(unconf.effective_boost_q16(stale_future), 0);

        let conf = store.record_commit("xinci", "xin ci", "新词", false, t0 + 10, "local");
        assert!(!conf.unconfirmed);
        assert!(conf.effective_boost_q16(t0 + 10) >= 2_500);

        // 2. Anti-poisoning rejects zero-width chars, emojis, oversized strings, and `hit_count == 0`.
        assert_eq!(
            store
                .record_commit("wo", "wo", "我\u{200B}们", false, t0, "local")
                .hit_count,
            0
        );
        assert_eq!(
            store
                .record_commit("wo", "wo", "我😀", false, t0, "local")
                .hit_count,
            0
        );
        assert_eq!(
            store
                .record_commit(
                    "changjuzi",
                    "chang ju zi",
                    "一二三四五六七八九",
                    false,
                    t0,
                    "local"
                )
                .hit_count,
            0
        );

        // 3. `export_delta` with truncation does not advance past unexported versions, and `merge_delta`
        //    canonicalizes code/syllables and assigns local monotonic version so peer entries re-export.
        store.record_commit("ceshia", "ce shi a", "测试一", false, t0 + 20, "local");
        store.record_commit("ceshib", "ce shi b", "测试二", false, t0 + 30, "local");
        let page1 = store.export_delta(0, 1);
        assert_eq!(page1.entries.len(), 1);
        assert!(page1.current_version < store.version());
        let page2 = store.export_delta(page1.current_version, 10);
        assert_eq!(page2.entries.len(), 2);

        let before_peer_merge = store.version();
        let peer_delta = UserDictDelta {
            since_version: 0,
            current_version: 1,
            entries: vec![
                UserWordEntry {
                    code: "FuNingNa".into(),
                    syllables: "FU'NING'NA".into(),
                    text: "芙宁娜".into(),
                    hit_count: 2,
                    last_used_ms: t0 + 40,
                    updated_version: 1,
                    source_device_id: "peer-b".into(),
                    unconfirmed: false,
                },
                UserWordEntry {
                    code: "zero".into(),
                    syllables: "zero".into(),
                    text: "零次".into(),
                    hit_count: 0,
                    last_used_ms: t0 + 40,
                    updated_version: 1,
                    source_device_id: "peer-b".into(),
                    unconfirmed: false,
                },
            ],
            bigrams: Vec::new(),
            tombstones: Vec::new(),
        };
        assert_eq!(store.merge_delta(&peer_delta), 1);
        let merged_hits = store.lookup_exact("funingna");
        assert_eq!(merged_hits.len(), 1);
        assert_eq!(merged_hits[0].syllables, "fu ning na");
        assert!(store
            .export_delta(before_peer_merge, 10)
            .entries
            .iter()
            .any(|e| e.text == "芙宁娜"));

        // 4. `demote_entry` / `remove_entry` emit tombstones that delete across `merge_delta`.
        let pre_del = store.version();
        assert!(store.remove_entry("funingna", "芙宁娜", t0 + 100));
        assert!(store.lookup_exact("funingna").is_empty());
        let del_delta = store.export_delta(pre_del, 10);
        assert_eq!(del_delta.tombstones.len(), 1);

        let mut store2 = UserDictStore::new();
        store2.record_commit("funingna", "fu ning na", "芙宁娜", false, t0 + 40, "peer-a");
        store2.merge_delta(&del_delta);
        assert!(store2.lookup_exact("funingna").is_empty());
    }
}
