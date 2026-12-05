//! Mandarin Pinyin syllable inventory and full-path Syllable Lattice (DAG) builder.

use super::config::FuzzyPinyinConfig;
use super::fuzzy::expand_fuzzy_syllables_static;

/// Complete sorted table of standard Mandarin Pinyin syllables (plus `lue`/`nue`/`hm`/`ng` variants).
pub const VALID_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong",
    "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou",
    "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de", "dei", "den",
    "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui",
    "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen", "feng", "fo",
    "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou",
    "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai", "han", "hang", "hao",
    "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun",
    "huo", "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju",
    "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao", "ke", "kei", "ken", "keng", "kong",
    "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun", "kuo", "la", "lai", "lan", "lang",
    "lao", "le", "lei", "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu",
    "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo", "lv", "lve", "ma", "mai", "man",
    "mang", "mao", "me", "mei", "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu",
    "mo", "mou", "mu", "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian",
    "niang", "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nue", "nuo", "nv",
    "nve", "o", "ou", "pa", "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian",
    "piao", "pie", "pin", "ping", "po", "pou", "pu", "qi", "qia", "qian", "qiang", "qiao", "qie",
    "qin", "qing", "qiong", "qiu", "qu", "quan", "que", "qun", "ran", "rang", "rao", "re", "ren",
    "reng", "ri", "rong", "rou", "ru", "rua", "ruan", "rui", "run", "ruo", "sa", "sai", "san",
    "sang", "sao", "se", "sen", "seng", "sha", "shai", "shan", "shang", "shao", "she", "shei",
    "shen", "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun",
    "shuo", "si", "song", "sou", "su", "suan", "sui", "sun", "suo", "ta", "tai", "tan", "tang",
    "tao", "te", "tei", "teng", "ti", "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan",
    "tui", "tun", "tuo", "wa", "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu", "xi", "xia",
    "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun",
    "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan",
    "yue", "yun", "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai",
    "zhan", "zhang", "zhao", "zhe", "zhei", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua",
    "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui",
    "zun", "zuo",
];

/// Returns `true` if `s` is a valid lowercase Mandarin Pinyin syllable.
pub fn is_valid_pinyin_syllable(s: &str) -> bool {
    VALID_SYLLABLES.binary_search(&s).is_ok()
}

/// Returns the subslice of [`VALID_SYLLABLES`] beginning with lowercase `prefix` (zero allocation).
pub fn syllables_starting_with(prefix: &str) -> &'static [&'static str] {
    if prefix.is_empty() {
        return &[];
    }
    let start = VALID_SYLLABLES.partition_point(|&s| s < prefix);
    let mut end = start;
    while end < VALID_SYLLABLES.len() && VALID_SYLLABLES[end].starts_with(prefix) {
        end += 1;
    }
    &VALID_SYLLABLES[start..end]
}

/// Returns `true` if ASCII lowercase byte `b` is a Mandarin syllable-initial consonant
/// (`b, p, m, f, d, t, n, l, g, k, h, j, q, x, r, z, c, s, y, w`).
#[inline]
pub fn is_consonant_initial(b: u8) -> bool {
    matches!(
        b,
        b'b' | b'p'
            | b'm'
            | b'f'
            | b'd'
            | b't'
            | b'n'
            | b'l'
            | b'g'
            | b'k'
            | b'h'
            | b'j'
            | b'q'
            | b'x'
            | b'r'
            | b'z'
            | b'c'
            | b's'
            | b'y'
            | b'w'
    )
}

/// Returns `true` if `prefix` is non-empty and matches the beginning of at least one valid syllable.
pub fn is_valid_syllable_prefix(prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let idx = VALID_SYLLABLES.partition_point(|&s| s < prefix);
    VALID_SYLLABLES
        .get(idx)
        .is_some_and(|s| s.starts_with(prefix))
}

/// Maps an unambiguous `j/q/x/y + v` (`ü`) prefix like `"yva"` or `"jv"` to `"yua"` / `"ju"`.
pub(crate) fn map_jqxy_v_prefix(prefix: &str) -> Option<String> {
    if prefix.starts_with("jv")
        || prefix.starts_with("qv")
        || prefix.starts_with("xv")
        || prefix.starts_with("yv")
    {
        let mut bytes = prefix.as_bytes().to_vec();
        bytes[1] = b'u';
        return std::str::from_utf8(&bytes).ok().map(str::to_string);
    }
    None
}

