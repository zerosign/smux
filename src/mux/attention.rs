//! Attention feature owner (docs/62, contract: docs/65).
//!
//! Owns session-level attention state, query derivation, and egress policy:
//! - **Ingest (stays in `vte::host::HostBridge`)**: `bell_latched`,
//!   `kitty_note`, `HostEvent::Notification`.
//! - **Derivation (`Attention::pane_signal` / `tab_signals` / `tab_badges`)**:
//!   single truth shared by tab-bar badges and IPC `attention` fields.
//! - **Egress (`Attention::flush`)**: active-pane watch-aware bell forwarding
//!   plus attributed `OSC 777` notifications across active, hidden, and stashed
//!   panes.

#[cfg(feature = "attention")]
mod imp {
    use crate::config::BellMode;
    use crate::mux::osc_7501::Urgency;
    use crate::mux::pane::Pane;
    use crate::mux::tab::TabPanes;
    use crate::mux::workspace::{PaneSlot, PaneVisit, Workspace};
    use crate::ui::sink::FrameBuffer;
    use crate::vte::HostEvent;

    /// Session-level attention coordinator holding cross-frame watch history and policy.
    #[derive(Debug)]
    pub struct Attention {
        /// (`tab_idx`, `pane_id`) visible at the end of the previous rendered frame;
        /// lets `flush` distinguish "bell while watched" from "bell arrived before focus".
        prev_active_key: Option<(usize, u32)>,
        bell: BellMode,
        notifications: bool,
        osc_7501: bool,
    }

    impl Default for Attention {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Attention {
        #[inline]
        #[must_use]
        pub const fn new() -> Self {
            Self {
                prev_active_key: None,
                bell: BellMode::Watch,
                notifications: true,
                osc_7501: true,
            }
        }

        #[inline]
        pub fn set_policy(&mut self, bell: BellMode, notifications: bool, osc_7501: bool) {
            self.bell = bell;
            self.notifications = notifications;
            self.osc_7501 = osc_7501;
        }

        /// Highest urgency for one pane: a latched bell outranks program state.
        #[must_use]
        pub fn pane(&self, pane: &Pane) -> Option<Urgency> {
            let bell = (self.bell != BellMode::Off && pane.grid.host().bell_latched())
                .then_some(Urgency::Bell);
            let state = self
                .osc_7501
                .then(|| {
                    pane.program_status()
                        .most_urgent_state()
                        .and_then(Urgency::from_state)
                })
                .flatten();
            bell.max(state)
        }

        fn tab_signal_iter<'a>(
            &'a self,
            workspace: &'a Workspace,
        ) -> impl Iterator<Item = Option<Urgency>> + 'a {
            workspace.tabs().iter().map(|tab| {
                let active = workspace.is_active_tab(tab.id);
                tab.inactive_panes(active)
                    .filter_map(|p| self.pane(p))
                    .max()
            })
        }

        /// Per-tab attention urgency derived across each tab's UNWATCHED panes.
        #[must_use]
        pub fn tabs(&self, workspace: &Workspace) -> Vec<Option<Urgency>> {
            self.tab_signal_iter(workspace).collect()
        }

        /// Per-tab UI badge glyph derived from `tabs` so UI stays decoupled
        /// from protocol-level urgency variants.
        #[must_use]
        pub fn tab_badges(&self, workspace: &Workspace) -> Vec<Option<char>> {
            self.tab_signal_iter(workspace)
                .map(|sig| sig.map(Urgency::glyph))
                .collect()
        }

        /// Emits attributed notifications and watch-aware bells across active,
        /// hidden, and stashed panes for one rendered frame, then records focus history.
        pub fn flush(&mut self, workspace: &mut Workspace, fb: &mut FrameBuffer) {
            let active = workspace.active_key();
            // On the first frame there is no prior focus, so treat it as watched since spawn.
            let was_same_active = self.prev_active_key.is_none_or(|key| key == active);

            let emit = self.notifications;
            workspace.for_each_pane_mut(|slot, pane| {
                let pane_label = match slot {
                    PaneSlot::Active { tab_id } => {
                        if pane.grid.host_mut().take_bell_latch()
                            && self.bell == BellMode::Watch
                            && was_same_active
                        {
                            fb.write_str("\x07");
                        }
                        label(tab_id, pane)
                    }
                    PaneSlot::Background { tab_id } => label(tab_id, pane),
                    PaneSlot::Stashed => {
                        pane.grid.host_mut().take_bell_latch();
                        format!("stashed #{} · {}", pane.id, pane.label("pane"))
                    }
                };
                emit_notifications(&pane_label, pane, fb, emit);
            });

            self.prev_active_key = Some(active);
        }
    }

    fn emit_notifications(pane_label: &str, pane: &mut Pane, fb: &mut FrameBuffer, emit: bool) {
        for event in pane.grid.host_mut().drain_events() {
            if let HostEvent::Notification { title, msg } = event
                && emit
            {
                fb.write_str(&seq(pane_label, &title, &msg));
            }
        }
    }

    /// Pane attribution for host-side attention events: "tab N · <title|proc>".
    #[inline]
    #[must_use]
    fn label(tab_id: u32, pane: &Pane) -> String {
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

    #[cfg(all(test, feature = "attention"))]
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
}

#[cfg(feature = "attention")]
pub use imp::{Attention, seq};

#[cfg(not(feature = "attention"))]
mod noop {
    use crate::config::BellMode;
    use crate::mux::osc_7501::Urgency;
    use crate::mux::pane::Pane;
    use crate::mux::workspace::{PaneVisit, Workspace};
    use crate::ui::sink::FrameBuffer;

    /// Zero-sized no-op `Attention` owner when compiled without `attention`.
    #[derive(Debug, Default)]
    pub struct Attention;

    impl Attention {
        #[inline]
        #[must_use]
        pub const fn new() -> Self {
            Self
        }

        #[inline]
        pub fn set_policy(&mut self, _: BellMode, _: bool, _: bool) {}

        #[inline]
        #[must_use]
        pub fn pane(&self, _: &Pane) -> Option<Urgency> {
            None
        }

        #[inline]
        #[must_use]
        pub fn tabs(&self, _: &Workspace) -> Vec<Option<Urgency>> {
            Vec::new()
        }

        #[inline]
        #[must_use]
        pub fn tab_badges(&self, _: &Workspace) -> Vec<Option<char>> {
            Vec::new()
        }

        #[inline]
        pub fn flush(&mut self, workspace: &mut Workspace, _: &mut FrameBuffer) {
            workspace.for_each_pane_mut(|_, pane| {
                pane.grid.host_mut().take_bell_latch();
                let _ = pane.grid.host_mut().drain_events();
            });
        }
    }
}

#[cfg(not(feature = "attention"))]
pub use noop::Attention;
