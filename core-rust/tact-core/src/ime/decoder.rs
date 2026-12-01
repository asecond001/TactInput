//! Whole-sentence Word Lattice DAG & Viterbi / N-Best Beam Search decoder (`ime-v2.md` §3, §5 Phase B).

use std::collections::{HashMap, HashSet};

use super::config::ImeConfig;
use super::dict_v2::{
    DictLayerKind, LayeredDictionary, KEY_MASK_INITIALS, KEY_MASK_MIXED_EN, SYL_MASK_INITIALS,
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
/// Maximum distinct 1-edit fuzzy-mutated phrase variants checked per `(end, syllable_count)`.
const MAX_SINGLE_FUZZY_PER_SPAN: usize = 12;
/// Maximum distinct 2-edit fuzzy-mutated phrase variants checked per `(end, syllable_count)`.
const MAX_DOUBLE_FUZZY_PER_SPAN: usize = 6;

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

#[derive(Debug, Clone)]
struct BeamState {
    score: i32,
    last_word_id: u32,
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
        if raw_preedit.is_empty() {
            return (Vec::new(), String::new());
        }

        let lattice = SyllableLattice::build(raw_preedit, &config.fuzzy);
        let display_segs = lattice.best_display_segments(raw_preedit);
        let segmented_preedit = display_segs.join("'");
        let n = lattice.clean.len();
        if n == 0 {
            return (Vec::new(), segmented_preedit);
        }

        // 1. Build Word Lattice DAG across `0..n`.
        let word_nodes_from = build_word_lattice(&lattice, dict, user_dict, config, now_ms);

        // 2. Run N-Best Beam Search over `0..=n` (tracking longest reachable pos as fallback).
        let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); n + 1];
        beams[0].push(BeamState {
            score: 0,
            last_word_id: 0,
            text: String::new(),
            syllables: String::new(),
            exact_only: true,
        });

        let mut longest_reached = 0usize;
        for pos in 0..n {
            if beams[pos].is_empty() {
                continue;
            }
            longest_reached = longest_reached.max(pos);
            let mut pruned_current = std::mem::take(&mut beams[pos]);
            pruned_current.sort_by_key(|a| std::cmp::Reverse(a.score));
            pruned_current.truncate(BEAM_WIDTH);

            for beam in &pruned_current {
                for node in &word_nodes_from[pos] {
                    let bigram_bonus = if beam.last_word_id != 0 && node.word_id != 0 {
                        dict.lookup_bigram(beam.last_word_id, node.word_id)
                            .map(|b| b as i32)
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let next_score = beam.score + node.score + bigram_bonus;
                    let mut next_text = String::with_capacity(beam.text.len() + node.text.len());
                    next_text.push_str(&beam.text);
                    next_text.push_str(&node.text);
                    let mut next_syls =
                        String::with_capacity(beam.syllables.len() + 1 + node.syllables.len());
                    if !beam.syllables.is_empty() {
                        next_syls.push_str(&beam.syllables);
                        next_syls.push(' ');
                    }
                    next_syls.push_str(&node.syllables);

                    beams[node.end].push(BeamState {
                        score: next_score,
                        last_word_id: node.word_id,
                        text: next_text,
                        syllables: next_syls,
                        exact_only: beam.exact_only && !node.is_fuzzy,
                    });
                }
            }
            beams[pos] = pruned_current;
        }
        if !beams[n].is_empty() {
            longest_reached = n;
        }

        // 3. Collect and rank Chinese candidates (N-Best sentences + exact full phrases + prefixes).
        let mut zh_candidates: Vec<DecodedCandidate> = Vec::new();
        let mut seen_texts: HashSet<String> = HashSet::new();

        let mut push_decoded = |cand: DecodedCandidate| {
            if seen_texts.insert(cand.candidate.text.clone()) {
                zh_candidates.push(cand);
            }
        };

        // 3a + 3b + 3b+. Full-span N-Best sentences, direct full words, and mixed ZH-EN entries,
        // sorted together by score descending so calibrated scores (e.g. `3b+` Mixed-EN) take precedence.
        let mut full_span_batch: Vec<DecodedCandidate> = Vec::new();

        // 3a. Full-span N-Best sentence hypotheses
        if !beams[n].is_empty() {
            let mut top_full = std::mem::take(&mut beams[n]);
            top_full.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| b.exact_only.cmp(&a.exact_only))
                    .then_with(|| a.text.cmp(&b.text))
            });
            for beam in top_full.into_iter().take(12) {
                let syl_str = beam.syllables;
                let weight = score_to_display_weight(beam.score + 20_000);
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
                    score: beam.score + 20_000,
                    is_english: false,
                    is_initials: false,
                });
            }
        }

        // 3b. Direct single-word exact nodes starting at 0 spanning full `0..n`
        let mut full_words: Vec<&WordNode> =
            word_nodes_from[0].iter().filter(|w| w.end == n).collect();
        full_words.sort_by_key(|a| std::cmp::Reverse(a.score));
        for w in full_words.into_iter().take(24) {
            let score = w.score + 19_500;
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
            });
        }

        // 3b+. Exact mixed Chinese-English entries (e.g., `cyuyan` -> `C语言`, `upan` -> `U盘`, `ipdizhi` -> `IP地址`).
        if config.mixed_en.enabled {
            for hit in dict.lookup_zh_exact(&lattice.clean, 0, false, 8) {
                if (hit.posting.key_mask & KEY_MASK_MIXED_EN) != 0 {
                    let score = hit.effective_unigram_q16 + 21_000;
                    full_span_batch.push(DecodedCandidate {
                        candidate: Candidate {
                            text: hit.posting.text.to_string(),
                            pinyin: lattice.clean.clone(),
                            comment: Some("中英".to_string()),
                            weight: score_to_display_weight(score),
                        },
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: lattice.clean.clone(),
                        score,
                        is_english: false,
                        is_initials: false,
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
            push_decoded(cand);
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
                        .unwrap_or(lower)
                })
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        let all_single_char_segs =
            !apostrophe_segs.is_empty() && apostrophe_segs.iter().all(|s| s.len() == 1);

        // 3d-1. Pure abbreviated initials (`nh` -> `你好`, `srf` -> `输入法`, `n'h` / `z'g`).
        if (2..=6).contains(&n)
            && (beams[n].is_empty() || !lattice.has_complete_parse)
            && (!has_apostrophe || all_single_char_segs)
        {
            for u in user_dict.lookup_initials(&lattice.clean) {
                let score = u.effective_boost_q16(now_ms) + 15_000;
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
                });
            }
            for hit in dict.lookup_zh_exact(&lattice.clean, 0, false, 16) {
                let is_dict_initials = hit.posting.syl_boundary_mask == SYL_MASK_INITIALS
                    || (hit.posting.key_mask & KEY_MASK_INITIALS) != 0
                        && (hit.posting.key_mask & super::dict_v2::KEY_MASK_PINYIN) == 0;
                let score = hit.effective_unigram_q16 + 14_500;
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
                    is_initials: is_dict_initials,
                });
            }
        }

        // 3d-2. Mixed apostrophe abbreviations (`chuang'z`, `fan'g`, `z'g`, `zhuan'j's`) across
        // any length `2..=16`, enforcing syllable boundaries (`syl_boundary_mask`) and querying `user_dict`.
        if apostrophe_segs.len() >= 2
            && (2..=16).contains(&n)
            && (beams[n].is_empty() || !lattice.has_complete_parse)
        {
            let seg_refs: Vec<&str> = apostrophe_segs.iter().map(String::as_str).collect();
            for u in user_dict.lookup_mixed_prefix(&seg_refs, 12) {
                let score = u.effective_boost_q16(now_ms) + 15_500;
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
                });
            }
            for (code, hit, quality) in dict.lookup_zh_mixed_apostrophe(&seg_refs, 24) {
                let score = hit.effective_unigram_q16 + 14_000 + (quality as i32) * 400;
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
                });
            }
        }

        // 3c. Prefix completion when input ends mid-syllable (e.g., `nih` -> `你好`, `shuruf` -> `输入法`)
        if beams[n].is_empty() {
            let mut prefix_hits = if apostrophe_segs.len() >= 2 {
                Vec::new()
            } else {
                dict.lookup_zh_prefix(&lattice.clean, false, 16)
            };
            if let Some(uv_query) = lattice.uv_prefix_query(config.fuzzy.u_v) {
                prefix_hits.extend(dict.lookup_zh_prefix(&uv_query, false, 16));
            }
            for (code, hit) in prefix_hits.into_iter().take(12) {
                let score = hit.effective_unigram_q16 + 12_000;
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
                });
            }
            if apostrophe_segs.len() < 2 {
                for u in user_dict.lookup_prefix(&lattice.clean, 8) {
                    let score = u.effective_boost_q16(now_ms) + 14_000;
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
                    });
                }
            }
        }

        abbr_prefix_batch.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.candidate.text.cmp(&b.candidate.text))
        });
        for cand in abbr_prefix_batch {
            push_decoded(cand);
        }

        // 3e. Also if `longest_reached > 0 && longest_reached < n` and beams[n] was empty,
        //     surface best partial beam at `longest_reached` BEFORE single-word prefix segments
        //     so typing mid-sentence keeps showing the longest decoded phrase at #1.
        if beams[n].is_empty() && longest_reached > 0 && !beams[longest_reached].is_empty() {
            let mut partial_beams = std::mem::take(&mut beams[longest_reached]);
            partial_beams.sort_by_key(|a| std::cmp::Reverse(a.score));
            for beam in partial_beams.into_iter().take(3) {
                let consumed_raw = lattice.raw_offset_for_clean(longest_reached);
                let syl_str = beam.syllables;
                let score = beam.score + 10_000;
                push_decoded(DecodedCandidate {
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
                });
            }
        }

        // 3f. Partial-prefix word candidates starting at `0` (for segment locking in long sentences,
        //     e.g., `lianggewanshang` -> user can pick `"两个"` and lock it while keeping `"wan'shang"`).
        let mut partial_words: Vec<&WordNode> =
            word_nodes_from[0].iter().filter(|w| w.end < n).collect();
        partial_words.sort_by(|a, b| b.end.cmp(&a.end).then_with(|| b.score.cmp(&a.score)));
        for w in partial_words.into_iter().take(20) {
            let consumed_raw = lattice.raw_offset_for_clean(w.end);
            let score = w.score + (w.end as i32) * 400 + 8_000;
            push_decoded(DecodedCandidate {
                candidate: Candidate {
                    text: w.text.clone(),
                    pinyin: w.syllables.clone(),
                    comment: None,
                    weight: score_to_display_weight(score),
                },
                consumed_raw_bytes: consumed_raw,
                consumed_clean_bytes: w.end,
                syllables: w.syllables.clone(),
                score,
                is_english: false,
                is_initials: false,
            });
        }

        // 4. Dual-track Mixed Chinese-English resolution (`ime-v2.md` §3.3)
        let is_valid_pinyin_prefix =
            lattice.is_valid_pinyin_prefix_parse_with_config(&config.fuzzy);
        let (en_candidates, promote_english) = MixedEnResolver::query_english_candidates(
            dict,
            &lattice.clean,
            &config.mixed_en,
            lattice.has_complete_parse,
            is_valid_pinyin_prefix,
            4,
        );

        let mut merged: Vec<DecodedCandidate> =
            Vec::with_capacity(zh_candidates.len() + en_candidates.len());
        if promote_english && !en_candidates.is_empty() {
            for (idx, en) in en_candidates.into_iter().enumerate() {
                if seen_texts.insert(en.text.clone()) {
                    let score = 50_000 - (idx as i32) * 100;
                    merged.push(DecodedCandidate {
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: en.pinyin.clone(),
                        score,
                        is_english: true,
                        is_initials: false,
                        candidate: en,
                    });
                }
            }
            merged.extend(zh_candidates);
        } else if !en_candidates.is_empty() {
            // Keep top 3 Chinese candidates first, then inject at most 1 English candidate at slot #4.
            let mut zh_iter = zh_candidates.into_iter();
            for first_zh in zh_iter.by_ref().take(3) {
                merged.push(first_zh);
            }
            if let Some(en) = en_candidates.into_iter().next() {
                if seen_texts.insert(en.text.clone()) {
                    merged.push(DecodedCandidate {
                        consumed_raw_bytes: raw_preedit.len(),
                        consumed_clean_bytes: n,
                        syllables: en.pinyin.clone(),
                        score: 18_500,
                        is_english: true,
                        is_initials: false,
                        candidate: en,
                    });
                }
            }
            merged.extend(zh_iter);
        } else {
            merged = zh_candidates;
        }

        // If neither Chinese nor English lexicon matched anything, surface raw ASCII as fallback.
        if merged.is_empty() && config.mixed_en.enabled && !lattice.clean.is_empty() {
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
            });
        }

        (merged, segmented_preedit)
    }
}

