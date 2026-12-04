//! Headless "Swipe 3-in-1" touch gesture state machine and spatial glide decoder.
//!
//! Supports arbitrary runtime toggles and combinations of:
//! 1. **Glide Typing**: Crossing >2 distinct keys enters spatial trajectory decode mode
//!    and resolves conflict against swipe-up symbols.
//! 2. **Cursor Movement**: Horizontal slide on the spacebar (or full keyboard when enabled)
//!    emits incremental cursor deltas.
//! 3. **Swipe-Up Symbol Input**: Single-key short upward swipe with vertical angle < 30°.
//! 4. **Tap / Rapid Multi-Tap / Jitter Rejection**: Stabilizes micro-jitter taps and filters
//!    ultra-short bounces, erratic vibration jitter, and out-of-bounds touches.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Number of equidistant points used when resampling trajectories for glide matching.
const RESAMPLE_POINTS: usize = 32;

/// Scope of horizontal slide cursor movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorMoveScope {
    /// Only horizontal drags starting on the spacebar move the cursor.
    SpacebarOnly,
    /// Horizontal drags on any key move the cursor (when glide typing is disabled,
    /// or on the spacebar when glide typing is also enabled).
    FullKeyboard,
}

/// Configurable switches and thresholds for the Swipe 3-in-1 gesture engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureConfig {
    pub glide_typing_enabled: bool,
    pub cursor_move_enabled: bool,
    pub cursor_move_scope: CursorMoveScope,
    pub swipe_up_symbol_enabled: bool,
    /// Minimum touch duration in milliseconds to accept as a deliberate tap.
    pub min_tap_duration_ms: u64,
    /// Maximum travel radius (px) around touch-down still treated as tap micro-jitter.
    pub jitter_radius_px: f32,
    /// Minimum upward displacement (px) required to trigger a swipe-up symbol.
    pub swipe_up_min_distance_px: f32,
    /// Maximum angular deviation from straight vertical up (degrees, exclusive).
    pub swipe_up_max_vertical_angle_deg: f32,
    /// Minimum horizontal displacement (px) to activate cursor sliding.
    pub cursor_activate_distance_px: f32,
    /// Horizontal step distance (px) per emitted cursor delta step.
    pub cursor_step_px: f32,
    /// Maximum angle from horizontal (degrees) to activate cursor sliding.
    pub cursor_max_horizontal_angle_deg: f32,
    /// Minimum distinct non-space keys visited to enter glide typing mode (>2 => 3).
    pub glide_min_distinct_keys: usize,
    /// Maximum distinct non-space keys permitted for a swipe-up symbol gesture.
    pub max_swipe_up_distinct_keys: usize,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            glide_typing_enabled: true,
            cursor_move_enabled: true,
            cursor_move_scope: CursorMoveScope::SpacebarOnly,
            swipe_up_symbol_enabled: true,
            min_tap_duration_ms: 12,
            jitter_radius_px: 8.0,
            swipe_up_min_distance_px: 24.0,
            swipe_up_max_vertical_angle_deg: 30.0,
            cursor_activate_distance_px: 14.0,
            cursor_step_px: 18.0,
            cursor_max_horizontal_angle_deg: 35.0,
            glide_min_distinct_keys: 3,
            max_swipe_up_distinct_keys: 2,
        }
    }
}

/// Geometry of a single key on a virtual keyboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyRect {
    pub id: String,
    pub label: String,
    pub swipe_up_symbol: Option<String>,
    pub is_space: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl KeyRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }
}

/// Virtual keyboard key layout used for hit-testing and glide trajectory scoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyboardLayout {
    pub width: f32,
    pub height: f32,
    pub keys: Vec<KeyRect>,
}

impl Default for KeyboardLayout {
    fn default() -> Self {
        Self::default_qwerty()
    }
}

