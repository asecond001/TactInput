//! IME-integrated spatial + language-prior glide typing decoder.
//!
//! Combines geometric trajectory similarity (resampled path, shape normalization,
//! start/end key proximity, turning-angle corners) with offline IME dictionary &
//! personal user-dict language priors so both Chinese Pinyin words/phrases and
//! English words decode accurately even on noisy mobile touch strokes.

use std::collections::HashMap;

use crate::gesture::{
    default_glide_lexicon, hypot, resample_path, word_ideal_path, KeyboardLayout,
};

use super::config::FuzzyPinyinConfig;
use super::dict_v2::LayeredDictionary;
use super::syllable::{SyllableLattice, VALID_SYLLABLES};
use super::user_dict::UserDictStore;

const GLIDE_RESAMPLE_POINTS: usize = 24;
const START_KEY_RADIUS_PX: f32 = 46.0;
const END_KEY_RADIUS_PX: f32 = 46.0;
const ENVELOPE_RADIUS_PX: f32 = 64.0;
const CORNER_MIN_SEG_PX: f32 = 14.0;
const CORNER_MIN_ANGLE_DEG: f32 = 32.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlideDecodeOutcome {
    pub best_code: String,
    pub alt_codes: Vec<String>,
}

/// Decode a sequence of canonical `360 x 216` touch coordinates against the active
/// layered dictionary and personal user dictionary.
pub fn decode_glide_trajectory(
    points: &[(f32, f32)],
    layout: &KeyboardLayout,
    dict: &LayeredDictionary,
    user_dict: &UserDictStore,
    fuzzy: &FuzzyPinyinConfig,
    is_chinese: bool,
    now_ms: u64,
) -> GlideDecodeOutcome {
    if points.is_empty() {
        return GlideDecodeOutcome {
            best_code: String::new(),
            alt_codes: Vec::new(),
        };
    }

    let first_pt = points[0];
    let last_pt = *points.last().unwrap_or(&first_pt);
    let user_loc = resample_path(points, GLIDE_RESAMPLE_POINTS);
    let user_shape = normalize_shape(&user_loc);
    let user_path_len = path_length(points);

    let start_letters = nearest_letter_keys(layout, first_pt, START_KEY_RADIUS_PX, 3);
    let end_letters = nearest_letter_keys(layout, last_pt, END_KEY_RADIUS_PX, 3);
    if start_letters.is_empty() || end_letters.is_empty() {
        return GlideDecodeOutcome {
            best_code: String::new(),
            alt_codes: Vec::new(),
        };
    }

    let mut end_mask = 0u32;
    for &(b, _) in &end_letters {
        end_mask |= letter_bit(b);
    }

    let mut envelope_mask = 0u32;
    for k in &layout.keys {
        if k.is_space || k.id.len() != 1 {
            continue;
        }
        let b = k.id.as_bytes()[0];
        if !b.is_ascii_lowercase() {
            continue;
        }
        let center = k.center();
        if user_loc
            .iter()
            .any(|&p| hypot(p.0 - center.0, p.1 - center.1) <= ENVELOPE_RADIUS_PX)
        {
            envelope_mask |= letter_bit(b);
        }
    }

    let corner_keys = detect_corner_keys(points, layout);

    let mut candidate_priors: HashMap<String, i32> = HashMap::with_capacity(128);
    let mut insert_candidate = |code: &str, prior_q16: i32| {
        if !accepts_code(code, end_mask, envelope_mask) {
            return;
        }
        if let Some(existing) = candidate_priors.get_mut(code) {
            if prior_q16 > *existing {
                *existing = prior_q16;
            }
        } else {
            candidate_priors.insert(code.to_string(), prior_q16);
        }
    };

    if is_chinese {
        for &(start_b, _) in &start_letters {
            dict.for_each_zh_key_with_first_letter(start_b, |code, prior_q16| {
                insert_candidate(code, prior_q16);
            });
        }

        let start_mask = start_letters
            .iter()
            .fold(0u32, |acc, &(b, _)| acc | letter_bit(b));
        user_dict.for_each_active_code(now_ms, |code, boost| {
            if let Some(&first_b) = code.as_bytes().first() {
                if first_b.is_ascii_lowercase() && (start_mask & letter_bit(first_b)) != 0 {
                    insert_candidate(code, 6_000 + boost);
                }
            }
        });

        for &syl in VALID_SYLLABLES {
            if let Some(&first_b) = syl.as_bytes().first() {
                if first_b.is_ascii_lowercase() && (start_mask & letter_bit(first_b)) != 0 {
                    insert_candidate(syl, -4_500);
                }
            }
        }
    } else {
        for &(start_b, _) in &start_letters {
            dict.for_each_en_key_with_first_letter(start_b, |code, prior_q16| {
                insert_candidate(code, prior_q16);
            });
        }
        let start_mask = start_letters
            .iter()
            .fold(0u32, |acc, &(b, _)| acc | letter_bit(b));
        for word in default_glide_lexicon() {
            if let Some(&first_b) = word.as_bytes().first() {
                if first_b.is_ascii_lowercase()
                    && (start_mask & letter_bit(first_b)) != 0
                    && VALID_SYLLABLES.binary_search(&word.as_str()).is_err()
                {
                    insert_candidate(&word, -3_500);
                }
            }
        }
    }

    let mut scored: Vec<(String, f32)> = Vec::with_capacity(candidate_priors.len());
    for (code, prior_q16) in candidate_priors {
        let Some(ideal_pts) = word_ideal_path(layout, &code) else {
            continue;
        };
        let ideal_len = path_length(&ideal_pts);
        if user_path_len > 25.0
            && (ideal_len < user_path_len * 0.35 || ideal_len > user_path_len * 2.4)
        {
            continue;
        }

        let tpl_loc = resample_path(&ideal_pts, GLIDE_RESAMPLE_POINTS);
        let tpl_shape = normalize_shape(&tpl_loc);

        let mut loc_dist = 0.0f32;
        let mut shape_dist = 0.0f32;
        for i in 0..GLIDE_RESAMPLE_POINTS {
            loc_dist += hypot(user_loc[i].0 - tpl_loc[i].0, user_loc[i].1 - tpl_loc[i].1);
            shape_dist += hypot(
                user_shape[i].0 - tpl_shape[i].0,
                user_shape[i].1 - tpl_shape[i].1,
            );
        }
        loc_dist /= GLIDE_RESAMPLE_POINTS as f32;
        shape_dist = (shape_dist / GLIDE_RESAMPLE_POINTS as f32) * 38.0;

        let start_dist = hypot(first_pt.0 - ideal_pts[0].0, first_pt.1 - ideal_pts[0].1);
        let ideal_last = *ideal_pts.last().unwrap_or(&ideal_pts[0]);
        let end_dist = hypot(last_pt.0 - ideal_last.0, last_pt.1 - ideal_last.1);

        let mut corner_penalty = 0.0f32;
        for &(_c_byte, c_pt) in &corner_keys {
            let min_corner_dist = ideal_pts
                .iter()
                .map(|&v| hypot(v.0 - c_pt.0, v.1 - c_pt.1))
                .fold(f32::INFINITY, f32::min);
            if min_corner_dist > 44.0 {
                corner_penalty += 12.0;
            } else if min_corner_dist <= 28.0 {
                corner_penalty -= 4.0;
            }
        }

        // Convert prior_q16 (roughly -18000..=16000) into a bounded bonus in [-18.0, +6.0]
        // so common words win ties without overriding genuine geometric fidelity.
        let normalized_prior = ((prior_q16 as f32) / 1000.0).clamp(-6.0, 18.0);
        let prior_bonus = -normalized_prior;

        let mut pinyin_validity_penalty = 0.0f32;
        if is_chinese {
            let lattice = SyllableLattice::build(&code, fuzzy);
            if !lattice.has_complete_parse {
                pinyin_validity_penalty = 18.0;
            }
        }

        let total = loc_dist * 0.90
            + shape_dist * 0.55
            + start_dist * 0.65
            + end_dist * 0.65
            + corner_penalty
            + prior_bonus
            + pinyin_validity_penalty;

        scored.push((code, total));
    }

    scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut ranked: Vec<String> = Vec::with_capacity(5);
    for (code, _) in scored {
        if !ranked.contains(&code) {
            ranked.push(code);
            if ranked.len() >= 5 {
                break;
            }
        }
    }

    if ranked.is_empty() {
        let mut fallback = String::new();
        for &(x, y) in points {
            if let Some(k) = layout.key_at(x, y) {
                if !k.is_space
                    && k.id.len() == 1
                    && fallback.as_bytes().last().copied() != Some(k.id.as_bytes()[0])
                {
                    fallback.push_str(&k.id);
                }
            }
        }
        return GlideDecodeOutcome {
            best_code: fallback,
            alt_codes: Vec::new(),
        };
    }

    let best_code = ranked.remove(0);
    GlideDecodeOutcome {
        best_code,
        alt_codes: ranked,
    }
}

