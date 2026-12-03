//! Chinese fullwidth punctuation mapping, paired curly quotes, and smart digit context.

use super::config::PunctuationConfig;

/// Stateful paired-quote tracker (`‘’` and `“”`) for Chinese punctuation mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotePairState {
    double_open: bool,
    single_open: bool,
}

impl QuotePairState {
    pub fn reset(&mut self) {
        self.double_open = false;
        self.single_open = false;
    }

    pub fn next_double_quote(&mut self) -> &'static str {
        let ch = if !self.double_open { "“" } else { "”" };
        self.double_open = !self.double_open;
        ch
    }

    pub fn next_single_quote(&mut self) -> &'static str {
        let ch = if !self.single_open { "‘" } else { "’" };
        self.single_open = !self.single_open;
        ch
    }
}

/// Maps ASCII punctuation characters to Chinese fullwidth punctuation while respecting
/// numeric context (`3.14`, `12:30`), inline-English follow, and quote pairing.
#[derive(Debug, Clone, Default)]
pub struct PunctuationMapper {
    quotes: QuotePairState,
    paren_open: usize,
    bracket_open: usize,
    angle_open: usize,
    last_committed_char: Option<char>,
    after_inline_english: bool,
}

impl PunctuationMapper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.quotes.reset();
        self.paren_open = 0;
        self.bracket_open = 0;
        self.angle_open = 0;
        self.last_committed_char = None;
        self.after_inline_english = false;
    }

    /// Clear transient preceding-character and inline-English flags (e.g. after host Backspace,
    /// Enter, or navigation) without resetting paired quotes or open brackets.
    pub fn clear_char_context(&mut self) {
        self.last_committed_char = None;
        self.after_inline_english = false;
    }

    /// Sync preceding-character context when the host moves the caret to `ch`
    /// without resetting paired quotes or open fullwidth brackets.
    pub fn sync_surrounding_char(&mut self, ch: Option<char>) {
        match ch {
            None => self.clear_char_context(),
            Some(c) => {
                self.last_committed_char = Some(c);
                self.after_inline_english = c.is_ascii_alphabetic();
            }
        }
    }

    pub fn record_committed_text(&mut self, text: &str, was_inline_english: bool) {
        if let Some(last) = text.chars().last() {
            self.last_committed_char = Some(last);
        }
        self.after_inline_english = was_inline_english;
    }

    /// Record a pass-through character committed directly by the host (e.g. digits `0..=9` or space).
    pub fn record_host_char(&mut self, ch: char) {
        self.last_committed_char = Some(ch);
        if !ch.is_ascii_alphanumeric() {
            self.after_inline_english = false;
        }
    }

    pub fn last_char(&self) -> Option<char> {
        self.last_committed_char
    }

    /// Returns `true` if `ch` is a recognized punctuation key handled in Chinese mode.
    pub fn is_mappable_punctuation(ch: char) -> bool {
        matches!(
            ch,
            ',' | '.'
                | '?'
                | '!'
                | ';'
                | ':'
                | '('
                | ')'
                | '['
                | ']'
                | '<'
                | '>'
                | '\\'
                | '^'
                | '_'
                | '\''
                | '"'
                | '$'
                | '~'
        )
    }

    /// Map an ASCII punctuation key `ch` under `cfg` (and optional `english_punct_after_en`).
    pub fn map_punctuation(
        &mut self,
        ch: char,
        cfg: &PunctuationConfig,
        english_punct_after_en: bool,
    ) -> Option<String> {
        self.map_punctuation_with_caret(ch, cfg, english_punct_after_en)
            .map(|(text, _)| text)
    }

    /// Map an ASCII punctuation key `ch`, returning `(text, caret_back_utf16)` so callers can move
    /// the host cursor inside auto-paired quotes/brackets (e.g. `“|”` / `（|）`).
    pub fn map_punctuation_with_caret(
        &mut self,
        ch: char,
        cfg: &PunctuationConfig,
        english_punct_after_en: bool,
    ) -> Option<(String, u8)> {
        if !Self::is_mappable_punctuation(ch) {
            return None;
        }

        if !cfg.chinese_punctuation {
            self.after_inline_english = false;
            return Some(self.map_halfwidth_with_pair(ch, cfg.auto_pair_quotes_and_brackets));
        }

        // Smart halfwidth `.` / `:` immediately after ASCII digits (`3.14`, `192.168.1.1`, `12:30`).
        if cfg.smart_digit_halfwidth
            && matches!(ch, '.' | ':')
            && self
                .last_committed_char
                .is_some_and(|prev| prev.is_ascii_digit())
        {
            self.after_inline_english = false;
            self.last_committed_char = Some(ch);
            return Some((ch.to_string(), 0));
        }

        // Closing a previously opened Chinese quote/bracket takes precedence over halfwidth
        // inline-English punctuation follow (e.g. `他说“Rust”` or `（API）`).
        let closing_cn: Option<&'static str> = match ch {
            '"' if self.quotes.double_open => Some(self.quotes.next_double_quote()),
            '\'' if self.quotes.single_open => Some(self.quotes.next_single_quote()),
            ')' if self.paren_open > 0 => {
                self.paren_open -= 1;
                Some("）")
            }
            ']' if self.bracket_open > 0 => {
                self.bracket_open -= 1;
                Some("】")
            }
            '>' if self.angle_open > 0 => {
                self.angle_open -= 1;
                Some("》")
            }
            _ => None,
        };
        if let Some(closer) = closing_cn {
            self.after_inline_english = false;
            self.last_committed_char = closer.chars().last();
            return Some((closer.to_string(), 0));
        }

        // Inline-English punctuation follow (`GitHub.` / `API,`).
        if english_punct_after_en && self.after_inline_english {
            self.after_inline_english = false;
            return Some(self.map_halfwidth_with_pair(ch, cfg.auto_pair_quotes_and_brackets));
        }

        let (mapped, caret_back): (String, u8) = if cfg.auto_pair_quotes_and_brackets {
            match ch {
                '"' => {
                    self.quotes.double_open = false;
                    ("“”".to_string(), 1)
                }
                '\'' => {
                    self.quotes.single_open = false;
                    ("‘’".to_string(), 1)
                }
                '(' => ("（）".to_string(), 1),
                '[' => ("【】".to_string(), 1),
                '<' => ("《》".to_string(), 1),
                _ => (self.map_chinese_single(ch)?, 0),
            }
        } else {
            (self.map_chinese_single(ch)?, 0)
        };

        self.after_inline_english = false;
        self.last_committed_char = if caret_back > 0 {
            mapped.chars().next()
        } else {
            mapped.chars().last()
        };
        Some((mapped, caret_back))
    }

    fn map_halfwidth_with_pair(&mut self, ch: char, auto_pair: bool) -> (String, u8) {
        // Avoid auto-pairing `'` directly after an ASCII letter (`It's`, `Don't`).
        let apostrophe_after_alpha = ch == '\''
            && self
                .last_committed_char
                .is_some_and(|c| c.is_ascii_alphabetic());
        if auto_pair && !apostrophe_after_alpha {
            let pair = match ch {
                '"' => Some("\"\""),
                '\'' => Some("''"),
                '(' => Some("()"),
                '[' => Some("[]"),
                _ => None,
            };
            if let Some(p) = pair {
                self.last_committed_char = Some(ch);
                return (p.to_string(), 1);
            }
        }
        self.last_committed_char = Some(ch);
        (ch.to_string(), 0)
    }

    fn map_chinese_single(&mut self, ch: char) -> Option<String> {
        let s = match ch {
            ',' => "，",
            '.' => "。",
            '?' => "？",
            '!' => "！",
            ';' => "；",
            ':' => "：",
            '(' => {
                self.paren_open += 1;
                "（"
            }
            ')' => {
                self.paren_open = self.paren_open.saturating_sub(1);
                "）"
            }
            '[' => {
                self.bracket_open += 1;
                "【"
            }
            ']' => {
                self.bracket_open = self.bracket_open.saturating_sub(1);
                "】"
            }
            '<' => {
                self.angle_open += 1;
                "《"
            }
            '>' => {
                self.angle_open = self.angle_open.saturating_sub(1);
                "》"
            }
            '\\' => "、",
            '^' => "……",
            '_' => "——",
            '$' => "￥",
            '~' => "～",
            '"' => self.quotes.next_double_quote(),
            '\'' => self.quotes.next_single_quote(),
            _ => return None,
        };
        Some(s.to_string())
    }
}