impl KeyboardLayout {
    /// Standard 360x216pt mobile QWERTY layout with swipe-up symbols and spacebar.
    pub fn default_qwerty() -> Self {
        let mut keys = Vec::with_capacity(27);
        let key_w = 36.0;
        let key_h = 54.0;

        let row0 = [
            ("q", "1"),
            ("w", "2"),
            ("e", "3"),
            ("r", "4"),
            ("t", "5"),
            ("y", "6"),
            ("u", "7"),
            ("i", "8"),
            ("o", "9"),
            ("p", "0"),
        ];
        for (idx, (ch, sym)) in row0.iter().enumerate() {
            keys.push(KeyRect {
                id: (*ch).to_string(),
                label: (*ch).to_string(),
                swipe_up_symbol: Some((*sym).to_string()),
                is_space: false,
                x: idx as f32 * key_w,
                y: 0.0,
                width: key_w,
                height: key_h,
            });
        }

        let row1 = [
            ("a", "@"),
            ("s", "#"),
            ("d", "$"),
            ("f", "%"),
            ("g", "&"),
            ("h", "*"),
            ("j", "-"),
            ("k", "+"),
            ("l", "="),
        ];
        for (idx, (ch, sym)) in row1.iter().enumerate() {
            keys.push(KeyRect {
                id: (*ch).to_string(),
                label: (*ch).to_string(),
                swipe_up_symbol: Some((*sym).to_string()),
                is_space: false,
                x: 18.0 + idx as f32 * key_w,
                y: key_h,
                width: key_w,
                height: key_h,
            });
        }

        let row2 = [
            ("z", "!"),
            ("x", "?"),
            ("c", ","),
            ("v", "."),
            ("b", "/"),
            ("n", ":"),
            ("m", ";"),
        ];
        for (idx, (ch, sym)) in row2.iter().enumerate() {
            keys.push(KeyRect {
                id: (*ch).to_string(),
                label: (*ch).to_string(),
                swipe_up_symbol: Some((*sym).to_string()),
                is_space: false,
                x: 54.0 + idx as f32 * key_w,
                y: key_h * 2.0,
                width: key_w,
                height: key_h,
            });
        }

        keys.push(KeyRect {
            id: "space".to_string(),
            label: " ".to_string(),
            swipe_up_symbol: None,
            is_space: true,
            x: 72.0,
            y: key_h * 3.0,
            width: 216.0,
            height: key_h,
        });

        Self {
            width: 360.0,
            height: 216.0,
            keys,
        }
    }

    /// Hit-test a touch coordinate against all keys.
    pub fn key_at(&self, x: f32, y: f32) -> Option<&KeyRect> {
        self.keys.iter().find(|k| k.contains(x, y))
    }

    /// Look up the center coordinates of a key by its lowercase ID.
    pub fn key_center(&self, id: &str) -> Option<(f32, f32)> {
        self.keys
            .iter()
            .find(|k| k.id.eq_ignore_ascii_case(id))
            .map(KeyRect::center)
    }
}

/// Phase of a touch input sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

/// Single touch coordinate sample fed into the headless gesture state machine.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TouchPoint {
    pub x: f32,
    pub y: f32,
    pub timestamp_ms: u64,
    pub phase: TouchPhase,
}

/// Reason a touch sequence produced no character output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IgnoreReason {
    OutOfBounds,
    AccidentalJitter,
    Cancelled,
}

/// Output event emitted by the headless Swipe 3-in-1 gesture engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GestureEvent {
    Tap {
        key_id: String,
        label: String,
    },
    SwipeUpSymbol {
        key_id: String,
        symbol: String,
    },
    CursorMove {
        delta: i32,
    },
    CursorMoveEnd,
    GlideUpdate {
        keys_traversed: Vec<String>,
    },
    GlideCommit {
        best_word: String,
        candidates: Vec<String>,
        keys_traversed: Vec<String>,
    },
    Ignored {
        reason: IgnoreReason,
    },
}

/// JSON schema for automated trajectory playback fixtures under `tests/trajectories/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrajectoryFixture {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub config: GestureConfig,
    pub points: Vec<TouchPoint>,
    pub expected_events: Vec<GestureEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveMode {
    Undecided,
    CursorMoving,
    Gliding,
    IgnoredOutOfBounds,
}

#[derive(Debug, Clone)]
struct ActiveGesture {
    start_point: TouchPoint,
    start_key: Option<KeyRect>,
    points: Vec<(f32, f32)>,
    visited_keys: Vec<String>,
    distinct_letter_keys: HashSet<String>,
    max_displacement: f32,
    total_path_length: f32,
    mode: ActiveMode,
    cursor_anchor_x: f32,
}

/// Headless Swipe 3-in-1 gesture state machine with built-in spatial glide decoder.
#[derive(Debug, Clone)]
pub struct GestureEngine {
    layout: KeyboardLayout,
    config: GestureConfig,
    lexicon: Vec<String>,
    resampled_lexicon: Vec<(String, Vec<(f32, f32)>)>,
    active: Option<ActiveGesture>,
}

impl Default for GestureEngine {
    fn default() -> Self {
        Self::new(KeyboardLayout::default_qwerty(), GestureConfig::default())
    }
}

impl GestureEngine {
    /// Construct a new gesture engine with the given layout and configuration.
    pub fn new(layout: KeyboardLayout, config: GestureConfig) -> Self {
        let lexicon = default_glide_lexicon();
        let resampled_lexicon = precompute_lexicon_paths(&layout, &lexicon);
        Self {
            layout,
            config,
            lexicon,
            resampled_lexicon,
            active: None,
        }
    }