#[inline]
fn letter_bit(b: u8) -> u32 {
    1u32 << (b - b'a')
}

fn accepts_code(code: &str, end_mask: u32, envelope_mask: u32) -> bool {
    let bytes = code.as_bytes();
    if bytes.len() < 2 || bytes.len() > 16 {
        return false;
    }
    let Some(&last) = bytes.last() else {
        return false;
    };
    if !last.is_ascii_lowercase() || (end_mask & letter_bit(last)) == 0 {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() && (envelope_mask & letter_bit(b)) != 0)
}

fn nearest_letter_keys(
    layout: &KeyboardLayout,
    pt: (f32, f32),
    radius_px: f32,
    max_keys: usize,
) -> Vec<(u8, f32)> {
    let mut list: Vec<(u8, f32)> = layout
        .keys
        .iter()
        .filter(|k| !k.is_space && k.id.len() == 1 && k.id.as_bytes()[0].is_ascii_lowercase())
        .map(|k| {
            let c = k.center();
            (k.id.as_bytes()[0], hypot(pt.0 - c.0, pt.1 - c.1))
        })
        .collect();
    list.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = Vec::with_capacity(max_keys);
    for (idx, (b, dist)) in list.into_iter().enumerate() {
        if idx == 0 || (dist <= radius_px && out.len() < max_keys) {
            out.push((b, dist));
        }
    }
    out
}