pub(crate) fn orthographic_uv_prefix_variants(token: &str, u_v: bool) -> Vec<String> {
    if !u_v {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(mapped) = map_jqxy_v_prefix(token) {
        out.push(mapped);
    }
    for (from, to) in [
        ("lue", "lve"),
        ("lve", "lue"),
        ("nue", "nve"),
        ("nve", "nue"),
    ] {
        if let Some(rest) = token.strip_prefix(from) {
            let v = format!("{to}{rest}");
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

/// Returns `true` if `prefix` is non-empty and matches the beginning of at least one valid syllable,
/// optionally accepting unambiguous `j/q/x/y + v` (`ü`) orthographic prefixes when `u_v` is active.
pub fn is_valid_syllable_prefix_with_u_v(prefix: &str, u_v: bool) -> bool {
    if is_valid_syllable_prefix(prefix) {
        return true;
    }
    if u_v {
        if let Some(mapped) = map_jqxy_v_prefix(prefix) {
            return is_valid_syllable_prefix(&mapped);
        }
    }
    false
}

/// Returns the unambiguous `ü` orthographic sibling for `lue`/`lve` and `nue`/`nve`.
pub(crate) fn orthographic_uv_sibling(canonical: &str) -> Option<&'static str> {
    match canonical {
        "lue" => Some("lve"),
        "lve" => Some("lue"),
        "nue" => Some("nve"),
        "nve" => Some("nue"),
        _ => None,
    }
}

/// Resolve `token` to its `&'static str` entry in [`VALID_SYLLABLES`], if present.
#[inline]
pub fn canonical_valid_syllable(token: &str) -> Option<&'static str> {
    VALID_SYLLABLES
        .binary_search(&token)
        .ok()
        .map(|idx| VALID_SYLLABLES[idx])
}

/// Returns `true` if `s` is an acceptable fuzzy-pre-expansion syllable token (e.g. `jv`/`qv`/`xv`/`yv`
/// when `u_v` tolerance is active, or `lve`/`nve` / `lue`/`nue`).
pub fn canonicalize_for_lattice(token: &str, fuzzy: &FuzzyPinyinConfig) -> Option<&'static str> {
    if let Some(canon) = canonical_valid_syllable(token) {
        return Some(canon);
    }
    if fuzzy.u_v {
        match token {
            "jv" => return Some("ju"),
            "qv" => return Some("qu"),
            "xv" => return Some("xu"),
            "yv" => return Some("yu"),
            "jve" => return Some("jue"),
            "qve" => return Some("que"),
            "xve" => return Some("xue"),
            "yve" => return Some("yue"),
            "jvan" => return Some("juan"),
            "qvan" => return Some("quan"),
            "xvan" => return Some("xuan"),
            "yvan" => return Some("yuan"),
            "jvn" => return Some("jun"),
            "qvn" => return Some("qun"),
            "xvn" => return Some("xun"),
            "yvn" => return Some("yun"),
            _ => {}
        }
    }
    None
}

/// One syllable edge in [`SyllableLattice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatticeEdge {
    /// Start byte index in the normalized clean letter buffer (without `'`).
    pub start: usize,
    /// End byte index in the normalized clean letter buffer (without `'`).
    pub end: usize,
    /// Canonical syllable text (or fuzzy-expanded candidate syllable).
    pub syllable: &'static str,
    /// Q16 penalty (`0` for exact match, negative for fuzzy substitution).
    pub penalty_q16: i32,
    /// Whether this edge was created via fuzzy expansion.
    pub is_fuzzy: bool,
    /// Number of fuzzy edits applied to this edge (`0` exact, `1` single edit, `2` double edit).
    pub fuzzy_edits: u8,
    /// Whether this edge represents an abbreviated initial rather than a full syllable.
    pub is_initial: bool,
}

/// Full-path Syllable DAG built from raw user preedit (supporting `'` separators and fuzzy expansion).
#[derive(Debug, Clone)]
pub struct SyllableLattice {
    /// Lowercase ASCII letters with `'` removed.
    pub clean: String,
    /// Mapping from clean byte offset `[0..=clean.len()]` back to raw `preedit` byte offset.
    pub clean_to_raw_pos: Vec<usize>,
    /// Outgoing edges grouped by `start` byte index (`0..clean.len()`).
    pub edges_from: Vec<Vec<LatticeEdge>>,
    /// Byte positions in `clean` where a hard `'` boundary forbids any edge from spanning across.
    pub hard_breaks: Vec<bool>,
    /// Whether `clean` has at least one complete full-syllable parse from `0` to `clean.len()`.
    pub has_complete_parse: bool,
}