    /// Update configuration at runtime (e.g. toggling swipe-up, cursor move, or glide).
    pub fn set_config(&mut self, config: GestureConfig) {
        self.config = config;
    }

    /// Read current configuration.
    pub fn config(&self) -> &GestureConfig {
        &self.config
    }

    /// Access the keyboard layout.
    pub fn layout(&self) -> &KeyboardLayout {
        &self.layout
    }

    /// Add custom words (English or Pinyin syllables) to the glide decoder lexicon.
    pub fn add_lexicon_words<I, S>(&mut self, words: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for w in words {
            let word = w.into().to_ascii_lowercase();
            if word.len() >= 2 && !self.lexicon.contains(&word) {
                if let Some(path) = word_ideal_path(&self.layout, &word) {
                    self.resampled_lexicon
                        .push((word.clone(), resample_path(&path, RESAMPLE_POINTS)));
                    self.lexicon.push(word);
                }
            }
        }
    }

    /// Reset any in-flight touch gesture.
    pub fn reset(&mut self) {
        self.active = None;
    }

    /// Process a single touch sample and return any resulting gesture events.
    pub fn process_touch(&mut self, point: TouchPoint) -> Vec<GestureEvent> {
        match point.phase {
            TouchPhase::Down => self.handle_down(point),
            TouchPhase::Move => self.handle_move(point),
            TouchPhase::Up => self.handle_up(point),
            TouchPhase::Cancel => {
                self.active = None;
                vec![GestureEvent::Ignored {
                    reason: IgnoreReason::Cancelled,
                }]
            }
        }
    }

    /// Replay a complete sequence of touch samples and collect all emitted events.
    pub fn replay_trajectory(&mut self, points: &[TouchPoint]) -> Vec<GestureEvent> {
        self.reset();
        let mut all = Vec::new();
        for &pt in points {
            all.extend(self.process_touch(pt));
        }
        all
    }

    fn handle_down(&mut self, point: TouchPoint) -> Vec<GestureEvent> {
        let hit = self.layout.key_at(point.x, point.y).cloned();
        let (mode, visited_keys, distinct_letter_keys) = match &hit {
            Some(k) => {
                let mut distinct = HashSet::new();
                if !k.is_space {
                    distinct.insert(k.id.clone());
                }
                (ActiveMode::Undecided, vec![k.id.clone()], distinct)
            }
            None => (ActiveMode::IgnoredOutOfBounds, Vec::new(), HashSet::new()),
        };

        self.active = Some(ActiveGesture {
            start_point: point,
            start_key: hit,
            points: vec![(point.x, point.y)],
            visited_keys,
            distinct_letter_keys,
            max_displacement: 0.0,
            total_path_length: 0.0,
            mode,
            cursor_anchor_x: point.x,
        });

        Vec::new()
    }

    fn handle_move(&mut self, point: TouchPoint) -> Vec<GestureEvent> {
        let mut events = Vec::new();
        let Some(active) = self.active.as_mut() else {
            return events;
        };

        if active.mode == ActiveMode::IgnoredOutOfBounds {
            return events;
        }

        if let Some(&(prev_x, prev_y)) = active.points.last() {
            active.total_path_length += hypot(point.x - prev_x, point.y - prev_y);
        }
        active.points.push((point.x, point.y));

        let dx = point.x - active.start_point.x;
        let dy = point.y - active.start_point.y;
        let dist_from_start = hypot(dx, dy);
        if dist_from_start > active.max_displacement {
            active.max_displacement = dist_from_start;
        }

        let mut entered_new_key = false;
        if let Some(k) = self.layout.key_at(point.x, point.y) {
            if !k.is_space {
                active.distinct_letter_keys.insert(k.id.clone());
                if active.visited_keys.last().map(String::as_str) != Some(k.id.as_str()) {
                    active.visited_keys.push(k.id.clone());
                    entered_new_key = true;
                }
            }
        }

        let started_on_space = active
            .start_key
            .as_ref()
            .map(|k| k.is_space)
            .unwrap_or(false);

        if active.mode == ActiveMode::Undecided {
            // 1. Check cursor movement activation.
            let cursor_allowed_here = self.config.cursor_move_enabled
                && (started_on_space
                    || (self.config.cursor_move_scope == CursorMoveScope::FullKeyboard
                        && !self.config.glide_typing_enabled));

            if cursor_allowed_here && dx.abs() >= self.config.cursor_activate_distance_px {
                let horiz_angle = dy.abs().atan2(dx.abs()).to_degrees();
                if horiz_angle <= self.config.cursor_max_horizontal_angle_deg {
                    active.mode = ActiveMode::CursorMoving;
                    active.cursor_anchor_x = active.start_point.x;
                }
            }

            // 2. Check glide typing activation (crossing >2 distinct non-space keys by default,
            //    or >=2 distinct keys with sufficient travel when swipe-up symbols are disabled).
            //    This cleanly resolves conflict with swipe-up symbols.
            let min_glide_keys =
                if self.config.glide_typing_enabled && !self.config.swipe_up_symbol_enabled {
                    if active.max_displacement >= 28.0 {
                        2
                    } else {
                        usize::MAX
                    }
                } else {
                    self.config.glide_min_distinct_keys
                };
            if active.mode == ActiveMode::Undecided
                && self.config.glide_typing_enabled
                && !started_on_space
                && active.distinct_letter_keys.len() >= min_glide_keys
            {
                active.mode = ActiveMode::Gliding;
                events.push(GestureEvent::GlideUpdate {
                    keys_traversed: active.visited_keys.clone(),
                });
                return events;
            }
        }

        match active.mode {
            ActiveMode::CursorMoving => {
                let step = self.config.cursor_step_px.max(1.0);
                while point.x - active.cursor_anchor_x >= step {
                    active.cursor_anchor_x += step;
                    events.push(GestureEvent::CursorMove { delta: 1 });
                }
                while active.cursor_anchor_x - point.x >= step {
                    active.cursor_anchor_x -= step;
                    events.push(GestureEvent::CursorMove { delta: -1 });
                }
            }
            ActiveMode::Gliding => {
                if entered_new_key {
                    events.push(GestureEvent::GlideUpdate {
                        keys_traversed: active.visited_keys.clone(),
                    });
                }
            }
            ActiveMode::Undecided | ActiveMode::IgnoredOutOfBounds => {}
        }

        events
    }

