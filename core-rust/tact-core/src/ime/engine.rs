//! `PinyinEngineV2`: Pure-Rust whole-sentence IME state machine with segment locking,
//! fuzzy Pinyin, mixed Chinese-English, inline capital English, smart punctuation,
//! hot-reloaded `LayeredDictionary`, and user self-learning / auto-word formation.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use super::compiler::{is_cjk_char, BinaryDictV2Builder, RawLexiconEntry};
use super::config::{ActiveDictManifest, ChineseScriptMode, ImeConfig, ShiftToggleMode};
use super::context::SessionContextTracker;
use super::decoder::{DecodeContext, DecodedCandidate, SentenceDecoder};
use super::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};
use super::mixed_en::{apply_zh_en_spacing, InlineEnglishState, MixedEnResolver};
use super::punctuation::PunctuationMapper;
use super::script_conv::{
    contains_traditional_only_char, simplified_to_traditional, traditional_to_simplified,
};
use super::user_dict::{UserBigramEntry, UserDictDelta, UserDictStore};
use super::{
    Candidate, Dictionary, InputContext, InputEngine, InputMode, KeyCode, KeyEvent, ProcessResult,
    RimeSchema,
};

/// Metadata emitted on every Chinese/word commit so TSF can asynchronously persist to `windows-daemon`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeCommitRecord {
    pub code: String,
    pub syllables: String,
    pub text: String,
    pub is_auto_formed: bool,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedSegment {
    pub text: String,
    pub raw_pinyin: String,
    pub syllables: String,
    pub from_bracket_pick: bool,
    pub is_english: bool,
    pub is_initials: bool,
    pub tail_word_id: u32,
}

/// Outcome of attempting to commit or lock a candidate on the active page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateCommitOutcome {
    /// Whole composition finished and produced text to commit to the host.
    Committed(String),
    /// Partial prefix candidate locked into `committed_segments`; composition stays open.
    PartialLocked,
    /// `index_on_page` was out of bounds or no active candidates existed.
    InvalidIndex,
}

/// TactInput V2 pure-Rust offline Chinese/English Pinyin engine.
pub struct PinyinEngineV2 {
    schema: RimeSchema,
    config: ImeConfig,
    dict: Arc<LayeredDictionary>,
    user_dict: UserDictStore,
    legacy_dict: Option<Dictionary>,
    legacy_dirty: bool,
    mode: InputMode,
    raw_preedit: String,
    caret_pos: usize,
    committed_segments: Vec<CommittedSegment>,
    inline_en: InlineEnglishState,
    punct: PunctuationMapper,
    page_index: usize,
    segmented_display: String,
    decoded_candidates: Vec<DecodedCandidate>,
    last_commit: Option<ImeCommitRecord>,
    last_commit_caret_back: u8,
    last_committed_tail_word: u32,
    last_committed_tail_word_alt: u32,
    last_committed_tail_text: String,
    surrounding_window: String,
    surrounding_raw: String,
    last_surrounding_bigram_anchor: Option<String>,
    last_surrounding_topic_digest: Option<(usize, u64)>,
    session_context: SessionContextTracker,
    last_commit_bigrams: Vec<UserBigramEntry>,
    now_ms_override: Option<u64>,
}

impl std::fmt::Debug for PinyinEngineV2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinyinEngineV2")
            .field("schema", &self.schema.schema_id)
            .field("mode", &self.mode)
            .field("raw_preedit", &self.raw_preedit)
            .field("page_size", &self.config.page_size)
            .finish()
    }
}

impl Default for PinyinEngineV2 {
    fn default() -> Self {
        Self::new_builtin()
    }
}

impl PinyinEngineV2 {
    /// Construct a `PinyinEngineV2` preloaded with the built-in fallback dictionary compiled into `TACTDICT v2`.
    pub fn new_builtin() -> Self {
        let dict = Dictionary::builtin();
        // The built-in lexicon is immutable, so reuse its process-wide compiled image
        // instead of rebuilding `TACTDICT v2` on every keyboard session.
        let layered = builtin_layered_dict();
        Self::with_schema_dict_and_layered(RimeSchema::default(), dict, layered)
    }

    /// Construct a `PinyinEngineV2` backed by a production [`LayeredDictionary`] and [`ImeConfig`].
    pub fn with_layered_dict(dict: Arc<LayeredDictionary>, config: ImeConfig) -> Self {
        let cfg = config.normalized();
        let schema = RimeSchema {
            page_size: cfg.page_size,
            ..RimeSchema::default()
        };
        Self {
            schema,
            mode: cfg.default_input_mode,
            config: cfg,
            dict,
            user_dict: UserDictStore::new(),
            legacy_dict: None,
            legacy_dirty: false,
            raw_preedit: String::new(),
            caret_pos: 0,
            committed_segments: Vec::new(),
            inline_en: InlineEnglishState::default(),
            punct: PunctuationMapper::new(),
            page_index: 0,
            segmented_display: String::new(),
            decoded_candidates: Vec::new(),
            last_commit: None,
            last_commit_caret_back: 0,
            last_committed_tail_word: 0,
            last_committed_tail_word_alt: 0,
            last_committed_tail_text: String::new(),
            surrounding_window: String::new(),
            surrounding_raw: String::new(),
            last_surrounding_bigram_anchor: None,
            last_surrounding_topic_digest: None,
            session_context: SessionContextTracker::new(),
            last_commit_bigrams: Vec::new(),
            now_ms_override: None,
        }
    }

    /// Backward-compatible constructor accepting a legacy `RimeSchema` and `Dictionary`.
    pub fn with_schema_and_dict(schema: RimeSchema, dict: Dictionary) -> Self {
        let layered = compile_legacy_dict_to_layered(&dict);
        Self::with_schema_dict_and_layered(schema, dict, layered)
    }

    fn with_schema_dict_and_layered(
        schema: RimeSchema,
        dict: Dictionary,
        layered: LayeredDictionary,
    ) -> Self {
        let cfg = ImeConfig {
            page_size: schema.page_size.clamp(1, 9),
            ..ImeConfig::default()
        };
        Self {
            schema,
            config: cfg,
            dict: Arc::new(layered),
            user_dict: UserDictStore::new(),
            legacy_dict: Some(dict),
            legacy_dirty: false,
            mode: InputMode::Chinese,
            raw_preedit: String::new(),
            caret_pos: 0,
            committed_segments: Vec::new(),
            inline_en: InlineEnglishState::default(),
            punct: PunctuationMapper::new(),
            page_index: 0,
            segmented_display: String::new(),
            decoded_candidates: Vec::new(),
            last_commit: None,
            last_commit_caret_back: 0,
            last_committed_tail_word: 0,
            last_committed_tail_word_alt: 0,
            last_committed_tail_text: String::new(),
            surrounding_window: String::new(),
            surrounding_raw: String::new(),
            last_surrounding_bigram_anchor: None,
            last_surrounding_topic_digest: None,
            session_context: SessionContextTracker::new(),
            last_commit_bigrams: Vec::new(),
            now_ms_override: None,
        }
    }

    /// Access active [`ImeConfig`].
    pub fn config(&self) -> &ImeConfig {
        &self.config
    }

    /// Hot-update [`ImeConfig`] (e.g. after `ime_config.json` reload) and re-rank current candidates.
    pub fn update_config(&mut self, config: ImeConfig) {
        let normalized = config.normalized();
        self.schema.page_size = normalized.page_size;
        self.config = normalized;
        self.page_index = 0;
        self.recompute_candidates();
    }

    /// Atomically swap the active [`LayeredDictionary`] (e.g. after `dicts_active.json` hot-reload).
    pub fn set_layered_dict(&mut self, dict: Arc<LayeredDictionary>) {
        self.dict = dict;
        self.legacy_dict = None;
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
        for seg in &mut self.committed_segments {
            seg.tail_word_id = 0;
        }
        self.legacy_dirty = false;
        self.recompute_candidates();
    }

    /// Access the active [`LayeredDictionary`].
    pub fn layered_dict(&self) -> &Arc<LayeredDictionary> {
        &self.dict
    }

    /// Access the active RIME schema.
    pub fn schema(&self) -> &RimeSchema {
        &self.schema
    }

    /// Legacy mutable dictionary access (triggers transparent recompile on next query).
    pub fn dictionary_mut(&mut self) -> &mut Dictionary {
        self.legacy_dirty = true;
        self.legacy_dict.get_or_insert_with(Dictionary::empty)
    }

    /// Access the in-memory [`UserDictStore`].
    pub fn user_dict(&self) -> &UserDictStore {
        &self.user_dict
    }

    /// Whether temporary inline English composition (`Shift+A..Z`) is active.
    pub fn is_inline_english(&self) -> bool {
        self.inline_en.active
    }

    /// Mutable access to [`UserDictStore`].
    pub fn user_dict_mut(&mut self) -> &mut UserDictStore {
        &mut self.user_dict
    }

    /// Demote a learned user word/phrase (reducing frequency and recency boost).
    pub fn demote_user_word(&mut self, code: &str, text: &str) -> bool {
        let now = self.current_now_ms();
        let mut changed = self.user_dict.demote_entry(code, text, now);
        if self.config.chinese_script == ChineseScriptMode::Traditional {
            let simp = traditional_to_simplified(text);
            if simp != text {
                changed |= self.user_dict.demote_entry(code, &simp, now);
            }
        }
        if changed && self.has_active_composition() {
            self.recompute_candidates();
        }
        changed
    }

    /// Remove a learned user word/phrase outright and emit a sync tombstone.
    pub fn remove_user_word(&mut self, code: &str, text: &str) -> bool {
        let now = self.current_now_ms();
        let mut changed = self.user_dict.remove_entry(code, text, now);
        if self.config.chinese_script == ChineseScriptMode::Traditional {
            let simp = traditional_to_simplified(text);
            if simp != text {
                changed |= self.user_dict.remove_entry(code, &simp, now);
            }
        }
        if changed && self.has_active_composition() {
            self.recompute_candidates();
        }
        changed
    }

    /// Merge incremental user-dict updates received from `windows-daemon` or E2EE sync.
    pub fn merge_user_dict_delta(&mut self, delta: &UserDictDelta) -> usize {
        let applied = self.user_dict.merge_delta(delta);
        if applied > 0 && !self.raw_preedit.is_empty() {
            self.recompute_candidates();
        }
        applied
    }

    /// Take the most recent commit record for asynchronous daemon persistence.
    pub fn take_last_commit(&mut self) -> Option<ImeCommitRecord> {
        self.last_commit.take()
    }

    /// Take any personal contextual bigrams recorded during the most recent commit.
    pub fn take_last_commit_bigrams(&mut self) -> Vec<UserBigramEntry> {
        std::mem::take(&mut self.last_commit_bigrams)
    }

    /// Update the active host process basename (e.g., `"code.exe"`, `"yuanshen.exe"`) for
    /// offline domain affinity scoring.
    pub fn set_host_app(&mut self, app_name: Option<&str>) {
        self.session_context.set_host_app(app_name);
    }

    /// Update preceding host document context read immediately before the caret (e.g. via TSF
    /// `ITfRange::GetText`), resolving both the trailing CJK text and static bigram `prev_word_id`.
    pub fn set_surrounding_context(&mut self, preceding_text: &str) {
        self.sync_legacy_dict_if_dirty();
        let normalized_cow: std::borrow::Cow<'_, str> = if self.config.chinese_script
            == ChineseScriptMode::Traditional
            || contains_traditional_only_char(preceding_text)
        {
            std::borrow::Cow::Owned(traditional_to_simplified(preceding_text))
        } else {
            std::borrow::Cow::Borrowed(preceding_text)
        };
        let lookup_text = normalized_cow.as_ref();
        self.surrounding_window = trailing_chars_slice(lookup_text, 96).to_string();
        self.surrounding_raw = trailing_chars_slice(preceding_text, 96).to_string();
        let (word_id, alt_word_id, trailing_cjk, matched) =
            self.dict.resolve_surrounding_prev_words(lookup_text);
        if trailing_cjk.is_empty() {
            self.last_committed_tail_word = 0;
            self.last_committed_tail_word_alt = 0;
            self.last_committed_tail_text.clear();
            self.last_surrounding_bigram_anchor = None;
        } else {
            self.last_committed_tail_word = word_id;
            self.last_committed_tail_word_alt = alt_word_id;
            self.last_committed_tail_text = trailing_cjk.to_string();
            let anchor = if !matched.is_empty() {
                matched.to_string()
            } else if trailing_cjk.chars().count() > 2 {
                trailing_cjk
                    .chars()
                    .last()
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            } else {
                trailing_cjk.to_string()
            };
            self.last_surrounding_bigram_anchor = if anchor.is_empty() {
                None
            } else {
                Some(anchor)
            };
        }
        if self.config.contextual_prediction
            && !lookup_text.is_empty()
            && self.dict.has_topic_packs()
        {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in lookup_text.as_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            let digest = (lookup_text.len(), h);
            if self.last_surrounding_topic_digest != Some(digest) {
                self.last_surrounding_topic_digest = Some(digest);
                let now = self.current_now_ms();
                for (term, layers) in self.dict.scan_text_topic_terms(lookup_text, 96) {
                    self.session_context.record_commit(&term, layers, now);
                }
            }
        }
        self.punct
            .sync_surrounding_char(preceding_text.chars().last());
    }

    /// Take and clear the cursor rewind count (UTF-16 code units) for the most recent commit.
    pub fn take_last_commit_caret_back(&mut self) -> u8 {
        std::mem::take(&mut self.last_commit_caret_back)
    }

    /// Deterministic clock override for headless time-decay tests.
    pub fn set_now_ms_override(&mut self, now_ms: Option<u64>) {
        self.now_ms_override = now_ms;
    }

    /// Notify the engine that the host processed a non-IME character (such as digit `0..=9` or space)
    /// so smart digit punctuation (`3.14`, `12:30`) and ZH-EN auto-spacing track context accurately.
    pub fn notify_host_passthrough_char(&mut self, ch: char) {
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
        self.last_surrounding_bigram_anchor = None;
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        append_chars_bounded(&mut self.surrounding_window, s, 96);
        append_chars_bounded(&mut self.surrounding_raw, s, 96);
        self.punct.record_host_char(ch);
    }

