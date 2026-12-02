//! Pure-offline short-term session topic cache (Cache LM) and host-application domain affinity.
//!
//! Tracks up to [`SESSION_RECENT_CAP`] recently committed Chinese/mixed words within a rolling
//! [`SESSION_CACHE_TTL_MS`] window to gently boost contextually repeating terms and active
//! domain topic packs (`builtin-games`, `builtin-tech-digital`, `builtin-ai-llm`).
//! Contains zero networking or OS UI dependencies.

use std::collections::VecDeque;

use super::compiler::is_cjk_char;
use super::dict_v2::LayeredDictionary;

/// Maximum recent committed words retained in the session cache.
pub const SESSION_RECENT_CAP: usize = 24;
/// Rolling time-to-live (10 minutes) for short-term cache and domain affinity.
pub const SESSION_CACHE_TTL_MS: u64 = 10 * 60 * 1000;
/// Maximum Q16 boost granted by recent exact word repetition.
pub const MAX_CACHE_BOOST_Q16: i32 = 1_100;
/// Maximum Q16 boost granted dynamically to an active domain topic pack.
pub const MAX_TOPIC_AFFINITY_BOOST_Q16: i32 = 1_200;

#[derive(Debug, Clone)]
struct RecentCommit {
    text: String,
    timestamp_ms: u64,
    topic_layers: Vec<String>,
}

/// Short-term session context tracker (Cache LM + domain topic affinity).
#[derive(Debug, Default, Clone)]
pub struct SessionContextTracker {
    recent_words: VecDeque<RecentCommit>,
    host_app_lower: Option<String>,
}

impl SessionContextTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the current focused host executable basename (e.g. `"code.exe"`, `"yuanshen.exe"`).
    pub fn set_host_app(&mut self, app_name: Option<&str>) {
        self.host_app_lower = app_name
            .map(|s| {
                s.rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(s)
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|s| !s.is_empty());
    }

    /// Current normalized host application basename, if set.
    pub fn host_app(&self) -> Option<&str> {
        self.host_app_lower.as_deref()
    }

    /// Clear transient committed history (preserving the active host app name).
    pub fn clear_recent(&mut self) {
        self.recent_words.clear();
    }

    /// Record a committed phrase and any topic pack layer IDs that contain it.
    pub fn record_commit(&mut self, text: &str, topic_layers: Vec<String>, now_ms: u64) {
        let trimmed = text.trim();
        let char_count = trimmed.chars().count();
        if trimmed.is_empty() || char_count > 8 || !trimmed.chars().any(is_cjk_char) {
            return;
        }
        if self.recent_words.len() >= SESSION_RECENT_CAP {
            self.recent_words.pop_front();
        }
        self.recent_words.push_back(RecentCommit {
            text: trimmed.to_string(),
            timestamp_ms: now_ms,
            topic_layers,
        });
    }

    /// Return the short-term Q16 recency boost for multi-character words seen recently in this session.
    pub fn cache_boost_for_word(&self, text: &str, now_ms: u64) -> i32 {
        if text.is_empty() || self.recent_words.is_empty() || text.chars().count() < 2 {
            return 0;
        }
        for (age_rank, item) in self.recent_words.iter().rev().enumerate() {
            let elapsed = now_ms.saturating_sub(item.timestamp_ms);
            if elapsed > SESSION_CACHE_TTL_MS {
                continue;
            }
            if item.text == text {
                let time_decay = 1.0 - (elapsed as f64) / (SESSION_CACHE_TTL_MS as f64);
                let base = (MAX_CACHE_BOOST_Q16 - (age_rank as i32) * 35).max(320) as f64;
                let boost = (base * time_decay).round() as i32;
                return boost.clamp(300, MAX_CACHE_BOOST_Q16);
            }
        }
        0
    }

    /// Compute per-topic-pack Q16 boosts indexed by `layer_index - 2` for `dict.topic_packs()`.
    pub fn compute_topic_layer_boosts(&self, dict: &LayeredDictionary, now_ms: u64) -> Vec<i32> {
        let packs = dict.topic_packs();
        if packs.is_empty() {
            return Vec::new();
        }

        packs
            .iter()
            .map(|pack| {
                let id = pack.id.as_str();
                let mut weighted_hits = 0.0f64;
                for (age_rank, item) in self.recent_words.iter().rev().enumerate() {
                    let elapsed = now_ms.saturating_sub(item.timestamp_ms);
                    if elapsed > SESSION_CACHE_TTL_MS {
                        continue;
                    }
                    if item.topic_layers.iter().any(|l| l == id) {
                        let time_factor =
                            1.0 - 0.5 * ((elapsed as f64) / (SESSION_CACHE_TTL_MS as f64));
                        let rank_factor = (1.0 - (age_rank as f64) * 0.03).max(0.4);
                        weighted_hits += time_factor * rank_factor;
                    }
                }
                let commit_boost = if weighted_hits >= 2.5 {
                    1_150
                } else if weighted_hits >= 1.5 {
                    950
                } else if weighted_hits >= 0.5 {
                    550
                } else {
                    0
                };
                let app_boost = self
                    .host_app_lower
                    .as_deref()
                    .map(|app| host_app_affinity_q16(app, id))
                    .unwrap_or(0);
                (commit_boost + app_boost).clamp(0, MAX_TOPIC_AFFINITY_BOOST_Q16)
            })
            .collect()
    }
}

