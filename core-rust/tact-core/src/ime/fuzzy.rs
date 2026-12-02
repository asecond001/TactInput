//! Fine-grained fuzzy Pinyin expansion (`ime-v2.md` §3.1).
//!
//! Expands a canonical Mandarin syllable into bounded equivalent syllables (capped at 4
//! variants per span) with controlled Q16 log-probability penalties so exact matches always win
//! when valid high-frequency exact words exist.

use super::config::FuzzyPinyinConfig;
use super::syllable::is_valid_pinyin_syllable;

/// Maximum fuzzy-expanded variants returned per syllable span (including the exact syllable).
pub const MAX_FUZZY_VARIANTS_PER_SPAN: usize = 4;

/// Expand `canonical` into `(candidate_syllable, penalty_q16)` pairs.
///
/// The exact `canonical` syllable is always first with `penalty_q16 = 0`.
pub fn expand_fuzzy_syllables(canonical: &str, cfg: &FuzzyPinyinConfig) -> Vec<(String, i32)> {
    expand_fuzzy_syllables_detailed(canonical, cfg)
        .into_iter()
        .map(|(syl, pen, _)| (syl, pen))
        .collect()
}

/// Expand `canonical` into `(candidate_syllable, penalty_q16, edit_count)` tuples,
/// prioritizing lower-edit (higher-score) variants before applying `MAX_FUZZY_VARIANTS_PER_SPAN`.
pub fn expand_fuzzy_syllables_detailed(
    canonical: &str,
    cfg: &FuzzyPinyinConfig,
) -> Vec<(String, i32, u8)> {
    let mut out = Vec::with_capacity(MAX_FUZZY_VARIANTS_PER_SPAN);
    out.push((canonical.to_string(), 0, 0));

    if !cfg.enabled || canonical.is_empty() {
        return out;
    }

    let penalty = if cfg.penalty_q16 < 0 {
        cfg.penalty_q16
    } else {
        -3840
    };

    // 1. Collect candidate initial variants.
    let mut initial_variants: Vec<(&'static str, i32)> = Vec::with_capacity(3);
    let (init, rest) = split_initial(canonical);
    initial_variants.push((init, 0));

    let push_init = |list: &mut Vec<(&'static str, i32)>, new_init: &'static str| {
        if !list.iter().any(|(i, _)| *i == new_init) {
            list.push((new_init, penalty));
        }
    };

    match init {
        "zh" if cfg.z_zh => push_init(&mut initial_variants, "z"),
        "z" if cfg.z_zh => push_init(&mut initial_variants, "zh"),
        "ch" if cfg.c_ch => push_init(&mut initial_variants, "c"),
        "c" if cfg.c_ch => push_init(&mut initial_variants, "ch"),
        "sh" if cfg.s_sh => push_init(&mut initial_variants, "s"),
        "s" if cfg.s_sh => push_init(&mut initial_variants, "sh"),
        "n" => {
            if cfg.l_n {
                push_init(&mut initial_variants, "l");
            }
        }
        "l" => {
            if cfg.l_n {
                push_init(&mut initial_variants, "n");
            }
            if cfg.r_l {
                push_init(&mut initial_variants, "r");
            }
        }
        "r" if cfg.r_l => push_init(&mut initial_variants, "l"),
        "f" if cfg.f_h => push_init(&mut initial_variants, "h"),
        "h" if cfg.f_h => push_init(&mut initial_variants, "f"),
        "k" if cfg.k_g => push_init(&mut initial_variants, "g"),
        "g" if cfg.k_g => push_init(&mut initial_variants, "k"),
        _ => {}
    }

    // 2. Collect all valid fuzzy variants across initial × final pairs so 1-edit variants
    //    never get evicted by earlier 2-edit combinations before truncation.
    let mut fuzzy_candidates: Vec<(String, i32, u8)> = Vec::new();
    for (iv, init_pen) in initial_variants {
        let mut final_variants: Vec<(String, i32)> = Vec::with_capacity(3);
        final_variants.push((rest.to_string(), 0));

        match rest {
            "an" if cfg.an_ang => final_variants.push(("ang".to_string(), penalty)),
            "ang" if cfg.an_ang => final_variants.push(("an".to_string(), penalty)),
            "en" if cfg.en_eng => final_variants.push(("eng".to_string(), penalty)),
            "eng" if cfg.en_eng => final_variants.push(("en".to_string(), penalty)),
            "in" if cfg.in_ing => final_variants.push(("ing".to_string(), penalty)),
            "ing" if cfg.in_ing => final_variants.push(("in".to_string(), penalty)),
            "ian" if cfg.ian_iang => final_variants.push(("iang".to_string(), penalty)),
            "iang" if cfg.ian_iang => final_variants.push(("ian".to_string(), penalty)),
            "uan" if cfg.uan_uang => final_variants.push(("uang".to_string(), penalty)),
            "uang" if cfg.uan_uang => final_variants.push(("uan".to_string(), penalty)),
            _ => {}
        }

        if cfg.u_v {
            match (iv, rest) {
                ("l" | "n", "u") => final_variants.push(("v".to_string(), (penalty * 2) / 3)),
                ("l" | "n", "v") => final_variants.push(("u".to_string(), (penalty * 2) / 3)),
                ("l" | "n", "ue") => final_variants.push(("ve".to_string(), 0)),
                ("l" | "n", "ve") => final_variants.push(("ue".to_string(), 0)),
                _ => {}
            }
        }

        for (fv, fin_pen) in final_variants {
            let combined = format!("{iv}{fv}");
            if combined == canonical {
                continue;
            }
            if !is_valid_pinyin_syllable(&combined) {
                continue;
            }
            let edits = u8::from(init_pen != 0) + u8::from(fin_pen != 0);
            let total_pen = if edits >= 2 {
                // Sub-additive 2-edit marginal cost preserves valid 2-edit fuzzy words over w=30 compounds
                // without weakening 1-edit exact-vs-fuzzy separation.
                ((penalty * 7) / 5).max(init_pen + fin_pen)
            } else {
                init_pen + fin_pen
            };
            if let Some(existing) = fuzzy_candidates.iter_mut().find(|(s, _, _)| s == &combined) {
                if total_pen > existing.1 {
                    *existing = (combined, total_pen, edits);
                }
            } else {
                fuzzy_candidates.push((combined, total_pen, edits));
            }
        }
    }

    fuzzy_candidates.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    for cand in fuzzy_candidates
        .into_iter()
        .take(MAX_FUZZY_VARIANTS_PER_SPAN.saturating_sub(1))
    {
        out.push(cand);
    }

    out
}

fn split_initial(syl: &str) -> (&'static str, &str) {
    for init in [
        "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x",
        "r", "z", "c", "s", "y", "w",
    ] {
        if let Some(rest) = syl.strip_prefix(init) {
            return (init, rest);
        }
    }
    ("", syl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_edit_fuzzy_variants_are_not_starved_by_two_edit_variants() {
        let cfg = FuzzyPinyinConfig::all_enabled();
        let lang_variants: Vec<String> = expand_fuzzy_syllables("lang", &cfg)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(lang_variants[0], "lang");
        assert!(lang_variants.contains(&"lan".to_string()));
        assert!(lang_variants.contains(&"nang".to_string()));
        assert!(
            lang_variants.contains(&"rang".to_string()),
            "1-edit 'rang' must not be starved by 2-edit 'nan': {lang_variants:?}"
        );

        let lu_variants: Vec<String> = expand_fuzzy_syllables("lu", &cfg)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(
            lu_variants.contains(&"ru".to_string()),
            "1-edit 'ru' must not be starved by 2-edit 'nv': {lu_variants:?}"
        );
    }
}