impl SyllableLattice {
    /// Build a full-path syllable lattice over `raw_preedit`.
    pub fn build(raw_preedit: &str, fuzzy: &FuzzyPinyinConfig) -> Self {
        let mut clean = String::with_capacity(raw_preedit.len());
        let mut clean_to_raw_pos = Vec::with_capacity(raw_preedit.len() + 1);
        let mut hard_breaks_after: Vec<usize> = Vec::new();

        for (raw_idx, ch) in raw_preedit.char_indices() {
            if ch == '\'' {
                if !clean.is_empty() {
                    hard_breaks_after.push(clean.len());
                }
            } else if ch.is_ascii_alphabetic() {
                clean_to_raw_pos.push(raw_idx);
                clean.push(ch.to_ascii_lowercase());
            }
        }
        clean_to_raw_pos.push(raw_preedit.len());

        let n = clean.len();
        let mut hard_breaks = vec![false; n + 1];
        for b in hard_breaks_after {
            if b > 0 && b < n {
                hard_breaks[b] = true;
            }
        }

        let mut edges_from = vec![Vec::new(); n];
        if n == 0 {
            return Self {
                clean,
                clean_to_raw_pos,
                edges_from,
                hard_breaks,
                has_complete_parse: false,
            };
        }

        for start in 0..n {
            let max_end = (start + 6).min(n);
            for end in (start + 1)..=max_end {
                // Do not span across a user-typed `'`.
                if (start + 1..end).any(|mid| hard_breaks[mid]) {
                    break;
                }
                let slice = &clean[start..end];
                if let Some(canon) = canonicalize_for_lattice(slice, fuzzy) {
                    if fuzzy.enabled {
                        let (variants, count) = expand_fuzzy_syllables_static(canon, fuzzy);
                        for &(syl, penalty_q16, fuzzy_edits) in &variants[..count] {
                            edges_from[start].push(LatticeEdge {
                                start,
                                end,
                                syllable: syl,
                                penalty_q16,
                                is_fuzzy: penalty_q16 != 0,
                                fuzzy_edits,
                                is_initial: false,
                            });
                        }
                    } else {
                        edges_from[start].push(LatticeEdge {
                            start,
                            end,
                            syllable: canon,
                            penalty_q16: 0,
                            is_fuzzy: false,
                            fuzzy_edits: 0,
                            is_initial: false,
                        });
                        if fuzzy.u_v {
                            if let Some(alt) = orthographic_uv_sibling(canon) {
                                edges_from[start].push(LatticeEdge {
                                    start,
                                    end,
                                    syllable: alt,
                                    penalty_q16: 0,
                                    is_fuzzy: false,
                                    fuzzy_edits: 0,
                                    is_initial: false,
                                });
                            }
                        }
                    }
                }
            }
        }

        let has_complete_parse = compute_complete_parse(&edges_from, n);

        Self {
            clean,
            clean_to_raw_pos,
            edges_from,
            hard_breaks,
            has_complete_parse,
        }
    }

    /// Returns `true` if `clean` can be parsed into zero or more complete exact syllables followed by
    /// an optional valid syllable prefix (e.g. `wom`, `shur`, `sho`, `nih`, `sh`).
    pub fn is_valid_pinyin_prefix_parse(&self) -> bool {
        self.is_valid_pinyin_prefix_parse_with_u_v(false)
    }

    /// Variant of [`Self::is_valid_pinyin_prefix_parse`] that also honors `fuzzy.u_v` prefixes
    /// such as `jv`, `yva`, `qvn`.
    pub fn is_valid_pinyin_prefix_parse_with_config(&self, fuzzy: &FuzzyPinyinConfig) -> bool {
        self.is_valid_pinyin_prefix_parse_with_u_v(fuzzy.u_v)
    }