struct LatticeChain<'a> {
    end: usize,
    code: String,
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

fn build_word_lattice(
    lattice: &SyllableLattice,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    config: &ImeConfig,
    now_ms: u64,
) -> Vec<Vec<WordNode>> {
    let n = lattice.clean.len();
    let mut word_nodes_from: Vec<Vec<WordNode>> = vec![Vec::new(); n];
    let has_user_entries = !user_dict.is_empty();

    let mut chains: Vec<LatticeChain<'_>> = Vec::with_capacity(128);
    let mut fuzzy_counts_by_span: HashMap<(usize, usize, u8), usize> = HashMap::with_capacity(64);
    type SpanQueryKey = (usize, String, u32);
    type SpanQueryVal = (usize, u8, i32, u8);
    let mut unique_queries: HashMap<SpanQueryKey, SpanQueryVal> = HashMap::with_capacity(128);
    let mut best_by_end_text: HashMap<(usize, String), WordNode> = HashMap::with_capacity(64);

    for start in 0..n {
        if lattice.edges_from[start].is_empty() {
            continue;
        }
        chains.clear();
        fuzzy_counts_by_span.clear();
        unique_queries.clear();
        best_by_end_text.clear();

        for e in &lattice.edges_from[start] {
            chains.push(LatticeChain {
                end: e.end,
                code: e.syllable.clone(),
                parent: None,
                syl: e.syllable.as_str(),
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
            if usize::from(syl_count) >= MAX_WORD_SYLLABLES
                || cur >= n
                || lattice.edges_from[cur].is_empty()
            {
                head += 1;
                continue;
            }
            let pen = chains[head].pen;
            let fcnt = chains[head].fcnt;
            let bmask = chains[head].bmask;
            let cur_code = chains[head].code.clone();

            for e in &lattice.edges_from[cur] {
                let next_fcnt = fcnt + e.fuzzy_edits;
                let next_len = syl_count + 1;
                if next_fcnt > 2 || (next_fcnt > 1 && next_len > 2) {
                    continue;
                }
                if next_fcnt > 0 && next_len > 3 {
                    continue;
                }
                let mut next_code = String::with_capacity(cur_code.len() + e.syllable.len());
                next_code.push_str(&cur_code);
                next_code.push_str(&e.syllable);
                let next_bmask = if !cur_code.is_empty() {
                    bmask | (1u32 << cur_code.len().min(31))
                } else {
                    bmask
                };
                chains.push(LatticeChain {
                    end: e.end,
                    code: next_code,
                    parent: Some(head),
                    syl: e.syllable.as_str(),
                    bmask: next_bmask,
                    syl_count: next_len,
                    pen: pen + e.penalty_q16,
                    fcnt: next_fcnt,
                });
            }
            head += 1;
        }

        // Deduplicate `(end, code, boundary_mask)` keeping the lowest-penalty (exact preferred) chain.
        for (idx, chain) in chains.iter_mut().enumerate() {
            let end = chain.end;
            let bmask = chain.bmask;
            let syl_count = chain.syl_count;
            let pen = chain.pen;
            let fcnt = chain.fcnt;
            let code = std::mem::take(&mut chain.code);
            let key = (end, code, bmask);
            match unique_queries.get_mut(&key) {
                Some(existing) if pen > existing.2 => {
                    *existing = (idx, syl_count, pen, fcnt);
                }
                None => {
                    unique_queries.insert(key, (idx, syl_count, pen, fcnt));
                }
                _ => {}
            }
        }

        // Sort deduplicated queries by `(fuzzy_edits ASC, penalty DESC)` so low-edit fuzzy words
        // (e.g. `lanfan` -> `nan fang`) are never starved by higher-edit combinations.
        let mut sorted_queries: Vec<(SpanQueryKey, SpanQueryVal)> =
            unique_queries.drain().collect();
        sorted_queries.sort_by(|a, b| {
            a.1 .3
                .cmp(&b.1 .3)
                .then_with(|| b.1 .2.cmp(&a.1 .2))
                .then_with(|| a.0 .1.cmp(&b.0 .1))
        });

        // Query LayeredDictionary + UserDictStore for each unique `(end, code, bmask)` span.
        for ((end, code, bmask), (chain_idx, syl_count, fuzzy_pen, fcnt)) in sorted_queries {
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
                let c = fuzzy_counts_by_span
                    .entry((end, syl_count as usize, tier))
                    .or_insert(0);
                if *c >= limit {
                    continue;
                }
                *c += 1;
            }
            let require_boundary = true;
            let per_layer_limit = if syl_count == 1 { 12 } else { 8 };
            let hits = dict.lookup_zh_exact(&code, bmask, require_boundary, per_layer_limit);
            if !hits.is_empty() {
                let syl_display = format_chain_syllables(&chains, chain_idx);
                // Prefer unsplit single-syllable word over forced 2-syllable split of the same span
                // unless user explicitly separated with `'` (e.g. `xian` -> `先` vs `xi'an` -> `西安`).
                let has_single_syl_cover = syl_count >= 2
                    && !(start + 1..end).any(|m| lattice.hard_breaks[m])
                    && lattice.edges_from[start]
                        .iter()
                        .any(|e| !e.is_fuzzy && e.end == end);
                let split_penalty = if has_single_syl_cover { -900 } else { 0 };

                for hit in hits {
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
                    let text = hit.posting.text.to_string();
                    let raw_user_boost = if has_user_entries {
                        user_dict.boost_for(&code, &text, now_ms)
                    } else {
                        0
                    };
                    let (user_boost, max_node_score) = if syl_count == 1 {
                        (
                            (raw_user_boost / 8).clamp(0, 1_400),
                            SINGLE_SYL_MAX_SCORE_Q16,
                        )
                    } else {
                        (raw_user_boost, i32::MAX)
                    };
                    let score = ((hit.effective_unigram_q16 - WORD_ANCHOR_Q16)
                        + fuzzy_pen
                        + split_penalty
                        + user_boost)
                        .min(max_node_score);
                    upsert_word_node(
                        &mut best_by_end_text,
                        WordNode {
                            end,
                            // TopicPack `word_id` is independent of BaseZh's bigram ID space.
                            word_id: if hit.layer_kind == DictLayerKind::BaseZh {
                                hit.posting.word_id
                            } else {
                                0
                            },
                            text,
                            syllables: syl_display.clone(),
                            score,
                            is_fuzzy,
                        },
                    );
                }
            }

            // Also include any user-learned / auto-formed word for `code` (even if not in static dict).
            if has_user_entries && (!is_fuzzy || config.fuzzy.enabled) {
                for u in user_dict.lookup_exact(&code) {
                    let raw_user_boost = u.effective_boost_q16(now_ms);
                    let score = if syl_count == 1 {
                        ((4_800 - WORD_ANCHOR_Q16)
                            + fuzzy_pen
                            + (raw_user_boost / 8).clamp(0, 1_400))
                        .min(SINGLE_SYL_MAX_SCORE_Q16)
                    } else {
                        // User-formed multi-syllable words receive strong priority over single-char concatenation.
                        (8_500 - WORD_ANCHOR_Q16) + fuzzy_pen + raw_user_boost
                    };
                    upsert_word_node(
                        &mut best_by_end_text,
                        WordNode {
                            end,
                            word_id: 0,
                            text: u.text.clone(),
                            syllables: u.syllables.clone(),
                            score,
                            is_fuzzy,
                        },
                    );
                }
            }
        }

        word_nodes_from[start] = best_by_end_text.drain().map(|(_, v)| v).collect();
        word_nodes_from[start].sort_by_key(|a| std::cmp::Reverse(a.score));
    }

    word_nodes_from
}

fn upsert_word_node(map: &mut HashMap<(usize, String), WordNode>, node: WordNode) {
    let key = (node.end, node.text.clone());
    match map.get_mut(&key) {
        Some(existing) if node.score > existing.score => *existing = node,
        None => {
            map.insert(key, node);
        }
        _ => {}
    }
}

fn score_to_display_weight(score: i32) -> u32 {
    (score.saturating_add(40_000)).max(1) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};
    use crate::ime::dict_v2::{DictLayerKind, MmapDictV2};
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

        let initials_hits = user_dict.lookup_initials("fnn");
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
}