fn host_app_affinity_q16(app_lower: &str, layer_id: &str) -> i32 {
    if is_dev_or_tech_app(app_lower)
        && matches!(layer_id, "builtin-tech-digital" | "builtin-ai-llm")
    {
        return 400;
    }
    if is_game_app(app_lower) && layer_id == "builtin-games" {
        return 400;
    }
    0
}

fn is_dev_or_tech_app(app_lower: &str) -> bool {
    matches!(
        app_lower,
        "code.exe"
            | "code - insiders.exe"
            | "cursor.exe"
            | "windsurf.exe"
            | "devenv.exe"
            | "idea64.exe"
            | "pycharm64.exe"
            | "clion64.exe"
            | "rustrover64.exe"
            | "webstorm64.exe"
            | "goland64.exe"
            | "windowsterminal.exe"
            | "wt.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "cmd.exe"
            | "obsidian.exe"
    )
}

fn is_game_app(app_lower: &str) -> bool {
    matches!(
        app_lower,
        "yuanshen.exe"
            | "genshinimpact.exe"
            | "starrail.exe"
            | "zenlesszonezero.exe"
            | "client-win64-shipping.exe"
            | "leagueclient.exe"
            | "league of legends.exe"
            | "valorant-win64-shipping.exe"
            | "cs2.exe"
            | "dota2.exe"
            | "steam.exe"
            | "steamwebhelper.exe"
            | "wegame.exe"
            | "discord.exe"
            | "kook.exe"
            | "yy.exe"
            | "blackmythwukong.exe"
            | "b1-win64-shipping.exe"
            | "naraka.exe"
            | "deltaforce.exe"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ime::compiler::{BinaryDictV2Builder, RawLexiconEntry};
    use crate::ime::dict_v2::{DictLayer, DictLayerKind, MmapDictV2};
    use std::sync::Arc;

    #[test]
    fn session_cache_boosts_recent_multi_char_words_and_expires_after_ttl() {
        let mut tracker = SessionContextTracker::new();
        let t0 = 1_700_000_000_000u64;
        tracker.record_commit("上下文", Vec::new(), t0);
        tracker.record_commit("的", Vec::new(), t0 + 100);

        assert!(tracker.cache_boost_for_word("上下文", t0 + 1_000) >= 900);
        assert_eq!(
            tracker.cache_boost_for_word("的", t0 + 1_000),
            0,
            "single-char words must never receive cache recency inflation"
        );
        assert_eq!(
            tracker.cache_boost_for_word("上下文", t0 + SESSION_CACHE_TTL_MS + 1),
            0
        );
    }

    #[test]
    fn topic_layer_affinity_combines_commits_and_host_app_safely() {
        let mut b_games = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        b_games.add_entries([RawLexiconEntry {
            text: "芙宁娜".to_string(),
            syllables: vec!["fu".into(), "ning".into(), "na".into()],
            weight: 1000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let mut b_ai = BinaryDictV2Builder::new(DictLayerKind::TopicPack, -1000);
        b_ai.add_entries([RawLexiconEntry {
            text: "大模型".to_string(),
            syllables: vec!["da".into(), "mo".into(), "xing".into()],
            weight: 1000,
            is_english: false,
            is_mixed_en: false,
        }]);
        let dict = LayeredDictionary::from_layers(
            None,
            None,
            vec![
                DictLayer {
                    id: "builtin-games".to_string(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: -1000,
                    dict: MmapDictV2::from_bytes(Arc::from(b_games.build().unwrap())).unwrap(),
                },
                DictLayer {
                    id: "builtin-ai-llm".to_string(),
                    kind: DictLayerKind::TopicPack,
                    priority_bias: -1000,
                    dict: MmapDictV2::from_bytes(Arc::from(b_ai.build().unwrap())).unwrap(),
                },
            ],
        );

        let mut tracker = SessionContextTracker::new();
        let t0 = 1_700_000_000_000u64;
        tracker.set_host_app(Some(r"C:\Program Files\Microsoft VS Code\Code.exe"));
        let boosts0 = tracker.compute_topic_layer_boosts(&dict, t0);
        assert_eq!(boosts0, vec![0, 400]);

        tracker.record_commit("芙宁娜", vec!["builtin-games".to_string()], t0);
        tracker.record_commit("圣遗物", vec!["builtin-games".to_string()], t0 + 500);
        tracker.record_commit("那维莱特", vec!["builtin-games".to_string()], t0 + 1000);
        let boosts1 = tracker.compute_topic_layer_boosts(&dict, t0 + 1500);
        assert_eq!(boosts1[0], 1_150);
        assert_eq!(boosts1[1], 400);
        assert!(boosts1.iter().all(|&b| b <= MAX_TOPIC_AFFINITY_BOOST_Q16));
    }
}