    /// Clear transient punctuation / spacing char context (e.g. after host Backspace, Enter, or
    /// cursor navigation).
    pub fn notify_host_context_break(&mut self) {
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
        self.last_surrounding_bigram_anchor = None;
        self.punct.clear_char_context();
    }

    /// Full session reset for focus loss / window switches (clears both composition and punctuation state).
    pub fn reset_focus_context(&mut self) {
        self.reset();
        self.surrounding_window.clear();
        self.surrounding_raw.clear();
        self.last_surrounding_bigram_anchor = None;
        self.punct.reset();
    }

    /// Apply a host passthrough key event observed before the current IME-handled keystroke.
    pub fn apply_host_passthrough(&mut self, ev: crate::ipc::HostPassthroughEvent) {
        match ev {
            crate::ipc::HostPassthroughEvent::Char(ch) => self.notify_host_passthrough_char(ch),
            crate::ipc::HostPassthroughEvent::BreakContext => self.notify_host_context_break(),
        }
    }

    /// Directly set preedit text (useful when committing a glide-typed Pinyin sequence or tests).
    pub fn set_preedit(&mut self, pinyin: &str) {
        self.committed_segments.clear();
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
        self.last_surrounding_bigram_anchor = None;
        self.inline_en.reset();
        self.raw_preedit = pinyin
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '\'')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        self.caret_pos = self.raw_preedit.len();
        self.page_index = 0;
        self.recompute_candidates();
    }

    /// Decode a canonical `360 x 216` glide touch trajectory against the active IME dictionary
    /// and personal user dictionary. In Chinese mode, applies `best_code` as preedit while
    /// preserving surrounding contextual bigram/topic state.
    pub fn decode_glide_points(&mut self, points: &[(f32, f32)]) -> (String, Vec<String>) {
        let now_ms = self.current_now_ms();
        let layout = crate::gesture::KeyboardLayout::default_qwerty();
        let outcome = super::glide::decode_glide_trajectory(
            points,
            &layout,
            &self.dict,
            &self.user_dict,
            &self.config.fuzzy,
            self.mode == InputMode::Chinese,
            now_ms,
        );
        if self.mode == InputMode::Chinese && !outcome.best_code.is_empty() {
            self.committed_segments.clear();
            self.inline_en.reset();
            self.raw_preedit = outcome.best_code.clone();
            self.caret_pos = self.raw_preedit.len();
            self.page_index = 0;
            self.recompute_candidates();
        }
        (outcome.best_code, outcome.alt_codes)
    }

    /// Segment raw Pinyin input into syllable tokens for display.
    pub fn segment_pinyin(raw: &str) -> Vec<String> {
        let lattice = super::syllable::SyllableLattice::build(
            raw,
            &super::config::FuzzyPinyinConfig::default(),
        );
        lattice.best_display_segments(raw)
    }

    /// Return all ranked candidates across pages (diagnostic / test inspection).
    pub fn all_candidates(&self) -> Vec<Candidate> {
        self.decoded_candidates
            .iter()
            .map(|d| d.candidate.clone())
            .collect()
    }

    fn current_now_ms(&self) -> u64 {
        self.now_ms_override.unwrap_or_else(current_unix_ms)
    }

    /// Whether any Pinyin preedit, locked segments, or inline-English buffer is currently active.
    pub fn has_active_composition(&self) -> bool {
        self.inline_en.active || !self.raw_preedit.is_empty() || !self.committed_segments.is_empty()
    }

    fn sync_legacy_dict_if_dirty(&mut self) {
        if self.legacy_dirty {
            if let Some(ref legacy) = self.legacy_dict {
                self.dict = Arc::new(compile_legacy_dict_to_layered(legacy));
            }
            self.legacy_dirty = false;
            self.last_committed_tail_word = 0;
            self.last_committed_tail_text.clear();
        }
    }

    fn recompute_candidates(&mut self) {
        self.sync_legacy_dict_if_dirty();
        self.decoded_candidates.clear();
        self.segmented_display.clear();

        if self.inline_en.active {
            let raw = self.inline_en.raw_buffer.clone();
            let alnum_lower: String = raw
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let (mut en_cands, _) = MixedEnResolver::query_english_candidates(
                &self.dict,
                &raw,
                &self.config.mixed_en,
                false,
                false,
                9,
            );
            let mut mixed_exact: Vec<Candidate> = Vec::new();
            let mut mixed_prefix: Vec<Candidate> = Vec::new();
            if self.config.mixed_en.enabled && !alnum_lower.is_empty() {
                let script = self.config.chinese_script;
                for hit in self.dict.lookup_zh_exact(&alnum_lower, 0, false, 4) {
                    if (hit.posting.key_mask & super::dict_v2::KEY_MASK_MIXED_EN) != 0
                        && hit.posting.syl_boundary_mask != super::dict_v2::SYL_MASK_INITIALS
                    {
                        if script == ChineseScriptMode::Simplified
                            && contains_traditional_only_char(hit.posting.text)
                        {
                            continue;
                        }
                        let text = match script {
                            ChineseScriptMode::Simplified => hit.posting.text.to_string(),
                            ChineseScriptMode::Traditional => {
                                simplified_to_traditional(hit.posting.text)
                            }
                        };
                        mixed_exact.push(Candidate {
                            text,
                            pinyin: alnum_lower.clone(),
                            comment: Some("中英".to_string()),
                            weight: (hit.effective_unigram_q16.max(1) as u32)
                                .saturating_add(12_000),
                        });
                    }
                }
                for (code, hit) in self.dict.lookup_zh_prefix(&alnum_lower, false, 6) {
                    if (hit.posting.key_mask & super::dict_v2::KEY_MASK_MIXED_EN) != 0
                        && hit.posting.syl_boundary_mask != super::dict_v2::SYL_MASK_INITIALS
                    {
                        if script == ChineseScriptMode::Simplified
                            && contains_traditional_only_char(hit.posting.text)
                        {
                            continue;
                        }
                        let text = match script {
                            ChineseScriptMode::Simplified => hit.posting.text.to_string(),
                            ChineseScriptMode::Traditional => {
                                simplified_to_traditional(hit.posting.text)
                            }
                        };
                        if !mixed_exact.iter().any(|c| c.text == text) {
                            mixed_prefix.push(Candidate {
                                text,
                                pinyin: code.to_string(),
                                comment: Some("中英".to_string()),
                                weight: (hit.effective_unigram_q16.max(1) as u32)
                                    .saturating_add(6_000),
                            });
                        }
                    }
                }
            }
            let has_exact_en = en_cands
                .first()
                .is_some_and(|c| c.text.eq_ignore_ascii_case(&raw));
            if !has_exact_en {
                en_cands.retain(|c| c.text != raw);
                let raw_cand = Candidate {
                    text: raw.clone(),
                    pinyin: alnum_lower,
                    comment: Some("EN".to_string()),
                    weight: 60_000,
                };
                en_cands.insert(0, raw_cand);
            }
            let mut combined: Vec<(Candidate, bool)> = Vec::new();
            let mut push_entry = |c: Candidate, is_en: bool| {
                if !combined.iter().any(|(existing, _)| existing.text == c.text) {
                    combined.push((c, is_en));
                }
            };
            if has_exact_en {
                for c in en_cands {
                    push_entry(c, true);
                }
                for c in mixed_exact.into_iter().chain(mixed_prefix) {
                    push_entry(c, false);
                }
            } else {
                for c in mixed_exact {
                    push_entry(c, false);
                }
                for c in en_cands {
                    push_entry(c, true);
                }
                for c in mixed_prefix {
                    push_entry(c, false);
                }
            }
            for (idx, (mut c, is_english)) in combined.into_iter().take(9).enumerate() {
                let score = 60_000 - (idx as i32) * 100;
                c.weight = (score + 40_000).max(1) as u32;
                self.decoded_candidates.push(DecodedCandidate {
                    consumed_raw_bytes: raw.len(),
                    consumed_clean_bytes: raw.len(),
                    syllables: c.pinyin.clone(),
                    score,
                    is_english,
                    is_initials: false,
                    tail_word_id: 0,
                    candidate: c,
                });
            }
            self.segmented_display = raw;
            self.clamp_page_index();
            return;
        }

        if self.raw_preedit.is_empty() {
            if !self.committed_segments.is_empty() {
                self.segmented_display = self
                    .committed_segments
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<Vec<_>>()
                    .join("");
            }
            self.page_index = 0;
            return;
        }

        let mut prev_cjk_owned: Option<String> = None;
        let (prev_word_id, prev_word_id_alt, prev_cjk_text) = if let Some(last_seg) =
            self.committed_segments.last()
        {
            if last_seg.is_english {
                (0, 0, "")
            } else {
                let canonical_last = if self.config.chinese_script == ChineseScriptMode::Traditional
                    || contains_traditional_only_char(&last_seg.text)
                {
                    let owned = prev_cjk_owned.insert(traditional_to_simplified(&last_seg.text));
                    owned.as_str()
                } else {
                    last_seg.text.as_str()
                };
                let mut id = resolve_tail_word_id(
                    &self.dict,
                    canonical_last,
                    &last_seg.syllables,
                    last_seg.tail_word_id,
                );
                let (surr_id, surr_alt, _, _) =
                    self.dict.resolve_surrounding_prev_words(canonical_last);
                if id == 0 {
                    id = surr_id;
                }
                (id, surr_alt, canonical_last)
            }
        } else if self.config.contextual_prediction {
            (
                self.last_committed_tail_word,
                self.last_committed_tail_word_alt,
                self.last_committed_tail_text.as_str(),
            )
        } else {
            (0, 0, "")
        };

        let now = self.current_now_ms();
        let topic_layer_boosts = if self.config.contextual_prediction {
            self.session_context
                .compute_topic_layer_boosts(&self.dict, now)
        } else {
            Vec::new()
        };

        let (mut decoded, seg_disp) = SentenceDecoder::decode_with_context(
            &self.raw_preedit,
            &self.dict,
            &self.user_dict,
            &self.config,
            now,
            DecodeContext {
                prev_word_id,
                prev_word_id_alt,
                prev_cjk_text,
                surrounding_text: if self.config.contextual_prediction {
                    self.surrounding_window.as_str()
                } else {
                    ""
                },
                surrounding_raw: if self.config.contextual_prediction {
                    self.surrounding_raw.as_str()
                } else {
                    ""
                },
                session_cache: if self.config.contextual_prediction {
                    Some(&self.session_context)
                } else {
                    None
                },
                topic_layer_boosts: &topic_layer_boosts,
            },
        );
        apply_script_mode_to_candidates(&mut decoded, self.config.chinese_script);
        self.decoded_candidates = decoded;
        if self.committed_segments.is_empty() {
            self.segmented_display = seg_disp;
        } else {
            let locked: String = self
                .committed_segments
                .iter()
                .map(|s| s.text.as_str())
                .collect();
            self.segmented_display = format!("{locked}|{seg_disp}");
        }
        self.clamp_page_index();
    }

    fn clamp_page_index(&mut self) {
        let total = self.total_pages();
        if total == 0 {
            self.page_index = 0;
        } else if self.page_index >= total {
            self.page_index = total - 1;
        }
    }

    fn total_pages(&self) -> usize {
        let page_size = self.config.page_size.clamp(1, 9);
        if self.decoded_candidates.is_empty() {
            0
        } else {
            self.decoded_candidates.len().div_ceil(page_size)
        }
    }

    fn finalize_commit_text(&mut self, raw_text: String, was_inline_en: bool) -> String {
        let spaced = apply_zh_en_spacing(
            self.punct.last_char(),
            &raw_text,
            self.config.mixed_en.auto_space_between_zh_en,
        );
        self.punct.record_committed_text(&spaced, was_inline_en);
        spaced
    }

    fn finish_locked_and_commit(
        &mut self,
        tail_text: String,
        tail_raw: String,
        tail_syls: String,
        is_english: bool,
        is_initials: bool,
        tail_word_id: u32,
    ) -> String {
        let mut combined_text = String::new();
        let mut combined_code = String::new();
        let mut combined_syls = Vec::new();
        let seg_count = self.committed_segments.len() + 1;
        let any_bracket_pick = self.committed_segments.iter().any(|s| s.from_bracket_pick);
        let any_initials = is_initials || self.committed_segments.iter().any(|s| s.is_initials);
        let any_english = is_english || self.committed_segments.iter().any(|s| s.is_english);
        let prev_context_text = self.last_committed_tail_text.clone();
        let mut chain_texts: Vec<String> = Vec::with_capacity(seg_count);

        for seg in self.committed_segments.drain(..) {
            chain_texts.push(seg.text.clone());
            combined_text.push_str(&seg.text);
            combined_code.push_str(&learn_segment_code(&seg.raw_pinyin, &seg.syllables));
            if !seg.syllables.is_empty() {
                combined_syls.push(seg.syllables);
            }
        }
        chain_texts.push(tail_text.clone());
        combined_text.push_str(&tail_text);
        let tail_code = learn_segment_code(&tail_raw, &tail_syls);
        combined_code.push_str(&tail_code);
        if !tail_syls.is_empty() {
            combined_syls.push(tail_syls.clone());
        }

        let canonical_for_script = |s: &str| -> String {
            if self.config.chinese_script == ChineseScriptMode::Traditional
                || contains_traditional_only_char(s)
            {
                traditional_to_simplified(s)
            } else {
                s.to_string()
            }
        };
        let learn_combined = if any_english {
            combined_text.clone()
        } else {
            canonical_for_script(&combined_text)
        };
        let learn_tail = if is_english {
            tail_text.clone()
        } else {
            canonical_for_script(&tail_text)
        };
        let learn_chain_texts: Vec<String> = if any_english {
            chain_texts.clone()
        } else {
            chain_texts
                .iter()
                .map(|t| canonical_for_script(t))
                .collect()
        };

        let full_syl_str = combined_syls.join(" ");
        let now = self.current_now_ms();
        let char_count = learn_combined.chars().count();
        let syl_count = full_syl_str.split_whitespace().count();
        let all_clean_syls = full_syl_str
            .split_whitespace()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()));
        let is_auto_formed = !any_bracket_pick
            && !any_initials
            && !any_english
            && (2..=4).contains(&seg_count)
            && (2..=5).contains(&char_count)
            && self.config.auto_word_formation
            && learn_combined.chars().all(is_cjk_char)
            && syl_count == char_count
            && all_clean_syls;

        if !learn_combined.is_empty() {
            if is_auto_formed && !combined_code.is_empty() {
                self.user_dict.record_commit(
                    &combined_code,
                    &full_syl_str,
                    &learn_combined,
                    true,
                    now,
                    "local",
                );
                self.last_commit = Some(ImeCommitRecord {
                    code: combined_code.clone(),
                    syllables: full_syl_str,
                    text: learn_combined.clone(),
                    is_auto_formed: true,
                    timestamp_ms: now,
                });
            } else if seg_count == 1
                && !any_bracket_pick
                && !is_english
                && !is_initials
                && char_count <= 6
                && !combined_code.is_empty()
            {
                self.user_dict.record_commit(
                    &combined_code,
                    &full_syl_str,
                    &learn_combined,
                    false,
                    now,
                    "local",
                );
                self.last_commit = Some(ImeCommitRecord {
                    code: combined_code.clone(),
                    syllables: full_syl_str,
                    text: learn_combined.clone(),
                    is_auto_formed: false,
                    timestamp_ms: now,
                });
            } else if any_bracket_pick
                && !is_english
                && !is_initials
                && !tail_code.is_empty()
                && !learn_tail.is_empty()
            {
                // Avoid learning a mismatched joined compound when a `[` / `]` partial char pick
                // preceded the final word, while still updating frequency for the intact tail word.
                self.user_dict.record_commit(
                    &tail_code,
                    &tail_syls,
                    &learn_tail,
                    false,
                    now,
                    "local",
                );
            }
        }

        self.last_commit_bigrams.clear();
        let surrounding_anchor = self.last_surrounding_bigram_anchor.take();
        if self.config.contextual_prediction && !any_english {
            let mut prev_tok = surrounding_anchor
                .unwrap_or_else(|| trailing_cjk_suffix(&prev_context_text).to_string());
            for next_tok in &learn_chain_texts {
                if !prev_tok.is_empty() && !next_tok.is_empty() && next_tok.chars().all(is_cjk_char)
                {
                    if let Some(bg) = self.user_dict.record_bigram(&prev_tok, next_tok, now) {
                        self.last_commit_bigrams.push(bg);
                    }
                }
                prev_tok = next_tok.clone();
            }
        }

        if !learn_tail.is_empty() && !is_english {
            let tail_layers = self.dict.matching_topic_layer_ids(&tail_code, &learn_tail);
            self.session_context
                .record_commit(&learn_tail, tail_layers, now);
            if seg_count > 1 && learn_combined != learn_tail {
                let comb_layers = self
                    .dict
                    .matching_topic_layer_ids(&combined_code, &learn_combined);
                self.session_context
                    .record_commit(&learn_combined, comb_layers, now);
            }
            if !is_initials {
                let syls_vec: Vec<&str> = tail_syls.split_whitespace().collect();
                let chars_vec: Vec<char> = learn_tail.chars().collect();
                if chars_vec.len() >= 3 && syls_vec.len() == chars_vec.len() {
                    let mut span_count = 0usize;
                    for i in 0..chars_vec.len() {
                        for len in 2..=5.min(chars_vec.len() - i) {
                            if len == chars_vec.len() {
                                continue;
                            }
                            let sub_text: String = chars_vec[i..i + len].iter().collect();
                            let sub_code: String = syls_vec[i..i + len].concat();
                            let sub_layers =
                                self.dict.matching_topic_layer_ids(&sub_code, &sub_text);
                            let is_base_word = if sub_layers.is_empty() && (2..=4).contains(&len) {
                                self.dict.lookup_base_zh_word_id(&sub_code, &sub_text) != 0
                            } else {
                                false
                            };
                            if !sub_layers.is_empty() || is_base_word {
                                self.session_context
                                    .record_commit(&sub_text, sub_layers, now);
                                span_count += 1;
                                if span_count >= 12 {
                                    break;
                                }
                            }
                        }
                        if span_count >= 12 {
                            break;
                        }
                    }
                }
            }
        }

        self.raw_preedit.clear();
        self.caret_pos = 0;
        self.page_index = 0;
        self.decoded_candidates.clear();
        self.segmented_display.clear();
        if !learn_combined.is_empty() {
            append_chars_bounded(&mut self.surrounding_window, &learn_combined, 96);
        }
        if !combined_text.is_empty() {
            append_chars_bounded(&mut self.surrounding_raw, &combined_text, 96);
        }
        if is_english {
            self.last_committed_tail_word = 0;
            self.last_committed_tail_word_alt = 0;
            self.last_committed_tail_text.clear();
        } else {
            let mut id = resolve_tail_word_id(&self.dict, &learn_tail, &tail_syls, tail_word_id);
            let (surr_id, surr_alt, _, _) = self.dict.resolve_surrounding_prev_words(&learn_tail);
            if id == 0 {
                id = surr_id;
            }
            self.last_committed_tail_word = id;
            self.last_committed_tail_word_alt = surr_alt;
            self.last_committed_tail_text = trailing_cjk_suffix(&learn_tail).to_string();
        }

        self.finalize_commit_text(combined_text, is_english)
    }

    fn commit_inline_english(&mut self, text: String, is_english: bool) -> String {
        if !text.is_empty() {
            if !self.surrounding_raw.is_empty() {
                append_chars_bounded(&mut self.surrounding_raw, " ", 96);
            }
            append_chars_bounded(&mut self.surrounding_raw, &text, 96);
        }
        self.inline_en.reset();
        self.inline_en.just_committed_english = is_english;
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
        self.last_surrounding_bigram_anchor = None;
        self.caret_pos = 0;
        self.decoded_candidates.clear();
        self.segmented_display.clear();
        self.page_index = 0;
        self.finalize_commit_text(text, is_english)
    }

    fn resolve_inline_en_punct_commit(&self) -> (String, bool) {
        let page_start = self.page_index * self.config.page_size.max(1);
        let top = self
            .decoded_candidates
            .get(page_start)
            .or_else(|| self.decoded_candidates.first());
        if let Some(c) = top {
            if !c.is_english
                || c.candidate
                    .text
                    .eq_ignore_ascii_case(&self.inline_en.raw_buffer)
            {
                return (c.candidate.text.clone(), c.is_english);
            }
        }
        (self.inline_en.raw_buffer.clone(), true)
    }

    fn commit_composition_for_finalizer(&mut self) -> String {
        while self.has_active_composition() {
            if self.inline_en.active {
                let raw = self.inline_en.raw_buffer.clone();
                return self.commit_inline_english(raw, true);
            }
            if self.raw_preedit.is_empty() && !self.committed_segments.is_empty() {
                if let Some(last_seg) = self.committed_segments.pop() {
                    return self.finish_locked_and_commit(
                        last_seg.text,
                        last_seg.raw_pinyin,
                        last_seg.syllables,
                        last_seg.is_english,
                        last_seg.is_initials,
                        last_seg.tail_word_id,
                    );
                }
            }
            if let Some(full_pos) = self
                .decoded_candidates
                .iter()
                .position(|d| d.consumed_raw_bytes >= self.raw_preedit.len())
            {
                let item = self.decoded_candidates[full_pos].clone();
                let text = item.candidate.text;
                let code = item.candidate.pinyin;
                return self.finish_locked_and_commit(
                    text,
                    code,
                    item.syllables,
                    item.is_english,
                    item.is_initials,
                    item.tail_word_id,
                );
            }
            match self.commit_candidate_detailed(0) {
                CandidateCommitOutcome::Committed(committed) => return committed,
                CandidateCommitOutcome::PartialLocked => continue,
                CandidateCommitOutcome::InvalidIndex => break,
            }
        }
        let locked: String = self.committed_segments.drain(..).map(|s| s.text).collect();
        let raw = std::mem::take(&mut self.raw_preedit);
        self.caret_pos = 0;
        self.decoded_candidates.clear();
        self.segmented_display.clear();
        self.page_index = 0;
        self.finalize_commit_text(format!("{locked}{raw}"), false)
    }

    fn should_append_digit_to_preedit(&self, ch: char) -> bool {
        if !self.config.mixed_en.enabled
            || self.inline_en.active
            || !self.committed_segments.is_empty()
            || self.raw_preedit.is_empty()
            || !ch.is_ascii_digit()
        {
            return false;
        }
        let pos = self.caret_pos.min(self.raw_preedit.len());
        let mut next = self.raw_preedit.clone();
        next.insert(pos, ch);
        let alnum: String = next
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if self.raw_preedit.bytes().any(|b| b.is_ascii_digit()) {
            return true;
        }
        let lattice =
            super::syllable::SyllableLattice::build(&self.raw_preedit, &self.config.fuzzy);
        !lattice.has_complete_parse
            && self
                .dict
                .lookup_en_prefix(&alnum, true, 2)
                .iter()
                .any(|(code, _)| code.starts_with(&alnum))
    }

    /// Select the first (`pick_last = false`, `[`) or last (`pick_last = true`, `]`) character
    /// of the top candidate on the current page (以词定字).
    fn commit_bracket_char(&mut self, pick_last: bool) -> Option<String> {
        let page_size = self.config.page_size.clamp(1, 9);
        let global_idx = self.page_index.saturating_mul(page_size);
        let item = self
            .decoded_candidates
            .get(global_idx)
            .or_else(|| self.decoded_candidates.first())?
            .clone();
        let ch = if pick_last {
            item.candidate.text.chars().last()?
        } else {
            item.candidate.text.chars().next()?
        };
        let picked = ch.to_string();
        let picked_syl = if !item.is_initials
            && !item.is_english
            && item.syllables.split_whitespace().count() == item.candidate.text.chars().count()
        {
            if pick_last {
                item.syllables.split_whitespace().last()
            } else {
                item.syllables.split_whitespace().next()
            }
            .unwrap_or("")
            .to_string()
        } else {
            String::new()
        };
        let canonical_picked = if self.config.chinese_script == ChineseScriptMode::Traditional
            || contains_traditional_only_char(&picked)
        {
            traditional_to_simplified(&picked)
        } else {
            picked.clone()
        };
        let picked_word_id = if !picked_syl.is_empty() {
            self.dict
                .lookup_base_zh_word_id(&picked_syl, &canonical_picked)
        } else {
            0
        };
        let consumed = item.consumed_raw_bytes.min(self.raw_preedit.len());
        if consumed >= self.raw_preedit.len() {
            let locked: String = self.committed_segments.drain(..).map(|s| s.text).collect();
            self.raw_preedit.clear();
            self.caret_pos = 0;
            self.page_index = 0;
            self.decoded_candidates.clear();
            self.segmented_display.clear();
            self.last_committed_tail_word = picked_word_id;
            self.last_committed_tail_text = trailing_cjk_suffix(&canonical_picked).to_string();
            Some(self.finalize_commit_text(format!("{locked}{picked}"), false))
        } else {
            let consumed_raw = self.raw_preedit[..consumed].to_string();
            let remaining = self.raw_preedit[consumed..]
                .trim_start_matches('\'')
                .to_string();
            self.committed_segments.push(CommittedSegment {
                text: picked,
                raw_pinyin: consumed_raw,
                syllables: picked_syl,
                from_bracket_pick: true,
                is_english: false,
                is_initials: false,
                tail_word_id: picked_word_id,
            });
            self.raw_preedit = remaining;
            self.caret_pos = self.raw_preedit.len();
            self.page_index = 0;
            self.recompute_candidates();
            None
        }
    }

    /// Commit or partially lock `index_on_page`, distinguishing a valid partial lock from an
    /// out-of-bounds index so callers (e.g. `Down` + `Space`) do not accidentally force-commit.
    pub fn commit_candidate_detailed(&mut self, index_on_page: usize) -> CandidateCommitOutcome {
        let page_size = self.config.page_size.clamp(1, 9);
        if index_on_page >= page_size {
            return CandidateCommitOutcome::InvalidIndex;
        }
        let Some(page_start) = self.page_index.checked_mul(page_size) else {
            return CandidateCommitOutcome::InvalidIndex;
        };
        let Some(global_index) = page_start.checked_add(index_on_page) else {
            return CandidateCommitOutcome::InvalidIndex;
        };
        self.commit_candidate_at_global_index(global_index)
    }

    /// Commit or partially lock a candidate at a 0-based `global_index` across all decoded pages.
    pub fn commit_candidate_at_global_index(
        &mut self,
        global_index: usize,
    ) -> CandidateCommitOutcome {
        let Some(item) = self.decoded_candidates.get(global_index).cloned() else {
            return CandidateCommitOutcome::InvalidIndex;
        };

        if self.inline_en.active {
            return CandidateCommitOutcome::Committed(
                self.commit_inline_english(item.candidate.text, item.is_english),
            );
        }

        let consumed = item.consumed_raw_bytes.min(self.raw_preedit.len());
        if consumed >= self.raw_preedit.len() {
            let tail_raw = std::mem::take(&mut self.raw_preedit);
            CandidateCommitOutcome::Committed(self.finish_locked_and_commit(
                item.candidate.text,
                tail_raw,
                item.syllables,
                item.is_english,
                item.is_initials,
                item.tail_word_id,
            ))
        } else {
            let consumed_raw = self.raw_preedit[..consumed].to_string();
            let remaining = self.raw_preedit[consumed..]
                .trim_start_matches('\'')
                .to_string();
            self.committed_segments.push(CommittedSegment {
                text: item.candidate.text,
                raw_pinyin: consumed_raw,
                syllables: item.syllables,
                from_bracket_pick: false,
                is_english: item.is_english,
                is_initials: item.is_initials,
                tail_word_id: item.tail_word_id,
            });
            self.raw_preedit = remaining;
            self.caret_pos = self.raw_preedit.len();
            self.page_index = 0;
            self.recompute_candidates();
            CandidateCommitOutcome::PartialLocked
        }
    }
}

