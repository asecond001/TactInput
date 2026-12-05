//! Runtime configuration schemas for the TactInput V2 IME engine and active dictionary packs.
//!
//! 100% pure offline: only uses `serde` + `std::fs` (zero networking dependencies).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use super::{ImeError, InputMode};

/// Fine-grained fuzzy Pinyin configuration (`ImeConfig.fuzzy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FuzzyPinyinConfig {
    /// Master switch; when `false`, fuzzy syllable expansion is completely skipped (zero overhead).
    pub enabled: bool,
    // Initials (声母模糊音)
    pub z_zh: bool,
    pub c_ch: bool,
    pub s_sh: bool,
    pub l_n: bool,
    pub f_h: bool,
    pub r_l: bool,
    pub k_g: bool,
    // Finals (韵母模糊音)
    pub an_ang: bool,
    pub en_eng: bool,
    pub in_ing: bool,
    pub ian_iang: bool,
    pub uan_uang: bool,
    /// `u` / `v(ü)` tolerance (including `lve`/`nve` <-> `lue`/`nue` and `jqx+v`).
    pub u_v: bool,
    /// Q16-scaled log penalty per fuzzy-substituted syllable (1024 == 1.0 nat).
    /// Default `-2560` (~ -2.5 nat) ensures exact spelling always outranks fuzzy candidates
    /// when a valid high-frequency exact match exists.
    pub penalty_q16: i32,
}

impl Default for FuzzyPinyinConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            z_zh: false,
            c_ch: false,
            s_sh: false,
            l_n: false,
            f_h: false,
            r_l: false,
            k_g: false,
            an_ang: false,
            en_eng: false,
            in_ing: false,
            ian_iang: false,
            uan_uang: false,
            u_v: true,
            penalty_q16: -3840,
        }
    }
}

impl FuzzyPinyinConfig {
    /// Common southern China fuzzy preset (flat/retroflex + front/back nasal + `l`/`n` + `f`/`h`).
    pub fn southern_preset() -> Self {
        Self {
            enabled: true,
            z_zh: true,
            c_ch: true,
            s_sh: true,
            l_n: true,
            f_h: true,
            r_l: false,
            k_g: false,
            an_ang: true,
            en_eng: true,
            in_ing: true,
            ian_iang: false,
            uan_uang: false,
            u_v: true,
            penalty_q16: -3840,
        }
    }

    /// Enable all 13 fuzzy pairs (used by stress tests and power users).
    pub fn all_enabled() -> Self {
        Self {
            enabled: true,
            z_zh: true,
            c_ch: true,
            s_sh: true,
            l_n: true,
            f_h: true,
            r_l: true,
            k_g: true,
            an_ang: true,
            en_eng: true,
            in_ing: true,
            ian_iang: true,
            uan_uang: true,
            u_v: true,
            penalty_q16: -3840,
        }
    }
}

/// Mixed Chinese-English input configuration (`ImeConfig.mixed_en`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MixedEnConfig {
    /// Enable English lexicon lookup & mixed ZH-EN word ranking.
    pub enabled: bool,
    /// Promote English candidate to rank #1 automatically when input cannot form a complete Pinyin parse.
    pub auto_promote_non_pinyin: bool,
    /// Entering uppercase `Shift+A..Z` in Chinese mode enters temporary inline English spelling.
    pub inline_capital_english: bool,
    /// Automatically insert a single ASCII space between Chinese and English/digit boundaries on commit.
    pub auto_space_between_zh_en: bool,
    /// Emit halfwidth punctuation immediately after committing inline English (`GitHub.`).
    pub english_punct_after_inline_en: bool,
}

impl Default for MixedEnConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_promote_non_pinyin: true,
            inline_capital_english: true,
            auto_space_between_zh_en: false,
            english_punct_after_inline_en: true,
        }
    }
}

/// Chinese punctuation & paging key configuration (`ImeConfig.punctuation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PunctuationConfig {
    /// Map ASCII punctuation keys to fullwidth Chinese punctuation in Chinese mode.
    pub chinese_punctuation: bool,
    /// Emit halfwidth `.` and `:` immediately after digits (`3.14`, `12:30`, `192.168.1.1`).
    pub smart_digit_halfwidth: bool,
    /// Allow `,` / `.` to flip candidate pages while composing.
    pub comma_period_paging: bool,
    /// Directly emit matching pairs (`“”`, `‘’`, `（）`, `【】`, `《》`) with caret inside on open quote/bracket keys.
    #[serde(default)]
    pub auto_pair_quotes_and_brackets: bool,
}