    fn handle_up(&mut self, point: TouchPoint) -> Vec<GestureEvent> {
        let Some(mut active) = self.active.take() else {
            return Vec::new();
        };

        if active.mode == ActiveMode::IgnoredOutOfBounds {
            return vec![GestureEvent::Ignored {
                reason: IgnoreReason::OutOfBounds,
            }];
        }

        if let Some(&(prev_x, prev_y)) = active.points.last() {
            active.total_path_length += hypot(point.x - prev_x, point.y - prev_y);
        }
        active.points.push((point.x, point.y));

        if let Some(k) = self.layout.key_at(point.x, point.y) {
            if !k.is_space {
                active.distinct_letter_keys.insert(k.id.clone());
                if active.visited_keys.last().map(String::as_str) != Some(k.id.as_str()) {
                    active.visited_keys.push(k.id.clone());
                }
            }
        }

        let dx = point.x - active.start_point.x;
        let dy = point.y - active.start_point.y;
        let net_dist = hypot(dx, dy);
        if net_dist > active.max_displacement {
            active.max_displacement = net_dist;
        }

        let started_on_space = active
            .start_key
            .as_ref()
            .map(|k| k.is_space)
            .unwrap_or(false);

        // Catch final-sample glide transition if finger crossed threshold right on release.
        let min_glide_keys =
            if self.config.glide_typing_enabled && !self.config.swipe_up_symbol_enabled {
                if active.max_displacement >= 28.0 {
                    2
                } else {
                    usize::MAX
                }
            } else {
                self.config.glide_min_distinct_keys
            };
        if active.mode == ActiveMode::Undecided
            && self.config.glide_typing_enabled
            && !started_on_space
            && active.distinct_letter_keys.len() >= min_glide_keys
        {
            active.mode = ActiveMode::Gliding;
        }

        match active.mode {
            ActiveMode::CursorMoving => vec![GestureEvent::CursorMoveEnd],
            ActiveMode::Gliding => {
                let candidates = self.decode_glide(&active.points, &active.visited_keys);
                let best_word = candidates
                    .first()
                    .cloned()
                    .unwrap_or_else(|| active.visited_keys.concat());
                vec![GestureEvent::GlideCommit {
                    best_word,
                    candidates,
                    keys_traversed: active.visited_keys,
                }]
            }
            ActiveMode::IgnoredOutOfBounds => vec![GestureEvent::Ignored {
                reason: IgnoreReason::OutOfBounds,
            }],
            ActiveMode::Undecided => {
                let duration_ms = point
                    .timestamp_ms
                    .saturating_sub(active.start_point.timestamp_ms);
                let Some(start_key) = active.start_key else {
                    return vec![GestureEvent::Ignored {
                        reason: IgnoreReason::OutOfBounds,
                    }];
                };

                // Reject ultra-short contact bounces as accidental jitter.
                if duration_ms < self.config.min_tap_duration_ms {
                    return vec![GestureEvent::Ignored {
                        reason: IgnoreReason::AccidentalJitter,
                    }];
                }

                // Check single-key swipe-up symbol (vertical angle < 30° from straight up).
                if self.config.swipe_up_symbol_enabled && dy < 0.0 {
                    if let Some(symbol) = start_key.swipe_up_symbol.clone() {
                        let vertical_angle_deg = dx.abs().atan2(-dy).to_degrees();
                        if net_dist >= self.config.swipe_up_min_distance_px
                            && vertical_angle_deg < self.config.swipe_up_max_vertical_angle_deg
                            && active.distinct_letter_keys.len()
                                <= self.config.max_swipe_up_distinct_keys
                        {
                            return vec![GestureEvent::SwipeUpSymbol {
                                key_id: start_key.id,
                                symbol,
                            }];
                        }
                    }
                }

                // Reject erratic high-frequency palm/edge jitter (large total oscillation
                // with tiny net movement, or stray aborted drag outside tap tolerance).
                if active.total_path_length > self.config.jitter_radius_px * 3.0
                    && net_dist < self.config.jitter_radius_px
                {
                    return vec![GestureEvent::Ignored {
                        reason: IgnoreReason::AccidentalJitter,
                    }];
                }
                let ended_inside_start = start_key.contains(point.x, point.y);
                if !ended_inside_start
                    && active.max_displacement > self.config.swipe_up_min_distance_px * 2.0
                {
                    return vec![GestureEvent::Ignored {
                        reason: IgnoreReason::AccidentalJitter,
                    }];
                }

                // Normal tap (including small micro-jitter within jitter_radius_px or slight thumb lift drift).
                vec![GestureEvent::Tap {
                    key_id: start_key.id,
                    label: start_key.label,
                }]
            }
        }
    }

