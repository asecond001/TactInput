//! Mixed Chinese-English resolver and Inline Capital English state machine (`ime-v2.md` §3.3).

use super::config::MixedEnConfig;
use super::dict_v2::LayeredDictionary;
use super::Candidate;

/// State tracking whether the user triggered temporary Inline Capital English via `Shift+A..Z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InlineEnglishState {
    pub active: bool,
    pub raw_buffer: String,
    /// True immediately after committing inline English so the next punctuation key can follow English style.
    pub just_committed_english: bool,
}

impl InlineEnglishState {
    pub fn reset(&mut self) {
        self.active = false;
        self.raw_buffer.clear();
    }
}

/// Pure resolver querying English lexicon (`base_en`) and merging/promoting English candidates.
pub struct MixedEnResolver;

impl MixedEnResolver {
    /// Query exact and prefix English candidates for `raw_ascii` (preserving real casing from `base_en`,
    /// e.g. `github` -> `GitHub`, `vscode` -> `VSCode` / `VS Code`).
    pub fn query_english_candidates(
        dict: &LayeredDictionary,
        raw_ascii: &str,
        cfg: &MixedEnConfig,
        has_complete_pinyin: bool,
        is_valid_pinyin_prefix: bool,
        max_results: usize,
    ) -> (Vec<Candidate>, bool) {
        if !cfg.enabled || raw_ascii.is_empty() || max_results == 0 {
            return (Vec::new(), false);
        }

        let lower = raw_ascii
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>();
        if lower.is_empty() {
            return (Vec::new(), false);
        }

        let mut results: Vec<Candidate> = Vec::new();
        let mut seen = std::collections::HashSet::<String>::new();
        let allow_prefix_completion = !has_complete_pinyin && !is_valid_pinyin_prefix;
        let may_promote_pinyin_prefix_exact =
            cfg.auto_promote_non_pinyin && !has_complete_pinyin && lower.len() >= 4;

        // 1. Exact matches in `base_en`
        // Guard against 1..=2 letter English noise (`de`, `ta`, `wo`, `ni`, `bu`, `sh`) overriding Pinyin,
        // while still allowing explicit high-frequency 2-letter words (`ai`, `he`, `me`, `we`, `ok`, ...).
        let curated_two_letter = matches!(
            lower.as_str(),
            "ai" | "he"
                | "me"
                | "we"
                | "ok"
                | "go"
                | "no"
                | "do"
                | "so"
                | "to"
                | "in"
                | "on"
                | "ui"
                | "ux"
                | "ml"
        );
        if allow_prefix_completion || lower.len() >= 3 || curated_two_letter {
            let exact_cap = if allow_prefix_completion || may_promote_pinyin_prefix_exact {
                max_results
            } else {
                max_results.min(1)
            };
            for hit in dict.lookup_en_exact(&lower, exact_cap) {
                if seen.insert(hit.posting.text.to_string()) {
                    results.push(Candidate {
                        text: hit.posting.text.to_string(),
                        pinyin: lower.clone(),
                        comment: Some("EN".to_string()),
                        weight: (hit.effective_unigram_q16.max(1) as u32).saturating_add(10_000),
                    });
                }
            }
        }

        // 2. Prefix completions in `base_en` when input is not a short 2..=3 letter Pinyin prefix
        // (`wom`, `don`, `ton`, `con`, `sho`, `nh`), OR when `lower.len() >= 4` so multi-char English
        // words (`opena` -> `OpenAI`, `linu` -> `Linux`, `debu` -> `debug`, `gemin` -> `Gemini`) don't vanish mid-word.
        if (allow_prefix_completion || lower.len() >= 4)
            && lower.len() >= 2
            && results.len() < max_results
        {
            for (code, hit) in
                dict.lookup_en_prefix(&lower, false, max_results.saturating_sub(results.len()) + 4)
            {
                if seen.insert(hit.posting.text.to_string()) {
                    results.push(Candidate {
                        text: hit.posting.text.to_string(),
                        pinyin: code.to_string(),
                        comment: Some("EN".to_string()),
                        weight: (hit.effective_unigram_q16.max(1) as u32).saturating_add(2_000),
                    });
                    if results.len() >= max_results {
                        break;
                    }
                }
            }
        }

        // Promote English to #1 only when:
        // - input is clearly non-pinyin English (neither complete parse nor valid pinyin prefix), OR
        // - input is an exact 4+ letter English word whose prefix happened to split into pinyin+partial (e.g. `linux`).
        // Avoid auto-promoting 2-letter all-lowercase English codes (e.g. `nh`, `zg`).
        let is_short_ambiguous_lower = lower.len() <= 2
            && results
                .first()
                .is_some_and(|c| c.text.chars().all(|ch| ch.is_ascii_lowercase()));
        let is_two_letter_prefix_only =
            lower.len() <= 2 && results.first().is_some_and(|c| c.pinyin != lower);
        let promote_english = cfg.auto_promote_non_pinyin
            && !results.is_empty()
            && !has_complete_pinyin
            && !is_short_ambiguous_lower
            && !is_two_letter_prefix_only
            && (allow_prefix_completion || lower.len() >= 4);

        (results, promote_english)
    }
}

/// Optionally insert a single ASCII space when transitioning between Chinese Hanzi and ASCII
/// alphanumeric text (`"使用" + "Rust"` -> `"使用 Rust"`).
pub fn apply_zh_en_spacing(prev_tail: Option<char>, incoming: &str, enabled: bool) -> String {
    if !enabled || incoming.is_empty() {
        return incoming.to_string();
    }
    let Some(prev) = prev_tail else {
        return incoming.to_string();
    };
    let Some(first) = incoming.chars().next() else {
        return incoming.to_string();
    };

    let prev_is_cjk = super::compiler::is_cjk_char(prev);
    let first_is_cjk = super::compiler::is_cjk_char(first);
    let prev_is_ascii_word = prev.is_ascii_alphanumeric();
    let first_is_ascii_word = first.is_ascii_alphanumeric();

    if (prev_is_cjk && first_is_ascii_word) || (prev_is_ascii_word && first_is_cjk) {
        format!(" {incoming}")
    } else {
        incoming.to_string()
    }
}