    fn is_valid_pinyin_prefix_parse_with_u_v(&self, u_v: bool) -> bool {
        if self.has_complete_parse {
            return true;
        }
        let n = self.clean.len();
        if n == 0 {
            return false;
        }
        let reachable = compute_exact_reachable(&self.edges_from, n);
        for (pos, &is_reach) in reachable.iter().take(n).enumerate() {
            if !is_reach {
                continue;
            }
            if (pos + 1..n).any(|m| self.hard_breaks[m]) {
                continue;
            }
            if is_valid_syllable_prefix_with_u_v(&self.clean[pos..], u_v) {
                return true;
            }
        }
        false
    }

    /// If `u_v` is active and the unmatched trailing prefix starts with `jv`/`qv`/`xv`/`yv`
    /// (or earlier canonicalized `j/q/x/y + v` syllables), returns an equivalent canonical
    /// prefix query string for dictionary prefix lookup (e.g. `"yva"` -> `"yua"`).
    #[cfg(test)]
    pub(crate) fn uv_prefix_query(&self, u_v: bool) -> Option<String> {
        self.uv_prefix_queries(u_v).into_iter().next()
    }

    pub(crate) fn uv_prefix_queries(&self, u_v: bool) -> Vec<String> {
        if !u_v || self.clean.is_empty() {
            return Vec::new();
        }
        let n = self.clean.len();
        let mut dp: Vec<Option<String>> = vec![None; n + 1];
        dp[0] = Some(String::new());
        for i in 0..n {
            let Some(prefix) = dp[i].clone() else {
                continue;
            };
            for e in &self.edges_from[i] {
                if !e.is_fuzzy && !e.is_initial {
                    let candidate = format!("{prefix}{}", e.syllable);
                    let replace = match &dp[e.end] {
                        None => true,
                        Some(prev) => candidate.len() < prev.len(),
                    };
                    if replace {
                        dp[e.end] = Some(candidate);
                    }
                }
            }
        }
        let mut queries = Vec::new();
        for pos in (0..n).rev() {
            let Some(prefix) = &dp[pos] else {
                continue;
            };
            if (pos + 1..n).any(|m| self.hard_breaks[m]) {
                continue;
            }
            let tail = &self.clean[pos..];
            for mapped_tail in orthographic_uv_prefix_variants(tail, u_v) {
                let q = format!("{prefix}{mapped_tail}");
                if !queries.contains(&q) {
                    queries.push(q);
                }
            }
            if pos > 0 && prefix != &self.clean[..pos] {
                let q = format!("{prefix}{tail}");
                if !queries.contains(&q) {
                    queries.push(q);
                }
            }
        }
        queries
    }

    pub(crate) fn has_unsplit_jqxy_va_tail(&self, u_v: bool) -> bool {
        if !u_v || self.clean.len() < 3 || !self.clean.contains('v') {
            return false;
        }
        let bytes = self.clean.as_bytes();
        let n = bytes.len();
        for pos in 2..n {
            if !self.hard_breaks[pos]
                && bytes[pos - 1] == b'v'
                && matches!(bytes[pos - 2], b'j' | b'q' | b'x' | b'y')
                && matches!(bytes[pos], b'a' | b'e' | b'o')
                && !(pos - 1..n).any(|m| self.hard_breaks[m])
                && map_jqxy_v_prefix(&self.clean[pos - 2..]).is_some()
            {
                return true;
            }
        }
        false
    }

    /// Returns the furthest clean byte offset reachable via exact valid syllables + a valid
    /// trailing syllable prefix, identifying the anchor point where a typing error occurred.
    pub(crate) fn exact_fail_anchor(&self, u_v: bool) -> usize {
        let n = self.clean.len();
        if n == 0 {
            return 0;
        }
        let reachable = compute_exact_reachable(&self.edges_from, n);
        let mut furthest = 0usize;
        for (pos, &is_reach) in reachable.iter().enumerate() {
            if !is_reach {
                continue;
            }
            furthest = furthest.max(pos);
            let max_end = (pos + 6).min(n);
            for end in (pos + 1)..=max_end {
                if (pos + 1..end).any(|m| self.hard_breaks[m]) {
                    break;
                }
                if is_valid_syllable_prefix_with_u_v(&self.clean[pos..end], u_v) {
                    furthest = furthest.max(end);
                }
            }
        }
        furthest.min(n.saturating_sub(1))
    }

    /// Convert a clean byte length into the corresponding raw preedit byte offset.
    pub fn raw_offset_for_clean(&self, clean_len: usize) -> usize {
        self.clean_to_raw_pos
            .get(clean_len)
            .copied()
            .unwrap_or_else(|| self.clean_to_raw_pos.last().copied().unwrap_or(0))
    }