impl Default for PunctuationConfig {
    fn default() -> Self {
        Self {
            chinese_punctuation: true,
            smart_digit_halfwidth: true,
            comma_period_paging: false,
            auto_pair_quotes_and_brackets: false,
        }
    }
}

/// Output Chinese script variant (`ImeConfig.chinese_script`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChineseScriptMode {
    #[default]
    Simplified,
    Traditional,
}

/// Keybinding mode for toggling between Chinese and English input (`ImeConfig.shift_toggle_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShiftToggleMode {
    #[default]
    ShiftTap,
    LeftShiftOnly,
    RightShiftOnly,
    CtrlSpaceOnly,
    Disabled,
}

/// Candidate window layout orientation (`CandidateUiConfig.orientation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateOrientation {
    #[default]
    Horizontal,
    Vertical,
}

/// Candidate window color theme (`CandidateUiConfig.theme`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateTheme {
    System,
    #[default]
    Light,
    Dark,
}

/// Visual appearance settings for the floating candidate window (`ImeConfig.candidate_ui`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CandidateUiConfig {
    pub orientation: CandidateOrientation,
    pub theme: CandidateTheme,
    /// Candidate text font size in points (`12..=24`, default `16`).
    pub font_size_pt: u8,
    /// Show auxiliary hints/comments next to candidates (`中英`, initials expansion, etc.).
    pub show_candidate_comments: bool,
    /// Show the `中` / `EN` mode badge on the candidate bar.
    pub show_mode_badge: bool,
}

impl Default for CandidateUiConfig {
    fn default() -> Self {
        Self {
            orientation: CandidateOrientation::Horizontal,
            theme: CandidateTheme::Light,
            font_size_pt: 16,
            show_candidate_comments: true,
            show_mode_badge: false,
        }
    }
}

impl CandidateUiConfig {
    pub fn normalized(mut self) -> Self {
        self.font_size_pt = self.font_size_pt.clamp(12, 24);
        self
    }
}

/// Complete IME runtime configuration persisted at `%LOCALAPPDATA%\TactInput\data\ime_config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImeConfig {
    pub schema_version: u32,
    /// Default input mode when starting a new session (`Chinese` or `English`).
    pub default_input_mode: InputMode,
    /// Output Chinese script variant (`Simplified` or `Traditional`).
    pub chinese_script: ChineseScriptMode,
    /// Shortcut rule for switching between Chinese and English modes.
    pub shift_toggle_mode: ShiftToggleMode,
    /// Number of candidates displayed per page (`1..=9`, default `5`).
    pub page_size: usize,
    pub fuzzy: FuzzyPinyinConfig,
    pub mixed_en: MixedEnConfig,
    pub punctuation: PunctuationConfig,
    /// When tapping standalone `Shift` with non-empty preedit, commit the raw ASCII preedit.
    pub shift_commit_raw_preedit: bool,
    /// Automatically learn multi-segment phrases selected sequentially in a composition.
    pub auto_word_formation: bool,
    /// Allow `-` and `=` to page candidates backward/forward while composing.
    pub minus_equal_paging: bool,
    /// Allow `[` / `]` to select the first / last character of the top candidate (以词定字).
    pub bracket_char_select: bool,
    /// Pure-offline contextual prediction: surrounding text, personal context bigrams, and session topic affinity.
    pub contextual_prediction: bool,
    /// Candidate window visual settings.
    pub candidate_ui: CandidateUiConfig,
}

impl Default for ImeConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            default_input_mode: InputMode::Chinese,
            chinese_script: ChineseScriptMode::Simplified,
            shift_toggle_mode: ShiftToggleMode::ShiftTap,
            page_size: 5,
            fuzzy: FuzzyPinyinConfig::default(),
            mixed_en: MixedEnConfig::default(),
            punctuation: PunctuationConfig::default(),
            shift_commit_raw_preedit: true,
            auto_word_formation: true,
            minus_equal_paging: true,
            bracket_char_select: true,
            contextual_prediction: true,
            candidate_ui: CandidateUiConfig::default(),
        }
    }
}

