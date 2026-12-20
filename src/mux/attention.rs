//! Attention feature owner (docs/62, contract: docs/65).
//!
//! Owns session-level attention state and egress policy:
//! - **Ingest (stays in `vte::host::HostBridge`)**: `bell_latched`,
//!   `kitty_note`, `HostEvent::Notification`.
//! - **Derivation (this module)**: `pane` / `tabs` / `tab_badges` — single
//!   truth shared by tab-bar badges and IPC `attention` fields.
//! - **Egress (`Attention::flush`)**: active-pane watch-aware bell forwarding
//!   plus attributed `OSC 777` notifications across active, hidden, and stashed
//!   panes.

use crate::mux::osc_7501::Attention as Signal;
use crate::mux::pane::Pane;
use crate::mux::tab::Tab;
use crate::mux::workspace::Workspace;
use crate::ui::sink::FrameBuffer;
use crate::vte::host::HostEvent;

/// Session-level attention coordinator holding cross-frame watch history.
#[derive(Debug, Default)]
pub struct Attention {
    /// (`tab_idx`, `pane_id`) visible at the end of the previous rendered frame;
    /// lets `flush` distinguish "bell while watched" from "bell arrived before focus".
    prev_active_key: Option<(usize, u32)>,
}

impl Attention {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            prev_active_key: None,
        }
    }

    /// Emits attributed notifications and watch-aware bells across the active,
    /// hidden, and stashed panes for one rendered frame, then records focus history.
    pub fn flush(
        &mut self,
        workspace: &mut Workspace,
        active_notifications: Vec<(String, String)>,
        fb: &mut FrameBuffer,
    ) {
        let active_visible = (
            workspace.active_tab_idx(),
            workspace.active_tab().active_pane_id(),
        );
        // On the first frame there is no prior focus, so treat it as watched since spawn.
        let was_same_active = self.prev_active_key.is_none_or(|key| key == active_visible);

        if !active_notifications.is_empty() {
            let active_tab = workspace.active_tab();
            if let Some(pane) = active_tab.pane(active_visible.1) {
                let pane_label = label(active_tab.id, pane);
                for (title, msg) in active_notifications {
                    fb.write_str(&seq(&pane_label, &title, &msg));
                }
            }
        }

        let (tabs, stashed) = workspace.tabs_and_stashed_mut();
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
                let pane_label = label(tab_id, pane);
                for event in pane.grid.host_mut().drain_events() {
                    if let HostEvent::Notification { title, msg } = event {
                        fb.write_str(&seq(&pane_label, &title, &msg));
                    }
                }
            }
        }

        for (&s_id, stashed_pane) in stashed.iter_mut() {
            let pane_label = format!("stashed #{s_id} · {}", stashed_pane.pane.label("pane"));
            for event in stashed_pane.pane.grid.host_mut().drain_events() {
                if let HostEvent::Notification { title, msg } = event {
                    fb.write_str(&seq(&pane_label, &title, &msg));
                }
            }
            stashed_pane.pane.grid.host_mut().take_bell_latch();
        }

        self.prev_active_key = Some(active_visible);
    }
}

/// Pane attribution for host-side attention events: "tab N · <title|proc>".
#[inline]
#[must_use]
pub fn label(tab_id: u32, pane: &Pane) -> String {
    format!("tab {tab_id} · {}", pane.label("pane"))
}

/// OSC 777 emission with control/terminator sanitization so application
/// text can never break out of the notification sequence on the host.
#[must_use]
pub fn seq(label: &str, title: &str, msg: &str) -> String {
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

/// Highest attention signal for one pane: a latched bell outranks program
/// state (Bell is the top `Signal` variant, so `max()` suffices).
#[must_use]
pub fn pane(pane: &Pane) -> Option<Signal> {
    pane.grid
        .host()
        .bell_latched()
        .then_some(Signal::Bell)
        .max(
            pane.program_status()
                .most_urgent_state()
                .and_then(Signal::from_state),
        )
}

/// Per-tab attention signal derived across each tab's UNWATCHED panes.
#[must_use]
pub fn tabs(tabs: &[Tab], active_tab_idx: usize) -> Vec<Option<Signal>> {
    tabs.iter()
        .enumerate()
        .map(|(tab_idx, tab)| {
            tab.panes()
                .iter()
                .filter(|(pane_id, _)| {
                    !(tab_idx == active_tab_idx && **pane_id == tab.active_pane_id())
                })
                .filter_map(|(_, p)| pane(p))
                .max()
        })
        .collect()
}

/// Per-tab UI badge glyph derived from `tabs(...)` so UI stays decoupled from
/// protocol-level attention variants.
#[must_use]
pub fn tab_badges(all_tabs: &[Tab], active_tab_idx: usize) -> Vec<Option<char>> {
    tabs(all_tabs, active_tab_idx)
        .into_iter()
        .map(|sig| sig.map(Signal::glyph))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_sanitizes_escapes_and_semicolons() {
        // Title: control bytes AND ';' are stripped (terminator break-out
        // defense); message: control bytes stripped only.
        let out = seq(
            "tab 1 · shell",
            "evil\x1b[2;3H;\x07title",
            "bo\x07dy\x1bmsg",
        );
        assert!(out.starts_with("\x1b]777;notify;"));
        assert!(out.ends_with('\x07'));
        let inner = &out["\x1b]777;notify;".len()..out.len() - 1];
        let (title, msg) = inner.split_once(';').unwrap();
        assert!(!title.contains(';'), "title must not contain ';'");
        assert!(
            title.chars().all(|c| !c.is_control()),
            "title must be control-free"
        );
        assert!(msg.chars().all(|c| !c.is_control()));
        assert!(title.contains("evil"));
        assert!(title.contains("title"));
        assert!(msg.contains("bo"));
        assert!(msg.contains("dy"));
        assert!(msg.contains("msg"));
    }

    #[test]
    fn seq_title_falls_back_to_label() {
        let out = seq("tab 2 · zsh", "", "hi");
        let inner = &out["\x1b]777;notify;".len()..out.len() - 1];
        let (title, msg) = inner.split_once(';').unwrap();
        assert_eq!(title, "tab 2 · zsh");
        assert_eq!(msg, "hi");
    }
}
