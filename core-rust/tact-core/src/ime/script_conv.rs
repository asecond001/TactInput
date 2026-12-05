//! Pure-offline Simplified <-> Traditional Chinese script converter and Traditional-only detector.
//!
//! Backed by static `.rodata` OpenCC (Apache-2.0) tables generated in [`super::script_tables`],
//! requiring zero heap initialization and zero network dependencies.

use super::script_tables::{
    ST_CHARS, ST_PHRASES, ST_PHRASE_MAX_CHARS, TRAD_ONLY_CHARS, TS_CHARS, TS_PHRASES,
    TS_PHRASE_MAX_CHARS,
};

/// Returns `true` when `ch` is a strictly Traditional Chinese character that must not appear
/// in Simplified Chinese output mode.
#[inline]
pub fn is_traditional_only_char(ch: char) -> bool {
    if ch.is_ascii() {
        return false;
    }
    TRAD_ONLY_CHARS.binary_search(&ch).is_ok()
}

/// Returns `true` if `text` contains at least one strictly Traditional character.
#[inline]
pub fn contains_traditional_only_char(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(is_traditional_only_char)
}

/// Convert Simplified Chinese text into Traditional Chinese using phrase-first longest match.
pub fn simplified_to_traditional(text: &str) -> String {
    convert_text(text, ST_PHRASES, ST_PHRASE_MAX_CHARS, ST_CHARS)
}

/// Convert Traditional Chinese text into Simplified Chinese using phrase-first longest match.
pub fn traditional_to_simplified(text: &str) -> String {
    convert_text(text, TS_PHRASES, TS_PHRASE_MAX_CHARS, TS_CHARS)
}

#[inline]
fn map_char(ch: char, table: &[(char, char)]) -> char {
    match table.binary_search_by_key(&ch, |(k, _)| *k) {
        Ok(idx) => table[idx].1,
        Err(_) => ch,
    }
}

fn convert_text(
    text: &str,
    phrases: &[(&str, &str)],
    max_phrase_chars: usize,
    char_map: &[(char, char)],
) -> String {
    if text.is_ascii() || text.is_empty() {
        return text.to_string();
    }

    let mut boundaries: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
    let char_count = boundaries.len();
    boundaries.push(text.len());

    let mut out = String::with_capacity(text.len() + 8);
    let mut i = 0usize;
    while i < char_count {
        let remaining = char_count - i;
        let max_len = max_phrase_chars.min(remaining);
        let mut matched_len = 0usize;

        if max_len >= 2 {
            let start_byte = boundaries[i];
            for len in (2..=max_len).rev() {
                let end_byte = boundaries[i + len];
                let slice = &text[start_byte..end_byte];
                if let Ok(pos) = phrases.binary_search_by_key(&slice, |(k, _)| *k) {
                    out.push_str(phrases[pos].1);
                    matched_len = len;
                    break;
                }
            }
        }

        if matched_len > 0 {
            i += matched_len;
        } else {
            let ch = text[boundaries[i]..boundaries[i + 1]]
                .chars()
                .next()
                .expect("valid char slice");
            out.push(map_char(ch, char_map));
            i += 1;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traditional_only_char_classification_matches_contract() {
        for ch in "對說來嗎們門過國學開車發後夥體電網軟腦".chars() {
            assert!(
                is_traditional_only_char(ch),
                "expected `{ch}` to be Traditional-only"
            );
        }
        for ch in "对说来吗们门过国学开车发后干面台里云复准乾吒於的是一我你他".chars()
        {
            assert!(
                !is_traditional_only_char(ch),
                "expected `{ch}` NOT to be Traditional-only"
            );
        }
        assert!(!contains_traditional_only_char("GitHub 123 hello"));
        assert!(contains_traditional_only_char("你好嗎"));
        assert!(!contains_traditional_only_char("你好吗"));
    }

    #[test]
    fn simplified_to_traditional_disambiguates_phrases_and_chars() {
        let cases = [
            ("头发", "頭髮"),
            ("发现", "發現"),
            ("以后", "以後"),
            ("皇后", "皇后"),
            ("面包", "麪包"),
            ("下面", "下面"),
            ("干净", "乾淨"),
            ("干活", "幹活"),
            ("电脑", "電腦"),
            ("输入法", "輸入法"),
            ("中国", "中國"),
            ("软件", "軟件"),
            ("一分钟", "一分鐘"),
            ("一只", "一隻"),
            ("GitHub", "GitHub"),
            ("今天天气真好", "今天天氣真好"),
        ];
        for (simp, expected_trad) in cases {
            assert_eq!(
                simplified_to_traditional(simp),
                expected_trad,
                "failed converting `{simp}`"
            );
        }
    }

    #[test]
    fn traditional_to_simplified_normalizes_context_cleanly() {
        assert_eq!(traditional_to_simplified("穿了兩件"), "穿了两件");
        assert_eq!(traditional_to_simplified("戴上眼鏡"), "戴上眼镜");
        assert_eq!(traditional_to_simplified("電腦輸入法"), "电脑输入法");
        assert_eq!(traditional_to_simplified("HairDryer"), "HairDryer");
    }
}
