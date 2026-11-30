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
    last_committed_char: Option<char>,
    after_inline_english: bool,
}

impl PunctuationMapper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.quotes.reset();
        self.last_committed_char = None;
        self.after_inline_english = false;
    }

    /// Clear transient preceding-character and inline-English flags (e.g. after host Backspace,
    /// Enter, or navigation) without resetting paired quotes.
    pub fn clear_char_context(&mut self) {
        self.last_committed_char = None;
        self.after_inline_english = false;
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
        if !Self::is_mappable_punctuation(ch) {
            return None;
        }

        if !cfg.chinese_punctuation {
            self.after_inline_english = false;
            self.last_committed_char = Some(ch);
            return Some(ch.to_string());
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
            return Some(ch.to_string());
        }

        // Inline-English punctuation follow (`GitHub.` / `API,`).
        if english_punct_after_en && self.after_inline_english {
            self.after_inline_english = false;
            self.last_committed_char = Some(ch);
            return Some(ch.to_string());
        }

        let mapped: String = match ch {
            ',' => "，".to_string(),
            '.' => "。".to_string(),
            '?' => "？".to_string(),
            '!' => "！".to_string(),
            ';' => "；".to_string(),
            ':' => "：".to_string(),
            '(' => "（".to_string(),
            ')' => "）".to_string(),
            '[' => "【".to_string(),
            ']' => "】".to_string(),
            '<' => "《".to_string(),
            '>' => "》".to_string(),
            '\\' => "、".to_string(),
            '^' => "……".to_string(),
            '_' => "——".to_string(),
            '$' => "￥".to_string(),
            '~' => "～".to_string(),
            '"' => self.quotes.next_double_quote().to_string(),
            '\'' => self.quotes.next_single_quote().to_string(),
            _ => return None,
        };

        self.after_inline_english = false;
        self.last_committed_char = mapped.chars().last();
        Some(mapped)
    }
}
