//! Whole-sentence Word Lattice DAG & Viterbi / N-Best Beam Search decoder (`ime-v2.md` §3, §5 Phase B).

use std::collections::HashMap;

use super::config::ImeConfig;
use super::context::SessionContextTracker;
use super::dict_v2::{
    DictLayerKind, LayeredDictionary, LayeredHit, KEY_MASK_INITIALS, KEY_MASK_MIXED_EN,
    KEY_MASK_PINYIN, SYL_MASK_INITIALS,
};
use super::mixed_en::MixedEnResolver;
use super::syllable::SyllableLattice;
use super::user_dict::UserDictStore;
use super::Candidate;

/// Baseline log-normalization anchor (in Q16 units where 1024 == 1.0 nat).
/// Ensures every unigram word log-probability stays strictly negative (`unigram_q16 - WORD_ANCHOR_Q16 < 0`),
/// so multi-syllable words naturally outrank concatenations of unrelated single characters.
const WORD_ANCHOR_Q16: i32 = 12_000;
/// Upper bound on any single-syllable `WordNode` score so personal `user_dict` frequency breaks
/// ties among single-character homophones without ever making `char1 + char2` beat a valid word.
const SINGLE_SYL_MAX_SCORE_Q16: i32 = -3_000;
/// Maximum syllables in a single dictionary phrase lookup.
const MAX_WORD_SYLLABLES: usize = 6;
/// Beam width retained per lattice node during N-Best Viterbi decoding.
const BEAM_WIDTH: usize = 24;
/// Guaranteed minimum distinct surface texts preserved per lattice node before allocating slots
/// to secondary `last_word_id` segmentations.
const MIN_DISTINCT_TEXTS_PER_BEAM: usize = 16;
/// Maximum distinct `(text, last_word_id)` paths kept for the same surface string per lattice node.
const MAX_BEAMS_PER_TEXT: usize = 2;
/// Maximum distinct 1-edit fuzzy-mutated phrase variants checked per `(end, syllable_count)`.
const MAX_SINGLE_FUZZY_PER_SPAN: usize = 12;
/// Maximum distinct 2-edit fuzzy-mutated phrase variants checked per `(end, syllable_count)`.
const MAX_DOUBLE_FUZZY_PER_SPAN: usize = 6;
/// Deep single-syllable homophone limit for standalone 1-syllable queries and primary first-syllable partial locking.
const SINGLE_SYL_CANDIDATE_LIMIT: usize = 160;
/// Single-syllable homophone limit for valid secondary first-syllable interpretations (e.g. `fan` in `fangan`).
const SECONDARY_FIRST_SYL_LIMIT: usize = 48;
/// Diverse multi-syllable partial-prefix word budget in Stage 3f.
const PARTIAL_MULTI_WORD_LIMIT: usize = 24;
/// Maximum 1-edit fuzzy first-syllable edges expanded in Stage 3f.
const MAX_FUZZY_FIRST_SYL_EDGES: usize = 4;

/// Decoded candidate produced by [`SentenceDecoder`] including byte-consumption metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedCandidate {
    pub candidate: Candidate,
    /// Number of bytes consumed from `raw_preedit` (allows partial-prefix segment locking).
    pub consumed_raw_bytes: usize,
    /// Number of clean (non-apostrophe) bytes consumed.
    pub consumed_clean_bytes: usize,
    /// Space-delimited syllable key for user-dictionary recording.
    pub syllables: String,
    /// Combined decoder score (higher is better).
    pub score: i32,
    pub is_english: bool,
    /// True when matched purely via dictionary `KEY_MASK_INITIALS` without full syllable metadata.
    pub is_initials: bool,
    /// 1-based `BaseZh` trailing `word_id` for continuation bigram scoring (`0` if non-BaseZh).
    pub tail_word_id: u32,
}

#[derive(Debug, Clone)]
struct WordNode {
    end: usize,
    word_id: u32,
    text: String,
    syllables: String,
    score: i32,
    is_fuzzy: bool,
}

/// Borrowed contextual state passed into [`SentenceDecoder::decode_with_context`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DecodeContext<'a> {
    pub prev_word_id: u32,
    pub prev_word_id_alt: u32,
    pub prev_cjk_text: &'a str,
    pub surrounding_text: &'a str,
    pub surrounding_raw: &'a str,
    pub session_cache: Option<&'a SessionContextTracker>,
    pub topic_layer_boosts: &'a [i32],
}

#[derive(Debug, Clone)]
struct BeamState {
    score: i32,
    last_word_id: u32,
    last_word_text: String,
    text: String,
    syllables: String,
    /// True if every word in this path is an exact (non-fuzzy) match.
    exact_only: bool,
}

/// Pure-Rust N-Best Viterbi / Beam Search sentence decoder over [`LayeredDictionary`] + [`UserDictStore`].
pub struct SentenceDecoder;

impl SentenceDecoder {
    /// Decode `raw_preedit` into ranked [`DecodedCandidate`]s (whole-sentence hypotheses,
    /// exact words, English dual-track candidates, abbreviations, and prefix completions).
    pub fn decode(
        raw_preedit: &str,
        dict: &LayeredDictionary,
        user_dict: &UserDictStore,
        config: &ImeConfig,
        now_ms: u64,
    ) -> (Vec<DecodedCandidate>, String) {
        Self::decode_with_context(
            raw_preedit,
            dict,
            user_dict,
            config,
            now_ms,
            DecodeContext::default(),
        )
    }

    /// Decode `raw_preedit` conditioned on a preceding `BaseZh` `prev_word_id` (`0` for cold start),
    /// propagating continuation bigram probability across locked segments and consecutive commits.
    pub fn decode_with_prev_word(
        raw_preedit: &str,
        dict: &LayeredDictionary,
        user_dict: &UserDictStore,
        config: &ImeConfig,
        now_ms: u64,
        prev_word_id: u32,
    ) -> (Vec<DecodedCandidate>, String) {
        Self::decode_with_context(
            raw_preedit,
            dict,
            user_dict,
            config,
            now_ms,
            DecodeContext {
                prev_word_id,
                ..DecodeContext::default()
            },
        )
    }

    /// Decode `raw_preedit` conditioned on surrounding text, personal context bigrams,
    /// session Cache LM recency, and dynamic topic-pack affinity.
    pub fn decode_with_context(
        raw_preedit: &str,
        dict: &LayeredDictionary,
        user_dict: &UserDictStore,
        config: &ImeConfig,
        now_ms: u64,
        ctx: DecodeContext<'_>,
    ) -> (Vec<DecodedCandidate>, String) {
        Self::decode_with_context_internal(
            raw_preedit,
            dict,
            user_dict,
            config,
            now_ms,
            ctx,
            true,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_with_context_internal(
        raw_preedit: &str,
        dict: &LayeredDictionary,
        user_dict: &UserDictStore,
        config: &ImeConfig,
        now_ms: u64,
        ctx: DecodeContext<'_>,
        allow_mixed_split: bool,
        allow_typo_repair: bool,
    ) -> (Vec<DecodedCandidate>, String) {
        if raw_preedit.is_empty() {
            return (Vec::new(), String::new());
        }

        let prev_word_id = ctx.prev_word_id;
        let ctx_enabled = config.contextual_prediction;
        let lattice = SyllableLattice::build(raw_preedit, &config.fuzzy);
        let display_segs = lattice.best_display_segments(raw_preedit);
        let mut segmented_preedit = display_segs.join("'");
        let n = lattice.clean.len();
        if n == 0 {
            return (Vec::new(), segmented_preedit);
        }

        // 1. Build Word Lattice DAG across `0..n`.
        let word_nodes_from = build_word_lattice(&lattice, dict, user_dict, config, now_ms, &ctx);

        // 2. Run N-Best Beam Search over `0..=n` (deferred String materialization; tracking longest reachable pos).
        #[derive(Clone, Copy)]
        struct PendingBeam {
            score: i32,
            exact_only: bool,
            last_word_id: u32,
            prev_pos: u16,
            prev_beam_idx: u16,
            node_idx: u16,
        }
        #[derive(Clone, Copy, Default)]
        struct BgCacheSlot {
            key: u64,
            bonus: i32,
            valid: bool,
        }

        let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); n + 1];
        let mut pending_beams: Vec<Vec<PendingBeam>> = vec![Vec::new(); n + 1];
        beams[0].push(BeamState {
            score: 0,
            last_word_id: prev_word_id,
            last_word_text: if ctx_enabled {
                ctx.prev_cjk_text.to_string()
            } else {
                String::new()
            },
            text: String::new(),
            syllables: String::new(),
            exact_only: true,
        });

        let (beam_width, min_distinct) = if n > 24 {
            (18usize, 12usize)
        } else {
            (BEAM_WIDTH, MIN_DISTINCT_TEXTS_PER_BEAM)
        };
        let mut bg_cache = [BgCacheSlot::default(); 256];
        let mut scratch_text = String::with_capacity(64);
        let mut longest_reached = 0usize;

        for pos in 0..n {
            if pos > 0 && !pending_beams[pos].is_empty() {
                let pending = std::mem::take(&mut pending_beams[pos]);
                beams[pos] = materialize_pruned_beams(
                    pending,
                    &beams,
                    &word_nodes_from,
                    &mut scratch_text,
                    beam_width,
                    min_distinct,
                );
            }
            if beams[pos].is_empty() {
                continue;
            }
            longest_reached = longest_reached.max(pos);
            let nodes = &word_nodes_from[pos];
            let has_user_bg = ctx_enabled && user_dict.bigram_count() > 0;

            for (beam_idx, beam) in beams[pos].iter().enumerate() {
                for (node_idx, node) in nodes.iter().enumerate() {
                    let static_bg = if beam.last_word_id != 0 && node.word_id != 0 {
                        let key = ((beam.last_word_id as u64) << 32) | (node.word_id as u64);
                        let slot_idx =
                            ((key ^ (key >> 17) ^ (key >> 33)) as usize) & (bg_cache.len() - 1);
                        let slot = bg_cache[slot_idx];
                        let primary_bg = if slot.valid && slot.key == key {
                            slot.bonus
                        } else {
                            let val = dict
                                .lookup_bigram(beam.last_word_id, node.word_id)
                                .map(|b| ((b as i32) * 5) / 4)
                                .unwrap_or(0);
                            bg_cache[slot_idx] = BgCacheSlot {
                                key,
                                bonus: val,
                                valid: true,
                            };
                            val
                        };
                        if pos == 0 && ctx.prev_word_id_alt != 0 {
                            let alt_bg = dict
                                .lookup_bigram(ctx.prev_word_id_alt, node.word_id)
                                .map(|b| (((b as i32) * 5) / 4 * 3) / 4)
                                .unwrap_or(0);
                            primary_bg.max(alt_bg)
                        } else {
                            primary_bg
                        }
                    } else if pos == 0 && ctx.prev_word_id_alt != 0 && node.word_id != 0 {
                        dict.lookup_bigram(ctx.prev_word_id_alt, node.word_id)
                            .map(|b| (((b as i32) * 5) / 4 * 3) / 4)
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let personal_bg = if has_user_bg && !beam.last_word_text.is_empty() {
                        user_dict.bigram_boost_for_context(&beam.last_word_text, &node.text, now_ms)
                    } else {
                        0
                    };
                    let bigram_bonus = (static_bg + personal_bg).clamp(0, 5_200);
                    let next_score = beam.score + node.score + bigram_bonus;
                    pending_beams[node.end].push(PendingBeam {
                        score: next_score,
                        exact_only: beam.exact_only && !node.is_fuzzy,
                        last_word_id: node.word_id,
                        prev_pos: pos as u16,
                        prev_beam_idx: beam_idx as u16,
                        node_idx: node_idx as u16,
                    });
                }
            }
        }
        if !pending_beams[n].is_empty() {
            let pending = std::mem::take(&mut pending_beams[n]);
            beams[n] = materialize_top_distinct_beams(
                pending,
                &beams,
                &word_nodes_from,
                &mut scratch_text,
                12,
            );
            if !beams[n].is_empty() {
                longest_reached = n;
            }
        }

        fn build_pending_beam_state(
            cand: &PendingBeam,
            beams: &[Vec<BeamState>],
            word_nodes_from: &[Vec<WordNode>],
        ) -> BeamState {
            let prev = &beams[cand.prev_pos as usize][cand.prev_beam_idx as usize];
            let node = &word_nodes_from[cand.prev_pos as usize][cand.node_idx as usize];
            let mut next_text = String::with_capacity(prev.text.len() + node.text.len());
            next_text.push_str(&prev.text);
            next_text.push_str(&node.text);
            let next_syls = if prev.syllables.is_empty() {
                node.syllables.clone()
            } else {
                let mut s = String::with_capacity(prev.syllables.len() + 1 + node.syllables.len());
                s.push_str(&prev.syllables);
                s.push(' ');
                s.push_str(&node.syllables);
                s
            };
            BeamState {
                score: cand.score,
                last_word_id: node.word_id,
                last_word_text: node.text.clone(),
                text: next_text,
                syllables: next_syls,
                exact_only: cand.exact_only,
            }
        }

        fn materialize_pruned_beams(
            mut pending: Vec<PendingBeam>,
            beams: &[Vec<BeamState>],
            word_nodes_from: &[Vec<WordNode>],
            scratch_text: &mut String,
            beam_width: usize,
            min_distinct: usize,
        ) -> Vec<BeamState> {
            if pending.is_empty() {
                return Vec::new();
            }
            pending.sort_unstable_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| b.exact_only.cmp(&a.exact_only))
                    .then_with(|| a.last_word_id.cmp(&b.last_word_id))
            });
            if pending.len() == 1 {
                return vec![build_pending_beam_state(
                    &pending[0],
                    beams,
                    word_nodes_from,
                )];
            }

            let min_distinct = min_distinct.min(beam_width);
            let max_overflow = beam_width.saturating_sub(min_distinct);
            let mut primary: Vec<BeamState> = Vec::with_capacity(min_distinct);
            let mut overflow: Vec<BeamState> = Vec::with_capacity(beam_width);

            for cand in &pending {
                let prev = &beams[cand.prev_pos as usize][cand.prev_beam_idx as usize];
                let node = &word_nodes_from[cand.prev_pos as usize][cand.node_idx as usize];
                scratch_text.clear();
                scratch_text.push_str(&prev.text);
                scratch_text.push_str(&node.text);

                let mut seen_same_text = 0usize;
                let mut dup_pair = false;
                for existing in primary.iter().chain(overflow.iter()) {
                    if existing.text == *scratch_text {
                        seen_same_text += 1;
                        if existing.last_word_id == cand.last_word_id {
                            dup_pair = true;
                            break;
                        }
                    }
                }
                if dup_pair || seen_same_text >= MAX_BEAMS_PER_TEXT {
                    continue;
                }
                if seen_same_text == 0 && primary.len() < min_distinct {
                    primary.push(build_pending_beam_state(cand, beams, word_nodes_from));
                } else if overflow.len() < beam_width {
                    overflow.push(build_pending_beam_state(cand, beams, word_nodes_from));
                }
                if primary.len() >= min_distinct && overflow.len() >= max_overflow {
                    break;
                }
            }

