//! Pure-data UI view models shared between the IME session, Direct2D renderer, and popup window.

use tact_core::ime::{CandidateTheme, CandidateUiConfig, InputContext, InputMode};
use tact_core::ipc::{ClipboardHistoryEntry, SyncConnectionState};

use crate::pipe_client::ClipboardSnapshot;

/// Single candidate row/item displayed inside the candidate bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateItem {
    /// 1-based display shortcut label (`1`..=`9`).
    pub index_label: String,
    /// Candidate Chinese/English text (e.g. `"你好"`).
    pub text: String,
    /// Optional syllable/hint comment.
    pub comment: Option<String>,
    /// Whether this candidate is the currently highlighted selection.
    pub is_selected: bool,
}

/// Complete view model for rendering the Direct2D Candidate Window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CandidateViewModel {
    pub mode: InputMode,
    pub preedit: String,
    pub segmented_preedit: String,
    pub candidates: Vec<CandidateItem>,
    pub selected_index: usize,
    pub page_index: usize,
    pub total_pages: usize,
    pub has_prev_page: bool,
    pub has_next_page: bool,
    pub ui: CandidateUiConfig,
}

impl CandidateViewModel {
    /// Build a renderable candidate view model from `tact_core::ime::InputContext`.
    pub fn from_context(ctx: &InputContext, selected_index: usize) -> Self {
        Self::from_context_with_ui(ctx, selected_index, CandidateUiConfig::default())
    }

    /// Build a renderable candidate view model with explicit [`CandidateUiConfig`].
    pub fn from_context_with_ui(
        ctx: &InputContext,
        selected_index: usize,
        ui: CandidateUiConfig,
    ) -> Self {
        let clamped_selected = if ctx.candidates.is_empty() {
            0
        } else {
            selected_index.min(ctx.candidates.len() - 1)
        };

        let candidates = ctx
            .candidates
            .iter()
            .enumerate()
            .map(|(idx, cand)| CandidateItem {
                index_label: format!("{}.", idx + 1),
                text: cand.text.clone(),
                comment: if ui.show_candidate_comments {
                    cand.comment.clone()
                } else {
                    None
                },
                is_selected: idx == clamped_selected,
            })
            .collect();

        Self {
            mode: ctx.mode,
            preedit: ctx.preedit.clone(),
            segmented_preedit: if ctx.segmented_preedit.is_empty() {
                ctx.preedit.clone()
            } else {
                ctx.segmented_preedit.clone()
            },
            candidates,
            selected_index: clamped_selected,
            page_index: ctx.page_index,
            total_pages: ctx.total_pages,
            has_prev_page: ctx.has_prev_page,
            has_next_page: ctx.has_next_page,
            ui,
        }
    }

    /// Badge text for the active input mode (`中` or `EN`).
    pub fn mode_badge(&self) -> &'static str {
        match self.mode {
            InputMode::Chinese => "中",
            InputMode::English => "EN",
        }
    }
}

/// Single clipboard entry displayed inside the E2EE Clipboard History floating popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardItem {
    /// 1-based shortcut label (`1`..=`9`).
    pub index_label: String,
    /// Stable entry ID from the sync daemon.
    pub id: String,
    /// Full plaintext ready to commit on click / digit press.
    pub full_text: String,
    /// Single-line sanitized preview string rendered inside the popup.
    pub preview_text: String,
    /// Source device label (e.g. `"本机"` or `"ios-phone"`).
    pub source_label: String,
    /// Whether this row is currently highlighted.
    pub is_selected: bool,
}

impl ClipboardItem {
    /// Construct a displayable row from a `ClipboardHistoryEntry`.
    pub fn from_entry(index: usize, entry: &ClipboardHistoryEntry, is_selected: bool) -> Self {
        let sanitized: String = entry
            .text
            .chars()
            .map(|c| match c {
                '\r' | '\n' | '\t' => ' ',
                other => other,
            })
            .collect();
        let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview_text = truncate_chars(&collapsed, 36);
        let source_label = if entry.is_local {
            "本机".to_string()
        } else if entry.source_device_id.is_empty() {
            "远端".to_string()
        } else {
            truncate_chars(&entry.source_device_id, 14)
        };

        Self {
            index_label: format!("{}.", index + 1),
            id: entry.id.clone(),
            full_text: entry.text.clone(),
            preview_text,
            source_label,
            is_selected,
        }
    }
}

/// Complete view model for rendering the Direct2D E2EE Clipboard History floating popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardViewModel {
    pub daemon_online: bool,
    pub sync_state: SyncConnectionState,
    pub connected_peers: usize,
    pub entries: Vec<ClipboardItem>,
    pub selected_index: usize,
    pub notice: Option<String>,
    pub theme: CandidateTheme,
}

impl ClipboardViewModel {
    /// Build a clipboard popup view model from a fetched `ClipboardSnapshot` (default Light theme).
    pub fn from_snapshot(snapshot: &ClipboardSnapshot, selected_index: usize) -> Self {
        Self::from_snapshot_with_theme(snapshot, selected_index, CandidateTheme::Light)
    }

    /// Build a clipboard popup view model from a fetched `ClipboardSnapshot` honoring `theme`.
    pub fn from_snapshot_with_theme(
        snapshot: &ClipboardSnapshot,
        selected_index: usize,
        theme: CandidateTheme,
    ) -> Self {
        let clamped_selected = if snapshot.entries.is_empty() {
            0
        } else {
            selected_index.min(snapshot.entries.len() - 1)
        };
        let entries = snapshot
            .entries
            .iter()
            .take(9)
            .enumerate()
            .map(|(idx, entry)| ClipboardItem::from_entry(idx, entry, idx == clamped_selected))
            .collect();

        Self {
            daemon_online: snapshot.daemon_online,
            sync_state: snapshot.sync_state.clone(),
            connected_peers: snapshot.connected_peers,
            entries,
            selected_index: clamped_selected,
            notice: snapshot.notice.clone(),
            theme,
        }
    }

    /// Human-readable status pill label displayed in the popup header.
    pub fn status_badge(&self) -> String {
        if !self.daemon_online {
            return "离线模式".to_string();
        }
        match &self.sync_state {
            SyncConnectionState::Disconnected => "E2EE 待连".to_string(),
            SyncConnectionState::LanDirect { peer_count } => {
                format!("E2EE 局域网 · {peer_count}设备")
            }
            SyncConnectionState::RelayConnected => "E2EE 中继加密".to_string(),
            SyncConnectionState::LanAndRelay { peer_count } => {
                format!("E2EE 局域网+中继 · {peer_count}设备")
            }
        }
    }
}

/// UI state update emitted by [`crate::session::ImeSession`] after handling a key or mouse event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    /// Hide the popup window (neither composing nor viewing clipboard history).
    Hide,
    /// Show or refresh the candidate bar.
    ShowCandidates(CandidateViewModel),
    /// Show or refresh the E2EE clipboard history floating popup.
    ShowClipboard(ClipboardViewModel),
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}