fn detect_corner_keys(points: &[(f32, f32)], layout: &KeyboardLayout) -> Vec<(u8, (f32, f32))> {
    if points.len() < 3 {
        return Vec::new();
    }
    let mut simplified: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    simplified.push(points[0]);
    for &p in &points[1..points.len() - 1] {
        let prev = *simplified.last().unwrap();
        if hypot(p.0 - prev.0, p.1 - prev.1) >= CORNER_MIN_SEG_PX {
            simplified.push(p);
        }
    }
    if let Some(&last) = points.last() {
        simplified.push(last);
    }
    if simplified.len() < 3 {
        return Vec::new();
    }

    let first_b = nearest_letter_keys(layout, simplified[0], 100.0, 1)
        .first()
        .map(|&(b, _)| b);
    let last_b = nearest_letter_keys(layout, *simplified.last().unwrap(), 100.0, 1)
        .first()
        .map(|&(b, _)| b);

    let mut corners: Vec<(u8, (f32, f32))> = Vec::new();
    for i in 1..simplified.len() - 1 {
        let p0 = simplified[i - 1];
        let p1 = simplified[i];
        let p2 = simplified[i + 1];
        let v1 = (p1.0 - p0.0, p1.1 - p0.1);
        let v2 = (p2.0 - p1.0, p2.1 - p1.1);
        let l1 = hypot(v1.0, v1.1);
        let l2 = hypot(v2.0, v2.1);
        if l1 < 1.0 || l2 < 1.0 {
            continue;
        }
        let cos_theta = ((v1.0 * v2.0 + v1.1 * v2.1) / (l1 * l2)).clamp(-1.0, 1.0);
        let angle_deg = cos_theta.acos().to_degrees();
        if angle_deg > CORNER_MIN_ANGLE_DEG {
            if let Some(&(b, _)) = nearest_letter_keys(layout, p1, 46.0, 1).first() {
                if Some(b) != first_b
                    && Some(b) != last_b
                    && corners.last().map(|&(pb, _)| pb) != Some(b)
                {
                    corners.push((b, p1));
                }
            }
        }
    }
    corners
}