impl ImeConfig {
    /// Clamp fields into safe runtime bounds (e.g. `page_size` in `1..=9`).
    pub fn normalized(mut self) -> Self {
        self.page_size = self.page_size.clamp(1, 9);
        self.candidate_ui = self.candidate_ui.normalized();
        if self.schema_version == 0 {
            self.schema_version = 1;
        }
        self
    }

    /// Load `ime_config.json` or return `Self::default()` if the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, ImeError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let parsed: Self =
            serde_json::from_str(&raw).map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        Ok(parsed.normalized())
    }

    /// Persist `ime_config.json` atomically via a temporary sibling file.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ImeError> {
        let normalized = self.clone().normalized();
        let bytes = serde_json::to_vec_pretty(&normalized)
            .map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        write_bytes_atomic(path, &bytes)
    }
}

/// Safe lower bound for layer priority bias (Q16).
pub const MIN_LAYER_PRIORITY_BIAS: i32 = -3_000;
/// Safe upper bound for layer priority bias (Q16), keeping `effective_unigram_q16 < WORD_ANCHOR_Q16`.
pub const MAX_LAYER_PRIORITY_BIAS: i32 = 2_000;

/// Record of an installed topic dictionary pack tracked in `dicts_active.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivePackRecord {
    pub id: String,
    pub name: String,
    pub category: String,
    pub version: String,
    pub updated_at: String,
    /// Relative filename inside `data\dicts\packs\`, e.g. `moegirl-acg_e3b0c442.tactdict`.
    pub filename: String,
    pub sha256: String,
    pub entry_count: u32,
    pub enabled: bool,
    /// Default layer bias (`-1500` low-interference vs `0` standard).
    pub priority_bias: i16,
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

impl Default for ActivePackRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            category: "custom".to_string(),
            version: "1.0.0".to_string(),
            updated_at: String::new(),
            filename: String::new(),
            sha256: String::new(),
            entry_count: 0,
            enabled: true,
            priority_bias: -1500,
            license: "Local".to_string(),
            source_url: None,
        }
    }
}

/// Atomic pointer manifest persisted at `%LOCALAPPDATA%\TactInput\data\dicts_active.json`.
///
/// Immutable `.tactdict` files allow `TactInput.exe` to update packs safely even while host
/// applications hold read-only `mmap` handles on older `.tactdict` files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveDictManifest {
    pub schema_version: u32,
    /// Monotonically incremented on every update so TSF detects changes even within the same second.
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_zh_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_en_file: Option<String>,
    pub packs: Vec<ActivePackRecord>,
    /// Saved custom subscription manifest URLs in `TactInput.exe`.
    #[serde(default)]
    pub subscription_urls: Vec<String>,
}

impl Default for ActiveDictManifest {
    fn default() -> Self {
        Self {
            schema_version: 1,
            generation: 1,
            base_zh_file: None,
            base_en_file: None,
            packs: Vec::new(),
            subscription_urls: Vec::new(),
        }
    }
}

impl ActiveDictManifest {
    pub fn load_or_default(path: &Path) -> Result<Self, ImeError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let parsed: Self =
            serde_json::from_str(&raw).map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        Ok(parsed)
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), ImeError> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        write_bytes_atomic(path, &bytes)
    }

    /// Return a normalized copy with clamped `priority_bias` values and deduplicated pack IDs
    /// (keeping the last occurrence of any duplicate non-empty `id`).
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        let mut seen = std::collections::HashSet::with_capacity(out.packs.len());
        let mut deduped = Vec::with_capacity(out.packs.len());
        for mut pack in out.packs.into_iter().rev() {
            pack.priority_bias = pack.priority_bias.clamp(
                MIN_LAYER_PRIORITY_BIAS as i16,
                MAX_LAYER_PRIORITY_BIAS as i16,
            );
            let keep = pack.id.trim().is_empty() || seen.insert(pack.id.clone());
            if keep {
                deduped.push(pack);
            }
        }
        deduped.reverse();
        out.packs = deduped;
        out
    }
}

/// Filename of the bundled read-only built-in dictionary pack manifest inside `<install_dir>\dicts\packs\`.
pub const BUILTIN_MANIFEST_FILENAME: &str = "builtin_manifest.json";

/// Bundled built-in topic dictionary manifest shipped alongside the application binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuiltinDictManifest {
    pub schema_version: u32,
    pub packs: Vec<ActivePackRecord>,
}