    /// Decode a glide touch trajectory against the precomputed spatial lexicon.
    fn decode_glide(&self, raw_points: &[(f32, f32)], visited_keys: &[String]) -> Vec<String> {
        if raw_points.is_empty() {
            return Vec::new();
        }
        let sampled = resample_path(raw_points, RESAMPLE_POINTS);
        let first_pt = sampled[0];
        let last_pt = *sampled.last().unwrap_or(&first_pt);

        let first_key = visited_keys.first().map(String::as_str);
        let last_key = visited_keys.last().map(String::as_str);

        let mut scored: Vec<(&str, f32)> = Vec::with_capacity(self.resampled_lexicon.len());

        for (word, template) in &self.resampled_lexicon {
            if template.len() != sampled.len() {
                continue;
            }
            // Fast spatial endpoint pruning + endpoint anchoring.
            let start_dist = hypot(first_pt.0 - template[0].0, first_pt.1 - template[0].1);
            let end_dist = hypot(
                last_pt.0 - template[template.len() - 1].0,
                last_pt.1 - template[template.len() - 1].1,
            );
            if start_dist > 85.0 || end_dist > 85.0 {
                continue;
            }

            let mut mean_dist = 0.0f32;
            for (a, b) in sampled.iter().zip(template.iter()) {
                mean_dist += hypot(a.0 - b.0, a.1 - b.1);
            }
            mean_dist /= sampled.len() as f32;

            // Bonus when first/last characters match start/end keys directly.
            let mut bonus = 0.0f32;
            let mut chars = word.chars();
            if let (Some(fk), Some(wc)) = (first_key, chars.next()) {
                if fk.len() == 1 && fk.starts_with(wc) {
                    bonus -= 10.0;
                }
            }
            if let (Some(lk), Some(wc)) = (last_key, word.chars().last()) {
                if lk.len() == 1 && lk.starts_with(wc) {
                    bonus -= 10.0;
                }
            }

            // Bonus for matching traversed key subsequence.
            let seq_hits = count_key_subsequence_hits(word, visited_keys);
            let seq_ratio = seq_hits as f32 / word.len().max(1) as f32;
            bonus -= seq_ratio * 15.0;

            let total_score = mean_dist + 0.6 * start_dist + 0.6 * end_dist + bonus;
            scored.push((word.as_str(), total_score));
        }

        scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(b.0)));

        let mut results: Vec<String> = scored
            .into_iter()
            .take(5)
            .map(|(w, _)| w.to_string())
            .collect();

        if results.is_empty() && !visited_keys.is_empty() {
            results.push(visited_keys.concat());
        }
        results
    }
}

pub(crate) fn count_key_subsequence_hits(word: &str, visited_keys: &[String]) -> usize {
    let mut visited_idx = 0usize;
    let mut hits = 0usize;
    for ch in word.chars() {
        while visited_idx < visited_keys.len() {
            let matches = visited_keys[visited_idx]
                .chars()
                .next()
                .map(|k| k == ch)
                .unwrap_or(false);
            visited_idx += 1;
            if matches {
                hits += 1;
                break;
            }
        }
    }
    hits
}