            let rem = beam_width.saturating_sub(primary.len());
            primary.extend(overflow.into_iter().take(rem));
            primary.sort_by(cmp_beam_state);
            primary
        }

        fn materialize_top_distinct_beams(
            mut pending: Vec<PendingBeam>,
            beams: &[Vec<BeamState>],
            word_nodes_from: &[Vec<WordNode>],
            scratch_text: &mut String,
            limit: usize,
        ) -> Vec<BeamState> {
            pending.sort_unstable_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| b.exact_only.cmp(&a.exact_only))
                    .then_with(|| a.last_word_id.cmp(&b.last_word_id))
            });
            let mut out: Vec<BeamState> = Vec::with_capacity(limit);
            for cand in &pending {
                let prev = &beams[cand.prev_pos as usize][cand.prev_beam_idx as usize];
                let node = &word_nodes_from[cand.prev_pos as usize][cand.node_idx as usize];
                scratch_text.clear();
                scratch_text.push_str(&prev.text);
                scratch_text.push_str(&node.text);
                if !out.iter().any(|b| b.text == *scratch_text) {
                    out.push(build_pending_beam_state(cand, beams, word_nodes_from));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            out
        }

        // 3. Collect and rank Chinese candidates (N-Best sentences + exact full phrases + prefixes).
        let mut zh_candidates: Vec<DecodedCandidate> = Vec::new();
        let mut seen_texts: HashMap<String, usize> = HashMap::new();

        fn push_decoded_cand(
            cand: DecodedCandidate,
            zh_candidates: &mut Vec<DecodedCandidate>,
            seen_texts: &mut HashMap<String, usize>,
        ) {
            if let Some(&existing_idx) = seen_texts.get(&cand.candidate.text) {
                if cand.score > zh_candidates[existing_idx].score {
                    zh_candidates[existing_idx] = cand;
                }
            } else {
                seen_texts.insert(cand.candidate.text.clone(), zh_candidates.len());
                zh_candidates.push(cand);
            }
        }

        // 3a + 3b + 3b+. Full-span N-Best sentences, direct full words, and mixed ZH-EN entries,
        // sorted together by score descending so calibrated scores (e.g. `3b+` Mixed-EN) take precedence.
        let has_full_beam = !beams[n].is_empty();
        let full_len_offset = (n as i32) * 1_800;
        let mut full_span_batch: Vec<DecodedCandidate> = Vec::new();

        // 3a. Full-span N-Best sentence hypotheses
        if has_full_beam {
            let top_full = dedup_beams_by_text(std::mem::take(&mut beams[n]), 12);
            for beam in top_full {
                let syl_str = beam.syllables;
                let score = beam.score + 20_000 + full_len_offset;
                let weight = score_to_display_weight(score);
                full_span_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: beam.text,
                        pinyin: syl_str.clone(),
                        comment: None,
                        weight,
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: syl_str,
                    score,
                    is_english: false,
                    is_initials: false,
                    tail_word_id: beam.last_word_id,
                });
            }
        }

        // 3b. Direct single-word exact nodes starting at 0 spanning full `0..n`
        let mut full_words: Vec<(&WordNode, i32)> = word_nodes_from[0]
            .iter()
            .filter(|w| w.end == n)
            .map(|w| {
                let bg = combined_bigram_bonus_with_alt(
                    dict,
                    user_dict,
                    prev_word_id,
                    ctx.prev_word_id_alt,
                    ctx.prev_cjk_text,
                    w.word_id,
                    &w.text,
                    now_ms,
                    ctx_enabled,
                );
                (w, w.score + bg + 19_500 + full_len_offset)
            })
            .collect();
        full_words.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.is_fuzzy.cmp(&b.0.is_fuzzy))
                .then_with(|| a.0.text.cmp(&b.0.text))
        });
        let has_single_syl_full = word_nodes_from[0]
            .iter()
            .any(|w| w.end == n && !w.syllables.contains(' '));
        let full_words_limit = if has_single_syl_full {
            SINGLE_SYL_CANDIDATE_LIMIT
        } else if n <= 6 {
            48
        } else {
            24
        };
        for (w, score) in full_words.into_iter().take(full_words_limit) {
            full_span_batch.push(DecodedCandidate {
                candidate: Candidate {
                    text: w.text.clone(),
                    pinyin: w.syllables.clone(),
                    comment: None,
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: raw_preedit.len(),
                consumed_clean_bytes: n,
                syllables: w.syllables.clone(),
                score,
                is_english: false,
                is_initials: false,
                tail_word_id: w.word_id,
            });
        }

        // 3b+. Exact mixed Chinese-English entries (e.g., `cyuyan` -> `C语言`, `upan` -> `U盘`, `ipdizhi` -> `IP地址`, `5g` -> `5G`).
        let has_ascii_digits = raw_preedit.bytes().any(|b| b.is_ascii_digit());
        let alnum_clean: String = if has_ascii_digits {
            raw_preedit
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_lowercase())
                .collect()
        } else {
            String::new()
        };
        if config.mixed_en.enabled {
            let mixed_key = if has_ascii_digits {
                alnum_clean.as_str()
            } else {
                lattice.clean.as_str()
            };
            for hit in dict.lookup_zh_exact(mixed_key, 0, false, 8) {
                if (hit.posting.key_mask & KEY_MASK_MIXED_EN) != 0
                    && hit.posting.syl_boundary_mask != SYL_MASK_INITIALS
                {
                    let score = hit.effective_unigram_q16 + 21_000 + full_len_offset;
                    full_span_batch.push(DecodedCandidate {
                        candidate: Candidate {
                            text: hit.posting.text.to_string(),
                            pinyin: mixed_key.to_string(),
                            comment: Some("中英".to_string()),
                            weight: score_to_display_weight(score),
                        },
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: mixed_key.to_string(),
                        score,
                        is_english: false,
                        is_initials: false,
                        tail_word_id: base_zh_word_id(&hit),
                    });
                }
            }
        }

        full_span_batch.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.candidate.text.cmp(&b.candidate.text))
        });
        for cand in full_span_batch {
            push_decoded_cand(cand, &mut zh_candidates, &mut seen_texts);
        }

        // 3d + 3c. Abbreviated initials and mid-syllable prefix completions, sorted by score descending
        // so user-learned prefixes/initials and higher-weighted topic packs rank properly.
        let mut abbr_prefix_batch: Vec<DecodedCandidate> = Vec::new();
        let has_apostrophe = raw_preedit.contains('\'');
        let apostrophe_segs: Vec<String> = if has_apostrophe {
            raw_preedit
                .split('\'')
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let lower = s
                        .chars()
                        .filter(|c| c.is_ascii_alphabetic())
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<String>();
                    super::syllable::canonicalize_for_lattice(&lower, &config.fuzzy)
                        .map(str::to_string)
                        .or_else(|| {
                            if config.fuzzy.u_v {
                                super::syllable::map_jqxy_v_prefix(&lower)
                            } else {
                                None
                            }
                        })
                        .unwrap_or(lower)
                })
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        let all_single_char_segs =
            !apostrophe_segs.is_empty() && apostrophe_segs.iter().all(|s| s.len() == 1);

        // 3d-1. Pure abbreviated initials (`nh` -> `你好`, `srf` -> `输入法`, `n'h` / `z'g`),
        // including collision keys (`fa`, `oe`, `ea`) and digraphs (`zhg`, `shm`, `shj`).
        if (2..=6).contains(&n) && (!has_apostrophe || all_single_char_segs) {
            let is_pinyin_collision = has_full_beam && lattice.has_complete_parse;
            let is_single_syl_exact = is_pinyin_collision
                && word_nodes_from[0]
                    .iter()
                    .any(|w| w.end == n && !w.syllables.contains(' '));
            let collision_penalty = if is_single_syl_exact {
                -5_000
            } else if is_pinyin_collision {
                -4_500
            } else {
                0
            };
            for u in user_dict.lookup_initials(&lattice.clean, now_ms) {
                let score = u.effective_boost_q16(now_ms) + 15_000 + collision_penalty;
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: u.text.clone(),
                        pinyin: u.syllables.clone(),
                        comment: Some(u.syllables.clone()),
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: u.syllables.clone(),
                    score,
                    is_english: false,
                    is_initials: true,
                    tail_word_id: 0,
                });
            }
            for hit in dict.lookup_zh_initials(&lattice.clean, 16) {
                let rare_compound_penalty = if hit.posting.unigram_q16 < 2_150 {
                    -((2_150 - hit.posting.unigram_q16 as i32) * 3)
                } else {
                    0
                };
                let ctx_boost = contextual_node_boost(
                    hit.layer_index,
                    hit.posting.text,
                    false,
                    &ctx,
                    now_ms,
                    ctx_enabled,
                );
                let bg = combined_bigram_bonus_with_alt(
                    dict,
                    user_dict,
                    prev_word_id,
                    ctx.prev_word_id_alt,
                    ctx.prev_cjk_text,
                    hit.base_zh_word_id,
                    hit.posting.text,
                    now_ms,
                    ctx_enabled,
                );
                let score = hit.effective_unigram_q16
                    + 14_500
                    + collision_penalty
                    + rare_compound_penalty
                    + ctx_boost
                    + bg;
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: hit.posting.text.to_string(),
                        pinyin: lattice.clean.clone(),
                        comment: None,
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: lattice.clean.clone(),
                    score,
                    is_english: false,
                    is_initials: true,
                    tail_word_id: base_zh_word_id(&hit),
                });
            }
            // Two-word un-apostrophed 简拼 split (`wmks` -> `我们开始`, `jttq` -> `今天天气`)
            // when `(4..=6).contains(&n)` has no full-pinyin parse.
            if !has_full_beam && (4..=6).contains(&n) && !has_apostrophe {
                for split in 2..=(n - 2) {
                    let left_hits = dict.lookup_zh_initials(&lattice.clean[..split], 4);
                    let right_hits = dict.lookup_zh_initials(&lattice.clean[split..], 4);
                    for l_hit in &left_hits {
                        if l_hit.posting.unigram_q16 < 2_150 {
                            continue;
                        }
                        let left_bg = combined_bigram_bonus_with_alt(
                            dict,
                            user_dict,
                            prev_word_id,
                            ctx.prev_word_id_alt,
                            ctx.prev_cjk_text,
                            l_hit.base_zh_word_id,
                            l_hit.posting.text,
                            now_ms,
                            ctx_enabled,
                        );
                        for r_hit in &right_hits {
                            if r_hit.posting.unigram_q16 < 2_150 {
                                continue;
                            }
                            let bigram_bonus = combined_bigram_bonus(
                                dict,
                                user_dict,
                                l_hit.base_zh_word_id,
                                l_hit.posting.text,
                                r_hit.base_zh_word_id,
                                r_hit.posting.text,
                                now_ms,
                                ctx_enabled,
                            );
                            let l_ctx = contextual_node_boost(
                                l_hit.layer_index,
                                l_hit.posting.text,
                                false,
                                &ctx,
                                now_ms,
                                ctx_enabled,
                            );
                            let r_ctx = contextual_node_boost(
                                r_hit.layer_index,
                                r_hit.posting.text,
                                false,
                                &ctx,
                                now_ms,
                                ctx_enabled,
                            );
                            let score = (l_hit.effective_unigram_q16 + r_hit.effective_unigram_q16)
                                / 2
                                + 12_500
                                + l_ctx
                                + r_ctx
                                + left_bg
                                + bigram_bonus
                                - 1_200;
                            let combined_text =
                                format!("{}{}", l_hit.posting.text, r_hit.posting.text);
                            let combined_syl =
                                format!("{} {}", &lattice.clean[..split], &lattice.clean[split..]);
                            abbr_prefix_batch.push(DecodedCandidate {
                                candidate: Candidate {
                                    text: combined_text,
                                    pinyin: combined_syl.clone(),
                                    comment: None,
                                    weight: score_to_display_weight(score),
                                },
                                consumed_raw_bytes: raw_preedit.len(),
                                consumed_clean_bytes: n,
                                syllables: combined_syl,
                                score,
                                is_english: false,
                                is_initials: true,
                                tail_word_id: base_zh_word_id(r_hit),
                            });
                        }
                    }
                }
            }
        }

        // 3d-2. Mixed apostrophe abbreviations (`chuang'z`, `fan'g`, `z'g`, `zhuan'j's`) across
        // any length `2..=16`, enforcing syllable boundaries (`syl_boundary_mask`) and querying `user_dict`.
        let ends_with_lonely_vowel = apostrophe_segs
            .last()
            .is_some_and(|s| matches!(s.as_str(), "a" | "e" | "o"));
        if apostrophe_segs.len() >= 2
            && (2..=16).contains(&n)
            && (!has_full_beam || !lattice.has_complete_parse || ends_with_lonely_vowel)
        {
            let seg_refs: Vec<&str> = apostrophe_segs.iter().map(String::as_str).collect();
            let lonely_vowel_bonus = if ends_with_lonely_vowel {
                (n as i32) * 1_800 - 1_500
            } else {
                0
            };
            for u in user_dict.lookup_mixed_prefix(&seg_refs, 12, now_ms) {
                let is_single_syl = !u.syllables.contains(' ');
                let exact_all_user = !is_single_syl
                    && u.syllables.split_whitespace().count() == seg_refs.len()
                    && u.syllables
                        .split_whitespace()
                        .zip(seg_refs.iter())
                        .all(|(a, b)| a == *b);
                let eff_lonely_bonus = if ends_with_lonely_vowel {
                    if exact_all_user {
                        lonely_vowel_bonus + 16_000
                    } else {
                        lonely_vowel_bonus
                    }
                } else {
                    0
                };
                let boost = u.effective_boost_q16(now_ms);
                let score = if is_single_syl {
                    4_800 + (boost / 8).clamp(0, 1_400) + eff_lonely_bonus
                } else {
                    boost + 15_500 + eff_lonely_bonus
                };
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: u.text.clone(),
                        pinyin: u.syllables.clone(),
                        comment: Some(u.syllables.clone()),
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: u.syllables.clone(),
                    score,
                    is_english: false,
                    is_initials: false,
                    tail_word_id: 0,
                });
            }
            for (code, hit, quality) in
                lookup_zh_mixed_apostrophe_uv(dict, &seg_refs, config.fuzzy.u_v, 24)
            {
                let rare_compound_penalty = if hit.posting.syl_boundary_mask != 0
                    && (hit.posting.unigram_q16 as i32) < 2_600
                {
                    -((2_600 - hit.posting.unigram_q16 as i32) * 3)
                } else {
                    0
                };
                let exact_all_segs = ends_with_lonely_vowel && rare_compound_penalty == 0 && {
                    let formatted = format_code_syllables(code, hit.posting.syl_boundary_mask);
                    let mut parts = formatted.split(' ');
                    seg_refs.iter().all(|s| parts.next() == Some(*s)) && parts.next().is_none()
                };
                let eff_lonely_bonus = if ends_with_lonely_vowel {
                    if exact_all_segs {
                        lonely_vowel_bonus + 16_000
                    } else {
                        lonely_vowel_bonus
                    }
                } else {
                    0
                };
                let ctx_boost = contextual_node_boost(
                    hit.layer_index,
                    hit.posting.text,
                    hit.posting.syl_boundary_mask == 0,
                    &ctx,
                    now_ms,
                    ctx_enabled,
                );
                let bg = combined_bigram_bonus_with_alt(
                    dict,
                    user_dict,
                    prev_word_id,
                    ctx.prev_word_id_alt,
                    ctx.prev_cjk_text,
                    hit.base_zh_word_id,
                    hit.posting.text,
                    now_ms,
                    ctx_enabled,
                );
                let score = hit.effective_unigram_q16
                    + 14_000
                    + rare_compound_penalty
                    + (quality as i32) * 400
                    + eff_lonely_bonus
                    + ctx_boost
                    + bg;
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: hit.posting.text.to_string(),
                        pinyin: code.to_string(),
                        comment: Some(code.to_string()),
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: code.to_string(),
                    score,
                    is_english: false,
                    is_initials: false,
                    tail_word_id: base_zh_word_id(&hit),
                });
            }

            // Two-word apostrophe split for 4..=8 segment queries (`wo'm'k's`, `jin't't'q`, `ni'h's'j`)
            // when neither a full sentence parse nor a single 4-char lexicon entry covers the whole query.
            if !has_full_beam && (4..=8).contains(&seg_refs.len()) {
                for split in 2..=(seg_refs.len() - 2) {
                    let left_hits = lookup_zh_mixed_apostrophe_uv(
                        dict,
                        &seg_refs[..split],
                        config.fuzzy.u_v,
                        4,
                    );
                    let right_hits = lookup_zh_mixed_apostrophe_uv(
                        dict,
                        &seg_refs[split..],
                        config.fuzzy.u_v,
                        4,
                    );
                    for (l_code, l_hit, l_q) in &left_hits {
                        let left_bg = combined_bigram_bonus_with_alt(
                            dict,
                            user_dict,
                            prev_word_id,
                            ctx.prev_word_id_alt,
                            ctx.prev_cjk_text,
                            l_hit.base_zh_word_id,
                            l_hit.posting.text,
                            now_ms,
                            ctx_enabled,
                        );
                        for (r_code, r_hit, r_q) in &right_hits {
                            let bigram_bonus = combined_bigram_bonus(
                                dict,
                                user_dict,
                                l_hit.base_zh_word_id,
                                l_hit.posting.text,
                                r_hit.base_zh_word_id,
                                r_hit.posting.text,
                                now_ms,
                                ctx_enabled,
                            );
                            let l_ctx = contextual_node_boost(
                                l_hit.layer_index,
                                l_hit.posting.text,
                                false,
                                &ctx,
                                now_ms,
                                ctx_enabled,
                            );
                            let r_ctx = contextual_node_boost(
                                r_hit.layer_index,
                                r_hit.posting.text,
                                false,
                                &ctx,
                                now_ms,
                                ctx_enabled,
                            );
                            let score = (l_hit.effective_unigram_q16 + r_hit.effective_unigram_q16)
                                / 2
                                + 12_500
                                + ((*l_q + *r_q) as i32) * 250
                                + l_ctx
                                + r_ctx
                                + left_bg
                                + bigram_bonus
                                - 800;
                            let combined_text =
                                format!("{}{}", l_hit.posting.text, r_hit.posting.text);
                            let combined_code = format!("{l_code} {r_code}");
                            abbr_prefix_batch.push(DecodedCandidate {
                                candidate: Candidate {
                                    text: combined_text,
                                    pinyin: combined_code.clone(),
                                    comment: Some(combined_code.clone()),
                                    weight: score_to_display_weight(score),
                                },
                                consumed_raw_bytes: raw_preedit.len(),
                                consumed_clean_bytes: n,
                                syllables: combined_code,
                                score,
                                is_english: false,
                                is_initials: false,
                                tail_word_id: base_zh_word_id(r_hit),
                            });
                        }
                    }
                }
            }
        }

        // 3c. Prefix completion when input ends mid-syllable (e.g., `nih` -> `你好`, `shuruf` -> `输入法`,
        // `yva` -> `原/元`, `lued` -> `掠夺`, `tianan'm` -> `天安门`).
        let unsplit_jqxy_va_tail = lattice.has_unsplit_jqxy_va_tail(config.fuzzy.u_v);
        let has_apostrophe_segs = apostrophe_segs.len() >= 2;
        if has_full_beam && !unsplit_jqxy_va_tail && !has_apostrophe_segs && (6..=14).contains(&n) {
            let has_any_exact_full_word =
                word_nodes_from[0].iter().any(|w| w.end == n && !w.is_fuzzy);
            if !has_any_exact_full_word {
                for (code, hit) in dict.lookup_zh_prefix(&lattice.clean, false, 6) {
                    if !is_pure_initials_hit(&hit)
                        && hit.posting.syl_boundary_mask.count_ones() >= 2
                        && hit.posting.unigram_q16 >= 5_600
                        && code.len() <= n + 2
                    {
                        let extra_pen = (code.len().saturating_sub(n) as i32) * 400;
                        let score =
                            hit.effective_unigram_q16 - extra_pen + 5_500 + (n as i32) * 1_600;
                        let syls = format_code_syllables(code, hit.posting.syl_boundary_mask);
                        abbr_prefix_batch.push(DecodedCandidate {
                            candidate: Candidate {
                                text: hit.posting.text.to_string(),
                                pinyin: syls.clone(),
                                comment: Some(code.to_string()),
                                weight: score_to_display_weight(score),
                            },
                            consumed_raw_bytes: raw_preedit.len(),
                            consumed_clean_bytes: n,
                            syllables: syls,
                            score,
                            is_english: false,
                            is_initials: false,
                            tail_word_id: base_zh_word_id(&hit),
                        });
                    }
                }
            }
        }
        if !has_full_beam || unsplit_jqxy_va_tail {
            let uv_queries = lattice.uv_prefix_queries(config.fuzzy.u_v);
            let prefix_fetch_limit = if n == 1 {
                64
            } else if prev_word_id != 0 || !ctx.prev_cjk_text.is_empty() {
                24
            } else {
                16
            };
            let extra_char_pen = if n == 1 { 75 } else { 150 };
            let mut prefix_items: Vec<(String, i32, LayeredHit<'_>)> = Vec::new();
            for (code, hit) in dict.lookup_zh_prefix(&lattice.clean, false, prefix_fetch_limit) {
                if !is_pure_initials_hit(&hit)
                    && (!has_apostrophe_segs
                        || hard_breaks_respect_code(
                            &lattice.hard_breaks,
                            code,
                            hit.posting.syl_boundary_mask,
                        ))
                {
                    let extra_pen = (code.len().saturating_sub(n) as i32) * extra_char_pen;
                    let ctx_boost = contextual_node_boost(
                        hit.layer_index,
                        hit.posting.text,
                        hit.posting.syl_boundary_mask == 0,
                        &ctx,
                        now_ms,
                        ctx_enabled,
                    );
                    let bg = combined_bigram_bonus(
                        dict,
                        user_dict,
                        prev_word_id,
                        ctx.prev_cjk_text,
                        hit.base_zh_word_id,
                        hit.posting.text,
                        now_ms,
                        ctx_enabled,
                    );
                    let base_3c = if hit.posting.syl_boundary_mask == 0 {
                        if n == 1 {
                            10_500
                        } else {
                            8_000
                        }
                    } else if n == 1 {
                        4_000
                    } else {
                        12_000
                    };
                    let score = hit.effective_unigram_q16 - extra_pen + base_3c + ctx_boost + bg;
                    prefix_items.push((code.to_string(), score, hit));
                }
            }
            for uv_q in &uv_queries {
                let uv_len = uv_q.len();
                let uv_bonus = if unsplit_jqxy_va_tail { 16_000 } else { 12_000 };
                for (code, hit) in dict.lookup_zh_prefix(uv_q, false, prefix_fetch_limit) {
                    if !is_pure_initials_hit(&hit)
                        && (!has_apostrophe_segs
                            || hard_breaks_respect_code(
                                &lattice.hard_breaks,
                                code,
                                hit.posting.syl_boundary_mask,
                            ))
                    {
                        let extra_pen = (code.len().saturating_sub(uv_len) as i32) * 150;
                        let ctx_boost = contextual_node_boost(
                            hit.layer_index,
                            hit.posting.text,
                            hit.posting.syl_boundary_mask == 0,
                            &ctx,
                            now_ms,
                            ctx_enabled,
                        );
                        let bg = combined_bigram_bonus(
                            dict,
                            user_dict,
                            prev_word_id,
                            ctx.prev_cjk_text,
                            hit.base_zh_word_id,
                            hit.posting.text,
                            now_ms,
                            ctx_enabled,
                        );
                        let score =
                            hit.effective_unigram_q16 - extra_pen + uv_bonus + ctx_boost + bg;
                        prefix_items.push((code.to_string(), score, hit));
                    }
                }
            }
            if config.fuzzy.enabled && !has_full_beam {
                for (fz_q, fz_pen) in
                    fuzzy_prefix_variants(&lattice.clean, Some(&lattice), &config.fuzzy, 4)
                {
                    let fz_len = fz_q.len();
                    for (code, hit) in dict.lookup_zh_prefix(&fz_q, true, 6) {
                        if !is_pure_initials_hit(&hit)
                            && (!has_apostrophe_segs
                                || hard_breaks_respect_code(
                                    &lattice.hard_breaks,
                                    code,
                                    hit.posting.syl_boundary_mask,
                                ))
                        {
                            let extra_pen = (code.len().saturating_sub(fz_len) as i32) * 150;
                            let ctx_boost = contextual_node_boost(
                                hit.layer_index,
                                hit.posting.text,
                                hit.posting.syl_boundary_mask == 0,
                                &ctx,
                                now_ms,
                                ctx_enabled,
                            );
                            let bg = combined_bigram_bonus(
                                dict,
                                user_dict,
                                prev_word_id,
                                ctx.prev_cjk_text,
                                hit.base_zh_word_id,
                                hit.posting.text,
                                now_ms,
                                ctx_enabled,
                            );
                            let base_3c = if hit.posting.syl_boundary_mask == 0 {
                                8_000
                            } else {
                                12_000
                            };
                            let score = hit.effective_unigram_q16 - extra_pen
                                + base_3c
                                + fz_pen
                                + ctx_boost
                                + bg;
                            prefix_items.push((code.to_string(), score, hit));
                        }
                    }
                }
            }
            prefix_items.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| a.0.len().cmp(&b.0.len()))
                    .then_with(|| a.2.posting.text.cmp(b.2.posting.text))
            });
            let keep_count = if n == 1 { 16 } else { 12 };
            let mut dedup_3c: Vec<(String, i32, LayeredHit<'_>)> = Vec::with_capacity(keep_count);
            for (code, score, hit) in prefix_items {
                if let Some(existing) = dedup_3c
                    .iter_mut()
                    .find(|(_, _, h)| h.posting.text == hit.posting.text)
                {
                    if existing.2.base_zh_word_id == 0 && hit.base_zh_word_id != 0 {
                        existing.2.base_zh_word_id = hit.base_zh_word_id;
                    }
                } else {
                    dedup_3c.push((code, score, hit));
                }
            }
            for (code, score, hit) in dedup_3c.into_iter().take(keep_count) {
                let syls = format_code_syllables(&code, hit.posting.syl_boundary_mask);
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: hit.posting.text.to_string(),
                        pinyin: syls.clone(),
                        comment: Some(code),
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: syls,
                    score,
                    is_english: false,
                    is_initials: false,
                    tail_word_id: base_zh_word_id(&hit),
                });
            }

            let mut user_prefix_hits = user_dict.lookup_prefix(&lattice.clean, 8, now_ms);
            for uv_q in &uv_queries {
                user_prefix_hits.extend(user_dict.lookup_prefix(uv_q, 8, now_ms));
            }
            for u in user_prefix_hits {
                if has_apostrophe_segs
                    && !hard_breaks_respect_syllables(&lattice.hard_breaks, &u.syllables)
                {
                    continue;
                }
                let is_single_syl = !u.syllables.contains(' ');
                if n == 1 && !is_single_syl {
                    continue;
                }
                let base_len = uv_queries
                    .iter()
                    .find(|q| u.code.starts_with(q.as_str()))
                    .map_or(n, String::len);
                let extra_pen = (u.code.len().saturating_sub(base_len) as i32) * 150;
                let bg = combined_bigram_bonus(
                    dict,
                    user_dict,
                    0,
                    ctx.prev_cjk_text,
                    0,
                    &u.text,
                    now_ms,
                    ctx_enabled,
                );
                let uv_user_bonus = if unsplit_jqxy_va_tail
                    && uv_queries.iter().any(|q| u.code.starts_with(q.as_str()))
                {
                    16_000
                } else if base_len >= 4 && base_len.saturating_mul(2) >= u.code.len() {
                    (9_000 + (base_len.saturating_mul(5_000)) / u.code.len().max(base_len))
                        .clamp(11_800, 14_000) as i32
                } else {
                    ((base_len.saturating_mul(14_000)) / u.code.len().max(base_len))
                        .clamp(3_500, 14_000) as i32
                };
                let cache_boost = contextual_node_boost(
                    usize::MAX,
                    &u.text,
                    is_single_syl,
                    &ctx,
                    now_ms,
                    ctx_enabled,
                );
                let raw_u = u.effective_boost_q16(now_ms);
                if let Some(existing) = abbr_prefix_batch
                    .iter_mut()
                    .find(|c| c.candidate.text == u.text && c.consumed_clean_bytes == n)
                {
                    let delta = if is_single_syl {
                        if n == 1 {
                            (raw_u / 12).clamp(0, 800)
                        } else {
                            (raw_u / 8).clamp(0, 1_400)
                        }
                    } else {
                        (raw_u / 2).clamp(0, 4_000)
                    };
                    existing.score += delta;
                    existing.candidate.weight = score_to_display_weight(existing.score);
                    continue;
                }
                let score = if is_single_syl {
                    4_800 + (raw_u / 8).clamp(0, 1_400) - extra_pen + bg + cache_boost
                } else {
                    raw_u - extra_pen + uv_user_bonus + bg + cache_boost
                };
                abbr_prefix_batch.push(DecodedCandidate {
                    candidate: Candidate {
                        text: u.text.clone(),
                        pinyin: u.syllables.clone(),
                        comment: Some(u.code.clone()),
                        weight: score_to_display_weight(score),
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: u.syllables.clone(),
                    score,
                    is_english: false,
                    is_initials: false,
                    tail_word_id: 0,
                });
            }
        }

        if !has_full_beam || unsplit_jqxy_va_tail {
            // 3c-tail. Beam-assisted tail prefix completion (e.g. `woxianz` -> `我现在`,
            // `jintiantianq` -> `今天天气`, `womenkaish` -> `我们开始`, `wo'xian'z` -> `我现在`).
            collect_beam_tail_prefix_completions(
                raw_preedit,
                &lattice,
                &beams,
                longest_reached,
                dict,
                user_dict,
                config,
                now_ms,
                &ctx,
                &mut abbr_prefix_batch,
            );

            // 3e. Also if `longest_reached > 0 && longest_reached < n`,
            //     include best partial beams at `longest_reached` in the same score-sorted batch
            //     so typing mid-sentence keeps showing strong partial phrases above weak rare tails.
            if longest_reached > 0 && !beams[longest_reached].is_empty() {
                let partial_beams = dedup_beams_by_text(beams[longest_reached].clone(), 3);
                for beam in partial_beams {
                    let consumed_raw = lattice.raw_offset_for_clean(longest_reached);
                    let syl_str = beam.syllables;
                    let score = beam.score + 10_000;
                    abbr_prefix_batch.push(DecodedCandidate {
                        candidate: Candidate {
                            text: beam.text,
                            pinyin: syl_str.clone(),
                            comment: None,
                            weight: score_to_display_weight(score),
                        },
                        consumed_raw_bytes: consumed_raw,
                        consumed_clean_bytes: longest_reached,
                        syllables: syl_str,
                        score,
                        is_english: false,
                        is_initials: false,
                        tail_word_id: beam.last_word_id,
                    });
                }
            }
        }

        let had_abbr_prefix = !abbr_prefix_batch.is_empty();
        abbr_prefix_batch.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.candidate.text.cmp(&b.candidate.text))
        });
        for cand in abbr_prefix_batch {
            push_decoded_cand(cand, &mut zh_candidates, &mut seen_texts);
        }
        if ends_with_lonely_vowel
            || (has_full_beam && lattice.has_complete_parse && had_abbr_prefix)
        {
            zh_candidates.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| a.candidate.text.cmp(&b.candidate.text))
            });
            seen_texts.clear();
            for (idx, c) in zh_candidates.iter().enumerate() {
                seen_texts.insert(c.candidate.text.clone(), idx);
            }
        }
        if let Some(top_zh) = zh_candidates.first() {
            if !top_zh.is_english && !top_zh.is_initials && top_zh.consumed_clean_bytes == n {
                if let Some(aligned) = align_segmented_preedit_to_syllables(
                    &lattice.clean,
                    &top_zh.syllables,
                    &config.fuzzy,
                ) {
                    segmented_preedit = aligned;
                }
            }
        }

        // 3f. Partial-prefix word candidates starting at `0` (for segment locking in long sentences,
        //     e.g., `lianggewanshang` -> user can pick `"两个"` and lock it while keeping `"wan'shang"`).
        //     Multi-syllable prefix words and first-syllable single characters use separate budgets so
        //     dense multi-syllable phrases never starve single-character choices (`liru` -> all `li` chars).
        let mut partial_selected: Vec<(WordNode, i32)> = select_diverse_partial_words(
            dict,
            user_dict,
            &word_nodes_from[0],
            n,
            &ctx,
            now_ms,
            ctx_enabled,
            PARTIAL_MULTI_WORD_LIMIT,
        )
        .into_iter()
        .map(|(w, sc)| (w.clone(), sc))
        .collect();
        partial_selected.extend(collect_first_syllable_partial_words(
            &lattice,
            &zh_candidates,
            &display_segs,
            dict,
            user_dict,
            config,
            now_ms,
            &ctx,
        ));
        partial_selected.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.end.cmp(&a.0.end))
                .then_with(|| a.0.is_fuzzy.cmp(&b.0.is_fuzzy))
                .then_with(|| a.0.text.cmp(&b.0.text))
        });
        let partial_ceiling = zh_candidates
            .last()
            .map_or(i32::MAX, |c| c.score.saturating_sub(1));
        for (w, raw_score) in partial_selected {
            if seen_texts.contains_key(&w.text) {
                continue;
            }
            seen_texts.insert(w.text.clone(), zh_candidates.len());
            let consumed_raw = lattice.raw_offset_for_clean(w.end);
            let score = raw_score.min(partial_ceiling);
            zh_candidates.push(DecodedCandidate {
                candidate: Candidate {
                    text: w.text,
                    pinyin: w.syllables.clone(),
                    comment: None,
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: consumed_raw,
                consumed_clean_bytes: w.end,
                syllables: w.syllables,
                score,
                is_english: false,
                is_initials: false,
                tail_word_id: w.word_id,
            });
        }

        // 3g. Seamless Mixed CN+EN splitting (`woyongpython` -> `我用Python`, `pythonxiangmu` -> `Python项目`).
        let mut has_mixed_cn_en = false;
        let has_ascii_digits_early = raw_preedit.bytes().any(|b| b.is_ascii_digit());
        if allow_mixed_split
            && config.mixed_en.enabled
            && !has_apostrophe
            && !has_ascii_digits_early
            && (5..=36).contains(&n)
        {
            let mixed_hits = collect_mixed_cn_en_candidates(
                raw_preedit,
                &lattice,
                &beams,
                &word_nodes_from,
                &zh_candidates,
                has_full_beam,
                dict,
                user_dict,
                config,
                now_ms,
                ctx,
            );
            if !mixed_hits.is_empty() {
                has_mixed_cn_en = true;
                let top_mixed_score = mixed_hits[0].score;
                let prev_top_score = zh_candidates.first().map_or(i32::MIN, |c| c.score);
                for mc in mixed_hits {
                    push_decoded_cand(mc, &mut zh_candidates, &mut seen_texts);
                }
                if top_mixed_score >= prev_top_score {
                    zh_candidates.sort_by(|a, b| {
                        b.score
                            .cmp(&a.score)
                            .then_with(|| a.candidate.text.cmp(&b.candidate.text))
                    });
                    seen_texts.clear();
                    for (idx, c) in zh_candidates.iter().enumerate() {
                        seen_texts.insert(c.candidate.text.clone(), idx);
                    }
                }
            }
        }

        // 4. Dual-track Mixed Chinese-English resolution (`ime-v2.md` §3.3)
        // Suppress English prefix competition when the user explicitly typed apostrophe Chinese.
        let suppress_en_for_apostrophe = has_apostrophe && !zh_candidates.is_empty();
        let en_query_key = if has_ascii_digits {
            alnum_clean.as_str()
        } else {
            lattice.clean.as_str()
        };
        let is_valid_pinyin_prefix =
            !has_ascii_digits && lattice.is_valid_pinyin_prefix_parse_with_config(&config.fuzzy);
        let en_fetch_limit = config.page_size.max(4);
        let (mut en_candidates, mut promote_english) = if suppress_en_for_apostrophe {
            (Vec::new(), false)
        } else {
            MixedEnResolver::query_english_candidates(
                dict,
                en_query_key,
                &config.mixed_en,
                lattice.has_complete_parse && !has_ascii_digits,
                is_valid_pinyin_prefix,
                en_fetch_limit,
            )
        };
        if ctx_enabled
            && config.mixed_en.enabled
            && !suppress_en_for_apostrophe
            && !ctx.surrounding_raw.is_empty()
            && en_query_key.len() >= 2
        {
            let ctx_en = extract_surrounding_en_candidates(
                ctx.surrounding_raw,
                en_query_key,
                !lattice.has_complete_parse,
            );
            if !ctx_en.is_empty() {
                let has_exact_ctx_en = ctx_en
                    .iter()
                    .any(|c| c.pinyin.eq_ignore_ascii_case(en_query_key));
                let mut merged_en = Vec::with_capacity(ctx_en.len() + en_candidates.len());
                for c in ctx_en {
                    merged_en.push(c);
                }
                for existing in en_candidates {
                    if !merged_en.iter().any(|c| c.text == existing.text) {
                        merged_en.push(existing);
                    }
                }
                merged_en.truncate(en_fetch_limit);
                en_candidates = merged_en;
                if has_exact_ctx_en
                    && !has_ascii_digits
                    && !word_nodes_from[0]
                        .iter()
                        .any(|w| w.end == n && w.score > -7_500)
                {
                    promote_english = true;
                }
            }
        }

        // 3h. Gated zero-regression keystroke typo correction (`wmoen` -> `我们`, `woomen` -> `我们`,
        // `shnme` -> `什么`, `nihap` -> `你好`, `tenxun` -> `腾讯`, `xihuna` -> `喜欢`).
        let en_exact_full_early = en_candidates
            .first()
            .is_some_and(|e| e.pinyin.eq_ignore_ascii_case(en_query_key) && e.weight >= 12_000);
        if allow_typo_repair
            && !has_apostrophe
            && !has_ascii_digits
            && !has_mixed_cn_en
            && !en_exact_full_early
            && (4..=20).contains(&n)
        {
            let has_exact_full_zh_word = has_full_beam
                && lattice.has_complete_parse
                && word_nodes_from[0].iter().any(|w| w.end == n && !w.is_fuzzy);
            let current_best_zh = zh_candidates.first().map_or(i32::MIN, |c| c.score);
            let has_full_len_zh = zh_candidates
                .iter()
                .any(|c| c.consumed_clean_bytes == n && c.score >= 15_000);
            if !has_exact_full_zh_word {
                let repaired = collect_typo_repair_candidates(
                    raw_preedit,
                    &lattice,
                    has_full_beam,
                    is_valid_pinyin_prefix,
                    has_full_len_zh,
                    current_best_zh,
                    dict,
                    user_dict,
                    config,
                    now_ms,
                    ctx,
                );
                if !repaired.is_empty() {
                    for rc in repaired {
                        push_decoded_cand(rc, &mut zh_candidates, &mut seen_texts);
                    }
                    zh_candidates.sort_by(|a, b| {
                        b.score
                            .cmp(&a.score)
                            .then_with(|| a.candidate.text.cmp(&b.candidate.text))
                    });
                    seen_texts.clear();
                    for (idx, c) in zh_candidates.iter().enumerate() {
                        seen_texts.insert(c.candidate.text.clone(), idx);
                    }
                }
            }
        }

        // 3d-hybrid. Mixed Full-Pinyin + Initials decoding (`woxzai` -> `我现在`, `zhegewti` -> `这个问题`).
        // Gated on `!is_valid_pinyin_prefix` so ongoing valid full-pinyin prefixes (`nih`, `woxianz`,
        // `womenn`, `wox`) remain cleanly handled by Stages 3c/3c-tail without spurious initial splits.
        if !has_full_beam
            && !is_valid_pinyin_prefix
            && !has_ascii_digits
            && !has_mixed_cn_en
            && !en_exact_full_early
            && (3..=28).contains(&n)
        {
            let current_strong_full_span = zh_candidates
                .first()
                .is_some_and(|c| c.consumed_clean_bytes == n && c.score >= 28_000);
            let hybrid_hits = collect_hybrid_mixed_pinyin_candidates(
                raw_preedit,
                &lattice,
                &word_nodes_from,
                is_valid_pinyin_prefix,
                current_strong_full_span,
                dict,
                user_dict,
                config,
                now_ms,
                ctx,
            );
            if !hybrid_hits.is_empty() {
                let top_hybrid_score = hybrid_hits[0].score;
                let top_hybrid_disp = hybrid_hits[0].syllables.clone();
                let prev_top_score = zh_candidates.first().map_or(i32::MIN, |c| c.score);
                for hc in hybrid_hits {
                    if let Some(&idx) = seen_texts.get(&hc.candidate.text) {
                        if !zh_candidates[idx].is_initials
                            && zh_candidates[idx].consumed_clean_bytes == n
                        {
                            continue;
                        }
                    }
                    push_decoded_cand(hc, &mut zh_candidates, &mut seen_texts);
                }
                if top_hybrid_score > prev_top_score {
                    zh_candidates.sort_by(|a, b| {
                        b.score
                            .cmp(&a.score)
                            .then_with(|| a.candidate.text.cmp(&b.candidate.text))
                    });
                    seen_texts.clear();
                    for (idx, c) in zh_candidates.iter().enumerate() {
                        seen_texts.insert(c.candidate.text.clone(), idx);
                    }
                    if zh_candidates
                        .first()
                        .is_some_and(|c| c.is_initials && c.consumed_clean_bytes == n)
                        && !top_hybrid_disp.is_empty()
                    {
                        segmented_preedit = top_hybrid_disp.replace(' ', "'");
                    }
                }
            }
        }

        // Also promote high-weight curated EN tokens (e.g., `openai`, `gemini`, `cuda`, `api`, `release`)
        // when Pinyin only succeeded via unattested multi-syllable char concatenations without a strong word node.
        let has_strong_full_zh_word = word_nodes_from[0]
            .iter()
            .any(|w| w.end == n && w.score > -7_500);
        let weak_or_split_zh = !has_full_beam
            || zh_candidates.is_empty()
            || zh_candidates.first().is_some_and(|c| {
                c.is_initials || c.consumed_clean_bytes < n || c.syllables.contains(' ')
            });
        let has_strong_zh_initials = zh_candidates
            .first()
            .is_some_and(|c| c.is_initials && c.score >= 18_500);
        let en_exact_full = en_candidates
            .first()
            .is_some_and(|e| e.pinyin.eq_ignore_ascii_case(en_query_key));
        let en_exact_strong_acronym = en_candidates.first().is_some_and(|e| {
            e.pinyin.eq_ignore_ascii_case(en_query_key)
                && e.weight >= 15_800
                && e.text.bytes().any(|b| b.is_ascii_uppercase())
        });
        let suppress_en_promote_for_initials = !has_ascii_digits
            && has_strong_zh_initials
            && (!en_exact_full || (n <= 3 && !en_exact_strong_acronym));
        let curated_en_over_split = config.mixed_en.auto_promote_non_pinyin
            && !has_apostrophe
            && lattice.has_complete_parse
            && n >= 3
            && weak_or_split_zh
            && !has_strong_full_zh_word
            && !suppress_en_promote_for_initials
            && en_candidates
                .first()
                .is_some_and(|e| e.pinyin == en_query_key && e.weight >= 15_800);

        let no_en_candidates = en_candidates.is_empty();
        let mut merged: Vec<DecodedCandidate> =
            Vec::with_capacity(zh_candidates.len() + en_candidates.len() + 1);
        if ((promote_english && !suppress_en_promote_for_initials) || curated_en_over_split)
            && !en_candidates.is_empty()
        {
            let promoted_texts: Vec<String> =
                en_candidates.iter().map(|e| e.text.clone()).collect();
            zh_candidates.retain(|c| !promoted_texts.contains(&c.candidate.text));
            for (idx, mut en) in en_candidates.into_iter().enumerate() {
                let score = 50_000 - (idx as i32) * 100;
                en.weight = score_to_display_weight(score);
                merged.push(DecodedCandidate {
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: en.pinyin.clone(),
                    score,
                    is_english: true,
                    is_initials: false,
                    tail_word_id: 0,
                    candidate: en,
                });
            }
            let mut prev_score = merged.last().map_or(i32::MAX, |c| c.score);
            for mut zh in zh_candidates {
                if zh.score >= prev_score {
                    zh.score = prev_score.saturating_sub(1);
                    zh.candidate.weight = score_to_display_weight(zh.score);
                }
                prev_score = zh.score;
                merged.push(zh);
            }
        } else if !en_candidates.is_empty() {
            // Keep top Chinese candidates first (up to page_size-1 / 3), allowing common EN ahead of
            // rare/Ext-A noise after slot #1, and preserving strictly non-increasing Candidate::weight.
            let slot_limit =
                if !lattice.has_complete_parse && en_exact_full && en_exact_strong_acronym {
                    1
                } else {
                    config.page_size.saturating_sub(1).clamp(1, 3)
                };
            let mut zh_iter = zh_candidates.into_iter().peekable();
            while merged.len() < slot_limit {
                let Some(next_zh) = zh_iter.peek() else {
                    break;
                };
                if !merged.is_empty()
                    && next_zh.consumed_clean_bytes == n
                    && next_zh.score < 16_200
                    && en_candidates[0].weight >= 15_000
                {
                    break;
                }
                merged.push(zh_iter.next().expect("peeked"));
            }
            let mut en_iter = en_candidates.into_iter();
            if let Some(mut en) = en_iter.next() {
                if !seen_texts.contains_key(&en.text) {
                    seen_texts.insert(en.text.clone(), merged.len());
                    let slot_score = merged.last().map_or(18_500, |c| c.score.saturating_sub(1));
                    en.weight = score_to_display_weight(slot_score);
                    merged.push(DecodedCandidate {
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: en.pinyin.clone(),
                        score: slot_score,
                        is_english: true,
                        is_initials: false,
                        tail_word_id: 0,
                        candidate: en,
                    });
                }
            }
            let mut prev_score = merged.last().map_or(i32::MAX, |c| c.score);
            for mut rest_zh in zh_iter {
                if rest_zh.score >= prev_score {
                    rest_zh.score = prev_score.saturating_sub(1);
                    rest_zh.candidate.weight = score_to_display_weight(rest_zh.score);
                }
                prev_score = rest_zh.score;
                merged.push(rest_zh);
            }
            for mut extra_en in en_iter {
                if !seen_texts.contains_key(&extra_en.text) {
                    seen_texts.insert(extra_en.text.clone(), merged.len());
                    let next_score = prev_score.saturating_sub(1);
                    extra_en.weight = score_to_display_weight(next_score);
                    prev_score = next_score;
                    merged.push(DecodedCandidate {
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: extra_en.pinyin.clone(),
                        score: next_score,
                        is_english: true,
                        is_initials: false,
                        tail_word_id: 0,
                        candidate: extra_en,
                    });
                }
            }
        } else {
            merged = zh_candidates;
        }

        // Surface raw ASCII as fallback when empty OR when OOV EN was only matched by partial <n fragments (`deepseek`).
        if config.mixed_en.enabled && !lattice.clean.is_empty() {
            if merged.is_empty() {
                merged.push(DecodedCandidate {
                    candidate: Candidate {
                        text: lattice.clean.clone(),
                        pinyin: lattice.clean.clone(),
                        comment: Some("EN".to_string()),
                        weight: 1_000,
                    },
                    consumed_raw_bytes: raw_preedit.len(),
                    consumed_clean_bytes: n,
                    syllables: lattice.clean.clone(),
                    score: 1_000,
                    is_english: true,
                    is_initials: false,
                    tail_word_id: 0,
                });
            } else if no_en_candidates
                && !has_full_beam
                && !has_apostrophe
                && n >= 4
                && !is_valid_pinyin_prefix
                && merged.iter().all(|c| c.consumed_clean_bytes < n)
                && !merged.iter().any(|c| c.candidate.text == lattice.clean)
            {
                let top_score = merged[0].score + 100;
                merged.insert(
                    0,
                    DecodedCandidate {
                        candidate: Candidate {
                            text: lattice.clean.clone(),
                            pinyin: lattice.clean.clone(),
                            comment: Some("EN".to_string()),
                            weight: score_to_display_weight(top_score),
                        },
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: lattice.clean.clone(),
                        score: top_score,
                        is_english: true,
                        is_initials: false,
                        tail_word_id: 0,
                    },
                );
            }
        }

        (merged, segmented_preedit)
    }
}