impl Default for BuiltinDictManifest {
    fn default() -> Self {
        Self {
            schema_version: 1,
            packs: Vec::new(),
        }
    }
}

impl BuiltinDictManifest {
    pub fn load_or_default(path: &Path) -> Result<Self, ImeError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let parsed: Self =
            serde_json::from_str(&raw).map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        Ok(parsed)
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), ImeError> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|e| ImeError::InvalidYaml(e.to_string()))?;
        write_bytes_atomic(path, &bytes)
    }
}

/// Compare two dotted/hyphenated pack version strings (e.g. `"0.5.0"` vs `"2026.12.01"` or `"v0.5.1"`).
///
/// Numeric segments are compared numerically with shorter numeric tails zero-padded so `"0.5.0" == "0.5"`;
/// non-numeric segments fall back to ASCII lexicographical comparison.
pub fn compare_pack_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn split_segments(raw: &str) -> Vec<&str> {
        raw.trim()
            .trim_start_matches(['v', 'V'])
            .split(['.', '-'])
            .filter(|s| !s.is_empty())
            .collect()
    }

    let sa = split_segments(a);
    let sb = split_segments(b);
    let max_len = sa.len().max(sb.len());
    for i in 0..max_len {
        let pa = sa.get(i).copied();
        let pb = sb.get(i).copied();
        let ord = match (pa, pb) {
            (None, None) => std::cmp::Ordering::Equal,
            (Some(x), None) => match x.parse::<u64>() {
                Ok(n) => n.cmp(&0),
                Err(_) => std::cmp::Ordering::Greater,
            },
            (None, Some(y)) => match y.parse::<u64>() {
                Ok(n) => 0u64.cmp(&n),
                Err(_) => std::cmp::Ordering::Less,
            },
            (Some(x), Some(y)) => match (x.parse::<u64>(), y.parse::<u64>()) {
                (Ok(nx), Ok(ny)) => nx.cmp(&ny),
                _ => x.cmp(y),
            },
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    std::cmp::Ordering::Equal
}

/// Static remote dictionary subscription manifest (`dict-manifest.json`, `ime-v2.md` §4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictSubscriptionManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub packs: Vec<DictSubscriptionPack>,
}

/// One downloadable dictionary pack entry inside `dict-manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictSubscriptionPack {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    pub version: String,
    #[serde(default)]
    pub updated_at: String,
    pub download_url: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub entry_count: u32,
    #[serde(default)]
    pub license: String,
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), ImeError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_ime_config_json_deserializes_with_new_defaults() {
        let legacy_json = r#"{
            "schema_version": 1,
            "page_size": 7,
            "shift_commit_raw_preedit": false,
            "auto_word_formation": true
        }"#;
        let cfg: ImeConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(cfg.page_size, 7);
        assert!(!cfg.shift_commit_raw_preedit);
        assert_eq!(cfg.default_input_mode, InputMode::Chinese);
        assert_eq!(cfg.chinese_script, ChineseScriptMode::Simplified);
        assert_eq!(cfg.shift_toggle_mode, ShiftToggleMode::ShiftTap);
        assert!(cfg.minus_equal_paging);
        assert!(cfg.bracket_char_select);
        assert_eq!(cfg.candidate_ui, CandidateUiConfig::default());
    }

    #[test]
    fn ime_config_normalizes_bounds_and_roundtrips() {
        let cfg = ImeConfig {
            schema_version: 0,
            default_input_mode: InputMode::English,
            chinese_script: ChineseScriptMode::Traditional,
            shift_toggle_mode: ShiftToggleMode::RightShiftOnly,
            page_size: 42,
            minus_equal_paging: false,
            bracket_char_select: false,
            candidate_ui: CandidateUiConfig {
                orientation: CandidateOrientation::Vertical,
                theme: CandidateTheme::Dark,
                font_size_pt: 99,
                show_candidate_comments: false,
                show_mode_badge: false,
            },
            ..ImeConfig::default()
        }
        .normalized();

        assert_eq!(cfg.schema_version, 1);
        assert_eq!(cfg.page_size, 9);
        assert_eq!(cfg.candidate_ui.font_size_pt, 24);

        let json = serde_json::to_string(&cfg).unwrap();
        let decoded: ImeConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, cfg);
    }
}
