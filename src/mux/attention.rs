//! Attention feature owner (docs/62, contract: docs/65).
//!
//! Sixel owns its pane's pixel ledger; keybindings own the chord trie; this
//! file owns everything *Session-level* about attention. The split follows
//! the same ingestion-vs-egress boundary as `vte::sixel`:
//!
//! - **Ingest (stays in `vte::host::HostBridge`)**: `bell_latched`,
//!   `kitty_note`, `HostEvent::Notification` — protocol arrival is the
//!   protocol handler's job.
//! - **Derivation (this file)**: `pane_attention` / `tab_attention` — the
//!   single truth shared by tab-bar badges and IPC `attention` fields.
//! - **Egress (this file)**: `drain_hidden` — attributed notifications for
//!   hidden and stashed panes, focus-aware bell policy for the visible one.
//!   The visible pane's raw `HostEvent` pump (presentation: APC/pointer) stays
//!   in Session because presentation is not attention.

use std::collections::HashMap;

use crate::mux::osc_7501::Attention;
use crate::mux::pane::Pane;
use crate::mux::tab::{StashedPane, Tab};
use crate::ui::sink::FrameBuffer;
use crate::vte::host::HostEvent;

/// Pane attribution for host-side attention events: "tab N · <title|proc>".
/// Titles come from the pane's own OSC 0/2 (`HostBridge`), falling back to
/// the child process name, mirroring the choose-tree naming source.
#[must_use]
pub fn attention_label(tab_id: u32, pane: &Pane) -> String {
    let raw = pane.grid.host().title();
    let base = if raw.is_empty() {
        pane.pty.process_name().unwrap_or_else(|| "pane".to_string())
    } else {
        raw.to_string()
    };
    format!("tab {tab_id} · {base}")
}

/// OSC 777 emission with control/terminator sanitization so application
/// text can never break out of the notification sequence on the host.
#[must_use]
pub fn attention_seq(label: &str, title: &str, msg: &str) -> String {
    let final_title = if title.is_empty() {
        label.to_string()
    } else {
        format!("{label} — {title}")
    };
    let safe_title: String = final_title
        .chars()
        .filter(|c| !c.is_control() && *c != ';')
        .collect();
    let safe_msg: String = msg.chars().filter(|c| !c.is_control()).collect();
    format!("\x1b]777;notify;{safe_title};{safe_msg}\x07")
}

/// Highest attention source for one pane: a latched bell outranks program
/// state (Bell is the top `Attention` variant, so `max()` suffices).
pub fn pane_attention(pane: &Pane) -> Option<Attention> {
    pane.grid
        .host()
        .bell_latched()
        .then_some(Attention::Bell)
        .max(
            pane.program_status()
                .most_urgent_state()
                .and_then(Attention::from_state),
        )
}

/// Per-tab attention (docs/62 §2.2): derived every frame over each tab's
/// UNWATCHED panes. Returns the source (not a glyph) so tab-bar badges and
/// IPC `attention` fields share one truth. Never stored; clears the frame
/// the signal is acknowledged.
#[must_use]
pub fn tab_attention(tabs: &[Tab], active_tab_idx: usize) -> Vec<Option<Attention>> {
    tabs.iter()
        .enumerate()
        .map(|(tab_idx, tab)| {
            tab.panes()
                .iter()
                .filter(|(pane_id, _)| {
                    !(tab_idx == active_tab_idx && **pane_id == tab.active_pane_id())
                })
                .filter_map(|(_, pane)| pane_attention(pane))
                .max()
        })
        .collect()
}

/// Attention egress for one rendered frame (docs/62 §2.1) for everything
/// BEYOND the visible pane:
///
/// - visible pane: bell policy — while continuously watched, raw BEL is
///   forwarded (foot's own urgency policy applies); a pane that just became
///   visible consumes its latch silently (arrival == acknowledgment).
/// - hidden panes: attributed notifications drain out, presentation events
///   dropped, bell latches KEPT (they are the tab badge source).
/// - stashed panes (docs/54): no badge surface exists, so notifications emit
///   attributed and bell/presentation state is consumed silently instead of
///   queueing forever.
///
/// `was_same_active` = the visible pane was also visible last frame
/// (Session's `prev_active_key` edge detector); no first-frame special case
/// lives here (Session decides it).
pub fn drain<S: std::hash::BuildHasher>(
    tabs: &mut [Tab],
    stashed: &mut HashMap<u32, StashedPane, S>,
    active_visible: (usize, u32),
    was_same_active: bool,
    fb: &mut FrameBuffer,
) {
    for (tab_idx, tab) in tabs.iter_mut().enumerate() {
        let tab_id = tab.id;
        for (pane_id, pane) in tab.panes_mut() {
            if (tab_idx, *pane_id) == active_visible {
                if pane.grid.host().bell_latched() {
                    if was_same_active {
                        fb.write_str("\x07");
                    }
                    pane.grid.host_mut().take_bell_latch();
                }
                continue;
            }
            let label = attention_label(tab_id, pane);
            for event in pane.grid.host_mut().drain_events() {
                if let HostEvent::Notification { title, msg } = event {
                    fb.write_str(&attention_seq(&label, &title, &msg));
                }
            }
        }
    }

    for (&s_id, stashed_pane) in stashed.iter_mut() {
        let base = {
            let raw = stashed_pane.pane.grid.host().title();
            if raw.is_empty() {
                stashed_pane
                    .pane
                    .pty
                    .process_name()
                    .unwrap_or_else(|| "pane".to_string())
            } else {
                raw.to_string()
            }
        };
        let label = format!("stashed #{s_id} · {base}");
        for event in stashed_pane.pane.grid.host_mut().drain_events() {
            if let HostEvent::Notification { title, msg } = event {
                fb.write_str(&attention_seq(&label, &title, &msg));
            }
        }
        stashed_pane.pane.grid.host_mut().take_bell_latch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_seq_sanitizes_escapes_and_semicolons() {
        // Title: control bytes AND ';' are stripped (terminator break-out
        // defense); message: control bytes stripped only.
        let seq = attention_seq(
            "tab 1 · shell",
            "evil\x1b[2;3H;\x07title",
            "bo\x07dy\x1bmsg",
        );
        assert!(seq.starts_with("\x1b]777;notify;"));
        assert!(seq.ends_with('\x07'));
        let inner = &seq["\x1b]777;notify;".len()..seq.len() - 1];
        let (title, msg) = inner.split_once(';').unwrap();
        assert!(!title.contains(';'), "title must not contain ';'");
        assert!(
            title.chars().all(|c| !c.is_control()),
            "title must be control-free"
        );
        assert!(msg.chars().all(|c| !c.is_control()));
        // Ordinary text survives.
        assert!(title.contains("evil"));
        assert!(title.contains("title"));
        assert!(msg.contains("bo"));
        assert!(msg.contains("dy"));
        assert!(msg.contains("msg"));
    }

    #[test]
    fn attention_seq_title_falls_back_to_label() {
        let seq = attention_seq("tab 2 · zsh", "", "hi");
        let inner = &seq["\x1b]777;notify;".len()..seq.len() - 1];
        let (title, msg) = inner.split_once(';').unwrap();
        assert_eq!(title, "tab 2 · zsh");
        assert_eq!(msg, "hi");
    }
}