fn path_length(points: &[(f32, f32)]) -> f32 {
    points
        .windows(2)
        .map(|w| hypot(w[1].0 - w[0].0, w[1].1 - w[0].1))
        .sum()
}

fn normalize_shape(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    if points.is_empty() {
        return Vec::new();
    }
    let n = points.len() as f32;
    let cx = points.iter().map(|p| p.0).sum::<f32>() / n;
    let cy = points.iter().map(|p| p.1).sum::<f32>() / n;
    let mean_sq = points
        .iter()
        .map(|p| {
            let dx = p.0 - cx;
            let dy = p.1 - cy;
            dx * dx + dy * dy
        })
        .sum::<f32>()
        / n;
    let scale = mean_sq.sqrt().max(20.0);
    points
        .iter()
        .map(|p| ((p.0 - cx) / scale, (p.1 - cy) / scale))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::user_dict::UserWordEntry;
    use crate::ime::{InputEngine, PinyinEngineV2};

    fn stroke_for_keys(layout: &KeyboardLayout, keys: &str, offset: (f32, f32)) -> Vec<(f32, f32)> {
        let mut anchors = Vec::new();
        for ch in keys.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            let (kx, ky) = layout.key_center(s).unwrap();
            anchors.push((kx + offset.0, ky + offset.1));
        }
        let mut dense = Vec::new();
        for w in anchors.windows(2) {
            for step in 0..6 {
                let t = step as f32 / 6.0;
                dense.push((
                    w[0].0 + (w[1].0 - w[0].0) * t,
                    w[0].1 + (w[1].1 - w[0].1) * t,
                ));
            }
        }
        if let Some(&last) = anchors.last() {
            dense.push(last);
        }
        dense
    }

    #[test]
    fn decodes_chinese_pinyin_phrases_and_two_key_syllables() {
        let mut engine = PinyinEngineV2::new_builtin();
        let layout = KeyboardLayout::default_qwerty();

        let nihao_pts = stroke_for_keys(&layout, "nihao", (5.0, -4.0));
        let (best, _) = engine.decode_glide_points(&nihao_pts);
        assert_eq!(best, "nihao");
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("你好")
        );

        engine.reset();
        let ni_pts = stroke_for_keys(&layout, "ni", (3.0, 2.0));
        let (best_ni, _) = engine.decode_glide_points(&ni_pts);
        assert_eq!(best_ni, "ni");

        engine.reset();
        let women_pts = stroke_for_keys(&layout, "women", (-4.0, 3.0));
        let (best_women, _) = engine.decode_glide_points(&women_pts);
        assert_eq!(best_women, "women");
    }

    #[test]
    fn decodes_user_dict_words_and_english_words() {
        let mut engine = PinyinEngineV2::new_builtin();
        engine
            .user_dict_mut()
            .merge_delta(&crate::ime::UserDictDelta {
                since_version: 0,
                current_version: 1,
                entries: vec![UserWordEntry {
                    code: "funingna".to_string(),
                    syllables: "fu ning na".to_string(),
                    text: "芙宁娜".to_string(),
                    hit_count: 6,
                    last_used_ms: 9_000_000_000_000,
                    updated_version: 1,
                    source_device_id: "test".to_string(),
                    unconfirmed: false,
                }],
                bigrams: Vec::new(),
                tombstones: Vec::new(),
            });

        let layout = KeyboardLayout::default_qwerty();
        let fnn_pts = stroke_for_keys(&layout, "funingna", (2.0, -2.0));
        let (best, _) = engine.decode_glide_points(&fnn_pts);
        assert_eq!(best, "funingna");
        assert_eq!(
            engine.context().candidates.first().map(|c| c.text.as_str()),
            Some("芙宁娜")
        );

        engine.set_mode(crate::ime::InputMode::English);
        let hello_pts = stroke_for_keys(&layout, "hello", (-3.0, 4.0));
        let (best_en, _) = engine.decode_glide_points(&hello_pts);
        assert_eq!(best_en, "hello");
    }
}