    /// Compute a user-friendly segmented preedit string (e.g. `"nihao"` -> `"ni'hao"`,
    /// preserving explicit apostrophes).
    pub fn best_display_segments(&self, raw_preedit: &str) -> Vec<String> {
        if self.clean.is_empty() {
            return Vec::new();
        }
        // Dynamic programming maximizing syllable count / valid cover; preserves user `'` breaks.
        let n = self.clean.len();
        let mut best_score = vec![i32::MIN / 4; n + 1];
        let mut back: Vec<Option<(usize, String)>> = vec![None; n + 1];
        best_score[0] = 0;

        for pos in 0..n {
            if best_score[pos] <= i32::MIN / 8 {
                continue;
            }
            let mut had_exact = false;
            for edge in &self.edges_from[pos] {
                if edge.is_fuzzy || edge.is_initial {
                    continue;
                }
                had_exact = true;
                let len = edge.end - pos;
                // Reward longer valid syllables quadratically while penalizing extra splits
                // so e.g. `jintian` segments as `jin'tian` rather than `jin'ti'an`.
                // Also penalize 1-letter mid-word zero-initial vowels (`a`/`e`/`o`) so
                // `sange` segments as `san'ge` instead of `sang'e`.
                let unsplit_jqxy_va = len == 1
                    && pos >= 2
                    && !self.hard_breaks[pos]
                    && matches!(&self.clean[pos..edge.end], "a" | "e" | "o")
                    && self.clean.as_bytes()[pos - 1] == b'v'
                    && matches!(self.clean.as_bytes()[pos - 2], b'j' | b'q' | b'x' | b'y');
                let lonely_mid_vowel_pen = if unsplit_jqxy_va {
                    180
                } else if len == 1
                    && pos > 0
                    && !self.hard_breaks[pos]
                    && matches!(&self.clean[pos..edge.end], "a" | "e" | "o")
                {
                    30
                } else {
                    0
                };
                let edge_score =
                    (len as i32) * 100 + (len * len) as i32 - 50 - lonely_mid_vowel_pen;
                let cand = best_score[pos] + edge_score;
                if cand > best_score[edge.end] {
                    best_score[edge.end] = cand;
                    back[edge.end] = Some((pos, self.clean[pos..edge.end].to_string()));
                }
            }
            if pos + 2 < n
                && self.clean.as_bytes()[pos + 1] == b'v'
                && matches!(self.clean.as_bytes()[pos], b'j' | b'q' | b'x' | b'y')
                && !(pos + 1..n).any(|m| self.hard_breaks[m])
            {
                let tail = &self.clean[pos..];
                if let Some(mapped) = map_jqxy_v_prefix(tail) {
                    if is_valid_syllable_prefix_with_u_v(&mapped, false) {
                        let len = n - pos;
                        let edge_score = (len as i32) * 100 + (len * len) as i32 - 50;
                        let cand = best_score[pos] + edge_score;
                        if cand > best_score[n] {
                            best_score[n] = cand;
                            back[n] = Some((pos, tail.to_string()));
                        }
                    }
                }
            }
            if !had_exact {
                // Advance cleanly by 1 char or until next hard break as trailing partial token.
                let mut next_end = pos + 1;
                while next_end < n && !self.hard_breaks[next_end] {
                    if !self.edges_from[next_end].is_empty() {
                        break;
                    }
                    next_end += 1;
                }
                let skipped = (next_end - pos) as i32;
                let cand = best_score[pos] - skipped * 200;
                if cand > best_score[next_end] {
                    best_score[next_end] = cand;
                    back[next_end] = Some((pos, self.clean[pos..next_end].to_string()));
                }
            }
        }

        if back[n].is_none() {
            return raw_preedit
                .split('\'')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
        }

        let mut segs = Vec::new();
        let mut cur = n;
        while cur > 0 {
            if let Some((prev, tok)) = &back[cur] {
                segs.push(tok.clone());
                cur = *prev;
            } else {
                break;
            }
        }
        segs.reverse();
        segs
    }
}

/// Returns `true` if `raw` (ignoring `'`) can be completely partitioned into valid Mandarin Pinyin syllables.
pub fn has_complete_pinyin_parse(raw: &str) -> bool {
    let lattice = SyllableLattice::build(raw, &FuzzyPinyinConfig::default());
    lattice.has_complete_parse
}