#[inline]
fn is_curated_short_en_token(tok: &str) -> bool {
    matches!(
        tok,
        "ai" | "ui"
            | "ux"
            | "pr"
            | "go"
            | "js"
            | "ts"
            | "db"
            | "ml"
            | "os"
            | "ci"
            | "cd"
            | "io"
            | "vr"
            | "ar"
    )
}

#[allow(clippy::too_many_arguments)]
fn collect_mixed_cn_en_candidates(
    raw_preedit: &str,
    lattice: &SyllableLattice,
    beams: &[Vec<BeamState>],
    word_nodes_from: &[Vec<WordNode>],
    zh_candidates: &[DecodedCandidate],
    has_full_beam: bool,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    _ctx: DecodeContext<'_>,
) -> Vec<DecodedCandidate> {
    let n = lattice.clean.len();
    let clean = lattice.clean.as_str();
    let mut out: Vec<DecodedCandidate> = Vec::new();
    let mut seen_texts = std::collections::HashSet::<String>::new();
    let has_full_exact_zh_word = has_full_beam
        && lattice.has_complete_parse
        && word_nodes_from[0].iter().any(|w| w.end == n && !w.is_fuzzy);
    if has_full_exact_zh_word {
        return out;
    }
    let has_strong_prefix_zh = !has_full_beam
        && zh_candidates.iter().any(|c| {
            c.consumed_clean_bytes == n && !c.is_initials && !c.is_english && c.score >= 16_000
        });
    let is_prefix_parse = lattice.is_valid_pinyin_prefix_parse_with_config(&config.fuzzy);

    // Pattern A: Chinese prefix (`0..split`) + English suffix (`split..n`).
    for split in 2..=(n.saturating_sub(2)) {
        let Some(best_zh) = beams.get(split).and_then(|b| b.first()) else {
            continue;
        };
        let right = &clean[split..];
        if right.len() < 2 {
            continue;
        }
        if right.len() == 2 && !is_curated_short_en_token(right) {
            continue;
        }
        let en_hits = dict.lookup_en_exact(right, 2);
        let Some(en_hit) = en_hits
            .into_iter()
            .find(|h| h.effective_unigram_q16 >= 4_500)
        else {
            continue;
        };
        let has_upper = en_hit.posting.text.bytes().any(|b| b.is_ascii_uppercase());

        if has_full_beam && lattice.has_complete_parse {
            if en_hit.effective_unigram_q16 < 5_800 || (!has_upper && right.len() < 5) {
                continue;
            }
            let straddles = word_nodes_from[..split]
                .iter()
                .any(|nodes| nodes.iter().any(|w| w.end > split && w.score >= -9_800));
            if straddles {
                continue;
            }
            let has_strong_zh_right = word_nodes_from[split].iter().any(|w| {
                w.end == n
                    && ((w.syllables.contains(' ') && w.score >= -9_800)
                        || (right.len() <= 3 && w.score >= -8_500))
            });
            if has_strong_zh_right {
                continue;
            }
        } else if is_prefix_parse {
            // Do not hijack ongoing Chinese prefix typing (`womenkaish`, `kadiy`, `zhuyixiux`).
            if en_hit.effective_unigram_q16 < 6_000 || (!has_upper && right.len() < 4) {
                continue;
            }
            if has_strong_prefix_zh && right.len() <= 3 {
                continue;
            }
        }

        let composed = format!("{}{}", best_zh.text, en_hit.posting.text);
        if !seen_texts.insert(composed.clone()) {
            continue;
        }
        let score =
            best_zh.score + 20_000 + (n as i32) * 1_800 + (en_hit.effective_unigram_q16 / 4)
                - 1_200;
        let syl_disp = format!("{} {}", best_zh.syllables, right);
        out.push(DecodedCandidate {
            candidate: Candidate {
                text: composed,
                pinyin: syl_disp.clone(),
                comment: Some("中英".to_string()),
                weight: score_to_display_weight(score),
            },
            consumed_raw_bytes: raw_preedit.len(),
            consumed_clean_bytes: n,
            syllables: syl_disp,
            score,
            is_english: false,
            is_initials: false,
            tail_word_id: 0,
        });
    }

    // Pattern B: English prefix (`0..split`) + Chinese suffix (`split..n`).
    let exact_cfg = super::config::FuzzyPinyinConfig::default();
    for split in 2..=(n.saturating_sub(2)) {
        let left = &clean[..split];
        let right = &clean[split..];
        if left.len() < 2 {
            continue;
        }
        if left.len() == 2 && !is_curated_short_en_token(left) {
            continue;
        }
        if left.len() == 3
            && !matches!(
                left,
                "api"
                    | "sdk"
                    | "sql"
                    | "ios"
                    | "ppt"
                    | "pdf"
                    | "vue"
                    | "git"
                    | "bug"
                    | "ssh"
                    | "npm"
                    | "css"
                    | "app"
                    | "cli"
                    | "ide"
            )
        {
            continue;
        }
        let en_hits = dict.lookup_en_exact(left, 2);
        let Some(en_hit) = en_hits
            .into_iter()
            .find(|h| h.effective_unigram_q16 >= 5_600)
        else {
            continue;
        };

        let left_is_pinyin = SyllableLattice::build(left, &exact_cfg).has_complete_parse;
        let has_upper = en_hit.posting.text.bytes().any(|b| b.is_ascii_uppercase());
        if left.len() <= 3 && !has_upper {
            continue;
        }
        let straddles = word_nodes_from[..split]
            .iter()
            .any(|nodes| nodes.iter().any(|w| w.end > split && w.score >= -9_800));
        if straddles {
            continue;
        }
        let has_zh_prefix_word = word_nodes_from[0]
            .iter()
            .any(|w| w.end >= split && w.score >= -9_800);
        if (left_is_pinyin || (has_full_beam && lattice.has_complete_parse))
            && (!has_upper || has_zh_prefix_word)
        {
            continue;
        }

        let (right_cands, _) = SentenceDecoder::decode_with_context_internal(
            right,
            dict,
            user_dict,
            config,
            now_ms,
            DecodeContext::default(),
            false,
            false,
        );
        let Some(right_top) = right_cands.first() else {
            continue;
        };
        if right_top.consumed_clean_bytes != right.len()
            || right_top.is_english
            || right_top.is_initials
        {
            continue;
        }
        let composed = format!("{}{}", en_hit.posting.text, right_top.candidate.text);
        if !seen_texts.insert(composed.clone()) {
            continue;
        }
        let score =
            right_top.score + (split as i32) * 1_800 + (en_hit.effective_unigram_q16 / 4) - 1_200;
        let syl_disp = format!("{left} {}", right_top.syllables);
        out.push(DecodedCandidate {
            candidate: Candidate {
                text: composed,
                pinyin: syl_disp.clone(),
                comment: Some("中英".to_string()),
                weight: score_to_display_weight(score),
            },
            consumed_raw_bytes: raw_preedit.len(),
            consumed_clean_bytes: n,
            syllables: syl_disp,
            score,
            is_english: false,
            is_initials: false,
            tail_word_id: right_top.tail_word_id,
        });
    }

    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.candidate.text.cmp(&b.candidate.text))
    });
    out.truncate(3);
    out
}

/// Extract case-preserved ASCII identifiers from host surrounding text that match `en_query_key`
/// exactly (case-insensitive) or by prefix when no complete Pinyin parse exists.
fn extract_surrounding_en_candidates(
    surrounding_raw: &str,
    en_query_key: &str,
    allow_prefix: bool,
) -> Vec<Candidate> {
    if surrounding_raw.is_empty() || en_query_key.len() < 2 {
        return Vec::new();
    }
    let mut exact_hits: Vec<String> = Vec::new();
    let mut prefix_hits: Vec<String> = Vec::new();
    for tok in surrounding_raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .rev()
    {
        if tok.len() < 2 || !tok.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if tok.eq_ignore_ascii_case(en_query_key) {
            if !exact_hits.iter().any(|t| t == tok) {
                exact_hits.push(tok.to_string());
            }
        } else if allow_prefix
            && en_query_key.len() >= 3
            && tok.len() > en_query_key.len()
            && tok[..en_query_key.len()].eq_ignore_ascii_case(en_query_key)
            && !prefix_hits.iter().any(|t| t == tok)
        {
            prefix_hits.push(tok.to_string());
        }
    }

    let mut out = Vec::with_capacity(exact_hits.len() + prefix_hits.len());
    for (idx, tok) in exact_hits.into_iter().enumerate() {
        out.push(Candidate {
            pinyin: tok.to_ascii_lowercase(),
            text: tok,
            comment: Some("上下文".to_string()),
            weight: 18_000u32.saturating_sub(idx as u32 * 50),
        });
    }
    for (idx, tok) in prefix_hits.into_iter().enumerate() {
        out.push(Candidate {
            pinyin: tok.to_ascii_lowercase(),
            text: tok,
            comment: Some("上下文".to_string()),
            weight: 14_000u32.saturating_sub(idx as u32 * 50),
        });
    }
    out.truncate(4);
    out
}

#[derive(Debug, Clone)]
struct HybridNode {
    end: usize,
    word_id: u32,
    text: String,
    seg_display: String,
    score: i32,
    used_full_syl: bool,
    is_single_init: bool,
    is_1byte_init: bool,
    is_multi_word: bool,
}

#[derive(Debug, Clone)]
struct HybridBeam {
    score: i32,
    last_word_id: u32,
    last_word_text: String,
    text: String,
    seg_display: String,
    used_full_syl: bool,
    has_multi_word: bool,
    last_was_single_init: bool,
    last_was_1byte_init: bool,
    single_init_count: u8,
}

fn push_hybrid_node(map: &mut HashMap<(usize, String), HybridNode>, node: HybridNode) {
    let key = (node.end, node.text.clone());
    match map.get_mut(&key) {
        Some(existing) => {
            if node.word_id != 0 {
                existing.word_id = node.word_id;
            }
            if node.score > existing.score {
                existing.seg_display = node.seg_display;
                existing.score = node.score;
                existing.used_full_syl |= node.used_full_syl;
                existing.is_single_init = node.is_single_init;
                existing.is_1byte_init = node.is_1byte_init;
                existing.is_multi_word |= node.is_multi_word;
            }
        }
        None => {
            map.insert(key, node);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn query_hybrid_pattern_hits<'a>(
    dict: &'a LayeredDictionary,
    user_dict: &UserDictStore,
    code: &str,
    bmask: u32,
    end: usize,
    seg_display: &str,
    init_penalty: i32,
    min_unigram: i32,
    ctx: DecodeContext<'_>,
    now_ms: u64,
    ctx_enabled: bool,
    has_user: bool,
    hits_buf: &mut Vec<LayeredHit<'a>>,
    out: &mut HashMap<(usize, String), HybridNode>,
) {
    dict.lookup_zh_exact_into(code, bmask, true, 6, hits_buf);
    for hit in hits_buf.iter() {
        if hit.posting.syl_boundary_mask == SYL_MASK_INITIALS
            || (hit.posting.key_mask & KEY_MASK_PINYIN) == 0
            || ((hit.posting.key_mask & super::dict_v2::KEY_MASK_ENGLISH) != 0
                && (hit.posting.key_mask & (KEY_MASK_PINYIN | KEY_MASK_MIXED_EN)) == 0)
            || hit.effective_unigram_q16 < min_unigram
        {
            continue;
        }
        let rare_pen = if (hit.posting.unigram_q16 as i32) < 2_600 {
            -((2_600 - hit.posting.unigram_q16 as i32) * 3)
        } else {
            0
        };
        let raw_user = if has_user {
            user_dict.boost_for(code, hit.posting.text, now_ms)
        } else {
            0
        };
        let user_boost = (raw_user / 2).clamp(0, 4_000);
        let ctx_boost = contextual_node_boost(
            hit.layer_index,
            hit.posting.text,
            false,
            &ctx,
            now_ms,
            ctx_enabled,
        );
        let score = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
            + init_penalty
            + rare_pen
            + user_boost
            + ctx_boost)
            .min(-3_200);
        push_hybrid_node(
            out,
            HybridNode {
                end,
                word_id: base_zh_word_id(hit),
                text: hit.posting.text.to_string(),
                seg_display: seg_display.to_string(),
                score,
                used_full_syl: true,
                is_single_init: false,
                is_1byte_init: false,
                is_multi_word: true,
            },
        );
    }
    if has_user {
        for u in user_dict.lookup_exact(code) {
            if !u.syllables.contains(' ') {
                continue;
            }
            let boost = (u.effective_boost_q16(now_ms) / 2).clamp(0, 4_000);
            let ctx_boost =
                contextual_node_boost(usize::MAX, &u.text, false, &ctx, now_ms, ctx_enabled);
            let score = ((5_500 - WORD_ANCHOR_Q16) + init_penalty + boost + ctx_boost).min(-3_200);
            push_hybrid_node(
                out,
                HybridNode {
                    end,
                    word_id: 0,
                    text: u.text.clone(),
                    seg_display: seg_display.to_string(),
                    score,
                    used_full_syl: true,
                    is_single_init: false,
                    is_1byte_init: false,
                    is_multi_word: true,
                },
            );
        }
    }
}

#[inline]
fn hybrid_initial_candidates(
    clean: &str,
    bytes: &[u8],
    hard_breaks: &[bool],
    pos: usize,
) -> (Option<(usize, &'static str, bool)>, usize) {
    let n = bytes.len();
    if pos >= n || !super::syllable::is_consonant_initial(bytes[pos]) {
        return (None, 0);
    }
    let digraph = if pos + 2 <= n && !hard_breaks[pos + 1] {
        match &clean[pos..pos + 2] {
            "zh" => Some((pos + 2, "zh", true)),
            "ch" => Some((pos + 2, "ch", true)),
            "sh" => Some((pos + 2, "sh", true)),
            _ => None,
        }
    } else {
        None
    };
    (digraph, pos + 1)
}

#[allow(clippy::too_many_arguments)]
fn collect_hybrid_mixed_pinyin_candidates(
    raw_preedit: &str,
    lattice: &SyllableLattice,
    word_nodes_from: &[Vec<WordNode>],
    is_valid_pinyin_prefix: bool,
    current_strong_full_span: bool,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    ctx: DecodeContext<'_>,
) -> Vec<DecodedCandidate> {
    let clean = lattice.clean.as_str();
    let bytes = clean.as_bytes();
    let n = bytes.len();
    if !(3..=28).contains(&n) {
        return Vec::new();
    }

    let ctx_enabled = config.contextual_prediction;
    let has_user = !user_dict.is_empty();
    let mut nodes_from: Vec<Vec<HybridNode>> = vec![Vec::new(); n];
    let mut hits_buf: Vec<LayeredHit<'_>> = Vec::with_capacity(64);
    let mut single_init_cache: HashMap<&str, Vec<(u32, String, i32)>> = HashMap::with_capacity(24);
    let mut code_buf = String::with_capacity(24);
    let mut prefix2_buf = String::with_capacity(16);

    for pos in 0..n {
        let mut node_map: HashMap<(usize, String), HybridNode> = HashMap::with_capacity(48);

        // 1. Existing exact full-pinyin WordNodes at `pos`.
        for w in &word_nodes_from[pos] {
            if w.is_fuzzy {
                continue;
            }
            push_hybrid_node(
                &mut node_map,
                HybridNode {
                    end: w.end,
                    word_id: w.word_id,
                    text: w.text.clone(),
                    seg_display: w.syllables.clone(),
                    score: w.score,
                    used_full_syl: true,
                    is_single_init: false,
                    is_1byte_init: false,
                    is_multi_word: w.text.chars().count() >= 2,
                },
            );
        }

        let (digraph_opt, single_end) =
            hybrid_initial_candidates(clean, bytes, &lattice.hard_breaks, pos);
        let mut init_slots: [(&str, usize, i32, bool); 2] = [("", 0, 0, false), ("", 0, 0, false)];
        let mut init_slot_len = 0usize;
        if let Some((dg_end, dg_slice, _)) = digraph_opt {
            init_slots[init_slot_len] = (dg_slice, dg_end, -1_200, true);
            init_slot_len += 1;
        }
        if single_end > pos {
            init_slots[init_slot_len] = (&clean[pos..single_end], single_end, -1_400, false);
            init_slot_len += 1;
        }

        // 2a. 2-syllable `[init, full]` (`xzai` -> `现在`, `gzuo` -> `工作`)
        //     and 3-syllable `[init, full, full]` (`shrufa` -> `输入法`).
        for &(init_str, i_end, init_pen, _is_dg) in &init_slots[..init_slot_len] {
            if i_end >= n {
                continue;
            }
            let cand_syls = super::syllable::syllables_starting_with(init_str);
            for e2 in &lattice.edges_from[i_end] {
                if e2.is_fuzzy {
                    continue;
                }
                let seg2 = format!("{init_str} {}", e2.syllable);
                for &s1 in cand_syls {
                    code_buf.clear();
                    code_buf.push_str(s1);
                    code_buf.push_str(e2.syllable);
                    let bmask2 = 1u32 << s1.len().min(31);
                    query_hybrid_pattern_hits(
                        dict,
                        user_dict,
                        &code_buf,
                        bmask2,
                        e2.end,
                        &seg2,
                        init_pen,
                        2_400,
                        ctx,
                        now_ms,
                        ctx_enabled,
                        has_user,
                        &mut hits_buf,
                        &mut node_map,
                    );
                }

                if e2.end < n {
                    for e3 in &lattice.edges_from[e2.end] {
                        if e3.is_fuzzy {
                            continue;
                        }
                        let seg3 = format!("{init_str} {} {}", e2.syllable, e3.syllable);
                        for &s1 in cand_syls {
                            code_buf.clear();
                            code_buf.push_str(s1);
                            code_buf.push_str(e2.syllable);
                            if !dict.has_zh_longer_prefix(&code_buf)
                                && !(has_user && user_dict.has_longer_prefix(&code_buf))
                            {
                                continue;
                            }
                            code_buf.push_str(e3.syllable);
                            let bmask3 = (1u32 << s1.len().min(31))
                                | (1u32 << (s1.len() + e2.syllable.len()).min(31));
                            query_hybrid_pattern_hits(
                                dict,
                                user_dict,
                                &code_buf,
                                bmask3,
                                e3.end,
                                &seg3,
                                init_pen,
                                2_400,
                                ctx,
                                now_ms,
                                ctx_enabled,
                                has_user,
                                &mut hits_buf,
                                &mut node_map,
                            );
                        }
                    }
                }
            }
        }

        // 2b. 2-syllable `[full, init]` (`wom` -> `我们`, `gongz` -> `工作`)
        //     and 3-syllable `[full, init, full]` / `[full, full, init]` (`buzdao` -> `不知道`).
        for e1 in &lattice.edges_from[pos] {
            if e1.is_fuzzy || e1.end >= n {
                continue;
            }
            if !dict.has_zh_longer_prefix(e1.syllable)
                && !(has_user && user_dict.has_longer_prefix(e1.syllable))
            {
                continue;
            }
            let (dg2_opt, s2_end) =
                hybrid_initial_candidates(clean, bytes, &lattice.hard_breaks, e1.end);
            let mut slot2: [(&str, usize, i32); 2] = [("", 0, 0), ("", 0, 0)];
            let mut slot2_len = 0usize;
            if let Some((dg_end, dg_slice, _)) = dg2_opt {
                slot2[slot2_len] = (dg_slice, dg_end, -1_200);
                slot2_len += 1;
            }
            if s2_end > e1.end {
                slot2[slot2_len] = (&clean[e1.end..s2_end], s2_end, -1_400);
                slot2_len += 1;
            }
            let bmask1 = 1u32 << e1.syllable.len().min(31);
            for &(init2, i2_end, pen2) in &slot2[..slot2_len] {
                let cand_s2 = super::syllable::syllables_starting_with(init2);
                let seg_fi = format!("{} {init2}", e1.syllable);
                for &s2 in cand_s2 {
                    code_buf.clear();
                    code_buf.push_str(e1.syllable);
                    code_buf.push_str(s2);
                    query_hybrid_pattern_hits(
                        dict,
                        user_dict,
                        &code_buf,
                        bmask1,
                        i2_end,
                        &seg_fi,
                        pen2,
                        2_400,
                        ctx,
                        now_ms,
                        ctx_enabled,
                        has_user,
                        &mut hits_buf,
                        &mut node_map,
                    );
                }

                if i2_end < n {
                    for e3 in &lattice.edges_from[i2_end] {
                        if e3.is_fuzzy {
                            continue;
                        }
                        let seg_fif = format!("{} {init2} {}", e1.syllable, e3.syllable);
                        for &s2 in cand_s2 {
                            code_buf.clear();
                            code_buf.push_str(e1.syllable);
                            code_buf.push_str(s2);
                            if !dict.has_zh_longer_prefix(&code_buf)
                                && !(has_user && user_dict.has_longer_prefix(&code_buf))
                            {
                                continue;
                            }
                            code_buf.push_str(e3.syllable);
                            let bmask_fif =
                                bmask1 | (1u32 << (e1.syllable.len() + s2.len()).min(31));
                            query_hybrid_pattern_hits(
                                dict,
                                user_dict,
                                &code_buf,
                                bmask_fif,
                                e3.end,
                                &seg_fif,
                                pen2,
                                2_400,
                                ctx,
                                now_ms,
                                ctx_enabled,
                                has_user,
                                &mut hits_buf,
                                &mut node_map,
                            );
                        }
                    }
                }
            }

            // `[full, full, init]` (`zhifub` -> `支付宝`, `shuruf` -> `输入法`)
            for e2 in &lattice.edges_from[e1.end] {
                if e2.is_fuzzy || e2.end >= n {
                    continue;
                }
                prefix2_buf.clear();
                prefix2_buf.push_str(e1.syllable);
                prefix2_buf.push_str(e2.syllable);
                if !dict.has_zh_longer_prefix(&prefix2_buf)
                    && !(has_user && user_dict.has_longer_prefix(&prefix2_buf))
                {
                    continue;
                }
                let (dg3_opt, s3_end) =
                    hybrid_initial_candidates(clean, bytes, &lattice.hard_breaks, e2.end);
                let bmask_ffi = bmask1 | (1u32 << (e1.syllable.len() + e2.syllable.len()).min(31));
                let mut slot3: [(&str, usize, i32); 2] = [("", 0, 0), ("", 0, 0)];
                let mut slot3_len = 0usize;
                if let Some((dg_end, dg_slice, _)) = dg3_opt {
                    slot3[slot3_len] = (dg_slice, dg_end, -1_200);
                    slot3_len += 1;
                }
                if s3_end > e2.end {
                    slot3[slot3_len] = (&clean[e2.end..s3_end], s3_end, -1_400);
                    slot3_len += 1;
                }
                for &(init3, i3_end, pen3) in &slot3[..slot3_len] {
                    let seg_ffi = format!("{} {} {init3}", e1.syllable, e2.syllable);
                    for &s3 in super::syllable::syllables_starting_with(init3) {
                        code_buf.clear();
                        code_buf.push_str(&prefix2_buf);
                        code_buf.push_str(s3);
                        query_hybrid_pattern_hits(
                            dict,
                            user_dict,
                            &code_buf,
                            bmask_ffi,
                            i3_end,
                            &seg_ffi,
                            pen3,
                            2_400,
                            ctx,
                            now_ms,
                            ctx_enabled,
                            has_user,
                            &mut hits_buf,
                            &mut node_map,
                        );
                    }
                }
            }
        }

        // 3. All-initials multi-char words (`2..=4` bytes: `zg`, `zgr`, `rg`, `xz`, `srf`).
        for ilen in 2..=4.min(n - pos) {
            let end_pos = pos + ilen;
            if (pos + 1..end_pos).any(|m| lattice.hard_breaks[m]) {
                break;
            }
            let slice = &clean[pos..end_pos];
            let init_pen = if ilen == 2 { -2_200 } else { -2_000 };
            for hit in dict.lookup_zh_initials(slice, 12) {
                if (hit.posting.unigram_q16 as i32) < 2_800 {
                    continue;
                }
                let ctx_boost = contextual_node_boost(
                    hit.layer_index,
                    hit.posting.text,
                    false,
                    &ctx,
                    now_ms,
                    ctx_enabled,
                );
                let score = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16) + init_pen + ctx_boost)
                    .min(-3_400);
                push_hybrid_node(
                    &mut node_map,
                    HybridNode {
                        end: end_pos,
                        word_id: base_zh_word_id(&hit),
                        text: hit.posting.text.to_string(),
                        seg_display: slice.to_string(),
                        score,
                        used_full_syl: false,
                        is_single_init: false,
                        is_1byte_init: false,
                        is_multi_word: true,
                    },
                );
            }
            if has_user {
                for u in user_dict.lookup_initials(slice, now_ms) {
                    let score = ((5_500 - WORD_ANCHOR_Q16)
                        + (u.effective_boost_q16(now_ms) / 2).clamp(0, 4_000)
                        + init_pen)
                        .min(-3_400);
                    push_hybrid_node(
                        &mut node_map,
                        HybridNode {
                            end: end_pos,
                            word_id: 0,
                            text: u.text.clone(),
                            seg_display: slice.to_string(),
                            score,
                            used_full_syl: false,
                            is_single_init: false,
                            is_1byte_init: false,
                            is_multi_word: true,
                        },
                    );
                }
            }
        }

        // 4. Single-char initial nodes (`1`-byte consonant or `2`-byte `zh`/`ch`/`sh`), cached per initial.
        for &(init_str, i_end, _, is_dg) in &init_slots[..init_slot_len] {
            let single_pen = if is_dg { -2_400 } else { -3_200 };
            let cached = single_init_cache.entry(init_str).or_insert_with(|| {
                let mut best_chars: HashMap<String, (u32, i32)> = HashMap::with_capacity(48);
                for &s in super::syllable::syllables_starting_with(init_str) {
                    dict.lookup_zh_exact_into(s, 0, true, 16, &mut hits_buf);
                    for h in hits_buf.iter() {
                        if h.posting.syl_boundary_mask == SYL_MASK_INITIALS
                            || (h.posting.key_mask & KEY_MASK_PINYIN) == 0
                            || h.effective_unigram_q16 < 4_000
                        {
                            continue;
                        }
                        let base_sc =
                            ((h.effective_unigram_q16 - WORD_ANCHOR_Q16) + single_pen).min(-5_200);
                        match best_chars.get_mut(h.posting.text) {
                            Some(prev) => {
                                if h.base_zh_word_id != 0 {
                                    prev.0 = h.base_zh_word_id;
                                }
                                if base_sc > prev.1 {
                                    prev.1 = base_sc;
                                }
                            }
                            None => {
                                best_chars.insert(
                                    h.posting.text.to_string(),
                                    (h.base_zh_word_id, base_sc),
                                );
                            }
                        }
                    }
                }
                let mut ranked: Vec<(u32, String, i32)> = best_chars
                    .into_iter()
                    .map(|(t, (wid, sc))| (wid, t, sc))
                    .collect();
                ranked.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
                ranked.truncate(16);
                ranked
            });
            for (wid, text_str, base_sc) in cached.iter() {
                push_hybrid_node(
                    &mut node_map,
                    HybridNode {
                        end: i_end,
                        word_id: *wid,
                        text: text_str.clone(),
                        seg_display: init_str.to_string(),
                        score: *base_sc,
                        used_full_syl: false,
                        is_single_init: true,
                        is_1byte_init: !is_dg,
                        is_multi_word: false,
                    },
                );
            }
        }

        let mut list: Vec<HybridNode> = node_map.into_values().collect();
        list.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.text.cmp(&b.text)));
        nodes_from[pos] = list;
    }

    // Beam search across 0..=n allowing controlled initial interleaving.
    let mut beams: Vec<Vec<HybridBeam>> = vec![Vec::new(); n + 1];
    beams[0].push(HybridBeam {
        score: 0,
        last_word_id: ctx.prev_word_id,
        last_word_text: if ctx_enabled {
            ctx.prev_cjk_text.to_string()
        } else {
            String::new()
        },
        text: String::new(),
        seg_display: String::new(),
        used_full_syl: false,
        has_multi_word: false,
        last_was_single_init: false,
        last_was_1byte_init: false,
        single_init_count: 0,
    });

    for pos in 0..n {
        if beams[pos].is_empty() || nodes_from[pos].is_empty() {
            continue;
        }
        if pos > 0 {
            let mut cur = std::mem::take(&mut beams[pos]);
            cur.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| a.single_init_count.cmp(&b.single_init_count))
                    .then_with(|| a.text.cmp(&b.text))
            });
            let mut pruned: Vec<HybridBeam> = Vec::with_capacity(12);
            for b in cur {
                if !pruned
                    .iter()
                    .any(|p| p.text == b.text && p.last_word_id == b.last_word_id)
                {
                    pruned.push(b);
                    if pruned.len() >= 12 {
                        break;
                    }
                }
            }
            beams[pos] = pruned;
        }

        for beam_idx in 0..beams[pos].len() {
            let beam = beams[pos][beam_idx].clone();
            for node in &nodes_from[pos] {
                if node.is_single_init && (beam.last_was_single_init || beam.single_init_count >= 2)
                {
                    continue;
                }
                let alt_prev = if pos == 0 { ctx.prev_word_id_alt } else { 0 };
                let bg = combined_bigram_bonus_with_alt(
                    dict,
                    user_dict,
                    beam.last_word_id,
                    alt_prev,
                    &beam.last_word_text,
                    node.word_id,
                    &node.text,
                    now_ms,
                    ctx_enabled,
                );
                let next_score = beam.score + node.score + bg;
                let mut next_text = String::with_capacity(beam.text.len() + node.text.len());
                next_text.push_str(&beam.text);
                next_text.push_str(&node.text);
                let next_seg = if beam.seg_display.is_empty() {
                    node.seg_display.clone()
                } else {
                    format!("{} {}", beam.seg_display, node.seg_display)
                };
                beams[node.end].push(HybridBeam {
                    score: next_score,
                    last_word_id: node.word_id,
                    last_word_text: node.text.clone(),
                    text: next_text,
                    seg_display: next_seg,
                    used_full_syl: beam.used_full_syl || node.used_full_syl,
                    has_multi_word: beam.has_multi_word || node.is_multi_word,
                    last_was_single_init: node.is_single_init,
                    last_was_1byte_init: node.is_1byte_init,
                    single_init_count: beam.single_init_count + u8::from(node.is_single_init),
                });
            }
        }
    }

    if beams[n].is_empty() {
        return Vec::new();
    }
    let mut final_beams = std::mem::take(&mut beams[n]);
    final_beams.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.text.cmp(&b.text)));

    let prefix_guard_pen = if is_valid_pinyin_prefix && current_strong_full_span {
        -5_000
    } else {
        0
    };
    let max_out = if config.fuzzy.enabled { 2 } else { 3 };
    let mut out: Vec<DecodedCandidate> = Vec::with_capacity(max_out);
    for b in final_beams {
        if !b.used_full_syl || b.last_was_1byte_init {
            continue;
        }
        if out.iter().any(|c| c.candidate.text == b.text) {
            continue;
        }
        let score = b.score + 18_500 + (n as i32) * 1_800 + prefix_guard_pen;
        out.push(DecodedCandidate {
            candidate: Candidate {
                text: b.text,
                pinyin: b.seg_display.clone(),
                comment: None,
                weight: score_to_display_weight(score),
            },
            consumed_raw_bytes: raw_preedit.len(),
            consumed_clean_bytes: n,
            syllables: b.seg_display,
            score,
            is_english: false,
            is_initials: true,
            tail_word_id: b.last_word_id,
        });
        if out.len() >= max_out {
            break;
        }
    }
    out
}