pub(crate) fn hypot(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

pub(crate) fn word_ideal_path(layout: &KeyboardLayout, word: &str) -> Option<Vec<(f32, f32)>> {
    let mut pts = Vec::with_capacity(word.len());
    for ch in word.chars() {
        let mut buf = [0u8; 4];
        let key = ch.encode_utf8(&mut buf);
        let center = layout.key_center(key)?;
        if pts.last() != Some(&center) {
            pts.push(center);
        }
    }
    if pts.is_empty() {
        return None;
    }
    Some(pts)
}

pub(crate) fn resample_path(points: &[(f32, f32)], n: usize) -> Vec<(f32, f32)> {
    if points.is_empty() || n == 0 {
        return Vec::new();
    }
    if points.len() == 1 || n == 1 {
        return vec![points[0]; n];
    }

    let mut cum_lengths = Vec::with_capacity(points.len());
    cum_lengths.push(0.0f32);
    for w in points.windows(2) {
        let seg = hypot(w[1].0 - w[0].0, w[1].1 - w[0].1);
        cum_lengths.push(cum_lengths[cum_lengths.len() - 1] + seg);
    }

    let total_len = *cum_lengths.last().unwrap_or(&0.0);
    if total_len <= f32::EPSILON {
        return vec![points[0]; n];
    }

    let mut out = Vec::with_capacity(n);
    let mut seg_idx = 0usize;
    for i in 0..n {
        let target = total_len * (i as f32) / ((n - 1) as f32);
        while seg_idx + 1 < cum_lengths.len() - 1 && cum_lengths[seg_idx + 1] < target {
            seg_idx += 1;
        }
        let seg_start = cum_lengths[seg_idx];
        let seg_end = cum_lengths[seg_idx + 1];
        let seg_len = seg_end - seg_start;
        let t = if seg_len > f32::EPSILON {
            ((target - seg_start) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let p0 = points[seg_idx];
        let p1 = points[seg_idx + 1];
        out.push((p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t));
    }
    out
}

fn precompute_lexicon_paths(
    layout: &KeyboardLayout,
    lexicon: &[String],
) -> Vec<(String, Vec<(f32, f32)>)> {
    let mut seen = HashMap::new();
    let mut out = Vec::with_capacity(lexicon.len());
    for word in lexicon {
        if seen.contains_key(word) {
            continue;
        }
        if let Some(path) = word_ideal_path(layout, word) {
            seen.insert(word.clone(), ());
            out.push((word.clone(), resample_path(&path, RESAMPLE_POINTS)));
        }
    }
    out
}

pub(crate) fn default_glide_lexicon() -> Vec<String> {
    const WORDS: &[&str] = &[
        // Common English words
        "hello",
        "world",
        "swipe",
        "test",
        "input",
        "fast",
        "good",
        "time",
        "work",
        "type",
        "rust",
        "sync",
        "clean",
        "open",
        "note",
        "code",
        "text",
        "copy",
        "paste",
        "clip",
        "safe",
        "lock",
        "keys",
        "home",
        "back",
        "next",
        "prev",
        "send",
        "read",
        "save",
        "load",
        "mode",
        "word",
        "hand",
        "line",
        "move",
        "left",
        "right",
        "down",
        "page",
        "quit",
        "exit",
        "help",
        "find",
        "edit",
        "view",
        "file",
        "data",
        "user",
        "pass",
        "zero",
        "pure",
        "core",
        "pipe",
        "host",
        "peer",
        "room",
        "mesh",
        "wire",
        "hash",
        "quick",
        "brown",
        "fox",
        "jumps",
        "over",
        "lazy",
        "dog",
        "great",
        "smart",
        "touch",
        "glide",
        "shift",
        "space",
        "enter",
        "clear",
        "check",
        "build",
        "start",
        "close",
        "write",
        "print",
        "share",
        "local",
        "cloud",
        "relay",
        "store",
        "crypt",
        "frame",
        "speed",
        "light",
        "sound",
        "focus",
        "point",
        "track",
        "trace",
        "match",
        "score",
        "west",
        "east",
        "north",
        "south",
        "water",
        "earth",
        "metal",
        "paper",
        "glass",
        "stone",
        "music",
        "video",
        "photo",
        "phone",
        "watch",
        "table",
        "chair",
        "house",
        "train",
        "plane",
        "drive",
        "walk",
        "think",
        "learn",
        "teach",
        "speak",
        "smile",
        "happy",
        "peace",
        "power",
        "dream",
        "heart",
        "worldwide",
        "keyboard",
        "cursor",
        // Common Pinyin words for Chinese glide typing
        "nihao",
        "zhongwen",
        "shurufa",
        "ceshi",
        "shijie",
        "zhongguo",
        "diannao",
        "shouji",
        "tongbu",
        "jiami",
        "anquan",
        "gongzuo",
        "xuexi",
        "kaifa",
        "xiexie",
        "zaijian",
        "jintian",
        "mingtian",
        "beijing",
        "shanghai",
        "pengyou",
        "xihuan",
        "keyi",
        "shenme",
        "zhidao",
        "shijian",
        "wenti",
        "xitong",
        "wenjian",
        "shuju",
        "mima",
        "jianpan",
        "huadong",
        "pinyin",
        "hanzi",
        "daima",
        "xiangmu",
        "wancheng",
        "baocun",
        "fuzhi",
        "zhantie",
        "shezhi",
        "kaishi",
        "jieshu",
        "weilai",
        "kuaile",
        "meihao",
        "qing",
    ];
    WORDS.iter().map(|s| (*s).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32, ts: u64, phase: TouchPhase) -> TouchPoint {
        TouchPoint {
            x,
            y,
            timestamp_ms: ts,
            phase,
        }
    }

    #[test]
    fn normal_tap_and_micro_jitter_stabilization() {
        let mut engine = GestureEngine::default();
        let (ax, ay) = engine.layout().key_center("a").unwrap();

        let events = engine.replay_trajectory(&[
            pt(ax, ay, 0, TouchPhase::Down),
            pt(ax + 2.5, ay - 2.0, 20, TouchPhase::Move),
            pt(ax + 1.0, ay + 1.5, 45, TouchPhase::Up),
        ]);

        assert_eq!(
            events,
            vec![GestureEvent::Tap {
                key_id: "a".to_string(),
                label: "a".to_string(),
            }]
        );
    }

    #[test]
    fn swipe_up_symbol_requires_angle_under_30_degrees() {
        let mut engine = GestureEngine::default();
        let (qx, qy) = engine.layout().key_center("q").unwrap();

        // Straight upward swipe (~7 degrees from vertical) triggers '1'.
        let events = engine.replay_trajectory(&[
            pt(qx, qy + 15.0, 0, TouchPhase::Down),
            pt(qx + 2.0, qy, 20, TouchPhase::Move),
            pt(qx + 4.0, qy - 18.0, 45, TouchPhase::Up),
        ]);
        assert_eq!(
            events,
            vec![GestureEvent::SwipeUpSymbol {
                key_id: "q".to_string(),
                symbol: "1".to_string(),
            }]
        );

        // Wide diagonal swipe (~45 degrees) must NOT trigger swipe-up symbol.
        let wide = engine.replay_trajectory(&[
            pt(qx, qy + 10.0, 0, TouchPhase::Down),
            pt(qx + 30.0, qy - 20.0, 45, TouchPhase::Up),
        ]);
        assert!(!wide
            .iter()
            .any(|e| matches!(e, GestureEvent::SwipeUpSymbol { .. })));
    }

    #[test]
    fn crossing_more_than_two_keys_resolves_to_glide_not_swipe_up() {
        let mut engine = GestureEngine::default();
        // Start on 'z', swipe steeply upward through 's', 'w', and across to 'e' & 'r' -> 4+ keys!
        let (zx, zy) = engine.layout().key_center("z").unwrap();
        let (sx, sy) = engine.layout().key_center("s").unwrap();
        let (wx, wy) = engine.layout().key_center("w").unwrap();
        let (ex, ey) = engine.layout().key_center("e").unwrap();
        let (tx, ty) = engine.layout().key_center("t").unwrap();

        let events = engine.replay_trajectory(&[
            pt(wx, wy, 0, TouchPhase::Down),
            pt(ex, ey, 30, TouchPhase::Move),
            pt(sx, sy, 60, TouchPhase::Move),
            pt(tx, ty, 90, TouchPhase::Move),
            pt(tx, ty, 110, TouchPhase::Up),
        ]);

        let commit = events.iter().find_map(|e| match e {
            GestureEvent::GlideCommit { best_word, .. } => Some(best_word.as_str()),
            _ => None,
        });
        assert_eq!(commit, Some("west"));

        // Also test steep upward path z -> s -> w -> e: must NOT emit swipe-up '!'
        let upward_glide = engine.replay_trajectory(&[
            pt(zx, zy, 0, TouchPhase::Down),
            pt(sx, sy, 25, TouchPhase::Move),
            pt(wx, wy, 50, TouchPhase::Move),
            pt(ex, ey, 75, TouchPhase::Move),
            pt(ex, ey, 95, TouchPhase::Up),
        ]);
        assert!(!upward_glide
            .iter()
            .any(|e| matches!(e, GestureEvent::SwipeUpSymbol { .. })));
        assert!(upward_glide
            .iter()
            .any(|e| matches!(e, GestureEvent::GlideCommit { .. })));
    }

    #[test]
    fn spacebar_horizontal_slide_moves_cursor() {
        let mut engine = GestureEngine::default();
        let (sx, sy) = engine.layout().key_center("space").unwrap();

        let events = engine.replay_trajectory(&[
            pt(sx, sy, 0, TouchPhase::Down),
            pt(sx + 20.0, sy, 25, TouchPhase::Move),
            pt(sx + 40.0, sy, 50, TouchPhase::Move),
            pt(sx + 40.0, sy, 70, TouchPhase::Up),
        ]);

        assert_eq!(
            events,
            vec![
                GestureEvent::CursorMove { delta: 1 },
                GestureEvent::CursorMove { delta: 1 },
                GestureEvent::CursorMoveEnd,
            ]
        );
    }

    #[test]
    fn full_keyboard_cursor_mode_works_when_glide_disabled() {
        let cfg = GestureConfig {
            glide_typing_enabled: false,
            cursor_move_enabled: true,
            cursor_move_scope: CursorMoveScope::FullKeyboard,
            swipe_up_symbol_enabled: true,
            ..GestureConfig::default()
        };
        let mut engine = GestureEngine::new(KeyboardLayout::default_qwerty(), cfg);
        let (gx, gy) = engine.layout().key_center("g").unwrap();

        let events = engine.replay_trajectory(&[
            pt(gx, gy, 0, TouchPhase::Down),
            pt(gx - 22.0, gy + 2.0, 30, TouchPhase::Move),
            pt(gx - 42.0, gy + 1.0, 60, TouchPhase::Move),
            pt(gx - 42.0, gy + 1.0, 80, TouchPhase::Up),
        ]);

        assert_eq!(
            events,
            vec![
                GestureEvent::CursorMove { delta: -1 },
                GestureEvent::CursorMove { delta: -1 },
                GestureEvent::CursorMoveEnd,
            ]
        );
    }

    #[test]
    fn pure_glide_mode_accepts_two_key_words() {
        let cfg = GestureConfig {
            glide_typing_enabled: true,
            swipe_up_symbol_enabled: false,
            ..GestureConfig::default()
        };
        let mut engine = GestureEngine::new(KeyboardLayout::default_qwerty(), cfg);
        let (dx, dy) = engine.layout().key_center("d").unwrap();
        let (ex, ey) = engine.layout().key_center("e").unwrap();

        let events = engine.replay_trajectory(&[
            pt(dx, dy, 0, TouchPhase::Down),
            pt((dx + ex) * 0.5, (dy + ey) * 0.5, 25, TouchPhase::Move),
            pt(ex, ey, 50, TouchPhase::Move),
            pt(ex, ey, 70, TouchPhase::Up),
        ]);
        assert!(events
            .iter()
            .any(|e| matches!(e, GestureEvent::GlideCommit { .. })));
    }

    #[test]
    fn modest_thumb_drift_still_registers_as_tap() {
        let cfg = GestureConfig {
            glide_typing_enabled: false,
            cursor_move_enabled: true,
            cursor_move_scope: CursorMoveScope::SpacebarOnly,
            swipe_up_symbol_enabled: true,
            ..GestureConfig::default()
        };
        let mut engine = GestureEngine::new(KeyboardLayout::default_qwerty(), cfg);
        let (tx, ty) = engine.layout().key_center("t").unwrap();

        // 30px slight downward-right lift drift when glide is off should still register as Tap 't'.
        let drifted = engine.replay_trajectory(&[
            pt(tx, ty, 0, TouchPhase::Down),
            pt(tx + 12.0, ty + 20.0, 20, TouchPhase::Move),
            pt(tx + 14.0, ty + 26.5, 45, TouchPhase::Up),
        ]);
        assert_eq!(
            drifted,
            vec![GestureEvent::Tap {
                key_id: "t".to_string(),
                label: "t".to_string(),
            }]
        );

        // Large 65px aborted drag outside the start key is still ignored.
        let aborted = engine.replay_trajectory(&[
            pt(tx, ty, 0, TouchPhase::Down),
            pt(tx + 40.0, ty + 35.0, 30, TouchPhase::Move),
            pt(tx + 52.0, ty + 39.0, 60, TouchPhase::Up),
        ]);
        assert_eq!(
            aborted,
            vec![GestureEvent::Ignored {
                reason: IgnoreReason::AccidentalJitter,
            }]
        );
    }
}