fn compute_exact_reachable(edges_from: &[Vec<LatticeEdge>], n: usize) -> Vec<bool> {
    let mut reachable = vec![false; n + 1];
    reachable[0] = true;
    for i in 0..n {
        if !reachable[i] {
            continue;
        }
        for e in &edges_from[i] {
            if !e.is_initial && !e.is_fuzzy {
                reachable[e.end] = true;
            }
        }
    }
    reachable
}

fn compute_complete_parse(edges_from: &[Vec<LatticeEdge>], n: usize) -> bool {
    if n == 0 {
        return false;
    }
    let mut reachable = vec![false; n + 1];
    reachable[0] = true;
    for i in 0..n {
        if !reachable[i] {
            continue;
        }
        for e in &edges_from[i] {
            if !e.is_initial {
                reachable[e.end] = true;
            }
        }
    }
    reachable[n]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segs(raw: &str) -> Vec<String> {
        let lattice = SyllableLattice::build(raw, &FuzzyPinyinConfig::default());
        lattice.best_display_segments(raw)
    }

    #[test]
    fn best_display_segments_keeps_medial_syllables_intact() {
        assert_eq!(segs("jintian"), vec!["jin", "tian"]);
        assert_eq!(segs("shijie"), vec!["shi", "jie"]);
        assert_eq!(segs("zhongguo"), vec!["zhong", "guo"]);
        assert_eq!(segs("xiansheng"), vec!["xian", "sheng"]);
        assert_eq!(segs("lianggewanshang"), vec!["liang", "ge", "wan", "shang"]);
        assert_eq!(segs("changan"), vec!["chang", "an"]);
        assert_eq!(segs("fangan"), vec!["fang", "an"]);
    }

    #[test]
    fn best_display_segments_respects_explicit_apostrophe_and_trailing_initials() {
        assert_eq!(segs("xi'an"), vec!["xi", "an"]);
        assert_eq!(segs("fan'gan"), vec!["fan", "gan"]);
        assert_eq!(segs("womend"), vec!["wo", "men", "d"]);
        assert_eq!(segs("xiansh"), vec!["xian", "sh"]);
    }

    #[test]
    fn default_config_supports_jqxy_uv_orthography_and_lue_nue_siblings() {
        let default_fuzzy = FuzzyPinyinConfig::default();
        assert!(!default_fuzzy.enabled);
        assert!(default_fuzzy.u_v);

        for (raw, canon) in [
            ("jv", "ju"),
            ("qv", "qu"),
            ("xv", "xu"),
            ("yv", "yu"),
            ("yvan", "yuan"),
            ("qvn", "qun"),
            ("xve", "xue"),
        ] {
            let lattice = SyllableLattice::build(raw, &default_fuzzy);
            assert!(lattice.has_complete_parse, "{raw} must parse cleanly");
            assert!(
                lattice.edges_from[0].iter().any(|e| e.end == raw.len()
                    && e.syllable == canon
                    && !e.is_fuzzy
                    && e.penalty_q16 == 0),
                "{raw} should produce zero-penalty edge '{canon}': {:?}",
                lattice.edges_from[0]
            );
        }

        let lue_lattice = SyllableLattice::build("lue", &default_fuzzy);
        assert!(lue_lattice.edges_from[0]
            .iter()
            .any(|e| e.syllable == "lve" && !e.is_fuzzy && e.penalty_q16 == 0));

        let nve_lattice = SyllableLattice::build("nve", &default_fuzzy);
        assert!(nve_lattice.edges_from[0]
            .iter()
            .any(|e| e.syllable == "nue" && !e.is_fuzzy && e.penalty_q16 == 0));

        let default_prefix_lattice = SyllableLattice::build("yva", &default_fuzzy);
        assert!(default_prefix_lattice.is_valid_pinyin_prefix_parse_with_config(&default_fuzzy));
        assert_eq!(
            default_prefix_lattice.uv_prefix_query(true).as_deref(),
            Some("yua")
        );
        let disabled_uv = FuzzyPinyinConfig {
            u_v: false,
            ..FuzzyPinyinConfig::default()
        };
        let disabled_prefix_lattice = SyllableLattice::build("yva", &disabled_uv);
        assert!(!disabled_prefix_lattice.is_valid_pinyin_prefix_parse_with_config(&disabled_uv));
    }
}