#[inline]
fn qwerty_neighbors(ch: u8) -> &'static [u8] {
    match ch {
        b'a' => b"sqwz",
        b'b' => b"vghn",
        b'c' => b"xdfv",
        b'd' => b"serfcx",
        b'e' => b"wsdr",
        b'f' => b"drtgvc",
        b'g' => b"ftyhbv",
        b'h' => b"gyujnb",
        b'i' => b"ujko",
        b'j' => b"huikmn",
        b'k' => b"jiolm",
        b'l' => b"kop",
        b'm' => b"njk",
        b'n' => b"bhjm",
        b'o' => b"iklp",
        b'p' => b"ol",
        b'q' => b"wa",
        b'r' => b"edft",
        b's' => b"awdxz",
        b't' => b"rfgy",
        b'u' => b"yhji",
        b'v' => b"cfgb",
        b'w' => b"qase",
        b'x' => b"zsdc",
        b'y' => b"tghu",
        b'z' => b"asx",
        _ => b"",
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_typo_repair_candidates(
    raw_preedit: &str,
    lattice: &SyllableLattice,
    has_full_beam: bool,
    is_valid_pinyin_prefix: bool,
    has_full_len_zh: bool,
    current_best_zh: i32,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    ctx: DecodeContext<'_>,
) -> Vec<DecodedCandidate> {
    let clean = lattice.clean.as_str();
    let bytes = clean.as_bytes();
    let n = bytes.len();
    let mut edits: Vec<(String, i32)> = Vec::with_capacity(48);
    let mut seen_edits = std::collections::HashSet::<String>::new();

    let mut push_edit = |cand: String, edit_pen: i32| {
        if cand != clean && seen_edits.insert(cand.clone()) {
            edits.push((cand, edit_pen));
        }
    };

    if !has_full_beam && is_valid_pinyin_prefix {
        // Tail-2-byte transposition when typo accidentally still forms a valid pinyin prefix
        // (`shenem` -> `shenme` where `shen+e+m` is parsed as a prefix, or `xihuna` -> `xihuan`).
        if (4..=8).contains(&n) && bytes[n - 2] != bytes[n - 1] {
            let mut buf = bytes.to_vec();
            buf.swap(n - 2, n - 1);
            if let Ok(s) = String::from_utf8(buf) {
                push_edit(s, -4_600);
            }
        }
        // Mid-word prefix typing (`woxianz`, `dajianh`, `qianb`, `shuruf`) is a valid ongoing prefix.
        // Only check short tail slip (`nihap`) when no full-coverage Chinese prefix exists yet.
        if n <= 6 && !has_full_len_zh {
            if let Some(&last_ch) = bytes.last() {
                for &nbr in qwerty_neighbors(last_ch) {
                    let mut buf = bytes.to_vec();
                    buf[n - 1] = nbr;
                    if let Ok(s) = String::from_utf8(buf) {
                        push_edit(s, -4_600);
                    }
                }
            }
        }
    } else {
        // 1. Consecutive doubled-letter collapse (`woomen` -> `women`, `niihao` -> `nihao`).
        for i in 0..n.saturating_sub(1) {
            if bytes[i] == bytes[i + 1] {
                let mut s = String::with_capacity(n - 1);
                s.push_str(&clean[..i]);
                s.push_str(&clean[i + 1..]);
                push_edit(s, -3_800);
            }
        }

        // 2. Adjacent-letter transposition (`wmoen` -> `women`, `nhiao` -> `nihao`, `xihuna` -> `xihuan`).
        for i in 0..n.saturating_sub(1) {
            if bytes[i] != bytes[i + 1] {
                let mut buf = bytes.to_vec();
                buf.swap(i, i + 1);
                if let Ok(s) = String::from_utf8(buf) {
                    push_edit(s, -4_000);
                }
            }
        }

        if !has_full_beam {
            // 3. Targeted missing vowel/`g` insertion around exact failure anchor (`wmen`, `shnme`, `jntian`, `tenxun`).
            let anchor = lattice.exact_fail_anchor(config.fuzzy.u_v);
            let ins_start = anchor.saturating_sub(2);
            let ins_end = (anchor + 1).min(n);
            for pos in ins_start..=ins_end {
                for &ch in b"aeioug" {
                    let mut s = String::with_capacity(n + 1);
                    s.push_str(&clean[..pos]);
                    s.push(ch as char);
                    s.push_str(&clean[pos..]);
                    push_edit(s, -4_300);
                }
            }

            // 4. Targeted QWERTY neighbor substitution around failure anchor (`womrn`, `zhonvguo`).
            let sub_start = anchor.saturating_sub(2);
            let sub_end = (anchor + 1).min(n.saturating_sub(1));
            for pos in sub_start..=sub_end {
                for &nbr in qwerty_neighbors(bytes[pos]) {
                    let mut buf = bytes.to_vec();
                    buf[pos] = nbr;
                    if let Ok(s) = String::from_utf8(buf) {
                        push_edit(s, -4_200);
                    }
                }
            }
        } else if n <= 8 {
            if let Some(&last_ch) = bytes.last() {
                // Tail QWERTY neighbor check for accidental complete parse on final key (`keyo` -> `keyi`).
                for &nbr in qwerty_neighbors(last_ch) {
                    let mut buf = bytes.to_vec();
                    buf[n - 1] = nbr;
                    if let Ok(s) = String::from_utf8(buf) {
                        push_edit(s, -4_200);
                    }
                }
            }
        }
    }

    let exact_cfg = super::config::FuzzyPinyinConfig::default();
    let mut word_hits: Vec<DecodedCandidate> = Vec::new();
    let mut full_parse_fallbacks: Vec<(String, i32)> = Vec::new();

    for (cand, edit_pen) in edits {
        // Fast single dictionary word check first (cheap binary search, skips full lattice build unless needed).
        let exact_hits = dict.lookup_zh_exact(&cand, 0, false, 4);
        let min_word_unigram = if has_full_beam { 6_200 } else { 4_200 };
        let mut matched_strong_word = false;
        let word_base = if !has_full_beam { 24_000 } else { 20_000 };
        for hit in exact_hits {
            if (hit.posting.key_mask & KEY_MASK_PINYIN) == 0
                || hit.posting.syl_boundary_mask == SYL_MASK_INITIALS
                || hit.effective_unigram_q16 < min_word_unigram
            {
                continue;
            }
            matched_strong_word = true;
            let score = (hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
                + word_base
                + (cand.len() as i32) * 1_800
                + edit_pen;
            if has_full_beam && score <= current_best_zh + 1_000 {
                continue;
            }
            if !has_full_beam && current_best_zh != i32::MIN && score <= current_best_zh {
                continue;
            }
            let syls = format_code_syllables(&cand, hit.posting.syl_boundary_mask);
            word_hits.push(DecodedCandidate {
                candidate: Candidate {
                    text: hit.posting.text.to_string(),
                    pinyin: syls.clone(),
                    comment: Some("纠错".to_string()),
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: raw_preedit.len(),
                consumed_clean_bytes: n,
                syllables: syls,
                score,
                is_english: false,
                is_initials: false,
                tail_word_id: base_zh_word_id(&hit),
            });
        }
        if !has_full_beam
            && !is_valid_pinyin_prefix
            && !has_full_len_zh
            && !matched_strong_word
            && full_parse_fallbacks.len() < 3
            && SyllableLattice::build(&cand, &exact_cfg).has_complete_parse
        {
            full_parse_fallbacks.push((cand, edit_pen));
        }
    }

    if word_hits.is_empty() && !has_full_beam && !is_valid_pinyin_prefix && !has_full_len_zh {
        for (cand, edit_pen) in full_parse_fallbacks {
            let exact_only_cfg = ImeConfig {
                fuzzy: exact_cfg.clone(),
                ..config.clone()
            };
            let (cands, _) = SentenceDecoder::decode_with_context_internal(
                &cand,
                dict,
                user_dict,
                &exact_only_cfg,
                now_ms,
                ctx,
                false,
                false,
            );
            if let Some(mut top) = cands.into_iter().next() {
                if !top.is_english && !top.is_initials && top.consumed_clean_bytes == cand.len() {
                    // Require strong phrase quality on multi-word beam repairs so genuine OOV English
                    // tokens (`wetype`) are not hijacked by disconnected rare Chinese characters.
                    let syl_cnt = (top.syllables.split_whitespace().count() as i32).max(1);
                    let len_base = 20_000 + (cand.len() as i32) * 1_800;
                    let raw_beam_score = top.score - len_base;
                    if raw_beam_score >= -5_800 * syl_cnt {
                        top.score = top.score + edit_pen - 800;
                        top.consumed_raw_bytes = raw_preedit.len();
                        top.consumed_clean_bytes = n;
                        top.candidate.comment = Some("纠错".to_string());
                        top.candidate.weight = score_to_display_weight(top.score);
                        if current_best_zh == i32::MIN || top.score > current_best_zh {
                            word_hits.push(top);
                        }
                    }
                }
            }
        }
    }

    word_hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.candidate.text.cmp(&b.candidate.text))
    });
    let mut deduped = Vec::with_capacity(3);
    let mut seen = std::collections::HashSet::<String>::new();
    for c in word_hits {
        if seen.insert(c.candidate.text.clone()) {
            deduped.push(c);
            if deduped.len() >= 3 {
                break;
            }
        }
    }
    deduped
}

#[derive(Debug, Clone, Copy)]
struct LatticeChain<'a> {
    end: usize,
    code_off: u32,
    code_len: u16,
    parent: Option<usize>,
    syl: &'a str,
    bmask: u32,
    syl_count: u8,
    pen: i32,
    fcnt: u8,
}

fn format_chain_syllables(chains: &[LatticeChain<'_>], idx: usize) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(chains[idx].syl_count as usize);
    let mut cur = Some(idx);
    while let Some(i) = cur {
        parts.push(chains[i].syl);
        cur = chains[i].parent;
    }
    parts.reverse();
    parts.join(" ")
}

#[inline]
fn chain_code<'a>(arena: &'a str, chain: &LatticeChain<'_>) -> &'a str {
    let off = chain.code_off as usize;
    let len = chain.code_len as usize;
    &arena[off..off + len]
}

fn build_word_lattice(
    lattice: &SyllableLattice,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    ctx: &DecodeContext<'_>,
) -> Vec<Vec<WordNode>> {
    let n = lattice.clean.len();
    let mut word_nodes_from: Vec<Vec<WordNode>> = vec![Vec::new(); n];
    let has_user_entries = !user_dict.is_empty();
    let ctx_enabled = config.contextual_prediction;

    let mut chains: Vec<LatticeChain<'_>> = Vec::with_capacity(128);
    let mut code_arena = String::with_capacity(512);
    let mut query_indices: Vec<usize> = Vec::with_capacity(128);
    let mut fuzzy_counts_by_span: HashMap<(usize, usize, u8), (usize, usize)> =
        HashMap::with_capacity(64);
    let mut hits_buf: Vec<LayeredHit<'_>> = Vec::with_capacity(160);
    let mut best_by_end_text: HashMap<(usize, &str), WordNode> = HashMap::with_capacity(64);

    for start in 0..n {
        if lattice.edges_from[start].is_empty() {
            continue;
        }
        chains.clear();
        code_arena.clear();
        query_indices.clear();
        fuzzy_counts_by_span.clear();
        best_by_end_text.clear();

        for e in &lattice.edges_from[start] {
            if e.fuzzy_edits >= 2 && n > 8 {
                continue;
            }
            let code_off = code_arena.len() as u32;
            code_arena.push_str(e.syllable);
            chains.push(LatticeChain {
                end: e.end,
                code_off,
                code_len: e.syllable.len() as u16,
                parent: None,
                syl: e.syllable,
                bmask: 0,
                syl_count: 1,
                pen: e.penalty_q16,
                fcnt: e.fuzzy_edits,
            });
        }

        let mut head = 0usize;
        while head < chains.len() {
            let cur = chains[head].end;
            let syl_count = chains[head].syl_count;
            let fcnt = chains[head].fcnt;
            let cur_off = chains[head].code_off as usize;
            let cur_len = chains[head].code_len as usize;
            if usize::from(syl_count) >= MAX_WORD_SYLLABLES
                || cur >= n
                || lattice.edges_from[cur].is_empty()
                || (syl_count >= 1
                    && !dict.has_zh_longer_prefix(&code_arena[cur_off..cur_off + cur_len])
                    && !(has_user_entries
                        && fcnt == 0
                        && user_dict.has_longer_prefix(&code_arena[cur_off..cur_off + cur_len])))
            {
                head += 1;
                continue;
            }
            let pen = chains[head].pen;
            let bmask = chains[head].bmask;
            let next_bmask = if cur_len > 0 {
                bmask | (1u32 << cur_len.min(31))
            } else {
                bmask
            };

            for e in &lattice.edges_from[cur] {
                let next_fcnt = fcnt + e.fuzzy_edits;
                let next_len = syl_count + 1;
                if next_fcnt > 2
                    || (next_fcnt > 1 && next_len > 3)
                    || (next_fcnt > 0 && next_len > 4)
                {
                    continue;
                }
                if next_fcnt > 0 && chains.len() >= 384 {
                    continue;
                }
                code_arena.reserve(cur_len + e.syllable.len());
                let next_off = code_arena.len() as u32;
                code_arena.extend_from_within(cur_off..cur_off + cur_len);
                code_arena.push_str(e.syllable);
                chains.push(LatticeChain {
                    end: e.end,
                    code_off: next_off,
                    code_len: (cur_len + e.syllable.len()) as u16,
                    parent: Some(head),
                    syl: e.syllable,
                    bmask: next_bmask,
                    syl_count: next_len,
                    pen: pen + e.penalty_q16,
                    fcnt: next_fcnt,
                });
            }
            head += 1;
        }

        // Deduplicate `(end, code, boundary_mask)` keeping the lowest-penalty (exact preferred) chain.
        query_indices.extend(0..chains.len());
        query_indices.sort_unstable_by(|&a, &b| {
            let ca = &chains[a];
            let cb = &chains[b];
            ca.end
                .cmp(&cb.end)
                .then_with(|| chain_code(&code_arena, ca).cmp(chain_code(&code_arena, cb)))
                .then_with(|| ca.bmask.cmp(&cb.bmask))
                .then_with(|| cb.pen.cmp(&ca.pen))
                .then_with(|| a.cmp(&b))
        });
        query_indices.dedup_by(|&mut dup, &mut keep| {
            let ca = &chains[dup];
            let cb = &chains[keep];
            ca.end == cb.end
                && ca.bmask == cb.bmask
                && chain_code(&code_arena, ca) == chain_code(&code_arena, cb)
        });

        // Sort deduplicated queries by `(fuzzy_edits ASC, penalty DESC)` so low-edit fuzzy words
        // (e.g. `lanfan` -> `nan fang`) are never starved by higher-edit combinations.
        query_indices.sort_unstable_by(|&a, &b| {
            let ca = &chains[a];
            let cb = &chains[b];
            ca.fcnt
                .cmp(&cb.fcnt)
                .then_with(|| cb.pen.cmp(&ca.pen))
                .then_with(|| chain_code(&code_arena, ca).cmp(chain_code(&code_arena, cb)))
        });

        // Query LayeredDictionary + UserDictStore for each unique `(end, code, bmask)` span.
        for &chain_idx in &query_indices {
            let chain = &chains[chain_idx];
            let end = chain.end;
            let bmask = chain.bmask;
            let syl_count = chain.syl_count;
            let raw_fuzzy_pen = chain.pen;
            let fcnt = chain.fcnt;
            let code = chain_code(&code_arena, chain);
            let is_fuzzy = fcnt > 0;
            if fcnt > 0 {
                let tier = fcnt.min(2);
                let limit = if tier == 1 {
                    if n > 8 {
                        6
                    } else {
                        MAX_SINGLE_FUZZY_PER_SPAN
                    }
                } else {
                    MAX_DOUBLE_FUZZY_PER_SPAN
                };
                let (hit_cnt, attempt_cnt) = fuzzy_counts_by_span
                    .get(&(end, syl_count as usize, tier))
                    .copied()
                    .unwrap_or((0, 0));
                if hit_cnt >= limit || attempt_cnt >= 16 {
                    continue;
                }
            }
            let require_boundary = true;
            let per_layer_limit = if syl_count == 1 {
                if start == 0 && end == n {
                    if is_fuzzy {
                        24
                    } else {
                        SINGLE_SYL_CANDIDATE_LIMIT
                    }
                } else if is_fuzzy {
                    4
                } else if config.fuzzy.enabled {
                    16
                } else {
                    24
                }
            } else if is_fuzzy || config.fuzzy.enabled {
                8
            } else {
                12
            };
            dict.lookup_zh_exact_into(
                code,
                bmask,
                require_boundary,
                per_layer_limit,
                &mut hits_buf,
            );
            if fcnt > 0 {
                let tier = fcnt.min(2);
                let entry = fuzzy_counts_by_span
                    .entry((end, syl_count as usize, tier))
                    .or_insert((0, 0));
                if !hits_buf.is_empty() {
                    entry.0 += 1;
                }
                entry.1 += 1;
            }
            let base_pen = if config.fuzzy.penalty_q16 < 0 {
                config.fuzzy.penalty_q16
            } else {
                -3_840
            };
            let fuzzy_pen = if fcnt >= 2 {
                ((base_pen * 7) / 5).max(raw_fuzzy_pen)
            } else {
                raw_fuzzy_pen
            };
            let has_matching_user = has_user_entries && (!is_fuzzy || config.fuzzy.enabled);
            if hits_buf.is_empty() && !has_matching_user {
                continue;
            }
            let mut syl_display_opt: Option<String> = None;
            // Prefer unsplit single-syllable word over forced 2-syllable split of the same span
            // unless user explicitly separated with `'` (e.g. `xian` -> `先` vs `xi'an` -> `西安`).
            let has_single_syl_cover = syl_count >= 2
                && !(start + 1..end).any(|m| lattice.hard_breaks[m])
                && lattice.edges_from[start]
                    .iter()
                    .any(|e| !e.is_fuzzy && e.end == end);
            let split_penalty = if has_single_syl_cover { -900 } else { 0 };
            if !hits_buf.is_empty() {
                for hit in &hits_buf {
                    // Guard against legacy prebuilt `.tactdict` files where multi-char initials
                    // abbreviations had `syl_boundary_mask == 0` on 1-syllable keys (e.g. `fa` -> `方案`).
                    if syl_count == 1
                        && (hit.posting.syl_boundary_mask == SYL_MASK_INITIALS
                            || ((hit.posting.key_mask & KEY_MASK_INITIALS) != 0
                                && (hit.posting.key_mask & KEY_MASK_MIXED_EN) == 0
                                && hit.posting.text.chars().count() > 1))
                    {
                        continue;
                    }
                    if (hit.posting.key_mask & super::dict_v2::KEY_MASK_ENGLISH) != 0
                        && (hit.posting.key_mask & (KEY_MASK_PINYIN | KEY_MASK_MIXED_EN)) == 0
                    {
                        continue;
                    }
                    let rare_compound_penalty =
                        if syl_count >= 2 && (hit.posting.unigram_q16 as i32) < 2_600 {
                            let mult = if syl_count >= 4 {
                                5
                            } else if hit.posting.unigram_q16 < 2_200 {
                                4
                            } else {
                                3
                            };
                            -((2_600 - hit.posting.unigram_q16 as i32) * mult)
                        } else {
                            0
                        };
                    let text_ref = hit.posting.text;
                    let raw_user_boost = if has_user_entries {
                        user_dict.boost_for(code, text_ref, now_ms)
                    } else {
                        0
                    };
                    let (user_boost, max_node_score) = if syl_count == 1 {
                        (
                            (raw_user_boost / 8).clamp(0, 1_400),
                            SINGLE_SYL_MAX_SCORE_Q16,
                        )
                    } else {
                        ((raw_user_boost / 2).clamp(0, 4_000), -3_200)
                    };
                    let ctx_boost = contextual_node_boost(
                        hit.layer_index,
                        text_ref,
                        syl_count == 1,
                        ctx,
                        now_ms,
                        ctx_enabled,
                    );
                    let multi_syl_fuzzy_pen =
                        if fcnt == 1 && syl_count >= 2 && hit.posting.unigram_q16 < 6_000 {
                            -2_000
                        } else {
                            0
                        };
                    let sentence_final_ba_bias =
                        if syl_count == 1 && end == n && start > 0 && n >= 6 && code == "ba" {
                            if text_ref == "吧" {
                                1_050
                            } else if text_ref == "把" {
                                -950
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                    let score = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
                        + fuzzy_pen
                        + multi_syl_fuzzy_pen
                        + split_penalty
                        + rare_compound_penalty
                        + sentence_final_ba_bias
                        + user_boost
                        + ctx_boost)
                        .min(max_node_score);
                    upsert_word_node_borrowed(
                        &mut best_by_end_text,
                        end,
                        hit.base_zh_word_id,
                        text_ref,
                        || {
                            syl_display_opt
                                .get_or_insert_with(|| format_chain_syllables(&chains, chain_idx))
                                .clone()
                        },
                        score,
                        is_fuzzy,
                    );
                }
            }

            // Also include any user-learned / auto-formed word for `code` matching this chain's syllables.
            if has_matching_user {
                let user_hits = user_dict.lookup_exact(code);
                if !user_hits.is_empty() {
                    let syl_display = syl_display_opt
                        .get_or_insert_with(|| format_chain_syllables(&chains, chain_idx));
                    for u in user_hits {
                        if (!u.syllables.is_empty()
                            && !u.syllables.eq_ignore_ascii_case(syl_display))
                            || hits_buf.iter().any(|h| h.posting.text == u.text)
                        {
                            continue;
                        }
                        let raw_user_boost = u.effective_boost_q16(now_ms);
                        let cache_boost = if syl_count >= 2 && ctx_enabled {
                            ctx.session_cache
                                .map_or(0, |s| s.cache_boost_for_word(&u.text, now_ms))
                        } else {
                            0
                        };
                        let score = if syl_count == 1 {
                            ((4_800 - WORD_ANCHOR_Q16)
                                + fuzzy_pen
                                + (raw_user_boost / 8).clamp(0, 1_400))
                            .min(SINGLE_SYL_MAX_SCORE_Q16)
                        } else {
                            // OOV user-learned words start conservatively on 1 hit and climb on repeat use.
                            ((3_200 - WORD_ANCHOR_Q16)
                                + fuzzy_pen
                                + split_penalty
                                + (raw_user_boost / 2).clamp(0, 5_600)
                                + cache_boost)
                                .min(-3_200)
                        };
                        upsert_word_node_borrowed(
                            &mut best_by_end_text,
                            end,
                            0,
                            &u.text,
                            || u.syllables.clone(),
                            score,
                            is_fuzzy,
                        );
                    }
                }
            }
        }

        word_nodes_from[start] = best_by_end_text.drain().map(|(_, v)| v).collect();
        word_nodes_from[start].sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.is_fuzzy.cmp(&b.is_fuzzy))
                .then_with(|| a.end.cmp(&b.end))
                .then_with(|| a.text.cmp(&b.text))
        });
    }

    word_nodes_from
}

fn cmp_beam_state(a: &BeamState, b: &BeamState) -> std::cmp::Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| b.exact_only.cmp(&a.exact_only))
        .then_with(|| a.text.cmp(&b.text))
        .then_with(|| a.last_word_id.cmp(&b.last_word_id))
        .then_with(|| a.syllables.cmp(&b.syllables))
}