fn learn_segment_code(raw_pinyin: &str, syllables: &str) -> String {
    let from_syls: String = syllables
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if !from_syls.is_empty() {
        return from_syls;
    }
    raw_pinyin
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

impl InputEngine for PinyinEngineV2 {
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
        self.last_commit_caret_back = 0;
        if key.code == KeyCode::TogglePunctuation {
            self.config.punctuation.chinese_punctuation =
                !self.config.punctuation.chinese_punctuation;
            return ProcessResult {
                handled: true,
                committed: None,
                context_changed: true,
            };
        }

        // Ignore Ctrl/Alt shortcuts so host applications keep standard shortcuts (Ctrl+C/V/S).
        if key.ctrl || key.alt {
            return ProcessResult {
                handled: false,
                committed: None,
                context_changed: false,
            };
        }

        if key.code == KeyCode::ShiftToggle {
            if self.config.shift_toggle_mode == ShiftToggleMode::Disabled {
                return ProcessResult {
                    handled: false,
                    committed: None,
                    context_changed: false,
                };
            }
            let committed = if self.inline_en.active {
                let raw = self.inline_en.raw_buffer.clone();
                Some(self.commit_inline_english(raw, true))
            } else if !self.raw_preedit.is_empty() || !self.committed_segments.is_empty() {
                let locked: String = self.committed_segments.drain(..).map(|s| s.text).collect();
                let raw = std::mem::take(&mut self.raw_preedit);
                self.caret_pos = 0;
                self.decoded_candidates.clear();
                self.segmented_display.clear();
                self.page_index = 0;
                if self.config.shift_commit_raw_preedit {
                    let was_ascii_raw = locked.is_empty() && !raw.is_empty() && raw.is_ascii();
                    let text = format!("{locked}{raw}");
                    self.punct.record_committed_text(&text, was_ascii_raw);
                    Some(text)
                } else {
                    None
                }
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
                KeyCode::Char(ch) => {
                    self.punct.record_host_char(ch);
                    ProcessResult {
                        handled: true,
                        committed: Some(ch.to_string()),
                        context_changed: false,
                    }
                }
                KeyCode::Space => {
                    self.punct.record_host_char(' ');
                    ProcessResult {
                        handled: true,
                        committed: Some(" ".to_string()),
                        context_changed: false,
                    }
                }
                _ => ProcessResult {
                    handled: false,
                    committed: None,
                    context_changed: false,
                },
            };
        }

        // Handle Inline Capital English mode (`Shift+A..Z` temporary English composition).
        if self.inline_en.active {
            match key.code {
                KeyCode::Char(ch) if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') => {
                    let pos = self.caret_pos.min(self.inline_en.raw_buffer.len());
                    self.inline_en.raw_buffer.insert(pos, ch);
                    self.caret_pos = pos + ch.len_utf8();
                    self.page_index = 0;
                    self.recompute_candidates();
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: true,
                    };
                }
                KeyCode::Char('.') => {
                    let pos = self.caret_pos.min(self.inline_en.raw_buffer.len());
                    let prev_char = self.inline_en.raw_buffer[..pos].chars().next_back();
                    let mut next_buf = self.inline_en.raw_buffer.clone();
                    next_buf.insert(pos, '.');
                    let next_lower = next_buf.to_ascii_lowercase();
                    let dot_cnt = next_buf.matches('.').count();
                    let consecutive_dots =
                        self.inline_en.raw_buffer.ends_with('.') || next_buf.contains("..");
                    let next_alnum: String = next_buf
                        .chars()
                        .filter(char::is_ascii_alphanumeric)
                        .map(|c| c.to_ascii_lowercase())
                        .collect();
                    let matches_dotted_en = pos > 0
                        && !consecutive_dots
                        && (prev_char.is_some_and(|c| c.is_ascii_digit())
                            || self.dict.lookup_en_prefix(&next_alnum, true, 8).iter().any(
                                |(_, hit)| {
                                    hit.posting.text.matches('.').count() >= dot_cnt
                                        && hit
                                            .posting
                                            .text
                                            .to_ascii_lowercase()
                                            .starts_with(&next_lower)
                                        && hit.posting.text.len() > next_buf.len()
                                },
                            ));
                    if matches_dotted_en {
                        self.inline_en.raw_buffer = next_buf;
                        self.caret_pos = pos + 1;
                        self.page_index = 0;
                        self.recompute_candidates();
                        return ProcessResult {
                            handled: true,
                            committed: None,
                            context_changed: true,
                        };
                    }
                    let (text, is_en) = self.resolve_inline_en_punct_commit();
                    let mut out = self.commit_inline_english(text, is_en);
                    let (punct_str, caret_back) = self
                        .punct
                        .map_punctuation_with_caret(
                            '.',
                            &self.config.punctuation,
                            self.config.mixed_en.english_punct_after_inline_en,
                        )
                        .unwrap_or_else(|| (".".to_string(), 0));
                    self.last_commit_caret_back = caret_back;
                    out.push_str(&punct_str);
                    return ProcessResult {
                        handled: true,
                        committed: Some(out),
                        context_changed: true,
                    };
                }
                KeyCode::PageDown => {
                    let changed = self.next_page();
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::PageUp => {
                    let changed = self.prev_page();
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Left => {
                    let changed = if self.caret_pos > 0 {
                        self.caret_pos -= 1;
                        true
                    } else {
                        false
                    };
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Right => {
                    let len = self.inline_en.raw_buffer.len();
                    let changed = if self.caret_pos < len {
                        self.caret_pos += 1;
                        true
                    } else {
                        false
                    };
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Home => {
                    let changed = self.caret_pos != 0;
                    self.caret_pos = 0;
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::End => {
                    let len = self.inline_en.raw_buffer.len();
                    let changed = self.caret_pos != len;
                    self.caret_pos = len;
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Space => {
                    let page_size = self.config.page_size.clamp(1, 9);
                    let page_start = self.page_index.saturating_mul(page_size);
                    let (text, is_en) = self
                        .decoded_candidates
                        .get(page_start)
                        .or_else(|| self.decoded_candidates.first())
                        .map(|d| (d.candidate.text.clone(), d.is_english))
                        .unwrap_or_else(|| (self.inline_en.raw_buffer.clone(), true));
                    let committed = self.commit_inline_english(text, is_en);
                    return ProcessResult {
                        handled: true,
                        committed: Some(committed),
                        context_changed: true,
                    };
                }
                KeyCode::Enter => {
                    let raw = self.inline_en.raw_buffer.clone();
                    let committed = self.commit_inline_english(raw, true);
                    return ProcessResult {
                        handled: true,
                        committed: Some(committed),
                        context_changed: true,
                    };
                }
                KeyCode::Escape => {
                    self.reset();
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: true,
                    };
                }
                KeyCode::Backspace => {
                    let changed = if self.caret_pos > 0 && !self.inline_en.raw_buffer.is_empty() {
                        self.caret_pos -= 1;
                        self.inline_en.raw_buffer.remove(self.caret_pos);
                        self.page_index = 0;
                        if self.inline_en.raw_buffer.is_empty() {
                            self.inline_en.reset();
                            self.caret_pos = 0;
                            self.decoded_candidates.clear();
                            self.segmented_display.clear();
                        } else {
                            self.recompute_candidates();
                        }
                        true
                    } else {
                        false
                    };
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Delete => {
                    let len = self.inline_en.raw_buffer.len();
                    let changed = if self.caret_pos < len {
                        self.inline_en.raw_buffer.remove(self.caret_pos);
                        self.page_index = 0;
                        if self.inline_en.raw_buffer.is_empty() {
                            self.inline_en.reset();
                            self.caret_pos = 0;
                            self.decoded_candidates.clear();
                            self.segmented_display.clear();
                        } else {
                            self.recompute_candidates();
                        }
                        true
                    } else {
                        false
                    };
                    return ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: changed,
                    };
                }
                KeyCode::Char(ch) if PunctuationMapper::is_mappable_punctuation(ch) => {
                    let (text, is_en) = self.resolve_inline_en_punct_commit();
                    let mut out = self.commit_inline_english(text, is_en);
                    let (punct_str, caret_back) = self
                        .punct
                        .map_punctuation_with_caret(
                            ch,
                            &self.config.punctuation,
                            self.config.mixed_en.english_punct_after_inline_en,
                        )
                        .unwrap_or_else(|| (ch.to_string(), 0));
                    self.last_commit_caret_back = caret_back;
                    out.push_str(&punct_str);
                    return ProcessResult {
                        handled: true,
                        committed: Some(out),
                        context_changed: true,
                    };
                }
                _ => {
                    return ProcessResult {
                        handled: false,
                        committed: None,
                        context_changed: false,
                    };
                }
            }
        }

        // Chinese mode
        match key.code {
            // Trigger Inline Capital English when starting with uppercase `Shift + A..Z`.
            KeyCode::Char(ch)
                if ch.is_ascii_uppercase()
                    && self.raw_preedit.is_empty()
                    && self.committed_segments.is_empty()
                    && self.config.mixed_en.inline_capital_english =>
            {
                self.inline_en.active = true;
                self.inline_en.raw_buffer = ch.to_string();
                self.caret_pos = self.inline_en.raw_buffer.len();
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            // Uppercase `A..Z` mid-Chinese-composition commits top Chinese candidate and transitions
            // cleanly into inline English (or appends uppercase) instead of leaking ahead of preedit.
            KeyCode::Char(ch) if ch.is_ascii_uppercase() && self.has_active_composition() => {
                let committed_prefix = self.commit_composition_for_finalizer();
                self.last_committed_tail_word = 0;
                self.last_committed_tail_text.clear();
                if self.config.mixed_en.inline_capital_english {
                    self.inline_en.active = true;
                    self.inline_en.raw_buffer = ch.to_string();
                    self.caret_pos = self.inline_en.raw_buffer.len();
                    self.page_index = 0;
                    self.recompute_candidates();
                    ProcessResult {
                        handled: true,
                        committed: Some(committed_prefix),
                        context_changed: true,
                    }
                } else {
                    let combined = format!("{committed_prefix}{ch}");
                    self.punct.record_host_char(ch);
                    ProcessResult {
                        handled: true,
                        committed: Some(combined),
                        context_changed: true,
                    }
                }
            }
            KeyCode::Char(ch) if ch.is_ascii_lowercase() => {
                self.raw_preedit.insert(self.caret_pos, ch);
                self.caret_pos += 1;
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Char('\'') if !self.raw_preedit.is_empty() => {
                self.raw_preedit.insert(self.caret_pos, '\'');
                self.caret_pos += 1;
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Char(ch) if self.should_append_digit_to_preedit(ch) => {
                let pos = self.caret_pos.min(self.raw_preedit.len());
                self.raw_preedit.insert(pos, ch);
                self.caret_pos = pos + 1;
                self.page_index = 0;
                self.recompute_candidates();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Char(d) if ('1'..='9').contains(&d) && self.has_active_composition() => {
                let idx = (d as u8 - b'1') as usize;
                match self.commit_candidate_detailed(idx) {
                    CandidateCommitOutcome::Committed(committed) => ProcessResult {
                        handled: true,
                        committed: Some(committed),
                        context_changed: true,
                    },
                    CandidateCommitOutcome::PartialLocked => ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: true,
                    },
                    CandidateCommitOutcome::InvalidIndex => ProcessResult {
                        handled: true,
                        committed: None,
                        context_changed: false,
                    },
                }
            }
            KeyCode::Char('=')
                if !self.raw_preedit.is_empty() && self.config.minus_equal_paging =>
            {
                let changed = self.next_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Char('-')
                if !self.raw_preedit.is_empty() && self.config.minus_equal_paging =>
            {
                let changed = self.prev_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Char('[')
                if self.config.bracket_char_select
                    && !self.raw_preedit.is_empty()
                    && !self.inline_en.active
                    && !self.decoded_candidates.is_empty() =>
            {
                let committed = self.commit_bracket_char(false);
                ProcessResult {
                    handled: true,
                    committed,
                    context_changed: true,
                }
            }
            KeyCode::Char(']')
                if self.config.bracket_char_select
                    && !self.raw_preedit.is_empty()
                    && !self.inline_en.active
                    && !self.decoded_candidates.is_empty() =>
            {
                let committed = self.commit_bracket_char(true);
                ProcessResult {
                    handled: true,
                    committed,
                    context_changed: true,
                }
            }
            KeyCode::Char(',')
                if !self.raw_preedit.is_empty() && self.config.punctuation.comma_period_paging =>
            {
                let changed = self.prev_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Char('.')
                if !self.raw_preedit.is_empty() && self.config.punctuation.comma_period_paging =>
            {
                let changed = self.next_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::PageDown if !self.raw_preedit.is_empty() => {
                let changed = self.next_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::PageUp if !self.raw_preedit.is_empty() => {
                let changed = self.prev_page();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Space if self.has_active_composition() => {
                let committed = match self.commit_candidate_detailed(0) {
                    CandidateCommitOutcome::Committed(text) => Some(text),
                    CandidateCommitOutcome::PartialLocked => None,
                    CandidateCommitOutcome::InvalidIndex => {
                        if self.raw_preedit.is_empty() {
                            self.committed_segments.pop().map(|last_seg| {
                                self.finish_locked_and_commit(
                                    last_seg.text,
                                    last_seg.raw_pinyin,
                                    last_seg.syllables,
                                    last_seg.is_english,
                                    last_seg.is_initials,
                                    last_seg.tail_word_id,
                                )
                            })
                        } else {
                            let locked: String =
                                self.committed_segments.drain(..).map(|s| s.text).collect();
                            let raw = std::mem::take(&mut self.raw_preedit);
                            self.caret_pos = 0;
                            self.decoded_candidates.clear();
                            self.segmented_display.clear();
                            self.page_index = 0;
                            self.last_committed_tail_word = 0;
                            self.last_committed_tail_text.clear();
                            Some(self.finalize_commit_text(format!("{locked}{raw}"), false))
                        }
                    }
                };
                ProcessResult {
                    handled: true,
                    committed,
                    context_changed: true,
                }
            }
            KeyCode::Enter if self.has_active_composition() => {
                let locked: String = self.committed_segments.drain(..).map(|s| s.text).collect();
                let raw = std::mem::take(&mut self.raw_preedit);
                self.caret_pos = 0;
                self.decoded_candidates.clear();
                self.segmented_display.clear();
                self.page_index = 0;
                self.last_committed_tail_word = 0;
                self.last_committed_tail_text.clear();
                let was_ascii = locked.is_empty() && !raw.is_empty();
                let out = self.finalize_commit_text(format!("{locked}{raw}"), was_ascii);
                ProcessResult {
                    handled: true,
                    committed: Some(out),
                    context_changed: true,
                }
            }
            KeyCode::Escape if self.has_active_composition() => {
                self.reset();
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: true,
                }
            }
            KeyCode::Backspace if self.has_active_composition() => {
                let changed = if self.caret_pos > 0 && !self.raw_preedit.is_empty() {
                    self.caret_pos -= 1;
                    self.raw_preedit.remove(self.caret_pos);
                    self.page_index = 0;
                    self.recompute_candidates();
                    true
                } else if let Some(last_seg) = self.committed_segments.pop() {
                    // Roll back the most recently locked Chinese segment to editable pinyin.
                    self.raw_preedit = format!("{}{}", last_seg.raw_pinyin, self.raw_preedit);
                    self.caret_pos = last_seg.raw_pinyin.len();
                    self.page_index = 0;
                    self.recompute_candidates();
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
            KeyCode::Delete if self.has_active_composition() => {
                let changed = if self.caret_pos < self.raw_preedit.len() {
                    self.raw_preedit.remove(self.caret_pos);
                    self.page_index = 0;
                    self.recompute_candidates();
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
            KeyCode::Left if self.has_active_composition() => {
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
            KeyCode::Right if self.has_active_composition() => {
                let changed = if self.caret_pos < self.raw_preedit.len() {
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
            KeyCode::Home if self.has_active_composition() => {
                let changed = self.caret_pos != 0;
                self.caret_pos = 0;
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::End if self.has_active_composition() => {
                let len = self.raw_preedit.len();
                let changed = self.caret_pos != len;
                self.caret_pos = len;
                ProcessResult {
                    handled: true,
                    committed: None,
                    context_changed: changed,
                }
            }
            KeyCode::Char(ch) if PunctuationMapper::is_mappable_punctuation(ch) => {
                if self.has_active_composition() {
                    let base = self.commit_composition_for_finalizer();
                    let (punct_str, caret_back) = self
                        .punct
                        .map_punctuation_with_caret(
                            ch,
                            &self.config.punctuation,
                            self.config.mixed_en.english_punct_after_inline_en,
                        )
                        .unwrap_or_else(|| (ch.to_string(), 0));
                    let combined = format!("{base}{punct_str}");
                    self.last_commit_caret_back = caret_back;
                    self.last_committed_tail_word = 0;
                    self.last_committed_tail_text.clear();
                    ProcessResult {
                        handled: true,
                        committed: Some(combined),
                        context_changed: true,
                    }
                } else if let Some((punct_str, caret_back)) = self.punct.map_punctuation_with_caret(
                    ch,
                    &self.config.punctuation,
                    self.config.mixed_en.english_punct_after_inline_en,
                ) {
                    self.last_commit_caret_back = caret_back;
                    self.last_committed_tail_word = 0;
                    self.last_committed_tail_text.clear();
                    ProcessResult {
                        handled: true,
                        committed: Some(punct_str),
                        context_changed: false,
                    }
                } else {
                    self.last_committed_tail_word = 0;
                    self.last_committed_tail_text.clear();
                    ProcessResult {
                        handled: false,
                        committed: None,
                        context_changed: false,
                    }
                }
            }
            KeyCode::Char(ch) if ch.is_ascii_digit() && !self.has_active_composition() => {
                self.last_committed_tail_word = 0;
                self.last_committed_tail_text.clear();
                self.punct.record_host_char(ch);
                ProcessResult {
                    handled: false,
                    committed: None,
                    context_changed: false,
                }
            }
            KeyCode::Char('0') if self.has_active_composition() => {
                let base = self.commit_composition_for_finalizer();
                self.last_committed_tail_word = 0;
                self.last_committed_tail_text.clear();
                self.punct.record_host_char('0');
                ProcessResult {
                    handled: true,
                    committed: Some(format!("{base}0")),
                    context_changed: true,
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
        let page_size = self.config.page_size.clamp(1, 9);
        let total_pages = self.total_pages();
        let start = self.page_index.saturating_mul(page_size);
        let end = (start + page_size).min(self.decoded_candidates.len());
        let candidates = if start < end {
            self.decoded_candidates[start..end]
                .iter()
                .map(|d| d.candidate.clone())
                .collect()
        } else {
            Vec::new()
        };

        let locked_prefix: String = self
            .committed_segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        let preedit = if self.inline_en.active {
            self.inline_en.raw_buffer.clone()
        } else if locked_prefix.is_empty() {
            self.raw_preedit.clone()
        } else {
            format!("{locked_prefix}{}", self.raw_preedit)
        };
        let caret_pos = if self.inline_en.active {
            self.caret_pos.min(preedit.len())
        } else {
            locked_prefix.len() + self.caret_pos.min(self.raw_preedit.len())
        };

        InputContext {
            mode: self.mode,
            preedit,
            segmented_preedit: self.segmented_display.clone(),
            caret_pos,
            candidates,
            page_index: self.page_index,
            total_pages,
            has_next_page: self.page_index + 1 < total_pages,
            has_prev_page: self.page_index > 0,
        }
    }

    fn commit_candidate(&mut self, index_on_page: usize) -> Option<String> {
        match self.commit_candidate_detailed(index_on_page) {
            CandidateCommitOutcome::Committed(text) => Some(text),
            CandidateCommitOutcome::PartialLocked | CandidateCommitOutcome::InvalidIndex => None,
        }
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
        self.raw_preedit.clear();
        self.caret_pos = 0;
        self.committed_segments.clear();
        self.inline_en.reset();
        self.page_index = 0;
        self.segmented_display.clear();
        self.decoded_candidates.clear();
        self.last_commit_caret_back = 0;
        self.last_committed_tail_word = 0;
        self.last_committed_tail_word_alt = 0;
        self.last_committed_tail_text.clear();
    }
}

#[inline]
fn trailing_chars_slice(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 || s.is_empty() {
        return "";
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s;
    }
    let skip = count - max_chars;
    match s.char_indices().nth(skip) {
        Some((idx, _)) => &s[idx..],
        None => "",
    }
}

#[inline]
fn append_chars_bounded(buf: &mut String, piece: &str, max_chars: usize) {
    if piece.is_empty() || max_chars == 0 {
        return;
    }
    buf.push_str(piece);
    let total = buf.chars().count();
    if total > max_chars {
        let drop_cnt = total - max_chars;
        if let Some((idx, _)) = buf.char_indices().nth(drop_cnt) {
            buf.drain(..idx);
        }
    }
}

fn apply_script_mode_to_candidates(decoded: &mut Vec<DecodedCandidate>, script: ChineseScriptMode) {
    match script {
        ChineseScriptMode::Simplified => {
            decoded.retain(|d| d.is_english || !contains_traditional_only_char(&d.candidate.text));
        }
        ChineseScriptMode::Traditional => {
            let mut seen: Vec<(String, usize)> = Vec::with_capacity(decoded.len());
            decoded.retain_mut(|d| {
                if !d.is_english {
                    d.candidate.text = simplified_to_traditional(&d.candidate.text);
                }
                let key = (d.candidate.text.clone(), d.consumed_raw_bytes);
                if seen.contains(&key) {
                    false
                } else {
                    seen.push(key);
                    true
                }
            });
        }
    }
}

fn trailing_cjk_suffix(text: &str) -> &str {
    if text.is_empty() {
        return "";
    }
    let mut start_idx = text.len();
    let mut count = 0usize;
    for (idx, ch) in text.char_indices().rev() {
        if !is_cjk_char(ch) {
            break;
        }
        start_idx = idx;
        count += 1;
        if count >= 4 {
            break;
        }
    }
    &text[start_idx..]
}

fn resolve_tail_word_id(
    dict: &LayeredDictionary,
    text: &str,
    syllables: &str,
    cached_word_id: u32,
) -> u32 {
    if cached_word_id != 0 {
        return cached_word_id;
    }
    if text.is_empty() || syllables.is_empty() {
        return 0;
    }
    let syls: Vec<&str> = syllables.split_whitespace().collect();
    let chars: Vec<char> = text.chars().collect();
    if syls.is_empty() || chars.is_empty() {
        return 0;
    }
    let full_code: String = syls.concat();
    let full_id = dict.lookup_base_zh_word_id(&full_code, text);
    if full_id != 0 {
        return full_id;
    }
    if syls.len() == chars.len() {
        if chars.len() >= 2 {
            let tail2_text: String = chars[chars.len() - 2..].iter().collect();
            let tail2_code: String = syls[syls.len() - 2..].concat();
            let id2 = dict.lookup_base_zh_word_id(&tail2_code, &tail2_text);
            if id2 != 0 {
                return id2;
            }
        }
        let tail1_text: String = chars[chars.len() - 1..].iter().collect();
        return dict.lookup_base_zh_word_id(syls[syls.len() - 1], &tail1_text);
    }
    0
}

/// Load `LayeredDictionary` from disk directories, falling back to the built-in Chinese base
/// dictionary if no on-disk `base_zh.tactdict` is present (while still keeping loaded topic packs).
pub fn load_layered_dict_or_builtin(
    data_dicts_dir: Option<&Path>,
    install_dicts_dir: Option<&Path>,
    manifest: &ActiveDictManifest,
) -> LayeredDictionary {
    let mut layered =
        LayeredDictionary::load_from_dirs(data_dicts_dir, install_dicts_dir, manifest);
    if layered.base_zh().is_none() {
        if let Some(mmap_v2) = builtin_base_zh() {
            layered.set_base_zh(mmap_v2);
        }
    }
    layered
}

/// Compiled `TACTDICT v2` bytes of the built-in base dictionary, built at most once per process.
///
/// Keyboard extensions create engines and reload dictionary layers on every session and
/// settings change; recompiling the immutable built-in lexicon each time is pure startup cost.
fn builtin_base_zh_bytes() -> Option<Arc<[u8]>> {
    static BYTES: OnceLock<Option<Arc<[u8]>>> = OnceLock::new();
    BYTES
        .get_or_init(|| compile_legacy_base_zh_bytes(&Dictionary::builtin()))
        .clone()
}

fn builtin_base_zh() -> Option<MmapDictV2> {
    builtin_base_zh_bytes().and_then(|bytes| MmapDictV2::from_bytes(bytes).ok())
}

fn builtin_layered_dict() -> LayeredDictionary {
    let mut layered = LayeredDictionary::empty();
    if let Some(mmap_v2) = builtin_base_zh() {
        layered.set_base_zh(mmap_v2);
    }
    layered
}

fn compile_legacy_base_zh(legacy: &Dictionary) -> Option<MmapDictV2> {
    compile_legacy_base_zh_bytes(legacy).and_then(|bytes| MmapDictV2::from_bytes(bytes).ok())
}

fn compile_legacy_base_zh_bytes(legacy: &Dictionary) -> Option<Arc<[u8]>> {
    let entries = legacy.all_entries();
    let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    let raw_entries = entries.into_iter().map(|e| {
        let syls: Vec<String> = e
            .syllables
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();
        let has_ascii = e.text.chars().any(|c| c.is_ascii_alphabetic());
        let has_cjk = e.text.chars().any(is_cjk_char);
        RawLexiconEntry {
            text: e.text,
            syllables: if syls.is_empty() { vec![e.code] } else { syls },
            weight: e.weight,
            is_english: has_ascii && !has_cjk,
            is_mixed_en: has_ascii && has_cjk,
        }
    });
    builder.add_entries(raw_entries);
    let bytes = builder.build().ok()?;
    Some(Arc::from(bytes))
}

fn compile_legacy_dict_to_layered(legacy: &Dictionary) -> LayeredDictionary {
    let mut layered = LayeredDictionary::empty();
    if let Some(mmap_v2) = compile_legacy_base_zh(legacy) {
        layered.set_base_zh(mmap_v2);
    }
    layered
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_input_mode_starts_english_when_configured() {
        let cfg = ImeConfig {
            default_input_mode: InputMode::English,
            ..ImeConfig::default()
        };
        let mut engine =
            PinyinEngineV2::with_layered_dict(Arc::new(LayeredDictionary::empty()), cfg);
        assert_eq!(engine.mode(), InputMode::English);
        let res = engine.process_key(KeyEvent::char_key('a'));
        assert_eq!(res.committed.as_deref(), Some("a"));
    }

    #[test]
    fn minus_equal_paging_respects_config_flag() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in ['s', 'h', 'i'] {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert!(engine.context().has_next_page);
        let next = engine.process_key(KeyEvent::char_key('='));
        assert!(next.handled);
        assert!(next.context_changed);
        assert_eq!(engine.context().page_index, 1);

        let mut cfg = engine.config().clone();
        cfg.minus_equal_paging = false;
        engine.update_config(cfg);
        let disabled = engine.process_key(KeyEvent::char_key('='));
        assert!(!disabled.handled);
        assert_eq!(engine.context().page_index, 0);
    }

    #[test]
    fn bracket_char_select_commits_first_or_last_char_without_polluting_user_dict() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(engine.context().candidates[0].text, "你好");

        let left = engine.process_key(KeyEvent::char_key('['));
        assert!(left.handled);
        assert_eq!(left.committed.as_deref(), Some("你"));
        assert!(!engine.has_active_composition());
        assert!(engine.take_last_commit().is_none());

        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let right = engine.process_key(KeyEvent::char_key(']'));
        assert!(right.handled);
        assert_eq!(right.committed.as_deref(), Some("好"));
        assert!(!engine.has_active_composition());
    }

    #[test]
    fn inline_english_types_win10_hyphen_and_commits_github_period() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in "Win10".chars() {
            let res = engine.process_key(KeyEvent::char_key(ch));
            assert!(res.handled);
        }
        assert_eq!(engine.context().preedit, "Win10");
        let commit_win10 = engine.process_key(KeyEvent::simple(KeyCode::Space));
        assert_eq!(commit_win10.committed.as_deref(), Some("Win10"));

        for ch in "GitHub".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let dot_commit = engine.process_key(KeyEvent::char_key('.'));
        assert!(dot_commit.handled);
        assert_eq!(dot_commit.committed.as_deref(), Some("GitHub."));
        assert!(!engine.has_active_composition());
    }

    #[test]
    fn uppercase_mid_chinese_composition_commits_chinese_and_enters_inline_en() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let res = engine.process_key(KeyEvent::char_key('A'));
        assert!(res.handled);
        assert_eq!(res.committed.as_deref(), Some("你好"));
        assert!(engine.is_inline_english());
        assert_eq!(engine.context().preedit, "A");
    }

    #[test]
    fn canonical_user_dict_learns_uv_and_fuzzy_codes_and_bracket_partial_does_not_autoform() {
        use super::super::compiler::{BinaryDictV2Builder, RawLexiconEntry};
        use super::super::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};
        use std::sync::Arc;

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "句子".to_string(),
                syllables: vec!["ju".to_string(), "zi".to_string()],
                weight: 9_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "橘子".to_string(),
                syllables: vec!["ju".to_string(), "zi".to_string()],
                weight: 9_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "南方".to_string(),
                syllables: vec!["nan".to_string(), "fang".to_string()],
                weight: 9_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "蓝帆".to_string(),
                syllables: vec!["lan".to_string(), "fan".to_string()],
                weight: 9_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好".to_string(),
                syllables: vec!["ni".to_string(), "hao".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世界".to_string(),
                syllables: vec!["shi".to_string(), "jie".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut dict = LayeredDictionary::empty();
        dict.set_base_zh(mmap);

        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(dict), ImeConfig::default());

        // 1. Default `u_v` input `jvzi` commits `"句子"` -> stored under canonical `"juzi"`.
        for ch in "jvzi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let juzi_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "句子")
            .unwrap();
        assert_eq!(engine.commit_candidate(juzi_idx).as_deref(), Some("句子"));
        assert!(
            engine.user_dict().boost_for("juzi", "句子", 0) > 0,
            "uv commit 'jvzi' should store canonical code 'juzi'"
        );
        // Typing `"jvzi"` or `"juzi"` again now promotes `"句子"` ahead of `"橘子"`.
        for ch in "juzi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(engine.context().candidates[0].text, "句子");
        engine.reset();

        // 2. Fuzzy input `"lanfan"` commits `"南方"` -> stored under canonical `"nanfang"`.
        let mut fuzzy_cfg = engine.config().clone();
        fuzzy_cfg.fuzzy = super::super::FuzzyPinyinConfig::southern_preset();
        engine.update_config(fuzzy_cfg);
        for ch in "lanfan".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let nanfang_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "南方")
            .unwrap();
        assert_eq!(
            engine.commit_candidate(nanfang_idx).as_deref(),
            Some("南方")
        );
        assert!(
            engine.user_dict().boost_for("nanfang", "南方", 0) > 0,
            "fuzzy commit 'lanfan' should store canonical code 'nanfang'"
        );

        // 3. Partial bracket pick (`[`) followed by `"世界"` must NOT auto-form `"你世界"`.
        engine.update_config(ImeConfig::default());
        for ch in "nihaoshijie".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        // Page/pick partial `"你好"` if it's top partial; lock `[` when top candidate is `"你好"` (or push partial first)
        let res = engine.process_key(KeyEvent::char_key('['));
        assert!(res.handled);
        if engine.has_active_composition() {
            let final_commit = engine.process_key(KeyEvent::simple(KeyCode::Space));
            assert!(final_commit.committed.is_some());
            assert_eq!(
                engine.user_dict().boost_for("nihaoshijie", "你世界", 0),
                0,
                "bracket-pick segment must never auto-form corrupted compound"
            );
            assert!(
                engine.take_last_commit().is_some_and(|r| !r.is_auto_formed)
                    || engine.take_last_commit().is_none()
            );
        }
    }

    #[test]
    fn commit_candidate_detailed_distinguishes_partial_lock_from_invalid_index() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in "lianggewanshang".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let partial_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "两个");
        if let Some(idx) = partial_idx {
            assert_eq!(
                engine.commit_candidate_detailed(idx),
                CandidateCommitOutcome::PartialLocked
            );
            assert!(engine.has_active_composition());
            assert!(engine.context().segmented_preedit.starts_with("两个|"));
        }
        assert_eq!(
            engine.commit_candidate_detailed(9),
            CandidateCommitOutcome::InvalidIndex
        );
    }

    #[test]
    fn mid_preedit_home_end_delete_caret_offset_and_initials_no_poison() {
        let mut engine = PinyinEngineV2::new_builtin();
        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(engine.context().caret_pos, 5);
        assert!(engine.process_key(KeyEvent::simple(KeyCode::Home)).handled);
        assert_eq!(engine.context().caret_pos, 0);
        let del0 = engine.process_key(KeyEvent::simple(KeyCode::Delete));
        assert!(del0.handled);
        assert_eq!(engine.context().preedit, "ihao");
        assert!(engine.process_key(KeyEvent::simple(KeyCode::End)).handled);
        assert_eq!(engine.context().caret_pos, 4);
        assert!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Delete))
                .handled
        );
        assert_eq!(engine.context().preedit, "ihao");
        engine.reset();

        // Inline English mid-word cursor movement + forward Delete + Home insert.
        for ch in "GitHub".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(engine.context().caret_pos, 6);
        for _ in 0..3 {
            assert!(
                engine
                    .process_key(KeyEvent::simple(KeyCode::Left))
                    .context_changed
            );
        }
        assert_eq!(engine.context().caret_pos, 3);
        assert!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Delete))
                .context_changed
        );
        assert_eq!(engine.context().preedit, "Gitub");
        assert!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Home))
                .context_changed
        );
        assert!(engine.process_key(KeyEvent::char_key('X')).context_changed);
        assert_eq!(engine.context().preedit, "XGitub");
        assert_eq!(engine.context().caret_pos, 1);
        let en_commit = engine.process_key(KeyEvent::simple(KeyCode::Space));
        assert_eq!(en_commit.committed.as_deref(), Some("XGitub"));

        // Static dict pure-initials ("nh" -> "你好") must not write unsearchable code "nh" into user_dict.
        for ch in "nh".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        if let Some(nh_idx) = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "你好")
        {
            let committed = engine.commit_candidate(nh_idx);
            assert_eq!(committed.as_deref(), Some("你好"));
            assert_eq!(engine.user_dict().boost_for("nh", "你好", 0), 0);
        }
    }

    #[test]
    fn auto_word_formation_caps_length_at_5_and_ignores_disabled_or_initials() {
        use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};
        use crate::ime::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "你好".to_string(),
                syllables: vec!["ni".to_string(), "hao".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "测试".to_string(),
                syllables: vec!["ce".to_string(), "shi".to_string()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中文".to_string(),
                syllables: vec!["zhong".to_string(), "wen".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世界".to_string(),
                syllables: vec!["shi".to_string(), "jie".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        let dict = Arc::new(layered);

        let mut engine = PinyinEngineV2::with_layered_dict(dict.clone(), ImeConfig::default());

        // 1. Auto-word formation is capped at 5 chars (`你好测试中文` = 6 chars across 3 segments).
        for ch in "nihaoceshizhongwen".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let idx1 = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "你好")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(idx1),
            CandidateCommitOutcome::PartialLocked
        );
        let idx2 = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "测试")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(idx2),
            CandidateCommitOutcome::PartialLocked
        );
        let idx3 = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "中文")
            .unwrap();
        assert_eq!(
            engine.commit_candidate(idx3).as_deref(),
            Some("你好测试中文")
        );
        assert_eq!(
            engine
                .user_dict()
                .boost_for("nihaoceshizhongwen", "你好测试中文", u64::MAX / 2),
            0,
            "6-char multi-segment commit must not auto-form a user_dict entry"
        );

        // 2. When `auto_word_formation == false`, 2-segment commits are NOT saved.
        let cfg_off = ImeConfig {
            auto_word_formation: false,
            ..ImeConfig::default()
        };
        let mut off_engine = PinyinEngineV2::with_layered_dict(dict.clone(), cfg_off);
        for ch in "nihaoshijie".chars() {
            off_engine.process_key(KeyEvent::char_key(ch));
        }
        let i1 = off_engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "你好")
            .unwrap();
        assert_eq!(
            off_engine.commit_candidate_detailed(i1),
            CandidateCommitOutcome::PartialLocked
        );
        let i2 = off_engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "世界")
            .unwrap();
        assert_eq!(off_engine.commit_candidate(i2).as_deref(), Some("你好世界"));
        assert_eq!(
            off_engine
                .user_dict()
                .boost_for("nihaoshijie", "你好世界", u64::MAX / 2),
            0
        );

        // 3. Valid <= 5-char multi-segment commit uses bump=1 (hit_count == 1).
        for ch in "nihaoshijie".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let j1 = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "你好")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(j1),
            CandidateCommitOutcome::PartialLocked
        );
        let j2 = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "世界")
            .unwrap();
        assert_eq!(engine.commit_candidate(j2).as_deref(), Some("你好世界"));
        let learned = engine
            .user_dict()
            .lookup_exact("nihaoshijie")
            .into_iter()
            .find(|e| e.text == "你好世界")
            .expect("4-char multi-segment commit should be auto-formed");
        assert_eq!(learned.hit_count, 1);
    }

    #[test]
    fn one_time_auto_formed_phrase_does_not_overwrite_base_zh_weight() {
        use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};
        use crate::ime::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "开始".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开".to_string(),
                syllables: vec!["kai".to_string()],
                weight: 2_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 4_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), ImeConfig::default());

        // Lock `"开"` then commit `"是"` once to form `"开是"` with hit_count=1.
        for ch in "kaishi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let kai_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "开")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(kai_idx),
            CandidateCommitOutcome::PartialLocked
        );
        let shi_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "是")
            .unwrap();
        assert_eq!(engine.commit_candidate(shi_idx).as_deref(), Some("开是"));

        // Re-typing `kaishi` must still rank high-frequency `"开始"` #1 over 1-hit auto-formed `"开是"`.
        for ch in "kaishi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("开始")
        );
    }

    #[test]
    fn locked_segment_and_bracket_bigram_continuation_with_rollback_and_clears() {
        use crate::ime::compiler::{BinaryDictV2Builder, RawBigramEntry, RawLexiconEntry};
        use crate::ime::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};

        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "明天".to_string(),
                syllables: vec!["ming".to_string(), "tian".to_string()],
                weight: 80_000,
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
            RawLexiconEntry {
                text: "开".to_string(),
                syllables: vec!["kai".to_string()],
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 95_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "始".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 2_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "时".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 98_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "这个".to_string(),
                syllables: vec!["zhe".to_string(), "ge".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        builder.add_bigrams([
            RawBigramEntry {
                prev_text: "开".to_string(),
                next_text: "始".to_string(),
                count: 5_000,
            },
            RawBigramEntry {
                prev_text: "明天".to_string(),
                next_text: "是".to_string(),
                count: 5_000,
            },
            RawBigramEntry {
                prev_text: "我".to_string(),
                next_text: "明天".to_string(),
                count: 3_000,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), ImeConfig::default());

        // 1. Locked segment bigram continuation (`明天` -> `是这个`) + Backspace rollback.
        for ch in "womingtianshizhege".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let wo_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "我")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(wo_idx),
            CandidateCommitOutcome::PartialLocked
        );
        let mt_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "明天")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(mt_idx),
            CandidateCommitOutcome::PartialLocked
        );
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("是这个"),
            "locked segment '明天' must bias remaining 'shizhege' toward '是这个'"
        );
        assert!(engine.process_key(KeyEvent::simple(KeyCode::Home)).handled);
        assert!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Backspace))
                .handled
        );
        assert_eq!(engine.context().preedit, "我mingtianshizhege");
        engine.reset();

        // 2. Bracket `[` full commit `开` -> post-commit `shi` picks `始` via bigram; then `,` clears it.
        for ch in "kaishi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let br = engine.process_key(KeyEvent::char_key('['));
        assert_eq!(br.committed.as_deref(), Some("开"));
        for ch in "shi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("始")
        );
        let comma_commit = engine.process_key(KeyEvent::char_key(','));
        assert_eq!(comma_commit.committed.as_deref(), Some("始，"));
        for ch in "shi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("时"),
            "punctuation commit must clear post-commit tail context"
        );
        engine.reset();

        // 3. Space commit after backspacing remaining preedit updates punct state & tail context.
        for ch in "kaishizhege".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let kai_partial = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "开")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(kai_partial),
            CandidateCommitOutcome::PartialLocked
        );
        for _ in 0.."shizhege".len() {
            engine.process_key(KeyEvent::simple(KeyCode::Backspace));
        }
        let space_out = engine.process_key(KeyEvent::simple(KeyCode::Space));
        assert_eq!(space_out.committed.as_deref(), Some("开"));
        for ch in "shi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("始")
        );
    }

    #[test]
    fn set_layered_dict_clears_stale_segment_tail_word_id_mid_composition() {
        let mut zh1_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh1_b.add_entries([
            RawLexiconEntry {
                text: "开".into(),
                syllables: vec!["kai".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "始".into(),
                syllables: vec!["shi".into()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "时".into(),
                syllables: vec!["shi".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        zh1_b.add_bigrams([crate::ime::compiler::RawBigramEntry {
            prev_text: "开".into(),
            next_text: "始".into(),
            count: 25_000,
        }]);
        let dict1 = Arc::new(LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh1_b.build().unwrap())).unwrap()),
            None,
            Vec::new(),
        ));

        // Second dict assigns different word_ids (by adding an earlier-sorted word) and changes bigram target.
        let mut zh2_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh2_b.add_entries([
            RawLexiconEntry {
                text: "啊".into(),
                syllables: vec!["a".into()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开".into(),
                syllables: vec!["kai".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "始".into(),
                syllables: vec!["shi".into()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "室".into(),
                syllables: vec!["shi".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        zh2_b.add_bigrams([crate::ime::compiler::RawBigramEntry {
            prev_text: "开".into(),
            next_text: "室".into(),
            count: 40_000,
        }]);
        let dict2 = Arc::new(LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh2_b.build().unwrap())).unwrap()),
            None,
            Vec::new(),
        ));

        let mut engine = PinyinEngineV2::with_layered_dict(dict1, ImeConfig::default());
        for ch in "kaishi".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let kai_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "开")
            .unwrap();
        assert_eq!(
            engine.commit_candidate_detailed(kai_idx),
            CandidateCommitOutcome::PartialLocked
        );
        assert_ne!(engine.committed_segments.last().unwrap().tail_word_id, 0);

        engine.set_layered_dict(dict2.clone());
        assert_eq!(engine.committed_segments.last().unwrap().tail_word_id, 0);
        let resolved_id = dict2.lookup_base_zh_word_id("", "开");
        assert_eq!(resolved_id, 0);
        // Recompute re-resolves via segment syllables/text cleanly without aliasing stale ID.
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("室")
        );
    }

    #[test]
    fn space_on_partial_candidate_locks_prefix_without_draining_raw_tail() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 500_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".into(),
                syllables: vec!["xian".into(), "zai".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let layered = Arc::new(LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            None,
            Vec::new(),
        ));
        let mut engine = PinyinEngineV2::with_layered_dict(layered, ImeConfig::default());
        for ch in "wox".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        // Top candidate `"我"` consumes `"wo"` (`< "wox"`), so Space locks `"我"` and keeps `"x"`.
        let lock_res = engine.process_key(KeyEvent::simple(KeyCode::Space));
        assert!(lock_res.handled);
        assert_eq!(lock_res.committed, None);
        assert_eq!(engine.raw_preedit, "x");
        assert_eq!(engine.committed_segments.len(), 1);
        assert_eq!(engine.committed_segments[0].text, "我");

        // Completing `"z"` (`xz` -> `现在`) and pressing Space commits `"我现在"` + forms user phrase.
        engine.process_key(KeyEvent::char_key('z'));
        let commit_res = engine.process_key(KeyEvent::simple(KeyCode::Space));
        assert_eq!(commit_res.committed.as_deref(), Some("我现在"));
    }

    #[test]
    fn auto_pair_quotes_and_brackets_and_default_mode_badge_off() {
        let default_cfg = ImeConfig::default();
        assert!(!default_cfg.candidate_ui.show_mode_badge);
        assert!(!default_cfg.punctuation.auto_pair_quotes_and_brackets);

        // Default off: alternating Chinese curly quotes and single brackets.
        let mut off_eng = PinyinEngineV2::with_layered_dict(
            Arc::new(LayeredDictionary::empty()),
            ImeConfig::default(),
        );
        assert_eq!(
            off_eng
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("“")
        );
        assert_eq!(off_eng.take_last_commit_caret_back(), 0);
        assert_eq!(
            off_eng
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("”")
        );
        assert_eq!(
            off_eng
                .process_key(KeyEvent::char_key('('))
                .committed
                .as_deref(),
            Some("（")
        );
        assert_eq!(off_eng.take_last_commit_caret_back(), 0);

        // Enabled: Chinese auto-pairs with caret_back == 1.
        let mut on_cfg = ImeConfig::default();
        on_cfg.punctuation.auto_pair_quotes_and_brackets = true;
        let mut on_eng =
            PinyinEngineV2::with_layered_dict(Arc::new(LayeredDictionary::empty()), on_cfg);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("“”")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('\''))
                .committed
                .as_deref(),
            Some("‘’")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('('))
                .committed
                .as_deref(),
            Some("（）")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('['))
                .committed
                .as_deref(),
            Some("【】")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('<'))
                .committed
                .as_deref(),
            Some("《》")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);

        // Toggle halfwidth punctuation: `"`, `'`, `(`, `[` also auto-pair cleanly, `<` stays `<`.
        on_eng.process_key(KeyEvent::simple(KeyCode::TogglePunctuation));
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("\"\"")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('('))
                .committed
                .as_deref(),
            Some("()")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 1);
        assert_eq!(
            on_eng
                .process_key(KeyEvent::char_key('<'))
                .committed
                .as_deref(),
            Some("<")
        );
        assert_eq!(on_eng.take_last_commit_caret_back(), 0);
    }

    #[test]
    fn contextual_prediction_surrounding_text_personal_bigrams_and_topic_cache() {
        use super::super::compiler::RawBigramEntry;
        use super::super::dict_v2::DictLayer;

        // Build synthetic dict testing all 4 contextual mechanisms + toggle-off cleanly.
        let mut base = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        base.add_entries([
            RawLexiconEntry {
                text: "慢慢".to_string(),
                syllables: vec!["man".into(), "man".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "跑".to_string(),
                syllables: vec!["pao".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "的".to_string(),
                syllables: vec!["de".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "地".to_string(),
                syllables: vec!["de".into()],
                weight: 25_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "得".to_string(),
                syllables: vec!["de".into()],
                weight: 20_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "打".to_string(),
                syllables: vec!["da".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "神原".to_string(),
                syllables: vec!["shen".into(), "yuan".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "深渊".to_string(),
                syllables: vec!["shen".into(), "yuan".into()],
                weight: 2_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "福宁".to_string(),
                syllables: vec!["fu".into(), "ning".into()],
                weight: 1_800,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        base.add_bigrams([
            RawBigramEntry {
                prev_text: "慢慢".to_string(),
                next_text: "地".to_string(),
                count: 4500,
            },
            RawBigramEntry {
                prev_text: "跑".to_string(),
                next_text: "得".to_string(),
                count: 4500,
            },
        ]);
        let mut games = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        games.add_entries([
            RawLexiconEntry {
                text: "圣遗物".to_string(),
                syllables: vec!["sheng".into(), "yi".into(), "wu".into()],
                weight: 2_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "那维莱特".to_string(),
                syllables: vec!["na".into(), "wei".into(), "lai".into(), "te".into()],
                weight: 2_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "符宁".to_string(),
                syllables: vec!["fu".into(), "ning".into()],
                weight: 2_400,
                is_english: false,
                is_mixed_en: false,
            },
        ]);

        let layered = Arc::new(LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(base.build().unwrap())).unwrap()),
            None,
            vec![DictLayer {
                id: "builtin-games".to_string(),
                kind: DictLayerKind::TopicPack,
                priority_bias: -1000,
                dict: MmapDictV2::from_bytes(Arc::from(games.build().unwrap())).unwrap(),
            }],
        ));

        let type_pinyin = |eng: &mut PinyinEngineV2, py: &str| {
            for ch in py.chars() {
                eng.process_key(KeyEvent::char_key(ch));
            }
        };

        let mut engine = PinyinEngineV2::with_layered_dict(layered, ImeConfig::default());
        engine.set_now_ms_override(Some(1_700_000_000_000));

        // 1. Surrounding context disambiguates `de` -> `地` after `"慢慢"` and `得` after `"跑"`.
        engine.set_surrounding_context("我们慢慢");
        type_pinyin(&mut engine, "de");
        assert_eq!(engine.context().candidates[0].text, "地");
        engine.reset();

        engine.set_surrounding_context("他跑");
        type_pinyin(&mut engine, "de");
        assert_eq!(engine.context().candidates[0].text, "得");
        engine.reset();

        // 2. Personal contextual bigram learning: teach `"打" -> "深渊"`.
        type_pinyin(&mut engine, "da");
        assert_eq!(engine.commit_candidate(0).as_deref(), Some("打"));
        type_pinyin(&mut engine, "shenyuan");
        assert_eq!(engine.context().candidates[0].text, "神原");
        let abyss_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "深渊")
            .expect("深渊 candidate present");
        assert_eq!(engine.commit_candidate(abyss_idx).as_deref(), Some("深渊"));
        assert!(!engine.take_last_commit_bigrams().is_empty());

        // Repeat once more after `"打"` via surrounding context (simulating cursor navigation back).
        engine.notify_host_context_break();
        engine.set_surrounding_context("今晚继续打");
        type_pinyin(&mut engine, "shenyuan");
        assert_eq!(
            engine.context().candidates[0].text,
            "深渊",
            "personal contextual bigram must rank 深渊 #1 after 打"
        );
        engine.reset();

        // 3. Domain topic affinity + host app hint: cold start favors `base_zh` `"福宁"`,
        // while recent `builtin-games` commits + `yuanshen.exe` lift topic-pack `"符宁"` to #1.
        type_pinyin(&mut engine, "funing");
        assert_eq!(engine.context().candidates[0].text, "福宁");
        engine.reset();

        engine.set_host_app(Some("Yuanshen.exe"));
        for syl in ["shengyiwu", "naweilaite"] {
            type_pinyin(&mut engine, syl);
            assert!(engine.commit_candidate(0).is_some());
        }
        type_pinyin(&mut engine, "funing");
        assert_eq!(engine.context().candidates[0].text, "符宁");

        // 4. Turning off `contextual_prediction` cleanly restores non-contextual ranking.
        let mut off_cfg = engine.config().clone();
        off_cfg.contextual_prediction = false;
        engine.update_config(off_cfg);
        assert_eq!(engine.context().candidates[0].text, "福宁");
    }

    #[test]
    fn expanded_base_zh_surrounding_context_disambiguates_real_phrases() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let base_zh_path = root.join("assets").join("dicts").join("base_zh.tactdict");
        if !base_zh_path.is_file() {
            return;
        }
        let zh = MmapDictV2::open(&base_zh_path).expect("open base_zh.tactdict");
        assert!(
            zh.header().bigram_count >= 15_000,
            "expected expanded base_zh bigrams >= 15,000, found {}",
            zh.header().bigram_count
        );
        let layered = Arc::new(LayeredDictionary::from_layers(Some(zh), None, Vec::new()));
        let mut engine = PinyinEngineV2::with_layered_dict(layered, ImeConfig::default());
        let type_pinyin = |eng: &mut PinyinEngineV2, py: &str| {
            for ch in py.chars() {
                eng.process_key(KeyEvent::char_key(ch));
            }
        };

        engine.set_surrounding_context("我今天");
        type_pinyin(&mut engine, "tianqi");
        assert_eq!(engine.context().candidates[0].text, "天气");
        engine.reset();

        engine.set_surrounding_context("他跑");
        type_pinyin(&mut engine, "de");
        assert_eq!(engine.context().candidates[0].text, "得");
        engine.reset();

        engine.set_surrounding_context("明天");
        type_pinyin(&mut engine, "zai");
        assert_eq!(engine.context().candidates[0].text, "再");
    }

    #[test]
    fn paging_past_page4_on_liru_partial_locks_deep_single_char_and_autoforms_phrase() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        for i in 0..80usize {
            let ch = char::from_u32(0x4E00 + i as u32).unwrap();
            zh_b.add_entries([RawLexiconEntry {
                text: ch.to_string(),
                syllables: vec!["li".into()],
                weight: 40_000 - (i as u32 * 300),
                is_english: false,
                is_mixed_en: false,
            }]);
        }
        zh_b.add_entries([
            RawLexiconEntry {
                text: "如".into(),
                syllables: vec!["ru".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "例如".into(),
                syllables: vec!["li".into(), "ru".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);

        let layered = Arc::new(LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            None,
            Vec::new(),
        ));
        let mut engine = PinyinEngineV2::with_layered_dict(layered, ImeConfig::default());
        for ch in "liru".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert!(engine.context().total_pages > 4);

        let target_li = char::from_u32(0x4E00 + 39).unwrap().to_string();
        let mut found_idx = None;
        loop {
            if let Some(idx) = engine
                .context()
                .candidates
                .iter()
                .position(|c| c.text == target_li)
            {
                found_idx = Some(idx);
                break;
            }
            if !engine.next_page() {
                break;
            }
        }
        assert!(engine.context().page_index >= 4);
        let idx = found_idx.expect("rank-40 'li' char must be reachable by paging");
        assert_eq!(
            engine.commit_candidate_detailed(idx),
            CandidateCommitOutcome::PartialLocked
        );
        assert_eq!(engine.raw_preedit, "ru");

        let ru_idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "如")
            .unwrap();
        let expected_phrase = format!("{target_li}如");
        assert_eq!(
            engine.commit_candidate_detailed(ru_idx),
            CandidateCommitOutcome::Committed(expected_phrase.clone())
        );
        assert!(engine
            .user_dict()
            .lookup_exact("liru")
            .iter()
            .any(|u| u.text == expected_phrase));
    }

    #[test]
    fn round4_contextual_prediction_surrounding_and_initials_audit() {
        let mut base_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        base_b.add_entries([
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 250_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "在".into(),
                syllables: vec!["zai".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "刷".into(),
                syllables: vec!["shua".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "慢慢".into(),
                syllables: vec!["man".into(), "man".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "美梦".into(),
                syllables: vec!["mei".into(), "meng".into()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "的".into(),
                syllables: vec!["de".into()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "地".into(),
                syllables: vec!["de".into()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "深远".into(),
                syllables: vec!["shen".into(), "yuan".into()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "深渊".into(),
                syllables: vec!["shen".into(), "yuan".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "附宁".into(),
                syllables: vec!["fu".into(), "ning".into()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "圣遗物".into(),
                syllables: vec!["sheng".into(), "yi".into(), "wu".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "打".into(),
                syllables: vec!["da".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        base_b.add_bigrams([
            crate::ime::RawBigramEntry {
                prev_text: "慢慢".into(),
                next_text: "地".into(),
                count: 4_800,
            },
            crate::ime::RawBigramEntry {
                prev_text: "打".into(),
                next_text: "出".into(),
                count: 100,
            },
        ]);

        let mut topic_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 1_800);
        topic_b.add_entries([
            RawLexiconEntry {
                text: "圣遗物".into(),
                syllables: vec!["sheng".into(), "yi".into(), "wu".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "符宁".into(),
                syllables: vec!["fu".into(), "ning".into()],
                weight: 95_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(base_b.build().unwrap())).unwrap());
        layered.add_topic_pack(crate::ime::dict_v2::DictLayer {
            id: "builtin-games".into(),
            kind: DictLayerKind::TopicPack,
            priority_bias: 1_800,
            dict: MmapDictV2::from_bytes(Arc::from(topic_b.build().unwrap())).unwrap(),
        });

        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), ImeConfig::default());
        engine.set_now_ms_override(Some(1_700_000_000_000));

        // 1. Whole-sentence commit ("我在刷圣遗物") must warm constituent TopicPack term ("圣遗物")
        // so `builtin-games` affinity activates on subsequent topic words ("符宁").
        let type_py = |eng: &mut PinyinEngineV2, s: &str| {
            for ch in s.chars() {
                eng.process_key(KeyEvent::char_key(ch));
            }
        };
        type_py(&mut engine, "wozaishuashengyiwu");
        assert_eq!(engine.commit_candidate(0).as_deref(), Some("我在刷圣遗物"));
        engine.notify_host_context_break();
        assert!(
            engine
                .session_context
                .cache_boost_for_word("圣遗物", 1_700_000_001_000)
                > 0,
            "constituent multi-char word '圣遗物' from whole-sentence commit must warm cache"
        );
        type_py(&mut engine, "funing");
        assert_eq!(
            engine.context().candidates[0].text,
            "符宁",
            "topic pack affinity warmed by whole-sentence commit must promote '符宁'"
        );
        engine.reset();

        // 2. Surrounding text containing topic terms activates topic affinity even before committing.
        engine.session_context = SessionContextTracker::new();
        engine.set_surrounding_context("这里一直在刷圣遗物，然后我切到");
        type_py(&mut engine, "funing");
        assert_eq!(
            engine.context().candidates[0].text,
            "符宁",
            "surrounding text scan must warm topic pack affinity"
        );
        engine.reset();

        // 3. `is_initials` ("mm" -> "慢慢") commit preserves trailing bigram context for "de" -> "地".
        engine.notify_host_context_break();
        type_py(&mut engine, "mm");
        assert_eq!(engine.context().candidates[0].text, "慢慢");
        assert_eq!(engine.commit_candidate(0).as_deref(), Some("慢慢"));
        type_py(&mut engine, "de");
        assert_eq!(
            engine.context().candidates[0].text,
            "地",
            "Chinese is_initials commit ('慢慢') must preserve static bigram continuity"
        );
        engine.reset();

        // 4. Personal bigram learned after multi-char surrounding context ("我们要打") anchors cleanly
        // to the matched word ("打") and transfers to a different surrounding prefix ("继续打").
        engine.notify_host_context_break();
        engine.set_surrounding_context("我们要打");
        type_py(&mut engine, "shenyuan");
        let idx = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "深渊")
            .unwrap();
        assert_eq!(engine.commit_candidate(idx).as_deref(), Some("深渊"));
        engine.notify_host_context_break();
        engine.set_surrounding_context("继续打");
        type_py(&mut engine, "shenyuan");
        assert_eq!(
            engine.context().candidates[0].text,
            "深渊",
            "anchored personal bigram ('打' -> '深渊') must transfer to '继续打'"
        );
    }

    #[test]
    fn round5_inline_en_mixed_zh_dotted_and_alnum_typing() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "U盘".into(),
                syllables: vec!["u".into(), "pan".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: true,
            },
            RawLexiconEntry {
                text: "C语言".into(),
                syllables: vec!["c".into(), "yu".into(), "yan".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: true,
            },
            RawLexiconEntry {
                text: "Python脚本".into(),
                syllables: vec!["python".into(), "jiao".into(), "ben".into()],
                weight: 130_000,
                is_english: false,
                is_mixed_en: true,
            },
        ]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "Python".into(),
                syllables: vec!["python".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Next.js".into(),
                syllables: vec!["nextjs".into()],
                weight: 200_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "IPv4".into(),
                syllables: vec!["ipv4".into()],
                weight: 180_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "K8s".into(),
                syllables: vec!["k8s".into()],
                weight: 200_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        layered.set_base_en(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap());
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), ImeConfig::default());

        // 1. Shift+U pan -> U盘
        for ch in "Upan".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(engine.context().candidates[0].text, "U盘");
        assert_eq!(engine.commit_candidate(0).as_deref(), Some("U盘"));
        engine.reset();

        // 2. Shift+N ext.js -> Next.js
        for ch in "Next.js".chars() {
            let r = engine.process_key(KeyEvent::char_key(ch));
            assert!(r.committed.is_none());
        }
        assert!(engine
            .context()
            .candidates
            .iter()
            .any(|c| c.text == "Next.js"));
        engine.reset();

        // 3. Lowercase Chinese-mode typing of `ipv4` and `k8s` keeps digits inside preedit.
        for ch in "ipv4".chars() {
            let r = engine.process_key(KeyEvent::char_key(ch));
            assert!(r.committed.is_none());
        }
        assert_eq!(engine.context().candidates[0].text, "IPv4");
        engine.reset();

        for ch in "k8s".chars() {
            let r = engine.process_key(KeyEvent::char_key(ch));
            assert!(r.committed.is_none());
        }
        assert_eq!(engine.context().candidates[0].text, "K8s");
    }

    #[test]
    fn round8_mid_composition_caret_partial_lock_and_pagination_audit() {
        let mut engine = PinyinEngineV2::new_builtin();
        engine.set_now_ms_override(Some(1_700_000_000_000));

        // 1. Caret-0 Backspace returns `context_changed: false`.
        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Home))
                .context_changed
        );
        let bs0 = engine.process_key(KeyEvent::simple(KeyCode::Backspace));
        assert!(bs0.handled && !bs0.context_changed);
        assert_eq!(engine.context().preedit, "nihao");
        engine.reset();

        // 2. Number key partial-selection returns `context_changed: true`.
        for ch in "lianggewanshang".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        if let Some(partial_idx) = engine
            .context()
            .candidates
            .iter()
            .position(|c| c.text == "两个")
        {
            let digit = (b'1' + partial_idx as u8) as char;
            let lock_res = engine.process_key(KeyEvent::char_key(digit));
            assert!(lock_res.handled);
            assert!(lock_res.committed.is_none());
            assert!(
                lock_res.context_changed,
                "number-key partial lock must emit context_changed: true"
            );
            assert_eq!(engine.context().preedit, "两个wanshang");

            // Delete remaining `wanshang`, then press Space -> commits through `finish_locked_and_commit`.
            for _ in 0.."wanshang".len() {
                engine.process_key(KeyEvent::simple(KeyCode::Backspace));
            }
            assert!(engine.has_active_composition());
            let sp = engine.process_key(KeyEvent::simple(KeyCode::Space));
            assert_eq!(sp.committed.as_deref(), Some("两个"));
            assert_eq!(
                engine.take_last_commit().map(|c| c.text),
                Some("两个".to_string())
            );
        }
        engine.reset();

        // 3. `inline_en` Space respects `page_index`, and `Backspace` resets `page_index`.
        for ch in "Py".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        if engine.context().has_next_page {
            assert!(
                engine
                    .process_key(KeyEvent::simple(KeyCode::PageDown))
                    .context_changed
            );
            let p1_top = engine.context().candidates[0].text.clone();
            assert_ne!(p1_top, "Py");
            let committed = engine
                .process_key(KeyEvent::simple(KeyCode::Space))
                .committed;
            assert_eq!(committed.as_deref(), Some(p1_top.as_str()));
        }
        engine.reset();
        for ch in "Pyt".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        if engine.context().has_next_page {
            engine.process_key(KeyEvent::simple(KeyCode::PageDown));
            assert_eq!(engine.context().page_index, 1);
            engine.process_key(KeyEvent::simple(KeyCode::Backspace));
            assert_eq!(engine.context().page_index, 0);
        }
        engine.reset();

        // 4. Punctuation finalization when paged onto a partial-only candidate commits full phrase (`你好？`),
        //    never leaking raw ASCII `hao`.
        for ch in "nihao".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        engine.process_key(KeyEvent::simple(KeyCode::PageDown));
        let punct = engine.process_key(KeyEvent::char_key('?'));
        assert_eq!(punct.committed.as_deref(), Some("你好？"));
    }

    #[test]
    fn round9_smart_punctuation_pairing_and_url_version_audit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([RawLexiconEntry {
            text: "U盘".into(),
            syllables: vec!["u".into(), "pan".into()],
            weight: 180_000,
            is_english: false,
            is_mixed_en: true,
        }]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "GitHub".into(),
                syllables: vec!["github".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Next.js".into(),
                syllables: vec!["nextjs".into()],
                weight: 200_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Node.js".into(),
                syllables: vec!["nodejs".into()],
                weight: 200_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        layered.set_base_en(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap());
        let mut cfg = ImeConfig::default();
        cfg.punctuation.auto_pair_quotes_and_brackets = false;
        cfg.mixed_en.english_punct_after_inline_en = true;
        cfg.mixed_en.auto_space_between_zh_en = false;
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), cfg);

        // 1. Closing Chinese quotes & brackets after inline English (`他说“Rust”`, `（API）`).
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("“")
        );
        for ch in "Rust".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let close_q = engine.process_key(KeyEvent::char_key('"'));
        assert_eq!(close_q.committed.as_deref(), Some("Rust”"));

        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('('))
                .committed
                .as_deref(),
            Some("（")
        );
        for ch in "API".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let close_p = engine.process_key(KeyEvent::char_key(')'));
        assert_eq!(close_p.committed.as_deref(), Some("API）"));

        // 2. `set_surrounding_context` updates punctuation follow & smart-digit context.
        engine.reset();
        engine.set_surrounding_context("GitHub");
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.set_surrounding_context("你好");
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(','))
                .committed
                .as_deref(),
            Some("，")
        );
        engine.set_surrounding_context("192.168.1");
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.notify_host_passthrough_char('1');
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );

        // 3. `inline_en` dotted terms (`Next.js`), version strings (`V0.7.0`), and no `Next..` trap.
        engine.reset();
        for ch in "Next.js".chars() {
            let r = engine.process_key(KeyEvent::char_key(ch));
            assert!(r.committed.is_none());
        }
        assert_eq!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Space))
                .committed
                .as_deref(),
            Some("Next.js")
        );
        engine.reset();
        for ch in "Next.".chars() {
            assert!(engine
                .process_key(KeyEvent::char_key(ch))
                .committed
                .is_none());
        }
        let second_dot = engine.process_key(KeyEvent::char_key('.'));
        assert_eq!(second_dot.committed.as_deref(), Some("Next.."));

        engine.reset();
        for ch in "V0.7.0".chars() {
            assert!(engine
                .process_key(KeyEvent::char_key(ch))
                .committed
                .is_none());
        }
        assert_eq!(
            engine
                .process_key(KeyEvent::simple(KeyCode::Space))
                .committed
                .as_deref(),
            Some("V0.7.0")
        );

        // 4. `inline_en` punctuation commit picks MixedZhEn / canonical-case top candidate & `It's` guard.
        engine.reset();
        for ch in "Upan".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let upan = engine.process_key(KeyEvent::char_key(','));
        assert_eq!(upan.committed.as_deref(), Some("U盘，"));

        engine.reset();
        for ch in "Github".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        let gh = engine.process_key(KeyEvent::char_key('.'));
        assert_eq!(gh.committed.as_deref(), Some("GitHub."));

        engine.reset();
        engine.config.punctuation.auto_pair_quotes_and_brackets = true;
        engine.process_key(KeyEvent::char_key('I'));
        engine.process_key(KeyEvent::char_key('t'));
        let apos = engine.process_key(KeyEvent::char_key('\''));
        assert_eq!(apos.committed.as_deref(), Some("It'"));
        assert_eq!(engine.take_last_commit_caret_back(), 0);
    }

    #[test]
    fn v080_punctuation_number_unit_and_url_polish() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "个".into(),
                syllables: vec!["ge".into()],
                weight: 500_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "年".into(),
                syllables: vec!["nian".into()],
                weight: 450_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "点".into(),
                syllables: vec!["dian".into()],
                weight: 420_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let mut cfg = ImeConfig::default();
        cfg.mixed_en.english_punct_after_inline_en = true;
        cfg.punctuation.auto_pair_quotes_and_brackets = true;
        let mut engine = PinyinEngineV2::with_layered_dict(Arc::new(layered), cfg);

        // 1. Digit / version / URL pass-through stays half-width (`.` / `:`).
        engine.notify_host_passthrough_char('1');
        engine.notify_host_passthrough_char('2');
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.notify_host_passthrough_char('5');

        engine.reset();
        engine.notify_host_passthrough_char('0');
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.notify_host_passthrough_char('8');
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.notify_host_passthrough_char('0');

        engine.reset();
        engine.set_surrounding_context("https");
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(':'))
                .committed
                .as_deref(),
            Some(":")
        );
        engine.set_surrounding_context("https://github.com");
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('.'))
                .committed
                .as_deref(),
            Some(".")
        );
        engine.notify_host_passthrough_char('8');
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(':'))
                .committed
                .as_deref(),
            Some(":")
        );

        // 2. Paired Chinese punctuation (`""` -> `“”`, `()` -> `（）`, `<>` -> `《》`).
        engine.reset();
        engine.set_surrounding_context("");
        let paired_q = engine.process_key(KeyEvent::char_key('"'));
        assert_eq!(paired_q.committed.as_deref(), Some("“”"));
        assert_eq!(engine.take_last_commit_caret_back(), 1);

        let paired_p = engine.process_key(KeyEvent::char_key('('));
        assert_eq!(paired_p.committed.as_deref(), Some("（）"));
        assert_eq!(engine.take_last_commit_caret_back(), 1);

        let paired_b = engine.process_key(KeyEvent::char_key('<'));
        assert_eq!(paired_b.committed.as_deref(), Some("《》"));
        assert_eq!(engine.take_last_commit_caret_back(), 1);

        // 3. Closing Chinese quote/paren after inline English (`“TactInput”`, `（E2EE）`).
        engine.config.punctuation.auto_pair_quotes_and_brackets = false;
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("“")
        );
        for ch in "TactInput".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('"'))
                .committed
                .as_deref(),
            Some("TactInput”")
        );
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key('('))
                .committed
                .as_deref(),
            Some("（")
        );
        for ch in "E2EE".chars() {
            engine.process_key(KeyEvent::char_key(ch));
        }
        assert_eq!(
            engine
                .process_key(KeyEvent::char_key(')'))
                .committed
                .as_deref(),
            Some("E2EE）")
        );

        // 4. Number + Chinese unit typing (`3ge -> 个`, `8nian -> 年`, `9dian -> 点`).
        for (digit, pinyin, exp_unit) in
            [('3', "ge", "个"), ('8', "nian", "年"), ('9', "dian", "点")]
        {
            engine.reset();
            engine.notify_host_passthrough_char(digit);
            for ch in pinyin.chars() {
                engine.process_key(KeyEvent::char_key(ch));
            }
            let sp = engine.process_key(KeyEvent::simple(KeyCode::Space));
            assert_eq!(sp.committed.as_deref(), Some(exp_unit));
        }
    }
}