fn dedup_beams_by_text(mut beams: Vec<BeamState>, limit: usize) -> Vec<BeamState> {
    beams.sort_by(cmp_beam_state);
    let mut out: Vec<BeamState> = Vec::with_capacity(limit);
    for beam in beams {
        if !out.iter().any(|b| b.text == beam.text) {
            out.push(beam);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn take_distinct_text_beams(beams: &[BeamState], limit: usize) -> Vec<&BeamState> {
    let mut out: Vec<&BeamState> = Vec::with_capacity(limit);
    for beam in beams {
        if !out.iter().any(|b| b.text == beam.text) {
            out.push(beam);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn select_diverse_partial_words<'a>(
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    nodes: &'a [WordNode],
    n: usize,
    ctx: &DecodeContext<'_>,
    now_ms: u64,
    ctx_enabled: bool,
    limit: usize,
) -> Vec<(&'a WordNode, i32)> {
    let mut scored: Vec<(&WordNode, i32)> = nodes
        .iter()
        .filter(|w| w.end < n && w.syllables.contains(' '))
        .map(|w| {
            let bg = combined_bigram_bonus_with_alt(
                dict,
                user_dict,
                ctx.prev_word_id,
                ctx.prev_word_id_alt,
                ctx.prev_cjk_text,
                w.word_id,
                &w.text,
                now_ms,
                ctx_enabled,
            );
            (w, w.score + bg + (w.end as i32) * 400 + 8_000)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.end.cmp(&a.0.end))
            .then_with(|| a.0.is_fuzzy.cmp(&b.0.is_fuzzy))
            .then_with(|| a.0.text.cmp(&b.0.text))
    });

    if scored.len() <= limit {
        return scored;
    }

    let primary_cap = limit.saturating_sub(6).min(scored.len());
    let mut selected: Vec<(&WordNode, i32)> = Vec::with_capacity(limit);
    let mut seen_ends: Vec<usize> = Vec::with_capacity(12);
    let mut picked = vec![false; scored.len()];

    for (idx, &(w, sc)) in scored.iter().take(primary_cap).enumerate() {
        selected.push((w, sc));
        picked[idx] = true;
        if !seen_ends.contains(&w.end) {
            seen_ends.push(w.end);
        }
    }

    for (idx, &(w, sc)) in scored.iter().enumerate() {
        if selected.len() >= limit {
            break;
        }
        if !picked[idx] && !seen_ends.contains(&w.end) {
            seen_ends.push(w.end);
            selected.push((w, sc));
            picked[idx] = true;
        }
    }

    for (idx, &(w, sc)) in scored.iter().enumerate() {
        if selected.len() >= limit {
            break;
        }
        if !picked[idx] {
            selected.push((w, sc));
        }
    }

    selected.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.end.cmp(&a.0.end))
            .then_with(|| a.0.is_fuzzy.cmp(&b.0.is_fuzzy))
            .then_with(|| a.0.text.cmp(&b.0.text))
    });
    selected
}

fn has_valid_continuation(lattice: &SyllableLattice, pos: usize, u_v: bool) -> bool {
    pos < lattice.clean.len()
        && (!lattice.edges_from[pos].is_empty()
            || (!lattice.has_complete_parse
                && super::syllable::is_valid_syllable_prefix_with_u_v(&lattice.clean[pos..], u_v)))
}

fn resolve_primary_first_syl_end(
    lattice: &SyllableLattice,
    zh_candidates: &[DecodedCandidate],
    display_segs: &[String],
    u_v: bool,
) -> Option<usize> {
    let n = lattice.clean.len();
    if let Some(top) = zh_candidates.first() {
        if !top.is_english && !top.is_initials && top.consumed_clean_bytes == n {
            if let Some(first_tok) = top.syllables.split_whitespace().next() {
                if first_tok.len() == n {
                    return None;
                }
                if first_tok.len() < n
                    && lattice.edges_from[0]
                        .iter()
                        .any(|e| !e.is_fuzzy && e.end == first_tok.len())
                {
                    return Some(first_tok.len());
                }
            }
        }
    }
    if let Some(seg) = display_segs.first() {
        if seg.len() < n
            && lattice.edges_from[0]
                .iter()
                .any(|e| !e.is_fuzzy && e.end == seg.len())
        {
            return Some(seg.len());
        }
    }
    lattice.edges_from[0]
        .iter()
        .filter(|e| !e.is_fuzzy && e.end < n && has_valid_continuation(lattice, e.end, u_v))
        .map(|e| e.end)
        .max()
        .or_else(|| {
            lattice.edges_from[0]
                .iter()
                .filter(|e| !e.is_fuzzy && e.end < n)
                .map(|e| e.end)
                .max()
        })
}

#[allow(clippy::too_many_arguments)]
fn collect_first_syllable_partial_words(
    lattice: &SyllableLattice,
    zh_candidates: &[DecodedCandidate],
    display_segs: &[String],
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    ctx: &DecodeContext<'_>,
) -> Vec<(WordNode, i32)> {
    let n = lattice.clean.len();
    if n == 0 || lattice.edges_from[0].is_empty() {
        return Vec::new();
    }

    let primary_first_end =
        resolve_primary_first_syl_end(lattice, zh_candidates, display_segs, config.fuzzy.u_v);
    let has_user_entries = !user_dict.is_empty();
    let ctx_enabled = config.contextual_prediction;

    let mut exact_edges: Vec<&super::syllable::LatticeEdge> = Vec::new();
    let mut fuzzy_edges: Vec<&super::syllable::LatticeEdge> = Vec::new();
    for e in &lattice.edges_from[0] {
        if e.end >= n {
            continue;
        }
        if !e.is_fuzzy {
            exact_edges.push(e);
        } else if e.fuzzy_edits <= 1 {
            fuzzy_edges.push(e);
        }
    }
    fuzzy_edges.sort_by(|a, b| {
        (Some(a.end) != primary_first_end)
            .cmp(&(Some(b.end) != primary_first_end))
            .then_with(|| b.penalty_q16.cmp(&a.penalty_q16))
            .then_with(|| a.syllable.cmp(b.syllable))
    });

    let mut selected_edges: Vec<(&super::syllable::LatticeEdge, usize)> = Vec::new();
    for e in exact_edges {
        let limit = if Some(e.end) == primary_first_end {
            SINGLE_SYL_CANDIDATE_LIMIT
        } else if has_valid_continuation(lattice, e.end, config.fuzzy.u_v) {
            SECONDARY_FIRST_SYL_LIMIT
        } else {
            continue;
        };
        selected_edges.push((e, limit));
    }

    let mut fuzzy_taken = 0usize;
    for e in fuzzy_edges {
        if fuzzy_taken >= MAX_FUZZY_FIRST_SYL_EDGES {
            break;
        }
        let limit = if Some(e.end) == primary_first_end {
            SECONDARY_FIRST_SYL_LIMIT
        } else if has_valid_continuation(lattice, e.end, config.fuzzy.u_v) {
            12
        } else {
            continue;
        };
        selected_edges.push((e, limit));
        fuzzy_taken += 1;
    }

    let mut hits_buf: Vec<LayeredHit<'_>> = Vec::with_capacity(SINGLE_SYL_CANDIDATE_LIMIT);
    let mut best_by_end_text: HashMap<(usize, &str), WordNode> =
        HashMap::with_capacity(SINGLE_SYL_CANDIDATE_LIMIT);
    for (edge, per_layer_limit) in selected_edges {
        let code = edge.syllable;
        dict.lookup_zh_exact_into(code, 0, true, per_layer_limit, &mut hits_buf);
        let has_matching_user = has_user_entries && (!edge.is_fuzzy || config.fuzzy.enabled);
        if hits_buf.is_empty() && !has_matching_user {
            continue;
        }

        for hit in &hits_buf {
            if hit.posting.syl_boundary_mask == SYL_MASK_INITIALS
                || ((hit.posting.key_mask & KEY_MASK_INITIALS) != 0
                    && (hit.posting.key_mask & KEY_MASK_MIXED_EN) == 0
                    && hit.posting.text.chars().count() > 1)
            {
                continue;
            }
            if (hit.posting.key_mask & super::dict_v2::KEY_MASK_ENGLISH) != 0
                && (hit.posting.key_mask & (KEY_MASK_PINYIN | KEY_MASK_MIXED_EN)) == 0
            {
                continue;
            }
            let text_ref = hit.posting.text;
            let raw_user_boost = if has_user_entries {
                user_dict.boost_for(code, text_ref, now_ms)
            } else {
                0
            };
            let user_boost = (raw_user_boost / 8).clamp(0, 1_400);
            let ctx_boost =
                contextual_node_boost(hit.layer_index, text_ref, true, ctx, now_ms, ctx_enabled);
            let score = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
                + edge.penalty_q16
                + user_boost
                + ctx_boost)
                .min(SINGLE_SYL_MAX_SCORE_Q16);
            upsert_word_node_borrowed(
                &mut best_by_end_text,
                edge.end,
                hit.base_zh_word_id,
                text_ref,
                || edge.syllable.to_string(),
                score,
                edge.is_fuzzy,
            );
        }

        if has_matching_user {
            for u in user_dict.lookup_exact(code) {
                if (!u.syllables.is_empty() && !u.syllables.eq_ignore_ascii_case(code))
                    || hits_buf.iter().any(|h| h.posting.text == u.text)
                {
                    continue;
                }
                let raw_user_boost = u.effective_boost_q16(now_ms);
                let score = ((4_800 - WORD_ANCHOR_Q16)
                    + edge.penalty_q16
                    + (raw_user_boost / 8).clamp(0, 1_400))
                .min(SINGLE_SYL_MAX_SCORE_Q16);
                upsert_word_node_borrowed(
                    &mut best_by_end_text,
                    edge.end,
                    0,
                    &u.text,
                    || u.syllables.clone(),
                    score,
                    edge.is_fuzzy,
                );
            }
        }
    }

    best_by_end_text
        .into_values()
        .map(|w| {
            let bg = combined_bigram_bonus_with_alt(
                dict,
                user_dict,
                ctx.prev_word_id,
                ctx.prev_word_id_alt,
                ctx.prev_cjk_text,
                w.word_id,
                &w.text,
                now_ms,
                ctx_enabled,
            );
            let sc = w.score + bg + (w.end as i32) * 400 + 8_000;
            (w, sc)
        })
        .collect()
}

fn upsert_word_node_borrowed<'a, F: FnOnce() -> String>(
    map: &mut HashMap<(usize, &'a str), WordNode>,
    end: usize,
    word_id: u32,
    text: &'a str,
    make_syllables: F,
    score: i32,
    is_fuzzy: bool,
) {
    match map.get_mut(&(end, text)) {
        Some(existing) => {
            if word_id != 0 {
                existing.word_id = word_id;
            }
            if score > existing.score {
                existing.syllables = make_syllables();
                existing.score = score;
                existing.is_fuzzy = is_fuzzy;
            }
        }
        None => {
            map.insert(
                (end, text),
                WordNode {
                    end,
                    word_id,
                    text: text.to_string(),
                    syllables: make_syllables(),
                    score,
                    is_fuzzy,
                },
            );
        }
    }
}

fn score_to_display_weight(score: i32) -> u32 {
    (score.saturating_add(40_000)).max(1) as u32
}

fn is_pure_initials_hit(hit: &LayeredHit<'_>) -> bool {
    if hit.posting.syl_boundary_mask == SYL_MASK_INITIALS {
        return true;
    }
    if (hit.posting.key_mask & KEY_MASK_PINYIN) == 0 && hit.layer_kind == DictLayerKind::BaseZh {
        return true;
    }
    (hit.posting.key_mask & KEY_MASK_INITIALS) != 0
        && hit.posting.syl_boundary_mask == 0
        && (hit.posting.key_mask & KEY_MASK_MIXED_EN) == 0
        && hit.posting.text.chars().count() > 1
}

fn format_code_syllables(code: &str, syl_boundary_mask: u32) -> String {
    let bits = syl_boundary_mask & !1u32;
    if bits == 0 || code.is_empty() {
        return code.to_string();
    }
    let mut out = String::with_capacity(code.len() + 8);
    let mut prev = 0usize;
    let mut rem = bits;
    while rem != 0 {
        let b = rem.trailing_zeros() as usize;
        rem &= rem - 1;
        if b > prev && b < code.len() && code.is_char_boundary(b) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&code[prev..b]);
            prev = b;
        }
    }
    if prev < code.len() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&code[prev..]);
    }
    out
}

fn split_tail_apostrophe_segments(
    tail: &str,
    tail_breaks: &[bool],
    u_v: bool,
) -> Option<Vec<String>> {
    let mut segs = Vec::new();
    let mut start = 0usize;
    for (idx, &is_brk) in tail_breaks.iter().enumerate() {
        if is_brk && idx > start {
            segs.push(&tail[start..idx]);
            start = idx;
        }
    }
    if start < tail.len() {
        segs.push(&tail[start..]);
    }
    if segs.len() < 2 {
        return None;
    }
    let mut norm_segs = Vec::with_capacity(segs.len());
    for (idx, seg) in segs.iter().enumerate() {
        let mapped = if u_v {
            super::syllable::map_jqxy_v_prefix(seg).unwrap_or_else(|| (*seg).to_string())
        } else {
            (*seg).to_string()
        };
        let is_last = idx + 1 == segs.len();
        let valid = if mapped.len() == 1 {
            true
        } else if is_last {
            super::syllable::is_valid_syllable_prefix_with_u_v(&mapped, u_v)
        } else {
            super::syllable::is_valid_pinyin_syllable(&mapped)
                || super::syllable::is_valid_syllable_prefix_with_u_v(&mapped, u_v)
        };
        if !valid {
            return None;
        }
        norm_segs.push(mapped);
    }
    Some(norm_segs)
}

struct TailPushContext<'a> {
    raw_preedit_len: usize,
    clean_len: usize,
    tail_len: usize,
    now_ms: u64,
    has_user_entries: bool,
    ctx_enabled: bool,
    dict: &'a LayeredDictionary,
    user_dict: &'a UserDictStore,
    decode_ctx: &'a DecodeContext<'a>,
}

fn push_dict_tail_hit(
    ctx: &TailPushContext<'_>,
    beam: &BeamState,
    code: &str,
    hit: &LayeredHit<'_>,
    apostrophe_bonus: i32,
    out: &mut Vec<DecodedCandidate>,
) {
    if is_pure_initials_hit(hit) {
        return;
    }
    let tail_text = hit.posting.text;
    let is_single_syl = hit.posting.syl_boundary_mask == 0;
    let raw_user = if ctx.has_user_entries {
        ctx.user_dict.boost_for(code, tail_text, ctx.now_ms)
    } else {
        0
    };
    let user_boost = if is_single_syl {
        (raw_user / 8).clamp(0, 1_400)
    } else {
        raw_user
    };
    let max_tail = if is_single_syl {
        SINGLE_SYL_MAX_SCORE_Q16
    } else {
        i32::MAX
    };
    let rare_compound_penalty = if !is_single_syl && (hit.posting.unigram_q16 as i32) < 2_600 {
        -((2_600 - hit.posting.unigram_q16 as i32) * 3)
    } else {
        0
    };
    let node_ctx_boost = contextual_node_boost(
        hit.layer_index,
        tail_text,
        is_single_syl,
        ctx.decode_ctx,
        ctx.now_ms,
        ctx.ctx_enabled,
    );
    let tail_node = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
        + rare_compound_penalty
        + user_boost
        + node_ctx_boost)
        .min(max_tail);
    let bigram_bonus = combined_bigram_bonus(
        ctx.dict,
        ctx.user_dict,
        beam.last_word_id,
        &beam.last_word_text,
        hit.base_zh_word_id,
        tail_text,
        ctx.now_ms,
        ctx.ctx_enabled,
    );
    let extra_pen = (code.len().saturating_sub(ctx.tail_len) as i32)
        * if apostrophe_bonus > 0 { 25 } else { 200 };
    let single_char_tail_pen =
        if ctx.tail_len == 1 && apostrophe_bonus == 0 && tail_text.chars().count() == 1 {
            -4_500
        } else {
            0
        };
    let score = beam.score + tail_node + bigram_bonus - extra_pen
        + single_char_tail_pen
        + apostrophe_bonus
        + 28_000;
    let tail_syls = format_code_syllables(code, hit.posting.syl_boundary_mask);
    let full_syls = if beam.syllables.is_empty() {
        tail_syls
    } else {
        format!("{} {tail_syls}", beam.syllables)
    };
    out.push(DecodedCandidate {
        candidate: Candidate {
            text: format!("{}{}", beam.text, tail_text),
            pinyin: full_syls.clone(),
            comment: Some(code.to_string()),
            weight: score_to_display_weight(score),
        },
        consumed_raw_bytes: ctx.raw_preedit_len,
        consumed_clean_bytes: ctx.clean_len,
        syllables: full_syls,
        score,
        is_english: false,
        is_initials: false,
        tail_word_id: base_zh_word_id(hit),
    });
}

fn push_user_tail_hit(
    ctx: &TailPushContext<'_>,
    beam: &BeamState,
    u: &super::user_dict::UserWordEntry,
    out: &mut Vec<DecodedCandidate>,
) {
    let is_single_syl = !u.syllables.contains(' ');
    let raw_user = u.effective_boost_q16(ctx.now_ms);
    let tail_node = if is_single_syl {
        ((4_800 - WORD_ANCHOR_Q16) + (raw_user / 8).clamp(0, 1_400)).min(SINGLE_SYL_MAX_SCORE_Q16)
    } else {
        (3_200 - WORD_ANCHOR_Q16) + raw_user
    };
    let bigram_bonus = combined_bigram_bonus(
        ctx.dict,
        ctx.user_dict,
        beam.last_word_id,
        &beam.last_word_text,
        0,
        &u.text,
        ctx.now_ms,
        ctx.ctx_enabled,
    );
    let extra_pen = (u.code.len().saturating_sub(ctx.tail_len) as i32) * 150;
    let score = beam.score + tail_node + bigram_bonus - extra_pen + 28_000;
    let full_syls = if beam.syllables.is_empty() {
        u.syllables.clone()
    } else {
        format!("{} {}", beam.syllables, u.syllables)
    };
    out.push(DecodedCandidate {
        candidate: Candidate {
            text: format!("{}{}", beam.text, u.text),
            pinyin: full_syls.clone(),
            comment: Some(u.code.clone()),
            weight: score_to_display_weight(score),
        },
        consumed_raw_bytes: ctx.raw_preedit_len,
        consumed_clean_bytes: ctx.clean_len,
        syllables: full_syls,
        score,
        is_english: false,
        is_initials: false,
        tail_word_id: 0,
    });
}

fn push_tail_initials_candidates(
    ctx: &TailPushContext<'_>,
    tail: &str,
    beams_at_pos: &[BeamState],
    allow_single_char_last_word: bool,
    out: &mut Vec<DecodedCandidate>,
) {
    const TAIL_INITIALS_PENALTY_Q16: i32 = 1_500;
    let dict_hits: Vec<LayeredHit<'_>> = ctx.dict.lookup_zh_initials(tail, 16);
    let user_hits = if ctx.has_user_entries {
        ctx.user_dict.lookup_initials(tail, ctx.now_ms)
    } else {
        Vec::new()
    };
    if dict_hits.is_empty() && user_hits.is_empty() {
        return;
    }

    for beam in take_distinct_text_beams(beams_at_pos, 4) {
        let is_multi_char_tail = beam.last_word_text.chars().count() >= 2;
        if !allow_single_char_last_word && !is_multi_char_tail && !tail.starts_with(['a', 'e', 'o'])
        {
            continue;
        }
        for hit in &dict_hits {
            let base_bonus = if is_multi_char_tail && hit.posting.unigram_q16 >= 5_500 {
                29_500
            } else if is_multi_char_tail {
                27_000
            } else {
                23_500
            };
            let rare_penalty = if hit.posting.text.chars().count() >= 2
                && (hit.posting.unigram_q16 as i32) < 2_150
            {
                -((2_150 - hit.posting.unigram_q16 as i32) * 3)
            } else {
                0
            };
            let node_ctx_boost = contextual_node_boost(
                hit.layer_index,
                hit.posting.text,
                false,
                ctx.decode_ctx,
                ctx.now_ms,
                ctx.ctx_enabled,
            );
            let tail_node =
                (hit.effective_unigram_q16 - WORD_ANCHOR_Q16) + rare_penalty + node_ctx_boost;
            let bigram_bonus = combined_bigram_bonus(
                ctx.dict,
                ctx.user_dict,
                beam.last_word_id,
                &beam.last_word_text,
                hit.base_zh_word_id,
                hit.posting.text,
                ctx.now_ms,
                ctx.ctx_enabled,
            );
            let score =
                beam.score + tail_node + bigram_bonus - TAIL_INITIALS_PENALTY_Q16 + base_bonus;
            let full_syls = if beam.syllables.is_empty() {
                tail.to_string()
            } else {
                format!("{} {tail}", beam.syllables)
            };
            out.push(DecodedCandidate {
                candidate: Candidate {
                    text: format!("{}{}", beam.text, hit.posting.text),
                    pinyin: full_syls.clone(),
                    comment: Some(tail.to_string()),
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: ctx.raw_preedit_len,
                consumed_clean_bytes: ctx.clean_len,
                syllables: full_syls,
                score,
                is_english: false,
                is_initials: true,
                tail_word_id: base_zh_word_id(hit),
            });
        }
        for u in user_hits.iter().take(6) {
            let tail_node = (3_200 - WORD_ANCHOR_Q16) + u.effective_boost_q16(ctx.now_ms);
            let bigram_bonus = combined_bigram_bonus(
                ctx.dict,
                ctx.user_dict,
                beam.last_word_id,
                &beam.last_word_text,
                0,
                &u.text,
                ctx.now_ms,
                ctx.ctx_enabled,
            );
            let score = beam.score + tail_node + bigram_bonus - TAIL_INITIALS_PENALTY_Q16 + 27_000;
            let full_syls = if beam.syllables.is_empty() {
                u.syllables.clone()
            } else {
                format!("{} {}", beam.syllables, u.syllables)
            };
            out.push(DecodedCandidate {
                candidate: Candidate {
                    text: format!("{}{}", beam.text, u.text),
                    pinyin: full_syls.clone(),
                    comment: Some(tail.to_string()),
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: ctx.raw_preedit_len,
                consumed_clean_bytes: ctx.clean_len,
                syllables: full_syls,
                score,
                is_english: false,
                is_initials: false,
                tail_word_id: 0,
            });
        }
    }
}

#[inline]
fn base_zh_word_id(hit: &LayeredHit<'_>) -> u32 {
    hit.base_zh_word_id
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn combined_bigram_bonus(
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    prev_word_id: u32,
    prev_text: &str,
    next_word_id: u32,
    next_text: &str,
    now_ms: u64,
    ctx_enabled: bool,
) -> i32 {
    combined_bigram_bonus_with_alt(
        dict,
        user_dict,
        prev_word_id,
        0,
        prev_text,
        next_word_id,
        next_text,
        now_ms,
        ctx_enabled,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn combined_bigram_bonus_with_alt(
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    prev_word_id: u32,
    prev_word_id_alt: u32,
    prev_text: &str,
    next_word_id: u32,
    next_text: &str,
    now_ms: u64,
    ctx_enabled: bool,
) -> i32 {
    let static_bg = if next_word_id != 0 {
        let primary = if prev_word_id != 0 {
            dict.lookup_bigram(prev_word_id, next_word_id)
                .map(|b| ((b as i32) * 5) / 4)
                .unwrap_or(0)
        } else {
            0
        };
        let alt = if prev_word_id_alt != 0 {
            dict.lookup_bigram(prev_word_id_alt, next_word_id)
                .map(|b| (((b as i32) * 5) / 4 * 3) / 4)
                .unwrap_or(0)
        } else {
            0
        };
        primary.max(alt)
    } else {
        0
    };
    let personal_bg = if ctx_enabled && !prev_text.is_empty() && user_dict.bigram_count() > 0 {
        user_dict.bigram_boost_for_context(prev_text, next_text, now_ms)
    } else {
        0
    };
    (static_bg + personal_bg).clamp(0, 5_200)
}

#[inline]
fn contextual_node_boost(
    hit_layer_index: usize,
    text: &str,
    is_single_syl: bool,
    ctx: &DecodeContext<'_>,
    now_ms: u64,
    ctx_enabled: bool,
) -> i32 {
    if !ctx_enabled {
        return 0;
    }
    let topic_boost = if hit_layer_index >= 2 {
        ctx.topic_layer_boosts
            .get(hit_layer_index - 2)
            .copied()
            .unwrap_or(0)
    } else {
        0
    };
    let cache_boost = if !is_single_syl {
        ctx.session_cache
            .map_or(0, |s| s.cache_boost_for_word(text, now_ms))
    } else {
        0
    };
    let surrounding_rep_boost = if !is_single_syl && !ctx.surrounding_text.is_empty() {
        let char_len = text.chars().count();
        if char_len >= 2 && ctx.surrounding_text.contains(text) {
            if char_len >= 3 {
                1_650
            } else {
                1_450
            }
        } else {
            0
        }
    } else {
        0
    };
    (topic_boost + cache_boost + surrounding_rep_boost).clamp(0, 2_400)
}

fn fuzzy_prefix_variants(
    token: &str,
    lattice: Option<&SyllableLattice>,
    fuzzy: &super::FuzzyPinyinConfig,
    limit: usize,
) -> Vec<(String, i32)> {
    if !fuzzy.enabled || token.len() < 2 || limit == 0 {
        return Vec::new();
    }
    let pen = if fuzzy.penalty_q16 < 0 {
        fuzzy.penalty_q16
    } else {
        -3_840
    };
    let mut out: Vec<(String, i32)> = Vec::new();
    let mut push = |s: String, p: i32| {
        if s == token {
            return;
        }
        if let Some(existing) = out.iter_mut().find(|(k, _)| k == &s) {
            if p > existing.1 {
                existing.1 = p;
            }
        } else {
            out.push((s, p));
        }
    };
    if let Some(lat) = lattice {
        for e in &lat.edges_from[0] {
            if e.is_fuzzy && e.fuzzy_edits == 1 && e.end < lat.clean.len() {
                let tail = &lat.clean[e.end..];
                if tail.len() <= 5 && !(e.end + 1..lat.clean.len()).any(|m| lat.hard_breaks[m]) {
                    push(format!("{}{tail}", e.syllable), e.penalty_q16);
                }
            }
        }
    }
    let swap_pairs: &[(&str, &str, bool)] = &[
        ("zh", "z", fuzzy.z_zh),
        ("z", "zh", fuzzy.z_zh),
        ("ch", "c", fuzzy.c_ch),
        ("c", "ch", fuzzy.c_ch),
        ("sh", "s", fuzzy.s_sh),
        ("s", "sh", fuzzy.s_sh),
        ("n", "l", fuzzy.l_n),
        ("l", "n", fuzzy.l_n),
        ("r", "l", fuzzy.r_l),
        ("l", "r", fuzzy.r_l),
        ("f", "h", fuzzy.f_h),
        ("h", "f", fuzzy.f_h),
        ("k", "g", fuzzy.k_g),
        ("g", "k", fuzzy.k_g),
    ];
    for &(from, to, enabled) in swap_pairs {
        if enabled {
            if let Some(rest) = token.strip_prefix(from) {
                if !rest.is_empty() && !matches!(rest.as_bytes()[0], b'h') {
                    push(format!("{to}{rest}"), pen);
                }
            }
        }
    }
    out.truncate(limit);
    out
}

fn hard_breaks_respect_syllables(hard_breaks: &[bool], syllables: &str) -> bool {
    if !hard_breaks.iter().any(|&b| b) {
        return true;
    }
    let mut off = 0usize;
    let mut boundaries = Vec::new();
    for tok in syllables.split_whitespace() {
        off += tok.len();
        boundaries.push(off);
    }
    hard_breaks
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, &b)| b)
        .all(|(idx, _)| boundaries.binary_search(&idx).is_ok())
}

fn hard_breaks_respect_code(hard_breaks: &[bool], code: &str, syl_boundary_mask: u32) -> bool {
    if !hard_breaks.iter().any(|&b| b) {
        return true;
    }
    let syls = format_code_syllables(code, syl_boundary_mask);
    hard_breaks_respect_syllables(hard_breaks, &syls)
}

fn align_segmented_preedit_to_syllables(
    clean: &str,
    syls: &str,
    fuzzy: &super::FuzzyPinyinConfig,
) -> Option<String> {
    let mut parts = Vec::new();
    let mut offset = 0usize;
    for tok in syls.split_whitespace() {
        let end = offset.checked_add(tok.len())?;
        if end > clean.len() || !clean.is_char_boundary(end) {
            return None;
        }
        let slice = &clean[offset..end];
        super::syllable::canonicalize_for_lattice(slice, fuzzy)?;
        parts.push(slice);
        offset = end;
    }
    if offset == clean.len() && !parts.is_empty() {
        Some(parts.join("'"))
    } else {
        None
    }
}

fn lookup_zh_mixed_apostrophe_uv<'a>(
    dict: &'a LayeredDictionary,
    segs: &[&str],
    u_v: bool,
    max_results: usize,
) -> Vec<(&'a str, LayeredHit<'a>, usize)> {
    let mut hits = dict.lookup_zh_mixed_apostrophe(segs, max_results);
    if !u_v || segs.is_empty() {
        return hits;
    }
    let mut variant_hits = false;
    for idx in 0..segs.len().min(2) {
        let seg = segs[idx];
        let alt = if let Some(rest) = seg.strip_prefix("lue") {
            Some(format!("lve{rest}"))
        } else if let Some(rest) = seg.strip_prefix("lve") {
            Some(format!("lue{rest}"))
        } else if let Some(rest) = seg.strip_prefix("nue") {
            Some(format!("nve{rest}"))
        } else if let Some(rest) = seg.strip_prefix("nve") {
            Some(format!("nue{rest}"))
        } else {
            super::syllable::orthographic_uv_sibling(seg).map(str::to_string)
        };
        if let Some(alt_seg) = alt {
            let mut alt_segs = segs.to_vec();
            alt_segs[idx] = alt_seg.as_str();
            hits.extend(dict.lookup_zh_mixed_apostrophe(&alt_segs, max_results));
            variant_hits = true;
        }
    }
    if variant_hits {
        hits.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.effective_unigram_q16.cmp(&a.1.effective_unigram_q16))
                .then_with(|| a.0.len().cmp(&b.0.len()))
                .then_with(|| a.1.posting.text.cmp(b.1.posting.text))
        });
        let mut deduped: Vec<(&'a str, LayeredHit<'a>, usize)> = Vec::with_capacity(hits.len());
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
        return deduped;
    }
    hits
}

#[allow(clippy::too_many_arguments)]
fn collect_beam_tail_prefix_completions(
    raw_preedit: &str,
    lattice: &SyllableLattice,
    beams: &[Vec<BeamState>],
    longest_reached: usize,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
    decode_ctx: &DecodeContext<'_>,
    out: &mut Vec<DecodedCandidate>,
) {
    const MAX_TAIL_BYTES: usize = 16;
    let n = lattice.clean.len();
    if n < 3 {
        return;
    }
    let has_user_entries = !user_dict.is_empty();
    let ctx_enabled = config.contextual_prediction;
    let min_pos = n.saturating_sub(MAX_TAIL_BYTES).max(1);
    let max_pos = if n >= 2 && lattice.hard_breaks[n - 1] {
        n - 1
    } else {
        n - 2
    };
    let max_tail_positions = if n > 14 { 3 } else { 5 };
    let tail_beams_limit = if n > 14 { 2 } else { 4 };
    let mut queried_positions = 0usize;

    for pos in (min_pos..=max_pos).rev() {
        if queried_positions >= max_tail_positions {
            break;
        }
        if n > 14 && pos + 8 < longest_reached {
            break;
        }
        if beams[pos].is_empty() {
            continue;
        }
        let tail = &lattice.clean[pos..n];
        let has_tail_breaks = (pos + 1..n).any(|m| lattice.hard_breaks[m]);

        if has_tail_breaks {
            let Some(norm_segs) = split_tail_apostrophe_segments(
                tail,
                &lattice.hard_breaks[pos..n],
                config.fuzzy.u_v,
            ) else {
                continue;
            };
            queried_positions += 1;
            let seg_refs: Vec<&str> = norm_segs.iter().map(String::as_str).collect();
            let hits = lookup_zh_mixed_apostrophe_uv(dict, &seg_refs, config.fuzzy.u_v, 10);
            let user_hits = if has_user_entries {
                user_dict.lookup_mixed_prefix(&seg_refs, 6, now_ms)
            } else {
                Vec::new()
            };
            let ctx = TailPushContext {
                raw_preedit_len: raw_preedit.len(),
                clean_len: n,
                tail_len: tail.len(),
                now_ms,
                has_user_entries,
                ctx_enabled,
                dict,
                user_dict,
                decode_ctx,
            };
            if hits.is_empty() && user_hits.is_empty() {
                if (4..=8).contains(&seg_refs.len()) {
                    for beam in take_distinct_text_beams(&beams[pos], tail_beams_limit) {
                        for split in 2..=(seg_refs.len() - 2) {
                            let left_hits = lookup_zh_mixed_apostrophe_uv(
                                dict,
                                &seg_refs[..split],
                                config.fuzzy.u_v,
                                4,
                            );
                            let right_hits = lookup_zh_mixed_apostrophe_uv(
                                dict,
                                &seg_refs[split..],
                                config.fuzzy.u_v,
                                4,
                            );
                            for (l_code, l_hit, l_q) in &left_hits {
                                let l_bg = combined_bigram_bonus(
                                    dict,
                                    user_dict,
                                    beam.last_word_id,
                                    &beam.last_word_text,
                                    l_hit.base_zh_word_id,
                                    l_hit.posting.text,
                                    now_ms,
                                    ctx_enabled,
                                );
                                for (r_code, r_hit, r_q) in &right_hits {
                                    let r_bg = combined_bigram_bonus(
                                        dict,
                                        user_dict,
                                        l_hit.base_zh_word_id,
                                        l_hit.posting.text,
                                        r_hit.base_zh_word_id,
                                        r_hit.posting.text,
                                        now_ms,
                                        ctx_enabled,
                                    );
                                    let l_ctx = contextual_node_boost(
                                        l_hit.layer_index,
                                        l_hit.posting.text,
                                        false,
                                        decode_ctx,
                                        now_ms,
                                        ctx_enabled,
                                    );
                                    let r_ctx = contextual_node_boost(
                                        r_hit.layer_index,
                                        r_hit.posting.text,
                                        false,
                                        decode_ctx,
                                        now_ms,
                                        ctx_enabled,
                                    );
                                    let score = beam.score
                                        + (l_hit.effective_unigram_q16
                                            + r_hit.effective_unigram_q16)
                                            / 2
                                        + ((*l_q + *r_q) as i32) * 200
                                        + l_ctx
                                        + r_ctx
                                        + l_bg
                                        + r_bg
                                        + 22_000;
                                    let combined_text = format!(
                                        "{}{}{}",
                                        beam.text, l_hit.posting.text, r_hit.posting.text
                                    );
                                    let combined_syl = if beam.syllables.is_empty() {
                                        format!("{l_code} {r_code}")
                                    } else {
                                        format!("{} {l_code} {r_code}", beam.syllables)
                                    };
                                    out.push(DecodedCandidate {
                                        candidate: Candidate {
                                            text: combined_text,
                                            pinyin: combined_syl.clone(),
                                            comment: Some(format!("{l_code} {r_code}")),
                                            weight: score_to_display_weight(score),
                                        },
                                        consumed_raw_bytes: raw_preedit.len(),
                                        consumed_clean_bytes: n,
                                        syllables: combined_syl,
                                        score,
                                        is_english: false,
                                        is_initials: false,
                                        tail_word_id: base_zh_word_id(r_hit),
                                    });
                                }
                            }
                        }
                    }
                }
                continue;
            }
            for beam in take_distinct_text_beams(&beams[pos], tail_beams_limit) {
                for (code, hit, quality) in &hits {
                    push_dict_tail_hit(&ctx, beam, code, hit, (*quality as i32) * 200, out);
                }
                for u in &user_hits {
                    push_user_tail_hit(&ctx, beam, u, out);
                }
            }
            continue;
        }

        let valid_initials_tail =
            (2..=6).contains(&tail.len()) && !tail.bytes().any(|b| matches!(b, b'i' | b'u' | b'v'));
        let allow_single_char_last_word = pos >= longest_reached;
        let has_exact_edge = lattice.edges_from[pos]
            .iter()
            .any(|e| !e.is_fuzzy && !e.is_initial);
        if !has_exact_edge
            && !super::syllable::is_valid_syllable_prefix_with_u_v(tail, config.fuzzy.u_v)
        {
            if pos >= longest_reached.saturating_sub(1) && valid_initials_tail {
                queried_positions += 1;
                let ctx = TailPushContext {
                    raw_preedit_len: raw_preedit.len(),
                    clean_len: n,
                    tail_len: tail.len(),
                    now_ms,
                    has_user_entries,
                    ctx_enabled,
                    dict,
                    user_dict,
                    decode_ctx,
                };
                push_tail_initials_candidates(
                    &ctx,
                    tail,
                    &beams[pos],
                    allow_single_char_last_word,
                    out,
                );
            }
            continue;
        }
        queried_positions += 1;

        let tail_lookup_limit = if n > 14 { 6 } else { 10 };
        let mut prefix_hits = dict.lookup_zh_prefix(tail, false, tail_lookup_limit);
        let uv_variants = super::syllable::orthographic_uv_prefix_variants(tail, config.fuzzy.u_v);
        for mapped in &uv_variants {
            for item in dict.lookup_zh_prefix(mapped, false, tail_lookup_limit) {
                if let Some(existing) = prefix_hits
                    .iter_mut()
                    .find(|d| d.1.posting.text == item.1.posting.text)
                {
                    if existing.1.base_zh_word_id == 0 && item.1.base_zh_word_id != 0 {
                        existing.1.base_zh_word_id = item.1.base_zh_word_id;
                    }
                } else {
                    prefix_hits.push(item);
                }
            }
        }
        let mut user_hits = if has_user_entries {
            user_dict.lookup_prefix(tail, 6, now_ms)
        } else {
            Vec::new()
        };
        if has_user_entries {
            for mapped in &uv_variants {
                user_hits.extend(user_dict.lookup_prefix(mapped, 6, now_ms));
            }
        }
        let mut fz_prefix_hits: Vec<(&str, LayeredHit<'_>, i32)> = Vec::new();
        if prefix_hits.is_empty() && config.fuzzy.enabled {
            for (fz_q, fz_pen) in fuzzy_prefix_variants(tail, None, &config.fuzzy, 2) {
                for (code, hit) in dict.lookup_zh_prefix(&fz_q, true, 6) {
                    if !fz_prefix_hits
                        .iter()
                        .any(|(_, h, _)| h.posting.text == hit.posting.text)
                    {
                        fz_prefix_hits.push((code, hit, fz_pen));
                    }
                }
            }
        }
        if prefix_hits.is_empty() && user_hits.is_empty() && fz_prefix_hits.is_empty() {
            if pos >= longest_reached.saturating_sub(1) && valid_initials_tail {
                let ctx = TailPushContext {
                    raw_preedit_len: raw_preedit.len(),
                    clean_len: n,
                    tail_len: tail.len(),
                    now_ms,
                    has_user_entries,
                    ctx_enabled,
                    dict,
                    user_dict,
                    decode_ctx,
                };
                push_tail_initials_candidates(
                    &ctx,
                    tail,
                    &beams[pos],
                    allow_single_char_last_word,
                    out,
                );
            }
            continue;
        }

        let ctx = TailPushContext {
            raw_preedit_len: raw_preedit.len(),
            clean_len: n,
            tail_len: uv_variants.first().map_or(tail.len(), String::len),
            now_ms,
            has_user_entries,
            ctx_enabled,
            dict,
            user_dict,
            decode_ctx,
        };
        for beam in take_distinct_text_beams(&beams[pos], tail_beams_limit) {
            for (code, hit) in &prefix_hits {
                push_dict_tail_hit(&ctx, beam, code, hit, 0, out);
            }
            for (code, hit, fz_pen) in &fz_prefix_hits {
                push_dict_tail_hit(&ctx, beam, code, hit, *fz_pen, out);
            }
            for u in &user_hits {
                push_user_tail_hit(&ctx, beam, u, out);
            }
        }
        if pos >= longest_reached.saturating_sub(1)
            && valid_initials_tail
            && !super::syllable::is_valid_syllable_prefix_with_u_v(tail, config.fuzzy.u_v)
        {
            push_tail_initials_candidates(
                &ctx,
                tail,
                &beams[pos],
                allow_single_char_last_word,
                out,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};
    use crate::ime::dict_v2::{DictLayer, DictLayerKind, MmapDictV2};
    use std::sync::Arc;

    #[test]
    fn two_char_initials_do_not_poison_one_syllable_viterbi_nodes() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "方案".to_string(),
                syllables: vec!["fang".to_string(), "an".to_string()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "发".to_string(),
                syllables: vec!["fa".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "大".to_string(),
                syllables: vec!["da".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let bytes = builder.build().unwrap();
        let mmap = MmapDictV2::from_bytes(Arc::from(bytes)).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);

        // Exact 1-syllable query with boundary match MUST NOT return "方案" (initials `fa`).
        let exact = layered.lookup_zh_exact("fa", 0, true, 12);
        assert!(exact.iter().all(|h| h.posting.text == "发"));

        // Non-boundary query (Phase 3d) CAN still return "方案".
        let relaxed = layered.lookup_zh_exact("fa", 0, false, 12);
        assert!(relaxed.iter().any(|h| h.posting.text == "方案"));

        // Multi-syllable Viterbi decode for "fada" must produce "发大", NEVER "方案大".
        let (decoded, _) = SentenceDecoder::decode(
            "fada",
            &layered,
            &UserDictStore::new(),
            &ImeConfig::default(),
            0,
        );
        assert_eq!(
            decoded.first().map(|d| d.candidate.text.as_str()),
            Some("发大")
        );
        assert!(!decoded.iter().any(|d| d.candidate.text == "方案大"));
    }

    #[test]
    fn mixed_en_and_user_prefix_and_initials_rank_by_score_across_layers() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "阿".to_string(),
                syllables: vec!["a".to_string()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "股".to_string(),
                syllables: vec!["gu".to_string()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "A股".to_string(),
                syllables: vec!["a".to_string(), "gu".to_string()],
                weight: 9_000,
                is_english: false,
                is_mixed_en: true,
            },
            RawLexiconEntry {
                text: "扶宁".to_string(),
                syllables: vec!["fu".to_string(), "ning".to_string()],
                weight: 3_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let bytes = builder.build().unwrap();
        let mmap = MmapDictV2::from_bytes(Arc::from(bytes)).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);

        let mut user_dict = UserDictStore::new();
        let now = 1_700_000_000_000;
        user_dict.record_commit("funaonao", "fu nao nao", "付奶奶", false, now, "local");
        for _ in 0..5 {
            user_dict.record_commit(
                "funingna",
                "fu ning na",
                "芙宁娜",
                false,
                now + 1000,
                "local",
            );
        }

        let (agu_decoded, _) = SentenceDecoder::decode(
            "agu",
            &layered,
            &user_dict,
            &ImeConfig::default(),
            now + 2000,
        );
        assert_eq!(
            agu_decoded.first().map(|d| d.candidate.text.as_str()),
            Some("A股")
        );

        let (prefix_decoded, _) = SentenceDecoder::decode(
            "funin",
            &layered,
            &user_dict,
            &ImeConfig::default(),
            now + 2000,
        );
        assert_eq!(
            prefix_decoded.first().map(|d| d.candidate.text.as_str()),
            Some("芙宁娜")
        );

        let initials_hits = user_dict.lookup_initials("fnn", now + 2000);
        assert_eq!(
            initials_hits.first().map(|e| e.text.as_str()),
            Some("芙宁娜")
        );
    }

    #[test]
    fn double_fuzzy_southern_preset_recovers_senlin_and_long_sentence_words() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "们".to_string(),
                syllables: vec!["men".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "神灵".to_string(),
                syllables: vec!["shen".to_string(), "ling".to_string()],
                weight: 9_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "南方".to_string(),
                syllables: vec!["nan".to_string(), "fang".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let bytes = builder.build().unwrap();
        let mmap = MmapDictV2::from_bytes(Arc::from(bytes)).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);

        let cfg = ImeConfig {
            fuzzy: crate::ime::FuzzyPinyinConfig::southern_preset(),
            ..ImeConfig::default()
        };

        let (senlin, _) =
            SentenceDecoder::decode("senlin", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(
            senlin.iter().any(|c| c.candidate.text == "神灵"),
            "double-fuzzy 'senlin' must not starve '神灵': {senlin:?}"
        );

        let (lanfan, _) =
            SentenceDecoder::decode("lanfan", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(
            lanfan.iter().any(|c| c.candidate.text == "南方"),
            "double-fuzzy 'lanfan' must not starve '南方': {lanfan:?}"
        );

        let (long_sent, _) =
            SentenceDecoder::decode("womensenlin", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(
            long_sent.iter().any(|c| c.candidate.text == "我们神灵"),
            "long sentence > 8 chars must still decode 2-syllable double-fuzzy '神灵': {long_sent:?}"
        );
    }

    #[test]
    fn default_config_decodes_jqxy_uv_lue_and_does_not_prepromote_jva_over_pinyin() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries(vec![
            RawLexiconEntry {
                text: "句子".to_string(),
                syllables: vec!["ju".to_string(), "zi".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "元".to_string(),
                syllables: vec!["yuan".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "略".to_string(),
                syllables: vec!["lve".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let zh_mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();

        let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_builder.add_entries(vec![RawLexiconEntry {
            text: "yvac".to_string(),
            syllables: vec!["yvac".to_string()],
            weight: 12_000,
            is_english: true,
            is_mixed_en: true,
        }]);
        let en_mmap = MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap();

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(zh_mmap);
        layered.set_base_en(en_mmap);

        let default_cfg = ImeConfig::default();

        let (jvzi, _) =
            SentenceDecoder::decode("jvzi", &layered, &UserDictStore::new(), &default_cfg, 0);
        assert_eq!(
            jvzi.first().map(|c| c.candidate.text.as_str()),
            Some("句子")
        );

        let (yvan, _) =
            SentenceDecoder::decode("yvan", &layered, &UserDictStore::new(), &default_cfg, 0);
        assert_eq!(yvan.first().map(|c| c.candidate.text.as_str()), Some("元"));

        let (lue, _) =
            SentenceDecoder::decode("lue", &layered, &UserDictStore::new(), &default_cfg, 0);
        assert_eq!(lue.first().map(|c| c.candidate.text.as_str()), Some("略"));

        let (yva, _) =
            SentenceDecoder::decode("yva", &layered, &UserDictStore::new(), &default_cfg, 0);
        assert_eq!(
            yva.first().map(|c| c.candidate.text.as_str()),
            Some("元"),
            "'yva' (prefix of 'yuan') must surface Chinese prefix completion '元' ahead of English 'yvac': {yva:?}"
        );
    }

    #[test]
    fn mixed_apostrophe_abbreviations_respect_boundaries_long_inputs_len1_and_user_dict() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries(vec![
            RawLexiconEntry {
                text: "反感".to_string(),
                syllables: vec!["fan".to_string(), "gan".to_string()],
                weight: 6_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方案".to_string(),
                syllables: vec!["fang".to_string(), "an".to_string()],
                weight: 11_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方".to_string(),
                syllables: vec!["fang".to_string()],
                weight: 12_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "创造".to_string(),
                syllables: vec!["chuang".to_string(), "zao".to_string()],
                weight: 9_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "专家说".to_string(),
                syllables: vec!["zhuan".to_string(), "jia".to_string(), "shuo".to_string()],
                weight: 8_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中国".to_string(),
                syllables: vec!["zhong".to_string(), "guo".to_string()],
                weight: 10_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "字".to_string(),
                syllables: vec!["zi".to_string()],
                weight: 11_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "西安".to_string(),
                syllables: vec!["xi".to_string(), "an".to_string()],
                weight: 8_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "先".to_string(),
                syllables: vec!["xian".to_string()],
                weight: 12_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "下".to_string(),
                syllables: vec!["xia".to_string()],
                weight: 12_500,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);

        let mut user_dict = UserDictStore::new();
        user_dict.record_commit("yonghuci", "yong hu ci", "用户词", false, 10_000, "local");
        let cfg = ImeConfig::default();

        let (fang, _) = SentenceDecoder::decode("fan'g", &layered, &user_dict, &cfg, 10_000);
        assert_eq!(
            fang.first().map(|c| c.candidate.text.as_str()),
            Some("反感")
        );
        assert!(
            !fang
                .iter()
                .any(|c| c.candidate.text == "方案" || c.candidate.text == "方"),
            "'fan'g' must enforce syllable boundary after 'fan': {fang:?}"
        );

        let (chuangz, _) = SentenceDecoder::decode("chuang'z", &layered, &user_dict, &cfg, 10_000);
        assert_eq!(
            chuangz.first().map(|c| c.candidate.text.as_str()),
            Some("创造"),
            "'chuang'z' (len 7 > 6) must resolve '创造': {chuangz:?}"
        );

        let (zg, _) = SentenceDecoder::decode("z'g", &layered, &user_dict, &cfg, 10_000);
        assert!(
            zg.iter().any(|c| c.candidate.text == "中国"),
            "'z'g' must not be suppressed by prefer_single_syl when '字' exists: {zg:?}"
        );

        let (zhuanjs, _) = SentenceDecoder::decode("zhuan'j's", &layered, &user_dict, &cfg, 10_000);
        assert_eq!(
            zhuanjs.first().map(|c| c.candidate.text.as_str()),
            Some("专家说")
        );

        let (xia, _) = SentenceDecoder::decode("xi'a", &layered, &user_dict, &cfg, 10_000);
        assert_eq!(xia.first().map(|c| c.candidate.text.as_str()), Some("西安"));
        assert!(!xia
            .iter()
            .any(|c| c.candidate.text == "先" || c.candidate.text == "下"));

        let (yhc, _) = SentenceDecoder::decode("yong'h'c", &layered, &user_dict, &cfg, 10_000);
        assert_eq!(
            yhc.first().map(|c| c.candidate.text.as_str()),
            Some("用户词")
        );
    }

    #[test]
    fn single_char_user_dict_hits_never_override_multi_syllable_word() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "开始".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开".to_string(),
                syllables: vec!["kai".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 1_180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "事".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);

        let now = 1_700_000_000_000;
        let mut user_dict = UserDictStore::new();
        for _ in 0..50 {
            user_dict.record_commit("kai", "kai", "开", false, now, "local");
        }
        for _ in 0..100 {
            user_dict.record_commit("shi", "shi", "是", false, now, "local");
        }

        let cfg = ImeConfig::default();
        let (kaishi, _) = SentenceDecoder::decode("kaishi", &layered, &user_dict, &cfg, now + 2000);
        assert_eq!(
            kaishi.first().map(|c| c.candidate.text.as_str()),
            Some("开始"),
            "heavily boosted single chars '开'+'是' must not beat '开始': {kaishi:?}"
        );

        let mut shi_dict = UserDictStore::new();
        for _ in 0..20 {
            shi_dict.record_commit("shi", "shi", "事", false, now + 1000, "local");
        }
        let (shi, _) = SentenceDecoder::decode("shi", &layered, &shi_dict, &cfg, now + 2000);
        assert_eq!(
            shi.first().map(|c| c.candidate.text.as_str()),
            Some("事"),
            "single-char query 'shi' should still respect user_dict frequency: {shi:?}"
        );
    }

    #[test]
    fn beam_tail_prefix_completion_handles_woxianz_apostrophe_uv_and_short_tails() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我们".to_string(),
                syllables: vec!["wo".to_string(), "men".to_string()],
                weight: 500_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你".to_string(),
                syllables: vec!["ni".to_string()],
                weight: 1_000_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "先".to_string(),
                syllables: vec!["xian".to_string()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在就".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string(), "jiu".to_string()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我先".to_string(),
                syllables: vec!["wo".to_string(), "xian".to_string()],
                weight: 1_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "西安".to_string(),
                syllables: vec!["xi".to_string(), "an".to_string()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "西安站".to_string(),
                syllables: vec!["xi".to_string(), "an".to_string(), "zhan".to_string()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "今天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "金天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "锦天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天".to_string(),
                syllables: vec!["tian".to_string()],
                weight: 250_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天气".to_string(),
                syllables: vec!["tian".to_string(), "qi".to_string()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开".to_string(),
                syllables: vec!["kai".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "远方".to_string(),
                syllables: vec!["yuan".to_string(), "fang".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);
        let cfg = ImeConfig::default();

        let (woxianz, _) =
            SentenceDecoder::decode("woxianz", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            woxianz.first().map(|c| c.candidate.text.as_str()),
            Some("我现在"),
            "'woxianz' must surface '我现在' at #1 over '我先': {woxianz:?}"
        );
        assert!(woxianz.iter().any(|c| c.candidate.text == "我先"));
        assert_eq!(woxianz[0].syllables, "wo xian zai");

        let (wo_xian_z, _) =
            SentenceDecoder::decode("wo'xian'z", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            wo_xian_z.first().map(|c| c.candidate.text.as_str()),
            Some("我现在")
        );
        assert!(
            !wo_xian_z
                .iter()
                .any(|c| c.candidate.text.contains("西安站")),
            "apostrophe boundary in 'wo'xian'z' must reject '我西安站': {wo_xian_z:?}"
        );

        let (womenn, _) =
            SentenceDecoder::decode("womenn", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            womenn.first().map(|c| c.candidate.text.as_str()),
            Some("我们"),
            "1-char trailing letter must not overtake '我们' via 1-char tail prefix: {womenn:?}"
        );

        let (jttq, _) =
            SentenceDecoder::decode("jintiantianq", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            jttq.first().map(|c| c.candidate.text.as_str()),
            Some("今天天气")
        );

        let (kaish, _) = SentenceDecoder::decode("kaish", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            kaish.first().map(|c| c.candidate.text.as_str()),
            Some("开始")
        );

        let (woyvanf, _) =
            SentenceDecoder::decode("woyvanf", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            woyvanf.first().map(|c| c.candidate.text.as_str()),
            Some("我远方")
        );
    }

    #[test]
    fn beam_dedup_prevents_segmentation_explosion_and_preserves_bigram_context() {
        use crate::ime::compiler::RawBigramEntry;

        // 1. Segmentation explosion check: 2-word + single-char paths producing identical text must
        // never squeeze out distinct lower-ranked full-span sentences in `top_full`.
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "今天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "金天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "锦天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "今".to_string(),
                syllables: vec!["jin".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天".to_string(),
                syllables: vec!["tian".to_string()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天气".to_string(),
                syllables: vec!["tian".to_string(), "qi".to_string()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "气".to_string(),
                syllables: vec!["qi".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "真好".to_string(),
                syllables: vec!["zhen".to_string(), "hao".to_string()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "真".to_string(),
                syllables: vec!["zhen".to_string()],
                weight: 95_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "好".to_string(),
                syllables: vec!["hao".to_string()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "津贴".to_string(),
                syllables: vec!["jin".to_string(), "tie".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        // Add 14 distinct `zhenhao` variants so at least 12 distinct full-span sentences exist.
        let mut extra = Vec::new();
        for (i, txt) in [
            "镇好", "针好", "珍好", "振好", "阵好", "诊好", "震好", "贞好", "枕好", "斟好", "榛好",
            "臻好", "甄好", "鸩好",
        ]
        .iter()
        .enumerate()
        {
            extra.push(RawLexiconEntry {
                text: (*txt).to_string(),
                syllables: vec!["zhen".to_string(), "hao".to_string()],
                weight: (10_000 - i as u32 * 200),
                is_english: false,
                is_mixed_en: false,
            });
        }
        builder.add_entries(extra);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);
        let cfg = ImeConfig::default();

        let (sent, _) = SentenceDecoder::decode(
            "jintiantianqizhenhao",
            &layered,
            &UserDictStore::new(),
            &cfg,
            0,
        );
        let full_span_count = sent
            .iter()
            .filter(|c| c.consumed_clean_bytes == 20 && !c.is_english)
            .count();
        assert!(
            full_span_count >= 12,
            "beam dedup must retain at least 12 distinct full-span sentences, got {full_span_count}: {sent:?}"
        );

        // 2. Markov bigram preservation: two segmentations of the same prefix `"中国"`+`"人"` vs
        // `"中"`+`"国人"` with different `last_word_id` must keep secondary `last_word_id` alive
        // so bigram `("国人", "民")` can promote the winning hypothesis.
        let mut bg_builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        bg_builder.add_entries([
            RawLexiconEntry {
                text: "中国".to_string(),
                syllables: vec!["zhong".to_string(), "guo".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "人".to_string(),
                syllables: vec!["ren".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中".to_string(),
                syllables: vec!["zhong".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "国人".to_string(),
                syllables: vec!["guo".to_string(), "ren".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "民".to_string(),
                syllables: vec!["min".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "敏".to_string(),
                syllables: vec!["min".to_string()],
                weight: 65_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        bg_builder.add_bigrams([RawBigramEntry {
            prev_text: "国人".to_string(),
            next_text: "民".to_string(),
            count: 50_000_000,
        }]);
        let bg_mmap = MmapDictV2::from_bytes(Arc::from(bg_builder.build().unwrap())).unwrap();
        let mut bg_layered = LayeredDictionary::empty();
        bg_layered.set_base_zh(bg_mmap);

        let (zgr, _) = SentenceDecoder::decode(
            "zhongguorenmin",
            &bg_layered,
            &UserDictStore::new(),
            &cfg,
            0,
        );
        assert_eq!(
            zgr.first().map(|c| c.candidate.text.as_str()),
            Some("中国人民"),
            "secondary last_word_id ('国人') must survive pruning to fire ('国人','民') bigram: {zgr:?}"
        );
    }

    #[test]
    fn partial_beams_tail_prefix_and_tie_break_are_diverse_and_deterministic() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "沃".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "先".to_string(),
                syllables: vec!["xian".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现".to_string(),
                syllables: vec!["xian".to_string()],
                weight: 70_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我先".to_string(),
                syllables: vec!["wo".to_string(), "xian".to_string()],
                weight: 1_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "在".to_string(),
                syllables: vec!["zai".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "林".to_string(),
                syllables: vec!["lin".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "您".to_string(),
                syllables: vec!["nin".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);
        let cfg = ImeConfig::default();

        // Both `"我现在"` and `"沃现在"` should appear (take_distinct_text_beams skips dup `"我"`).
        let (tail_res, _) =
            SentenceDecoder::decode("woxianz", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(tail_res.iter().any(|c| c.candidate.text == "我现在"));
        assert!(
            tail_res.iter().any(|c| c.candidate.text == "沃现在"),
            "distinct-text tail beams should surface '沃现在': {tail_res:?}"
        );

        // With equal net score, exact_only must deterministically beat fuzzy l_n match.
        let mut fuzzy_cfg = ImeConfig::default();
        fuzzy_cfg.fuzzy.enabled = true;
        fuzzy_cfg.fuzzy.l_n = true;
        fuzzy_cfg.fuzzy.penalty_q16 = 0;
        let (exact_tie, _) =
            SentenceDecoder::decode("lin", &layered, &UserDictStore::new(), &fuzzy_cfg, 0);
        assert_eq!(
            exact_tie.first().map(|c| c.candidate.text.as_str()),
            Some("林")
        );
    }

    #[test]
    fn phase_3c_applies_closeness_penalty_formats_syllables_and_filters_initials() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "你好".to_string(),
                syllables: vec!["ni".to_string(), "hao".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好世界啊".to_string(),
                syllables: vec![
                    "ni".to_string(),
                    "hao".to_string(),
                    "shi".to_string(),
                    "jie".to_string(),
                    "a".to_string(),
                ],
                weight: 115_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你会".to_string(),
                syllables: vec!["ni".to_string(), "hui".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);
        let cfg = ImeConfig::default();

        let (nih, _) = SentenceDecoder::decode("nih", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(nih.first().map(|c| c.candidate.text.as_str()), Some("你好"));
        assert_eq!(nih[0].syllables, "ni hao");
    }

    #[test]
    fn mixed_pinyin_initials_tail_woxz_womenks_nihaosj_woshisrf_and_guards() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我们".to_string(),
                syllables: vec!["wo".to_string(), "men".to_string()],
                weight: 500_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我".to_string(), // ensure `me` for negative `womenn` guard exists
                syllables: vec!["wo".to_string()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "么".to_string(),
                syllables: vec!["me".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "奶奶".to_string(),
                syllables: vec!["nai".to_string(), "nai".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "今天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好".to_string(),
                syllables: vec!["ni".to_string(), "hao".to_string()],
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
                text: "我是".to_string(),
                syllables: vec!["wo".to_string(), "shi".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "输入法".to_string(),
                syllables: vec!["shu".to_string(), "ru".to_string(), "fa".to_string()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "上海".to_string(),
                syllables: vec!["shang".to_string(), "hai".to_string()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我卡".to_string(),
                syllables: vec!["wo".to_string(), "ka".to_string()],
                weight: 20_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "卡".to_string(),
                syllables: vec!["ka".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "入".to_string(),
                syllables: vec!["ru".to_string()],
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_builder.add_entries([RawLexiconEntry {
            text: "Rust".to_string(),
            syllables: vec!["rust".to_string()],
            weight: 60_000,
            is_english: true,
            is_mixed_en: false,
        }]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        layered
            .set_base_en(MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap());

        let mut user_dict = UserDictStore::new();
        let now = 1_700_000_000_000;
        user_dict.record_commit("funingna", "fu ning na", "芙宁娜", false, now, "local");
        let cfg = ImeConfig::default();

        // 1. Mixed full-pinyin + initials (`woxz`, `wo'xz`) + full (`woxianz`, `woxianzai`)
        let (woxz, _) = SentenceDecoder::decode("woxz", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(
            woxz.first().map(|c| c.candidate.text.as_str()),
            Some("我现在")
        );
        assert!(woxz[0].is_initials);
        assert_eq!(woxz[0].consumed_clean_bytes, 4);

        let (wo_xz, _) = SentenceDecoder::decode("wo'xz", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(
            wo_xz.first().map(|c| c.candidate.text.as_str()),
            Some("我现在")
        );

        let (woxianz, _) =
            SentenceDecoder::decode("woxianz", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(woxianz[0].candidate.text, "我现在");
        assert!(!woxianz[0].is_initials);
        assert_eq!(woxianz[0].syllables, "wo xian zai");

        // 2. Multi-word + user_dict initials tail
        for (inp, exp) in [
            ("womenks", "我们开始"),
            ("jintianxz", "今天现在"),
            ("nihaosj", "你好世界"),
            ("woshisrf", "我是输入法"),
        ] {
            let (res, _) = SentenceDecoder::decode(inp, &layered, &user_dict, &cfg, now + 1000);
            assert_eq!(
                res.first().map(|c| c.candidate.text.as_str()),
                Some(exp),
                "expected '{exp}' for '{inp}': {res:?}"
            );
        }

        let (wofnn, _) = SentenceDecoder::decode("wofnn", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(wofnn[0].candidate.text, "我芙宁娜");
        assert!(!wofnn[0].is_initials);
        assert_eq!(wofnn[0].syllables, "wo fu ning na");

        // 3. Negative guards: `womenn`, `wox`, `wosh`, `woka`, `rust`
        let (womenn, _) = SentenceDecoder::decode("womenn", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(womenn[0].candidate.text, "我们");

        let (wox, _) = SentenceDecoder::decode("wox", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(wox[0].candidate.text, "我");

        let (wosh, _) = SentenceDecoder::decode("wosh", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(wosh[0].candidate.text, "我是");

        let (woka, _) = SentenceDecoder::decode("woka", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(woka[0].candidate.text, "我卡");

        let (rust, _) = SentenceDecoder::decode("rust", &layered, &user_dict, &cfg, now + 1000);
        assert_eq!(rust[0].candidate.text, "Rust");
    }

    #[test]
    fn rare_compound_penalty_and_standalone_single_char_depth() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "吃".to_string(),
                syllables: vec!["chi".to_string()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "握持".to_string(),
                syllables: vec!["wo".to_string(), "chi".to_string()],
                weight: 30,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "一定".to_string(),
                syllables: vec!["yi".to_string(), "ding".to_string()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "不是".to_string(),
                syllables: vec!["bu".to_string(), "shi".to_string()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "一丁不识".to_string(),
                syllables: vec![
                    "yi".to_string(),
                    "ding".to_string(),
                    "bu".to_string(),
                    "shi".to_string(),
                ],
                weight: 30,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "决策".to_string(),
                syllables: vec!["jue".to_string(), "ce".to_string()],
                weight: 3_400,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        // Add 20 distinct `shi` single characters to confirm standalone single-char limit > 12.
        for i in 0..20usize {
            let ch = char::from_u32(0x65F0 + i as u32).unwrap();
            builder.add_entries([RawLexiconEntry {
                text: ch.to_string(),
                syllables: vec!["shi".to_string()],
                weight: (20_000 - i as u32 * 400),
                is_english: false,
                is_mixed_en: false,
            }]);
        }
        let mmap = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(mmap);
        let cfg = ImeConfig::default();

        let (wochi, _) = SentenceDecoder::decode("wochi", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            wochi.first().map(|c| c.candidate.text.as_str()),
            Some("我吃")
        );

        let (ydbs, _) =
            SentenceDecoder::decode("yidingbushi", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            ydbs.first().map(|c| c.candidate.text.as_str()),
            Some("一定不是")
        );

        let (juece, _) = SentenceDecoder::decode("juece", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(
            juece.first().map(|c| c.candidate.text.as_str()),
            Some("决策")
        );

        let (shi, _) = SentenceDecoder::decode("shi", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(
            shi.len() >= 18,
            "standalone 1-syllable query should expose >12 homophones for paging, got {}",
            shi.len()
        );
    }

    #[test]
    fn cross_stage_has_full_beam_partial_3f_and_en_weights_are_calibrated() {
        use crate::ime::compiler::RawBigramEntry;
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "明天".to_string(),
                syllables: vec!["ming".to_string(), "tian".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "试".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 170_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "这个".to_string(),
                syllables: vec!["zhe".to_string(), "ge".to_string()],
                weight: 250_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "个人".to_string(),
                syllables: vec!["ge".to_string(), "ren".to_string()],
                weight: 260_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "握命".to_string(),
                syllables: vec!["wo".to_string(), "ming".to_string()],
                weight: 30,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "满".to_string(),
                syllables: vec!["man".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "晚上".to_string(),
                syllables: vec!["wan".to_string(), "shang".to_string()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 1_100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "时间".to_string(),
                syllables: vec!["shi".to_string(), "jian".to_string()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "尸检".to_string(),
                syllables: vec!["shi".to_string(), "jian".to_string()],
                weight: 150,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        // Flood `shiji` (`end=5`) and `shijian` (`end=7`) so naive `end DESC; take(20)` would
        // starve 1-char `shi` (`是`) in `3f`.
        for i in 0..10usize {
            builder.add_entries([
                RawLexiconEntry {
                    text: format!("世集{i}"),
                    syllables: vec!["shi".to_string(), "ji".to_string()],
                    weight: (50_000 - i as u32 * 500),
                    is_english: false,
                    is_mixed_en: false,
                },
                RawLexiconEntry {
                    text: format!("世间{i}"),
                    syllables: vec!["shi".to_string(), "jian".to_string()],
                    weight: (40_000 - i as u32 * 500),
                    is_english: false,
                    is_mixed_en: false,
                },
            ]);
        }
        builder.add_bigrams([RawBigramEntry {
            prev_text: "试".to_string(),
            next_text: "这个".to_string(),
            count: 4_000,
        }]);

        let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_builder.add_entries([
            RawLexiconEntry {
                text: "GitHub".to_string(),
                syllables: vec!["github".to_string()],
                weight: 60_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "man".to_string(),
                syllables: vec!["man".to_string()],
                weight: 70_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        layered
            .set_base_en(MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap());
        let cfg = ImeConfig::default();

        // 1. Complete parse must NOT leak `3c-tail` `"我明天试个人"`.
        let (full_sent, _) = SentenceDecoder::decode(
            "womingtianshizhege",
            &layered,
            &UserDictStore::new(),
            &cfg,
            0,
        );
        assert_eq!(full_sent[0].candidate.text, "我明天试这个");
        assert!(
            !full_sent.iter().any(|c| c.candidate.text == "我明天试个人"),
            "complete parse leaked 3c-tail completion: {full_sent:?}"
        );
        // `3f` must rank common `"我"` ahead of rare `"握命"` (`w=30`).
        let pos_wo = full_sent
            .iter()
            .position(|c| c.candidate.text == "我")
            .unwrap();
        let pos_woming = full_sent.iter().position(|c| c.candidate.text == "握命");
        assert!(pos_woming.is_none_or(|pw| pos_wo < pw));

        // 2. Diverse `3f` must preserve 1-char `"是"` and rank `"时间"` ahead of rare `"尸检"`.
        let (shi_long, _) =
            SentenceDecoder::decode("shijianshizhege", &layered, &UserDictStore::new(), &cfg, 0);
        assert!(
            shi_long.iter().any(|c| c.candidate.text == "是"),
            "diverse 3f must keep 1-char '是' for segment locking: {shi_long:?}"
        );
        let pos_shijian = shi_long
            .iter()
            .position(|c| c.candidate.text == "时间")
            .unwrap();
        if let Some(pos_shijian_rare) = shi_long.iter().position(|c| c.candidate.text == "尸检") {
            assert!(pos_shijian < pos_shijian_rare);
        }

        // 3. Stage 4 Mixed-EN weights stay monotonically calibrated.
        let (gh, _) = SentenceDecoder::decode("github", &layered, &UserDictStore::new(), &cfg, 0);
        assert_eq!(gh[0].candidate.text, "GitHub");
        assert_eq!(gh[0].candidate.weight, 90_000);

        let (man, _) = SentenceDecoder::decode("man", &layered, &UserDictStore::new(), &cfg, 0);
        let en_idx = man.iter().position(|c| c.candidate.text == "man").unwrap();
        assert!(en_idx <= 3);
        if en_idx > 0 {
            assert!(man[en_idx].candidate.weight <= man[en_idx - 1].candidate.weight);
        }
    }

    #[test]
    fn one_hit_user_commit_acts_as_tie_breaker_without_overwriting_static_weight() {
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
                text: "开示".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 2_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "恺氏".to_string(),
                syllables: vec!["kai".to_string(), "shi".to_string()],
                weight: 1_800,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let dict = MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap();
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(dict);

        let now = 1_700_000_000_000u64;
        let mut user_dict = UserDictStore::new();
        // A single accidental selection of rare `"开示"` must NOT overpower `"开始"` via 8_500 floor.
        user_dict.record_commit("kaishi", "kai shi", "开示", false, now, "local");
        let (after_one, _) =
            SentenceDecoder::decode("kaishi", &layered, &user_dict, &ImeConfig::default(), now);
        assert_eq!(after_one[0].candidate.text, "开始");
        // Yet 1 hit (+1_000) cleanly breaks close ties (`开示` > `恺氏`).
        let pos_kaishi2 = after_one
            .iter()
            .position(|c| c.candidate.text == "开示")
            .unwrap();
        let pos_kaishi3 = after_one
            .iter()
            .position(|c| c.candidate.text == "恺氏")
            .unwrap();
        assert!(pos_kaishi2 < pos_kaishi3);

        // Repeated selections accumulate log boost and eventually promote `"开示"`.
        for i in 1..=20u64 {
            user_dict.record_commit("kaishi", "kai shi", "开示", false, now + i, "local");
        }
        let (after_many, _) = SentenceDecoder::decode(
            "kaishi",
            &layered,
            &user_dict,
            &ImeConfig::default(),
            now + 21,
        );
        assert_eq!(after_many[0].candidate.text, "开示");
    }

    #[test]
    fn apostrophe_lonely_vowel_two_word_split_uv_and_en_guard() {
        let mut builder = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        builder.add_entries([
            RawLexiconEntry {
                text: "西安".to_string(),
                syllables: vec!["xi".to_string(), "an".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "系".to_string(),
                syllables: vec!["xi".to_string()],
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "啊".to_string(),
                syllables: vec!["a".to_string()],
                weight: 28_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "平安".to_string(),
                syllables: vec!["ping".to_string(), "an".to_string()],
                weight: 55_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "平".to_string(),
                syllables: vec!["ping".to_string()],
                weight: 25_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我".to_string(),
                syllables: vec!["wo".to_string()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我们".to_string(),
                syllables: vec!["wo".to_string(), "men".to_string()],
                weight: 70_000,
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
                text: "今天".to_string(),
                syllables: vec!["jin".to_string(), "tian".to_string()],
                weight: 65_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天气".to_string(),
                syllables: vec!["tian".to_string(), "qi".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "现在".to_string(),
                syllables: vec!["xian".to_string(), "zai".to_string()],
                weight: 65_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好".to_string(),
                syllables: vec!["ni".to_string(), "hao".to_string()],
                weight: 70_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "世界".to_string(),
                syllables: vec!["shi".to_string(), "jie".to_string()],
                weight: 65_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "研发".to_string(),
                syllables: vec!["yuan".to_string(), "fa".to_string()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "掠夺".to_string(),
                syllables: vec!["lve".to_string(), "duo".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_builder = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_builder.add_entries([RawLexiconEntry {
            text: "Xanax".to_string(),
            syllables: vec!["xanax".to_string()],
            weight: 90_000,
            is_english: true,
            is_mixed_en: false,
        }]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(builder.build().unwrap())).unwrap());
        layered
            .set_base_en(MmapDictV2::from_bytes(Arc::from(en_builder.build().unwrap())).unwrap());

        let cfg = ImeConfig::default();
        let ud = UserDictStore::new();

        // Lonely trailing vowel (`xi'a`, `ping'a`) must still surface `西安`, `平安` at #1,
        // and must NOT auto-promote `Xanax` from `base_en` on `x'a`.
        assert_eq!(
            SentenceDecoder::decode("xi'a", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "西安"
        );
        assert_eq!(
            SentenceDecoder::decode("ping'a", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "平安"
        );
        assert_eq!(
            SentenceDecoder::decode("x'a", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "西安"
        );

        // 2-word split across 4-segment abbreviated apostrophes without whole-phrase entries.
        assert_eq!(
            SentenceDecoder::decode("wo'm'k's", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们开始"
        );
        assert_eq!(
            SentenceDecoder::decode("jin't't'q", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "今天天气"
        );
        assert_eq!(
            SentenceDecoder::decode("ni'h's'j", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "你好世界"
        );

        // Sentence + multi-apostrophe tail (`wo'x'z`, `wo'men'k's`).
        assert_eq!(
            SentenceDecoder::decode("wo'x'z", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我现在"
        );
        assert_eq!(
            SentenceDecoder::decode("wo'men'k's", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们开始"
        );

        // Leading/trailing/double apostrophes + `yva'f` / `lue'd` u/v parity.
        assert_eq!(
            SentenceDecoder::decode("'ni''hao'", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "你好"
        );
        assert_eq!(
            SentenceDecoder::decode("yva'f", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "研发"
        );
        assert_eq!(
            SentenceDecoder::decode("lue'd", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "掠夺"
        );
    }

    #[test]
    fn mixed_en_competition_curated_splits_apostrophes_monotonicity_and_fallback() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "5G".to_string(),
                syllables: vec!["wu".to_string(), "g".to_string()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: true,
            },
            RawLexiconEntry {
                text: "无".to_string(),
                syllables: vec!["wu".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "成长".to_string(),
                syllables: vec!["cheng".to_string(), "zhang".to_string()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "常见".to_string(),
                syllables: vec!["chang".to_string(), "jian".to_string()],
                weight: 55_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "常规".to_string(),
                syllables: vec!["chan".to_string(), "gui".to_string()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "的".to_string(),
                syllables: vec!["de".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "额".to_string(),
                syllables: vec!["e".to_string()],
                weight: 15_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "爱".to_string(),
                syllables: vec!["ai".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "埃".to_string(),
                syllables: vec!["ai".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "癌".to_string(),
                syllables: vec!["ai".to_string()],
                weight: 8_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "阿".to_string(),
                syllables: vec!["a".to_string()],
                weight: 20_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "皮".to_string(),
                syllables: vec!["pi".to_string()],
                weight: 25_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "哦".to_string(),
                syllables: vec!["o".to_string()],
                weight: 15_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "盆".to_string(),
                syllables: vec!["pen".to_string()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "润".to_string(),
                syllables: vec!["run".to_string()],
                weight: 20_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "㠈".to_string(),
                syllables: vec!["run".to_string()],
                weight: 80,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "帮".to_string(),
                syllables: vec!["bang".to_string()],
                weight: 70_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "榜".to_string(),
                syllables: vec!["bang".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "棒".to_string(),
                syllables: vec!["bang".to_string()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "浜".to_string(),
                syllables: vec!["bang".to_string()],
                weight: 12_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "chang".to_string(),
                syllables: vec!["chang".to_string()],
                weight: 50_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "AI".to_string(),
                syllables: vec!["ai".to_string()],
                weight: 240_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "API".to_string(),
                syllables: vec!["api".to_string()],
                weight: 240_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "OpenAI".to_string(),
                syllables: vec!["openai".to_string()],
                weight: 230_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "run".to_string(),
                syllables: vec!["run".to_string()],
                weight: 150_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "bang".to_string(),
                syllables: vec!["bang".to_string()],
                weight: 100_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        layered.set_base_en(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap());

        let cfg = ImeConfig::default();
        let ud = UserDictStore::new();

        // 1. Apostrophe query `chan'g` must never promote EN `chang`.
        let (chang_res, _) = SentenceDecoder::decode("chan'g", &layered, &ud, &cfg, 0);
        assert_ne!(chang_res[0].candidate.text, "chang");

        // 2. Curated EN overlapping unattested multi-char concatenation (`api`, `openai`) promotes #1.
        assert_eq!(
            SentenceDecoder::decode("api", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "API"
        );
        assert_eq!(
            SentenceDecoder::decode("openai", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "OpenAI"
        );

        // 3. Curated 2-letter EN (`ai`) surfaces on page 1 without displacing Chinese #1 (`爱`).
        let (ai_res, _) = SentenceDecoder::decode("ai", &layered, &ud, &cfg, 0);
        assert_eq!(ai_res[0].candidate.text, "爱");
        assert!(ai_res.iter().take(4).any(|c| c.candidate.text == "AI"));

        // 4. Rare Ext-A (`㠈`, w=80) yields slot #2 to common EN `run`.
        let (run_res, _) = SentenceDecoder::decode("run", &layered, &ud, &cfg, 0);
        assert_eq!(run_res[0].candidate.text, "润");
        assert_eq!(run_res[1].candidate.text, "run");

        // 5. OOV EN starting with valid syllable (`deepsk` / `deepseek` absent from base_en) surfaces fallback #1.
        let (oov_res, _) = SentenceDecoder::decode("deepseek", &layered, &ud, &cfg, 0);
        assert_eq!(oov_res[0].candidate.text, "deepseek");

        // 6. Strict Candidate::weight monotonicity across full merged candidate list (`bang`, `openai`, `deepseek`).
        for inp in ["bang", "openai", "deepseek", "run", "ai"] {
            let (res, _) = SentenceDecoder::decode(inp, &layered, &ud, &cfg, 0);
            assert!(
                res.windows(2)
                    .all(|w| w[0].candidate.weight >= w[1].candidate.weight),
                "weight monotonicity violated for '{inp}': {:?}",
                res.iter()
                    .map(|c| (&c.candidate.text, c.candidate.weight))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn display_segmentation_lonely_vowel_override_and_strict_user_dict_boundaries() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "三个".to_string(),
                syllables: vec!["san".to_string(), "ge".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "很高".to_string(),
                syllables: vec!["hen".to_string(), "gao".to_string()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "南岸".to_string(),
                syllables: vec!["nan".to_string(), "an".to_string()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "上".to_string(),
                syllables: vec!["shang".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "饿".to_string(),
                syllables: vec!["e".to_string()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "上颚".to_string(),
                syllables: vec!["shang".to_string(), "e".to_string()],
                weight: 400,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方案".to_string(),
                syllables: vec!["fang".to_string(), "an".to_string()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "反感".to_string(),
                syllables: vec!["fan".to_string(), "gan".to_string()],
                weight: 35_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());

        let cfg = ImeConfig::default();
        let mut ud = UserDictStore::new();

        // 1. Segmented preedit aligns cleanly to winning syllables without `sang'e`/`heng'ao`/`na'nan`.
        assert_eq!(
            SentenceDecoder::decode("sange", &layered, &ud, &cfg, 0).1,
            "san'ge"
        );
        assert_eq!(
            SentenceDecoder::decode("hengao", &layered, &ud, &cfg, 0).1,
            "hen'gao"
        );
        assert_eq!(
            SentenceDecoder::decode("nanan", &layered, &ud, &cfg, 0).1,
            "nan'an"
        );

        // 2. Explicit apostrophe `shang'e`: `3d-2` lonely-vowel boost must replace stale `3a`/`3b` score.
        let (shange_res, _) = SentenceDecoder::decode("shang'e", &layered, &ud, &cfg, 0);
        assert_eq!(shange_res[0].candidate.text, "上颚");

        // 3. OOV user_dict entry with `"fan gan"` boundaries must NOT leak onto explicit `"fang'an"`.
        for i in 0..10u64 {
            ud.record_commit("fangan", "fan gan", "范甘", false, 1_000 + i, "local");
        }
        let (fangan_res, _) = SentenceDecoder::decode("fang'an", &layered, &ud, &cfg, 1_010);
        assert_eq!(fangan_res[0].candidate.text, "方案");
        assert!(
            !fangan_res.iter().any(|c| c.candidate.text == "范甘"),
            "user_dict 'fan gan' must not leak onto 'fang'an': {fangan_res:?}"
        );
    }

    #[test]
    fn decode_with_prev_word_promotes_bigram_at_pos0_and_in_prefix_stage_3c() {
        use crate::ime::compiler::RawBigramEntry;

        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "开".to_string(),
                syllables: vec!["kai".to_string()],
                weight: 40_000,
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
                text: "是".to_string(),
                syllables: vec!["shi".to_string()],
                weight: 90_000,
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
                weight: 95_000,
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
        zh_b.add_bigrams([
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
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let cfg = ImeConfig::default();
        let ud = UserDictStore::new();

        let kai_id = layered.lookup_base_zh_word_id("kai", "开");
        let mingtian_id = layered.lookup_base_zh_word_id("mingtian", "明天");
        assert_ne!(kai_id, 0);
        assert_ne!(mingtian_id, 0);

        // Cold decode `shi` picks unigram #1 (`时` / `是`), while `kai` context promotes `始` #1.
        assert_eq!(
            SentenceDecoder::decode("shi", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "时"
        );
        assert_eq!(
            SentenceDecoder::decode_with_prev_word("shi", &layered, &ud, &cfg, 0, kai_id).0[0]
                .candidate
                .text,
            "始"
        );

        // Stage 3c mid-syllable prefix `sh` also honors `kai` bigram.
        assert_eq!(
            SentenceDecoder::decode_with_prev_word("sh", &layered, &ud, &cfg, 0, kai_id).0[0]
                .candidate
                .text,
            "始"
        );

        // Sentence & Stage 3f partial lock under `mingtian` context promotes `是这个` and partial `是` > `时`.
        let (sent_res, _) =
            SentenceDecoder::decode_with_prev_word("shizhege", &layered, &ud, &cfg, 0, mingtian_id);
        assert_eq!(sent_res[0].candidate.text, "是这个");
        let pos_shi_is = sent_res
            .iter()
            .position(|c| c.candidate.text == "是")
            .unwrap();
        let pos_shi_time = sent_res
            .iter()
            .position(|c| c.candidate.text == "时")
            .unwrap();
        assert!(pos_shi_is < pos_shi_time);
    }

    #[test]
    fn fuzzy_calibrated_penalty_prevents_exact_inversions_and_preserves_two_edit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "一斤".to_string(),
                syllables: vec!["yi".to_string(), "jin".to_string()],
                weight: 800,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "已经".to_string(),
                syllables: vec!["yi".to_string(), "jing".to_string()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "思虑".to_string(),
                syllables: vec!["si".to_string(), "lv".to_string()],
                weight: 300,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "思路".to_string(),
                syllables: vec!["si".to_string(), "lu".to_string()],
                weight: 4_800,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "南方".to_string(),
                syllables: vec!["nan".to_string(), "fang".to_string()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "栏仿".to_string(),
                syllables: vec!["lan".to_string(), "fang".to_string()],
                weight: 30,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();

        let cfg = ImeConfig {
            fuzzy: super::super::config::FuzzyPinyinConfig::southern_preset(),
            ..ImeConfig::default()
        };
        assert_eq!(
            SentenceDecoder::decode("yijin", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "一斤"
        );
        assert_eq!(
            SentenceDecoder::decode("silv", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "思虑"
        );
        assert_eq!(
            SentenceDecoder::decode("lanfan", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "南方"
        );
    }

    #[test]
    fn apostrophe_single_letter_initials_do_not_leak_single_char_pinyin() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "吧".into(),
                syllables: vec!["ba".into()],
                weight: 600_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "保安".into(),
                syllables: vec!["bao".into(), "an".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "的".into(),
                syllables: vec!["de".into()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "第二".into(),
                syllables: vec!["di".into(), "er".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "万".into(),
                syllables: vec!["wan".into()],
                weight: 600_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我爱你".into(),
                syllables: vec!["wo".into(), "ai".into(), "ni".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        assert_eq!(
            SentenceDecoder::decode("b'a", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "保安"
        );
        assert_eq!(
            SentenceDecoder::decode("d'e", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "第二"
        );
        assert_eq!(
            SentenceDecoder::decode("w'a'n", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我爱你"
        );
    }

    #[test]
    fn hybrid_and_complete_parse_initials_surface_without_displacing_primary_pinyin() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "发".into(),
                syllables: vec!["fa".into()],
                weight: 400_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方案".into(),
                syllables: vec!["fang".into(), "an".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "哦".into(),
                syllables: vec!["o".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "额".into(),
                syllables: vec!["e".into()],
                weight: 30_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "偶尔".into(),
                syllables: vec!["ou".into(), "er".into()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "啊".into(),
                syllables: vec!["a".into()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "恩爱".into(),
                syllables: vec!["en".into(), "ai".into()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中国".into(),
                syllables: vec!["zhong".into(), "guo".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "什么".into(),
                syllables: vec!["shen".into(), "me".into()],
                weight: 230_000,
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
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        let (fa, _) = SentenceDecoder::decode("fa", &layered, &ud, &cfg, 0);
        assert_eq!(fa[0].candidate.text, "发");
        assert!(fa.iter().take(5).any(|c| c.candidate.text == "方案"));

        assert_eq!(
            SentenceDecoder::decode("oe", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "偶尔"
        );
        assert_eq!(
            SentenceDecoder::decode("ea", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "恩爱"
        );
        assert_eq!(
            SentenceDecoder::decode("zhg", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "中国"
        );
        assert_eq!(
            SentenceDecoder::decode("shm", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "什么"
        );
        assert_eq!(
            SentenceDecoder::decode("chsh", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "城市"
        );
    }

    #[test]
    fn english_prefix_and_short_en_do_not_hijack_strong_zh_initials() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "就是".into(),
                syllables: vec!["jiu".into(), "shi".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".into(),
                syllables: vec!["kai".into(), "shi".into()],
                weight: 210_000,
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
                text: "电脑".into(),
                syllables: vec!["dian".into(), "nao".into()],
                weight: 170_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "差不多".into(),
                syllables: vec!["cha".into(), "bu".into(), "duo".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "大模型".into(),
                syllables: vec!["da".into(), "mo".into(), "xing".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "JSON".into(),
                syllables: vec!["json".into()],
                weight: 220_000,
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
            RawLexiconEntry {
                text: "CSS".into(),
                syllables: vec!["css".into()],
                weight: 210_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "DNS".into(),
                syllables: vec!["dns".into()],
                weight: 210_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "cbd".into(),
                syllables: vec!["cbd".into()],
                weight: 80_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "dmx".into(),
                syllables: vec!["dmx".into()],
                weight: 80_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "GitHub".into(),
                syllables: vec!["github".into()],
                weight: 230_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "OpenAI".into(),
                syllables: vec!["openai".into()],
                weight: 230_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "API".into(),
                syllables: vec!["api".into()],
                weight: 240_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let layered = LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            Some(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap()),
            Vec::new(),
        );
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        for (inp, exp) in [
            ("js", "就是"),
            ("ks", "开始"),
            ("cs", "测试"),
            ("dn", "电脑"),
            ("cbd", "差不多"),
            ("dmx", "大模型"),
            ("github", "GitHub"),
            ("openai", "OpenAI"),
            ("api", "API"),
        ] {
            let (cands, _) = SentenceDecoder::decode(inp, &layered, &ud, &cfg, 0);
            assert_eq!(cands[0].candidate.text, exp, "failed for '{inp}'");
        }
    }

    #[test]
    fn topic_pack_overlap_preserves_base_zh_word_id_across_viterbi_and_prefix() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "设计".into(),
                syllables: vec!["she".into(), "ji".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方案".into(),
                syllables: vec!["fang".into(), "an".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "反感".into(),
                syllables: vec!["fan".into(), "gan".into()],
                weight: 6_500,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        zh_b.add_bigrams([super::super::compiler::RawBigramEntry {
            prev_text: "设计".into(),
            next_text: "方案".into(),
            count: 20_000,
        }]);
        let base_zh = MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap();
        let sheji_id = base_zh.lookup_word_id("sheji", "设计").unwrap();
        let fangan_id = base_zh.lookup_word_id("fangan", "方案").unwrap();

        let mut tp_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        tp_b.add_entries([
            RawLexiconEntry {
                text: "方案".into(),
                syllables: vec!["fang".into(), "an".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "范式".into(),
                syllables: vec!["fan".into(), "shi".into()],
                weight: 100,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let tp = MmapDictV2::from_bytes(Arc::from(tp_b.build().unwrap())).unwrap();

        let layered = LayeredDictionary::from_layers(
            Some(base_zh),
            None,
            vec![DictLayer {
                id: "tech".into(),
                kind: DictLayerKind::TopicPack,
                priority_bias: 0,
                dict: tp,
            }],
        );
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // Viterbi preserves BaseZh bigram into "方案" even though TopicPack "方案" outranks BaseZh.
        assert_eq!(
            SentenceDecoder::decode("shejifangan", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "设计方案"
        );

        // Prefix `fang`, apostrophe `fang'an`, and initials `fa` with prev_word_id=sheji preserve fangan_id.
        let (pref, _) =
            SentenceDecoder::decode_with_prev_word("fang", &layered, &ud, &cfg, 0, sheji_id);
        let fangan_pref = pref.iter().find(|c| c.candidate.text == "方案").unwrap();
        assert_eq!(fangan_pref.tail_word_id, fangan_id);

        let (apos, _) =
            SentenceDecoder::decode_with_prev_word("fang'an", &layered, &ud, &cfg, 0, sheji_id);
        assert_eq!(apos[0].candidate.text, "方案");
        assert_eq!(apos[0].tail_word_id, fangan_id);

        let (init_cands, _) =
            SentenceDecoder::decode_with_prev_word("fa", &layered, &ud, &cfg, 0, sheji_id);
        let fangan_init = init_cands
            .iter()
            .find(|c| c.candidate.text == "方案")
            .unwrap();
        assert_eq!(fangan_init.tail_word_id, fangan_id);
    }

    #[test]
    fn topic_pack_rare_compound_penalty_uses_raw_weight_and_clamps_extreme_bias() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "的".into(),
                syllables: vec!["de".into()],
                weight: 1_190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "科".into(),
                syllables: vec!["ke".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "机".into(),
                syllables: vec!["ji".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 1_000_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut tp_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1500);
        tp_b.add_entries([RawLexiconEntry {
            text: "可及".into(),
            syllables: vec!["ke".into(), "ji".into()],
            weight: 1_000, // raw unigram_q16 = 3537 >= 2600; with -1500 bias effective = 2037
            is_english: false,
            is_mixed_en: false,
        }]);
        let mut extreme_tp_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        extreme_tp_b.add_entries([RawLexiconEntry {
            text: "龌".into(),
            syllables: vec!["wo".into()],
            weight: 100,
            is_english: false,
            is_mixed_en: false,
        }]);

        let layered = LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            None,
            vec![
                DictLayer {
                    id: "domain".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: -1_500,
                    dict: MmapDictV2::from_bytes(Arc::from(tp_b.build().unwrap())).unwrap(),
                },
                DictLayer {
                    id: "extreme".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: 30_000,
                    dict: MmapDictV2::from_bytes(Arc::from(extreme_tp_b.build().unwrap())).unwrap(),
                },
            ],
        );
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // With raw unigram_q16 >= 2600, "可及" avoids the 3x penalty and beats unrelated "科机".
        assert_eq!(
            SentenceDecoder::decode("keji", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "可及"
        );
        // Extreme bias 30_000 was clamped to 2_000 so "我" stays ahead of obscure "龌" (q16=2358+2000=4358 < 7076).
        assert_eq!(
            SentenceDecoder::decode("wo", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我"
        );
    }

    #[test]
    fn tail_initials_dedup_across_layers_under_eight_hit_limit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([RawLexiconEntry {
            text: "我".into(),
            syllables: vec!["wo".into()],
            weight: 500_000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let mut tp1_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        let mut tp2_b = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
        for i in 0..8u32 {
            let entry = RawLexiconEntry {
                text: format!("词{i}"),
                syllables: vec!["x".into(), "y".into()],
                weight: 50_000 - i * 1_000,
                is_english: false,
                is_mixed_en: false,
            };
            zh_b.add_entries([entry.clone()]);
            tp1_b.add_entries([entry.clone()]);
            tp2_b.add_entries([entry]);
        }
        zh_b.add_entries([RawLexiconEntry {
            text: "幸运".into(),
            syllables: vec!["xing".into(), "yun".into()],
            weight: 10_000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let layered = LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            None,
            vec![
                DictLayer {
                    id: "tp1".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: 0,
                    dict: MmapDictV2::from_bytes(Arc::from(tp1_b.build().unwrap())).unwrap(),
                },
                DictLayer {
                    id: "tp2".into(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: 0,
                    dict: MmapDictV2::from_bytes(Arc::from(tp2_b.build().unwrap())).unwrap(),
                },
            ],
        );
        let hits = layered.lookup_zh_initials("xy", 10);
        assert!(hits.iter().any(|h| h.posting.text == "幸运"));
    }

    #[test]
    fn curated_en_over_split_promotes_sparse_complete_parse_en_without_hijacking_initials() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "个".into(),
                syllables: vec!["ge".into()],
                weight: 400_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你".into(),
                syllables: vec!["ni".into()],
                weight: 400_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "爱".into(),
                syllables: vec!["ai".into()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "差不多".into(),
                syllables: vec!["cha".into(), "bu".into(), "duo".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "OpenAI".into(),
                syllables: vec!["openai".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Gemini".into(),
                syllables: vec!["gemini".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "cbd".into(),
                syllables: vec!["cbd".into()],
                weight: 100_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let layered = LayeredDictionary::from_layers(
            Some(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap()),
            Some(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap()),
            Vec::new(),
        );
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        assert_eq!(
            SentenceDecoder::decode("openai", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "OpenAI"
        );
        assert_eq!(
            SentenceDecoder::decode("gemini", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "Gemini"
        );
        assert_eq!(
            SentenceDecoder::decode("cbd", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "差不多"
        );
    }

    #[test]
    fn multi_syllable_and_long_sentence_preserve_full_first_syllable_single_char_depth() {
        use crate::ime::compiler::RawBigramEntry;

        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        // 80 distinct `li` characters (CJK Unified Ideographs starting at U+4E00)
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
        // 80 distinct `shi` characters (CJK Unified Ideographs starting at U+5000)
        for i in 0..80usize {
            let ch = char::from_u32(0x5000 + i as u32).unwrap();
            zh_b.add_entries([RawLexiconEntry {
                text: ch.to_string(),
                syllables: vec!["shi".into()],
                weight: 40_000 - (i as u32 * 300),
                is_english: false,
                is_mixed_en: false,
            }]);
        }
        // Flood 20 multi-syllable prefix words (`shiji`, `shijian`) to test Stage 3f starvation resistance.
        for i in 0..10usize {
            zh_b.add_entries([
                RawLexiconEntry {
                    text: format!("世集{i}"),
                    syllables: vec!["shi".into(), "ji".into()],
                    weight: 60_000 - (i as u32 * 400),
                    is_english: false,
                    is_mixed_en: false,
                },
                RawLexiconEntry {
                    text: format!("世间{i}"),
                    syllables: vec!["shi".into(), "jian".into()],
                    weight: 55_000 - (i as u32 * 400),
                    is_english: false,
                    is_mixed_en: false,
                },
            ]);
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
            RawLexiconEntry {
                text: "利入".into(),
                syllables: vec!["li".into(), "ru".into()],
                weight: 10_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "这个".into(),
                syllables: vec!["zhe".into(), "ge".into()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "吃".into(),
                syllables: vec!["chi".into()],
                weight: 40_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "想".into(),
                syllables: vec!["xiang".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "下".into(),
                syllables: vec!["xia".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "法".into(),
                syllables: vec!["fa".into()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "想法".into(),
                syllables: vec!["xiang".into(), "fa".into()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "防".into(),
                syllables: vec!["fang".into()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "反".into(),
                syllables: vec!["fan".into()],
                weight: 48_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "安".into(),
                syllables: vec!["an".into()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "干".into(),
                syllables: vec!["gan".into()],
                weight: 45_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "方案".into(),
                syllables: vec!["fang".into(), "an".into()],
                weight: 100_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);

        let rank40_li = char::from_u32(0x4E00 + 39).unwrap().to_string();
        let rank1_li = char::from_u32(0x4E00).unwrap().to_string();
        zh_b.add_bigrams([RawBigramEntry {
            prev_text: "吃".into(),
            next_text: rank40_li.clone(),
            count: 8_000,
        }]);

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // 1 & 2. Standalone `li` and 2-syllable `liru` both expose all 80 `li` chars.
        let (li_cands, _) = SentenceDecoder::decode("li", &layered, &ud, &cfg, 0);
        let li_single_count = li_cands
            .iter()
            .filter(|c| c.candidate.text.chars().count() == 1 && c.consumed_clean_bytes == 2)
            .count();
        assert_eq!(li_single_count, 80);

        let (liru_cands, _) = SentenceDecoder::decode("liru", &layered, &ud, &cfg, 0);
        let liru_li_count = liru_cands
            .iter()
            .filter(|c| c.candidate.text.chars().count() == 1 && c.consumed_clean_bytes == 2)
            .count();
        assert_eq!(liru_li_count, 80);
        assert!(liru_li_count >= li_single_count);
        assert!(liru_cands.iter().any(|c| c.candidate.text == rank40_li));

        // 3. Long sentence flooded with 20+ multi-syllable prefix words still exposes all 80 `shi` chars.
        let (shi_long, _) = SentenceDecoder::decode("shijianshizhege", &layered, &ud, &cfg, 0);
        let shi_partial_count = shi_long
            .iter()
            .filter(|c| c.candidate.text.chars().count() == 1 && c.consumed_clean_bytes == 3)
            .count();
        assert_eq!(shi_partial_count, 80);
        assert!(shi_long.iter().any(|c| c.candidate.text == "世间0"));

        // 4. `xiangfa` must NOT emit dead-end `xia` (`consumed_clean_bytes == 3`) partial chars.
        let (xiangfa, _) = SentenceDecoder::decode("xiangfa", &layered, &ud, &cfg, 0);
        assert!(xiangfa
            .iter()
            .any(|c| c.candidate.text == "想" && c.consumed_clean_bytes == 5));
        assert!(!xiangfa
            .iter()
            .any(|c| c.candidate.text == "下" && c.consumed_clean_bytes == 3));

        // 5. `fangan` exposes both primary `fang` (4 bytes) and valid secondary `fan` (3 bytes).
        let (fangan, _) = SentenceDecoder::decode("fangan", &layered, &ud, &cfg, 0);
        assert!(fangan
            .iter()
            .any(|c| c.candidate.text == "防" && c.consumed_clean_bytes == 4));
        assert!(fangan
            .iter()
            .any(|c| c.candidate.text == "反" && c.consumed_clean_bytes == 3));

        // 6. Bigram context `吃` promotes rank-#40 `li` ahead of unboosted rank-#1 `li`.
        let chi_id = layered.lookup_base_zh_word_id("chi", "吃");
        assert_ne!(chi_id, 0);
        let (bg_liru, _) =
            SentenceDecoder::decode_with_prev_word("liru", &layered, &ud, &cfg, 0, chi_id);
        let pos_40 = bg_liru
            .iter()
            .position(|c| c.candidate.text == rank40_li)
            .unwrap();
        let pos_1 = bg_liru
            .iter()
            .position(|c| c.candidate.text == rank1_li)
            .unwrap();
        assert!(pos_40 < pos_1);
    }

    #[test]
    fn round1_segmentation_uv_and_apostrophe_boundary_audit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "甚至".into(),
                syllables: vec!["shen".into(), "zhi".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "生字".into(),
                syllables: vec!["sheng".into(), "zi".into()],
                weight: 10,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "与".into(),
                syllables: vec!["yu".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "啊".into(),
                syllables: vec!["a".into()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "研发".into(),
                syllables: vec!["yan".into(), "fa".into()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "远远".into(),
                syllables: vec!["yuan".into(), "yuan".into()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "元".into(),
                syllables: vec!["yuan".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "掠夺".into(),
                syllables: vec!["lve".into(), "duo".into()],
                weight: 85_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天安".into(),
                syllables: vec!["tian".into(), "an".into()],
                weight: 70_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "门".into(),
                syllables: vec!["men".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天安门".into(),
                syllables: vec!["tian".into(), "an".into(), "men".into()],
                weight: 95_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "上颚".into(),
                syllables: vec!["shang".into(), "e".into()],
                weight: 5_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "上二".into(),
                syllables: vec!["shang".into(), "er".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();

        // 1. Shifted-boundary fuzzy match must NOT produce invalid `"shen'gzi"`.
        let cfg_south = ImeConfig {
            fuzzy: crate::ime::FuzzyPinyinConfig::southern_preset(),
            ..ImeConfig::default()
        };
        let (cands_sz, seg_sz) = SentenceDecoder::decode("shengzi", &layered, &ud, &cfg_south, 0);
        assert_eq!(cands_sz[0].candidate.text, "甚至");
        assert_ne!(seg_sz, "shen'gzi");
        assert_eq!(seg_sz, "sheng'zi");

        // 2. `yva` must expose `yuan*` prefix completions (`元` / `远远`) instead of only `yu + a`.
        let cfg = ImeConfig::default();
        let (cands_yva, seg_yva) = SentenceDecoder::decode("yva", &layered, &ud, &cfg, 0);
        assert_ne!(seg_yva, "yv'a");
        assert!(
            cands_yva
                .iter()
                .take(5)
                .any(|c| c.candidate.text == "元" || c.candidate.text == "远远"),
            "expected yuan* prefix completion in top 5 for 'yva', got {:?}",
            cands_yva
                .iter()
                .take(5)
                .map(|c| &c.candidate.text)
                .collect::<Vec<_>>()
        );

        // 3. `lued` must expose `掠夺` (stored as `lve duo`) when `u_v` is active.
        let (cands_lued, _) = SentenceDecoder::decode("lued", &layered, &ud, &cfg, 0);
        assert!(
            cands_lued.iter().any(|c| c.candidate.text == "掠夺"),
            "expected 掠夺 for 'lued', got {:?}",
            cands_lued
                .iter()
                .take(5)
                .map(|c| &c.candidate.text)
                .collect::<Vec<_>>()
        );

        // 4a. `tianan'm` must expose `天安门`.
        let (cands_tam, _) = SentenceDecoder::decode("tianan'm", &layered, &ud, &cfg, 0);
        assert!(
            cands_tam.iter().any(|c| c.candidate.text == "天安门"),
            "expected 天安门 for 'tianan'm', got {:?}",
            cands_tam
                .iter()
                .take(5)
                .map(|c| &c.candidate.text)
                .collect::<Vec<_>>()
        );

        // 4b. `shang'e` must rank exact `上颚` (#1) ahead of prefix `上二` (`shang er`).
        let (cands_se, _) = SentenceDecoder::decode("shang'e", &layered, &ud, &cfg, 0);
        assert_eq!(
            cands_se[0].candidate.text,
            "上颚",
            "expected exact '上颚' at #1 for 'shang'e', got {:?}",
            cands_se
                .iter()
                .take(5)
                .map(|c| &c.candidate.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn round2_colloquial_glue_and_mid_sentence_homophones() {
        let mut entries = vec![
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 250_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "有".into(),
                syllables: vec!["you".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "喔唷".into(),
                syllables: vec!["wo".into(), "you".into()],
                weight: 400,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "他".into(),
                syllables: vec!["ta".into()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "说".into(),
                syllables: vec!["shuo".into()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "的".into(),
                syllables: vec!["de".into()],
                weight: 400_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "得".into(),
                syllables: vec!["de".into()],
                weight: 115_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "很好".into(),
                syllables: vec!["hen".into(), "hao".into()],
                weight: 210_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "明天".into(),
                syllables: vec!["ming".into(), "tian".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
        ];
        // Pack 15 `shi` homophones; `试` sits at rank #15 by static weight.
        let top_shi = [
            "是", "时", "十", "事", "实", "使", "世", "市", "师", "式", "始", "示", "士", "石",
        ];
        for (i, ch) in top_shi.iter().enumerate() {
            entries.push(RawLexiconEntry {
                text: (*ch).into(),
                syllables: vec!["shi".into()],
                weight: 200_000 - (i as u32) * 5_000,
                is_english: false,
                is_mixed_en: false,
            });
        }
        entries.push(RawLexiconEntry {
            text: "试".into(),
            syllables: vec!["shi".into()],
            weight: 60_000,
            is_english: false,
            is_mixed_en: false,
        });

        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries(entries);
        zh_b.add_bigrams(
            [
                ("我", "有", 3_800u32),
                ("我", "说", 4_400),
                ("他", "说", 4_400),
                ("说", "的", 4_650),
                ("说", "得", 4_600),
                ("得", "很好", 4_800),
                ("明天", "试", 4_800),
            ]
            .into_iter()
            .map(|(p, n, count)| crate::ime::RawBigramEntry {
                prev_text: p.into(),
                next_text: n.into(),
                count,
            }),
        );
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        assert_eq!(
            SentenceDecoder::decode("woyou", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我有"
        );
        assert_eq!(
            SentenceDecoder::decode("woshuode", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我说的"
        );
        assert_eq!(
            SentenceDecoder::decode("tashuodehenhao", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "他说得很好"
        );
        assert_eq!(
            SentenceDecoder::decode("mingtianshi", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "明天试"
        );
    }

    #[test]
    fn round3_initials_and_mixed_tail_absorption_audit() {
        let mut entries = vec![
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 250_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "梦".into(),
                syllables: vec!["meng".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "在".into(),
                syllables: vec!["zai".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "啊".into(),
                syllables: vec!["a".into()],
                weight: 90_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "去".into(),
                syllables: vec!["qu".into()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我们".into(),
                syllables: vec!["wo".into(), "men".into()],
                weight: 280_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "工作".into(),
                syllables: vec!["gong".into(), "zuo".into()],
                weight: 210_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "大家".into(),
                syllables: vec!["da".into(), "jia".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "见".into(),
                syllables: vec!["jian".into()],
                weight: 110_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好".into(),
                syllables: vec!["ni".into(), "hao".into()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "安全".into(),
                syllables: vec!["an".into(), "quan".into()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".into(),
                syllables: vec!["kai".into(), "shi".into()],
                weight: 190_000,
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
            RawLexiconEntry {
                text: "软件".into(),
                syllables: vec!["ruan".into(), "jian".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
        ];
        // Pack 11 `sj` phrases ahead of `设计` (#12) so 8-item truncation would hide it.
        let top_sj = [
            ("世界", vec!["shi", "jie"]),
            ("时间", vec!["shi", "jian"]),
            ("手机", vec!["shou", "ji"]),
            ("数据", vec!["shu", "ju"]),
            ("升级", vec!["sheng", "ji"]),
            ("实际", vec!["shi", "ji"]),
            ("事件", vec!["shi", "jian"]),
            ("收集", vec!["shou", "ji"]),
            ("双十一", vec!["shuang", "shi", "yi"]),
            ("睡觉", vec!["shui", "jiao"]),
            ("视角", vec!["shi", "jiao"]),
        ];
        for (i, (text, syls)) in top_sj.iter().enumerate() {
            entries.push(RawLexiconEntry {
                text: (*text).into(),
                syllables: syls.iter().map(|s| (*s).to_string()).collect(),
                weight: 170_000 - (i as u32) * 5_000,
                is_english: false,
                is_mixed_en: false,
            });
        }
        entries.push(RawLexiconEntry {
            text: "设计".into(),
            syllables: vec!["she".into(), "ji".into()],
            weight: 80_000,
            is_english: false,
            is_mixed_en: false,
        });

        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries(entries);
        zh_b.add_bigrams(
            [
                ("我们", "工作", 4_400u32),
                ("大家", "你好", 4_200),
                ("我们", "安全", 4_200),
                ("我们", "开始", 4_500),
                ("我", "现在", 4_500),
                ("现在", "开始", 4_500),
                ("软件", "设计", 4_800),
            ]
            .into_iter()
            .map(|(p, n, count)| crate::ime::RawBigramEntry {
                prev_text: p.into(),
                next_text: n.into(),
                count,
            }),
        );
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // 1. Absorbed trailing initial letter (`men+g -> meng`, `jia+n -> jian`) must still decode.
        assert_eq!(
            SentenceDecoder::decode("womengz", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们工作"
        );
        assert_eq!(
            SentenceDecoder::decode("dajianh", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "大家你好"
        );

        // 2. Zero-initial (`a/e/o`) tails must fall back to initials when prefix lookup is empty.
        assert_eq!(
            SentenceDecoder::decode("womenaq", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们安全"
        );

        // 3. Un-apostrophed 4-char 2+2 initials split (`wmks` -> `我们开始`).
        assert_eq!(
            SentenceDecoder::decode("wmks", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们开始"
        );

        // 4. Rank-#12 initials bigram rescue (`ruanjiansj` -> `软件设计`) and 5-seg apostrophe tail (`wo'x'z'k's`).
        assert_eq!(
            SentenceDecoder::decode("ruanjiansj", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "软件设计"
        );
        assert_eq!(
            SentenceDecoder::decode("wo'x'z'k's", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我现在开始"
        );
    }

    #[test]
    fn round5_mixed_en_alphanumeric_acronyms_and_prefixes_audit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "事实".into(),
                syllables: vec!["shi".into(), "shi".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".into(),
                syllables: vec!["kai".into(), "shi".into()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "可".into(),
                syllables: vec!["ke".into()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开放".into(),
                syllables: vec!["kai".into(), "fang".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "哦".into(),
                syllables: vec!["o".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "阿".into(),
                syllables: vec!["a".into()],
                weight: 60_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "K8s".into(),
                syllables: vec!["k8s".into()],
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
                text: "SSH".into(),
                syllables: vec!["ssh".into()],
                weight: 220_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "OpenAI".into(),
                syllables: vec!["openai".into()],
                weight: 230_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Linux".into(),
                syllables: vec!["linux".into()],
                weight: 240_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        layered.set_base_en(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // 1. Alphanumeric keys (`k8s`, `ipv4`) preserve digits instead of stripping to `ks` / `ipv`.
        assert_eq!(
            SentenceDecoder::decode("k8s", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "K8s"
        );
        assert_eq!(
            SentenceDecoder::decode("ipv4", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "IPv4"
        );

        // 2. Strong 3-letter uppercase tech acronym (`SSH`) is not hijacked by 2-char digraph `事实`.
        assert_eq!(
            SentenceDecoder::decode("ssh", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "SSH"
        );

        // 3. 4+ char English prefixes (`opena`, `linu`) remain available mid-word even when they form pinyin splits.
        assert!(SentenceDecoder::decode("opena", &layered, &ud, &cfg, 0)
            .0
            .iter()
            .any(|c| c.candidate.text == "OpenAI"));
        assert!(SentenceDecoder::decode("linu", &layered, &ud, &cfg, 0)
            .0
            .iter()
            .any(|c| c.candidate.text == "Linux"));
    }

    #[test]
    fn round6_fuzzy_precision_vs_exact_match_audit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "不".into(),
                syllables: vec!["bu".into()],
                weight: 320_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "烦".into(),
                syllables: vec!["fan".into()],
                weight: 50_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "不妨".into(),
                syllables: vec!["bu".into(), "fang".into()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "中国".into(),
                syllables: vec!["zhong".into(), "guo".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "程序".into(),
                syllables: vec!["cheng".into(), "xu".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "软件".into(),
                syllables: vec!["ruan".into(), "jian".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "支付宝".into(),
                syllables: vec!["zhi".into(), "fu".into(), "bao".into()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好世界".into(),
                syllables: vec!["ni".into(), "hao".into(), "shi".into(), "jie".into()],
                weight: 150_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "女力".into(),
                syllables: vec!["nv".into(), "li".into()],
                weight: 1_200,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "努力".into(),
                syllables: vec!["nu".into(), "li".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig {
            fuzzy: crate::ime::FuzzyPinyinConfig::all_enabled(),
            ..ImeConfig::default()
        };

        // 1. Exact `不烦` must not be hijacked by 1-edit fuzzy `不妨` under fuzzy mode.
        assert_eq!(
            SentenceDecoder::decode("bufan", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "不烦"
        );

        // 2. Stage 3c fuzzy prefix expansion surfaces `中国` (`zongg`), `程序` (`cengx`), `软件` (`luanj`).
        assert_eq!(
            SentenceDecoder::decode("zongg", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "中国"
        );
        assert_eq!(
            SentenceDecoder::decode("cengx", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "程序"
        );
        assert_eq!(
            SentenceDecoder::decode("luanj", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "软件"
        );

        // 3. 3-syllable 2-edit (`zihubao` -> `支付宝`) and 4-syllable 1-edit (`nihaosijie` -> `你好世界`).
        assert_eq!(
            SentenceDecoder::decode("zihubao", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "支付宝"
        );
        assert_eq!(
            SentenceDecoder::decode("nihaosijie", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "你好世界"
        );

        // 4. Calibrated full `-3_840` `u_v` penalty keeps exact `女力` ahead of `努力` on `nvli`.
        assert_eq!(
            SentenceDecoder::decode("nvli", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "女力"
        );
    }

    #[test]
    fn round7_user_dict_saturation_and_3c_3d2_audit() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "工作".into(),
                syllables: vec!["gong".into(), "zuo".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "共作".into(),
                syllables: vec!["gong".into(), "zuo".into()],
                weight: 2_500,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "什么".into(),
                syllables: vec!["shen".into(), "me".into()],
                weight: 240_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "时间".into(),
                syllables: vec!["shi".into(), "jian".into()],
                weight: 210_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".into(),
                syllables: vec!["shi".into()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "天啊".into(),
                syllables: vec!["tian".into(), "a".into()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());

        let mut ud = UserDictStore::new();
        let now = 1_700_000_000_000u64;
        // 1. Even with 15 commits on `工作` vs 30 commits on rare `共作`, neither saturates to `-1`
        //    so unigram priors still keep `工作` #1 (`工` vs lexicographically earlier `共`).
        for i in 0..15 {
            ud.record_commit("gongzuo", "gong zuo", "工作", false, now + i, "local");
        }
        for i in 0..30 {
            ud.record_commit("gongzuo", "gong zuo", "共作", false, now + 100 + i, "local");
        }
        let cfg = ImeConfig::default();
        assert_eq!(
            SentenceDecoder::decode("gongzuo", &layered, &ud, &cfg, now + 200).0[0]
                .candidate
                .text,
            "工作"
        );

        // 2. Stage 3c caps 1-syllable `user_dict` hits so high-hit `是` does not bury 2-char `什么`/`时间`.
        for i in 0..30 {
            ud.record_commit("shi", "shi", "是", false, now + 300 + i, "local");
        }
        let (sh_cands, _) = SentenceDecoder::decode("sh", &layered, &ud, &cfg, now + 400);
        assert_ne!(sh_cands[0].candidate.text, "是");
        assert!(sh_cands[0].candidate.text == "什么" || sh_cands[0].candidate.text == "时间");

        // 3. Stage 3d-2 checks exact syllable count so 3-syl `天安啊` cannot hijack 2-seg `tian'a`.
        ud.record_commit("tianana", "tian an a", "天安啊", false, now + 500, "local");
        assert_eq!(
            SentenceDecoder::decode("tian'a", &layered, &ud, &cfg, now + 510).0[0]
                .candidate
                .text,
            "天啊"
        );
    }

    #[test]
    fn commercial_benchmark_mixed_cn_en_and_typo_regressions() {
        let mut zh_b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        zh_b.add_entries([
            RawLexiconEntry {
                text: "我用".into(),
                syllables: vec!["wo".into(), "yong".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我".into(),
                syllables: vec!["wo".into()],
                weight: 280_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "用".into(),
                syllables: vec!["yong".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "配置".into(),
                syllables: vec!["pei".into(), "zhi".into()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "项目".into(),
                syllables: vec!["xiang".into(), "mu".into()],
                weight: 200_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "文档".into(),
                syllables: vec!["wen".into(), "dang".into()],
                weight: 170_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "我们".into(),
                syllables: vec!["wo".into(), "men".into()],
                weight: 300_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "哦".into(),
                syllables: vec!["o".into()],
                weight: 80_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "们".into(),
                syllables: vec!["men".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "开始".into(),
                syllables: vec!["kai".into(), "shi".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "奶酪".into(),
                syllables: vec!["nai".into(), "lao".into()],
                weight: 120_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "你好".into(),
                syllables: vec!["ni".into(), "hao".into()],
                weight: 290_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "什么".into(),
                syllables: vec!["shen".into(), "me".into()],
                weight: 280_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "腾讯".into(),
                syllables: vec!["teng".into(), "xun".into()],
                weight: 160_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "喜欢".into(),
                syllables: vec!["xi".into(), "huan".into()],
                weight: 210_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "这个".into(),
                syllables: vec!["zhe".into(), "ge".into()],
                weight: 280_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "是".into(),
                syllables: vec!["shi".into()],
                weight: 290_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "市".into(),
                syllables: vec!["shi".into()],
                weight: 180_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "版本".into(),
                syllables: vec!["ban".into(), "ben".into()],
                weight: 190_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "吧".into(),
                syllables: vec!["ba".into()],
                weight: 140_000,
                is_english: false,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "把".into(),
                syllables: vec!["ba".into()],
                weight: 220_000,
                is_english: false,
                is_mixed_en: false,
            },
        ]);
        zh_b.add_bigrams([
            crate::ime::compiler::RawBigramEntry {
                prev_text: "这个".into(),
                next_text: "是".into(),
                count: 6_500,
            },
            crate::ime::compiler::RawBigramEntry {
                prev_text: "版本".into(),
                next_text: "吧".into(),
                count: 4_800,
            },
        ]);

        let mut en_b = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
        en_b.add_entries([
            RawLexiconEntry {
                text: "Python".into(),
                syllables: vec!["python".into()],
                weight: 120_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Docker".into(),
                syllables: vec!["docker".into()],
                weight: 110_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "Gemini".into(),
                syllables: vec!["gemini".into()],
                weight: 100_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "AI".into(),
                syllables: vec!["ai".into()],
                weight: 120_000,
                is_english: true,
                is_mixed_en: false,
            },
            RawLexiconEntry {
                text: "WeType".into(),
                syllables: vec!["wetype".into()],
                weight: 50_000,
                is_english: true,
                is_mixed_en: false,
            },
        ]);

        let mut layered = LayeredDictionary::empty();
        layered.set_base_zh(MmapDictV2::from_bytes(Arc::from(zh_b.build().unwrap())).unwrap());
        layered.set_base_en(MmapDictV2::from_bytes(Arc::from(en_b.build().unwrap())).unwrap());
        let ud = UserDictStore::new();
        let cfg = ImeConfig::default();

        // Mixed CN+EN Pattern A (zh prefix + en suffix) & Pattern B (en prefix + zh suffix)
        for (input, expected) in [
            ("woyongpython", "我用Python"),
            ("peizhidocker", "配置Docker"),
            ("pythonxiangmu", "Python项目"),
            ("geminiwendang", "Gemini文档"),
        ] {
            let (cands, _) = SentenceDecoder::decode(input, &layered, &ud, &cfg, 0);
            assert!(
                cands.iter().take(2).any(|c| c.candidate.text == expected),
                "expected '{expected}' in top 2 for '{input}', got {:?}",
                cands
                    .iter()
                    .take(3)
                    .map(|c| &c.candidate.text)
                    .collect::<Vec<_>>()
            );
        }

        // Mixed CN+EN false-split guards: pure Chinese prefixes/words must not be hijacked by EN substrings (ai, etc.)
        assert_eq!(
            SentenceDecoder::decode("womenkaish", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "我们开始"
        );
        assert_eq!(
            SentenceDecoder::decode("nailao", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "奶酪"
        );

        // Typo repair: transposition, doubled key, missing vowel, QWERTY neighbor slip
        for (input, expected) in [
            ("wmoen", "我们"),
            ("nhiao", "你好"),
            ("shenem", "什么"),
            ("woomen", "我们"),
            ("shnme", "什么"),
            ("nihap", "你好"),
            ("tenxun", "腾讯"),
            ("xihuna", "喜欢"),
        ] {
            let (cands, _) = SentenceDecoder::decode(input, &layered, &ud, &cfg, 0);
            assert!(
                cands.iter().take(2).any(|c| c.candidate.text == expected),
                "expected typo repair '{expected}' in top 2 for '{input}', got {:?}",
                cands
                    .iter()
                    .take(3)
                    .map(|c| &c.candidate.text)
                    .collect::<Vec<_>>()
            );
        }

        // Exact English word must not be overridden by typo repair
        assert!(SentenceDecoder::decode("wetype", &layered, &ud, &cfg, 0)
            .0
            .iter()
            .take(2)
            .any(|c| c.candidate.text.eq_ignore_ascii_case("wetype")));

        // Bigram regressions: `这个是` and sentence-final `吧`
        assert_eq!(
            SentenceDecoder::decode("zhegeshi", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "这个是"
        );
        assert_eq!(
            SentenceDecoder::decode("banbenba", &layered, &ud, &cfg, 0).0[0]
                .candidate
                .text,
            "版本吧"
        );
    }
}
