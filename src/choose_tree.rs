use crate::bsp::{GridSize, Rect};
use crate::cell::TerminalCell;
use crate::compositor::{Compositor, RowCursor, Widget};
use crate::geom::{CellSize, ColSpan, Insets, cells};
use crate::theme::Theme;
use std::os::fd::OwnedFd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChooseTreeTarget {
    Tab { tab_idx: usize },
    Pane { tab_idx: usize, pane_id: u32 },
    StashedPane { pane_id: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChooseTreeEntry {
    pub target: ChooseTreeTarget,
    pub title: String,
    pub detail: String,
    pub is_active: bool,
    pub is_stashed: bool,
    pub depth: usize,
}

/// The ONE display form of an entry row (docs/65 Rule 6: State/Layout/View).
/// LAYOUT measures it, VIEW paints it — they can no longer disagree, which
/// is exactly what the old magic-numbered `display_len` allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryLine<'a> {
    pub prefix: &'static str,
    pub title: &'a str,
    pub sep: &'static str,
    pub detail: &'a str,
    pub badge: &'static str,
}

pub const PREFIX_SELECTED: &str = "▶ ";
pub const PREFIX_PLAIN: &str = "  ";
pub const SEP: &str = " ";
pub const BADGE_ACTIVE: &str = " ● active";
pub const BADGE_STASHED: &str = " ⚑ stashed";

impl EntryLine<'_> {
    /// Width in cells of the painted row (chars == cells under the
    /// narrow-presentation rule `RowCursor` itself assumes).
    #[inline]
    #[must_use]
    pub fn measure(&self) -> usize {
        crate::cell::text_cells(self.prefix)
            + crate::cell::text_cells(self.title)
            + crate::cell::text_cells(self.sep)
            + crate::cell::text_cells(self.detail)
            + crate::cell::text_cells(self.badge)
    }
}

impl ChooseTreeEntry {
    #[must_use]
    pub fn line(&self, is_selected: bool) -> EntryLine<'_> {
        EntryLine {
            prefix: if is_selected { PREFIX_SELECTED } else { PREFIX_PLAIN },
            title: &self.title,
            sep: SEP,
            detail: &self.detail,
            badge: if self.is_active {
                BADGE_ACTIVE
            } else if self.is_stashed {
                BADGE_STASHED
            } else {
                ""
            },
        }
    }

    /// Layout-side width. Selection-invariant by construction: both prefix
    /// forms are 2 cells and the badge depends only on flags.
    #[must_use]
    pub fn display_len(&self) -> usize {
        self.line(false).measure()
    }
}

#[derive(Debug, Clone)]
pub struct ChooseTreeState {
    pub selected_idx: usize,
    pub scroll_offset: usize,
    pub entries: Vec<ChooseTreeEntry>,
    pub bounds: Rect,
}

/// Outcome of feeding a stdin chunk to the open choose-tree. The routing
/// itself lives with the feature (docs/65: one owner per feature); `main.rs`
/// keeps only the side-effects that belong to the Session.
#[derive(Debug, PartialEq, Eq)]
pub enum TreeInput {
    /// Selection moved — host must re-render.
    Render,
    /// Apply this target (Enter / numeric quick-select).
    Select(ChooseTreeTarget),
    /// Close the menu (Esc / q / Q / Ctrl-C, or Enter on an empty list).
    Close,
    /// Uninteresting keystroke: swallowed, menu stays open.
    Swallow,
}

impl ChooseTreeState {
    /// Complete input routing for the choose-tree modal.
    pub fn handle_input(&mut self, bytes: &[u8]) -> TreeInput {
        match bytes {
            // Navigate Up: Up arrow or k / K
            b"\x1b[A" | b"k" | b"K" => {
                self.move_up();
                TreeInput::Render
            }
            // Navigate Down: Down arrow or j / J
            b"\x1b[B" | b"j" | b"J" => {
                self.move_down();
                TreeInput::Render
            }
            // Jump to top: g or Home
            b"g" | b"\x1b[H" => {
                self.move_top();
                TreeInput::Render
            }
            // Jump to bottom: G or End
            b"G" | b"\x1b[F" => {
                self.move_bottom();
                TreeInput::Render
            }
            // Select: Enter
            b"\r" | b"\n" => match self.current_target() {
                Some(target) => TreeInput::Select(target),
                None => TreeInput::Close,
            },
            // Exit without selection: Esc, q, Q, Ctrl+C
            b"\x1b" | b"q" | b"Q" | b"\x03" => TreeInput::Close,
            // Quick numeric select: 0..=9
            [b'0'..=b'9'] => match self.target_for_tab((bytes[0] - b'0') as usize) {
                Some(target) => TreeInput::Select(target),
                None => TreeInput::Swallow,
            },
            _ => TreeInput::Swallow,
        }
    }
}

impl ChooseTreeState {
    #[must_use]
    pub fn new(entries: Vec<ChooseTreeEntry>, initial_selected: usize) -> Self {
        let selected_idx = initial_selected.min(entries.len().saturating_sub(1));
        Self {
            selected_idx,
            scroll_offset: 0,
            entries,
            bounds: Rect::new(0, 0, 0, 0),
        }
    }

    pub fn move_up(&mut self) {
        if self.selected_idx > 0 {
            self.selected_idx -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.selected_idx + 1 < self.entries.len() {
            self.selected_idx += 1;
        }
    }

    pub fn move_top(&mut self) {
        self.selected_idx = 0;
    }

    pub fn move_bottom(&mut self) {
        if !self.entries.is_empty() {
            self.selected_idx = self.entries.len() - 1;
        }
    }

    #[must_use]
    pub fn current_target(&self) -> Option<ChooseTreeTarget> {
        self.entries.get(self.selected_idx).map(|e| e.target)
    }

    #[must_use]
    pub fn target_for_tab(&self, tab_num: usize) -> Option<ChooseTreeTarget> {
        self.entries.iter().find_map(|e| {
            if let ChooseTreeTarget::Tab { tab_idx } = e.target
                && tab_idx == tab_num {
                    return Some(e.target);
                }
            None
        })
    }

    #[must_use]
    pub fn is_inside_box(&self, col_1based: u16, row_1based: u16) -> bool {
        self.bounds
            .contains(col_1based.saturating_sub(1), row_1based.saturating_sub(1))
    }

    pub fn handle_mouse_click(
        &mut self,
        col_1based: u16,
        row_1based: u16,
    ) -> Option<ChooseTreeTarget> {
        let c = col_1based.saturating_sub(1);
        let r = row_1based.saturating_sub(1);
        // Flat panel (docs/65 UI pass): entry rows span `bounds.y + 1 ..
        // bottom()` — the old bottom border row no longer exists, so it must
        // NOT be reserved out of the click zone (the header row at
        // bounds.y is the old top border and stays excluded).
        if self.bounds.contains(c, r) && r > self.bounds.y && r < self.bounds.bottom() {
            let row_offset = (r - (self.bounds.y + 1)) as usize;
            let target_idx = self.scroll_offset + row_offset;
            if target_idx < self.entries.len() {
                self.selected_idx = target_idx;
                return Some(self.entries[target_idx].target);
            }
        }
        None
    }
}

impl ChooseTreeState {
    fn layout_box(&mut self, screen: GridSize, header_len: usize) -> usize {
        // LAYOUT (docs/65): measure via the VIEW's content format, size via
        // shared CellSize algebra, place via Rect::centered_in — the same
        // primitives the tab bar and future popups compose.
        let content_cols = self
            .entries
            .iter()
            .map(|e| CellSize::new(e.display_len(), 1))
            .fold(CellSize::new(header_len, 1), super::geom::CellSize::max)
            .cols;
        let chrome = 2; // one space of gap each side (flat panel, no border glyphs)
        let box_w = CellSize::new(content_cols, 1)
            .padded(chrome, 0)
            .fit_within(CellSize::new(screen.width.saturating_sub(2), usize::MAX))
            .cols
            .max(header_len + chrome);

        let content_h = self
            .entries
            .len()
            .min(screen.height.saturating_sub(2))
            .max(1);
        self.bounds = Rect::centered_in(screen, CellSize::new(box_w, content_h + 1));

        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        }
        if self.selected_idx >= self.scroll_offset + content_h {
            self.scroll_offset = self.selected_idx.saturating_sub(content_h - 1);
        }
        content_h
    }

 fn draw_entry_row(
        row_cells: &mut [TerminalCell],
        span: ColSpan,
        entry: Option<&ChooseTreeEntry>,
        is_selected: bool,
        theme: &Theme,
    ) {
        let mut cursor = RowCursor::new(row_cells, span);
        let Some(entry) = entry else {
            cursor.fill(theme.overlay_inner_bg);
            return;
        };

        let bg = if is_selected {
            theme.overlay_selected_bg
        } else {
            theme.overlay_inner_bg
        };
        let white = crate::pen::color::rgb(255, 255, 255);

        let line = entry.line(is_selected); // THE same format layout measured
        let prefix_fg = if is_selected {
            white
        } else {
            theme.overlay_title
        };
        cursor.write_str(line.prefix, prefix_fg, bg, is_selected);

        let title_fg = if is_selected {
            white
        } else if entry.is_stashed {
            theme.overlay_stashed_badge
        } else if entry.depth == 0 {
            theme.overlay_border
        } else {
            theme.overlay_title
        };
        let title_bold = is_selected || entry.depth == 0 || entry.is_stashed;
        cursor.write_str(line.title, title_fg, bg, title_bold);
        cursor.write_str(line.sep, white, bg, false);

        let detail_fg = if is_selected {
            theme.overlay_detail_selected
        } else {
            theme.overlay_detail
        };
        cursor.write_str(line.detail, detail_fg, bg, false);

        if entry.is_active {
            cursor.write_str(line.badge, theme.overlay_active_badge, bg, true);
        } else if entry.is_stashed {
            cursor.write_str(line.badge, theme.overlay_stashed_badge, bg, true);
        }
        cursor.fill(bg);
    }
}

impl Widget for ChooseTreeState {
    #[inline]
    fn bounds(&self) -> Rect {
        self.bounds
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &Theme) {
        let screen = compositor.size();
        if screen.width < 20 || screen.height < 5 || self.entries.is_empty() {
            return;
        }

        let title_prefix = " Windows, Panes & Stash ";
        let shortcuts = "[j/k: Move | Enter: Select/Restore | Esc: Exit]";
        let header_len = crate::cell::text_cells(title_prefix) + crate::cell::text_cells(shortcuts);
        let content_h = self.layout_box(screen, header_len);

        // Flat panel pass (docs/65 UI decision: "flat + gap, keep resize"):
        // one background fill for the whole bounds, zero box glyphs anywhere.
        // The inner padding is a box-model inset, not `x + 1 .. right - 1`.
        let panel_bg = theme.overlay_inner_bg;
        let panel = self
            .bounds
            .clip(Rect::new(0, 0, cells(screen.width), cells(screen.height)));
        let pad = Insets::symmetric(0, 1);
        let inner = panel.inset(pad);

        for r in panel.y as usize..panel.bottom() as usize {
            let row = compositor.front_row_mut(r);
            RowCursor::new(row, panel.content_span()).fill(panel_bg);
            compositor.damage.mark_row(r);
        }

        // Header line: title, shortcuts, and right-aligned scroll hints.
        let more_up = self.scroll_offset > 0;
        let more_down = self.scroll_offset + content_h < self.entries.len();
        let hint: &str = match (more_up, more_down) {
            (true, true) => "[▲▼ more]",
            (true, false) => "[▲ more]",
            (false, true) => "[▼ more]",
            (false, false) => "",
        };
        {
            let top = compositor.front_row_mut(panel.y as usize);
            let mut cursor = RowCursor::new(top, inner.content_span());
            cursor.write_str(title_prefix, theme.overlay_title, panel_bg, true);
            cursor.write_str(shortcuts, theme.overlay_shortcuts, panel_bg, false);
            if !hint.is_empty() {
                let hint_start = inner
                    .right()
                    .saturating_sub(cells(crate::cell::text_cells(hint)) + 1)
                    .max(inner.x);
                RowCursor::new(top, ColSpan::new(hint_start as usize, inner.right() as usize))
                    .write_str(hint, theme.overlay_border, panel_bg, true);
            }
        }

        // Entry rows (row indexing box_y + 1 + r is unchanged: the header
        // occupies the old border row, so mouse click mapping stays valid).
        for r in 0..content_h {
            let row_idx = panel.y as usize + 1 + r;
            if row_idx >= screen.height {
                break;
            }
            let entry_idx = self.scroll_offset + r;
            let row_cells = compositor.front_row_mut(row_idx);
            Self::draw_entry_row(
                row_cells,
                inner.content_span(),
                self.entries.get(entry_idx),
                entry_idx == self.selected_idx,
                theme,
            );
            compositor.damage.mark_row(row_idx);
        }
    }
}

#[must_use]
pub fn get_pane_process_name(master_fd: &OwnedFd) -> Option<String> {
    use rustix::termios::tcgetpgrp;
    if let Ok(pgrp) = tcgetpgrp(master_fd) {
        let pgrp_raw: i32 = pgrp.as_raw_pid();
        if pgrp_raw > 0
            && let Ok(comm) = std::fs::read_to_string(format!("/proc/{pgrp_raw}/comm")) {
                let trimmed = comm.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_choose_tree_navigation_and_clamping() {
        let entries = vec![
            ChooseTreeEntry {
                target: ChooseTreeTarget::Tab { tab_idx: 0 },
                title: "Tab #1".into(),
                detail: "[1 pane]".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            ChooseTreeEntry {
                target: ChooseTreeTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[120x40]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
            ChooseTreeEntry {
                target: ChooseTreeTarget::StashedPane { pane_id: 2 },
                title: "Pane #2 (antigravity)".into(),
                detail: "[stashed]".into(),
                is_active: false,
                is_stashed: true,
                depth: 1,
            },
        ];

        let mut state = ChooseTreeState::new(entries, 0);
        assert_eq!(state.selected_idx, 0);

        state.move_down();
        assert_eq!(state.selected_idx, 1);
        assert_eq!(
            state.current_target(),
            Some(ChooseTreeTarget::Pane {
                tab_idx: 0,
                pane_id: 1
            })
        );

        state.move_down();
        assert_eq!(state.selected_idx, 2);
        assert_eq!(
            state.current_target(),
            Some(ChooseTreeTarget::StashedPane { pane_id: 2 })
        );

        state.move_bottom();
        assert_eq!(state.selected_idx, 2);

        state.move_top();
        assert_eq!(state.selected_idx, 0);
    }

    #[test]
    fn mouse_click_maps_last_entry_row_of_flat_panel() {
        let entries = vec![
            ChooseTreeEntry {
                target: ChooseTreeTarget::Tab { tab_idx: 0 },
                title: "#1".into(),
                detail: "zsh".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            ChooseTreeEntry {
                target: ChooseTreeTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[80x24]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
        ];
        let mut s = ChooseTreeState::new(entries.clone(), 0);
        let content_h = s.layout_box(
            crate::bsp::GridSize::new(80, 24),
            "Windows, Panes & Stash".chars().count(),
        );
        assert_eq!(content_h, 2);
        // Last entry row sits at bounds.bottom() - 1 (was the border row).
        let last_row = s.bounds.bottom() - 1;
        let target = s.handle_mouse_click(s.bounds.x + 1, last_row + 1);
        assert_eq!(target, Some(entries[1].target));
        assert_eq!(s.selected_idx, 1);
        // Header row (old top border) selects nothing.
        assert_eq!(s.handle_mouse_click(s.bounds.x + 1, s.bounds.y + 1), None);
    }

    #[test]
    fn display_len_measures_the_painted_line_exactly() {
        let e = ChooseTreeEntry {
            target: ChooseTreeTarget::Pane {
                tab_idx: 0,
                pane_id: 1,
            },
            title: "Pane #1".into(),
            detail: "[80x24]".into(),
            is_active: true,
            is_stashed: false,
            depth: 1,
        };
        // "  " + "Pane #1" + " " + "[80x24]" + " ● active" = 2+7+1+7+9 = 26
        // (old magic constants would have said 10 for the badge — one cell
        //  of padding that no longer exists now that layout measures THE
        //  format the view writes).
        assert_eq!(e.display_len(), 26);
        // Selection-invariant: both prefix forms are two cells.
        assert_eq!(e.line(true).measure(), e.line(false).measure());
        // The badge string is THE shared constant the view writes.
        assert_eq!(e.line(false).badge, BADGE_ACTIVE);
        let plain = ChooseTreeEntry {
            title: "t".into(),
            detail: "d".into(),
            is_active: false,
            is_stashed: false,
            ..e.clone()
        };
        assert_eq!(plain.display_len(), 2 + 1 + 1 + 1);
        assert_eq!(plain.line(false).badge, "");
    }

    #[test]
    fn test_handle_input_routing() {
        let entries = vec![
            ChooseTreeEntry {
                target: ChooseTreeTarget::Tab { tab_idx: 0 },
                title: "#1".into(),
                detail: "zsh".into(),
                is_active: true,
                is_stashed: false,
                depth: 0,
            },
            ChooseTreeEntry {
                target: ChooseTreeTarget::Pane {
                    tab_idx: 0,
                    pane_id: 1,
                },
                title: "Pane #1".into(),
                detail: "[80x24]".into(),
                is_active: true,
                is_stashed: false,
                depth: 1,
            },
        ];
        let mut s = ChooseTreeState::new(entries, 0);

        // Navigation -> Render, and moves the selection.
        assert_eq!(s.handle_input(b"j"), TreeInput::Render);
        assert_eq!(s.selected_idx, 1);
        assert_eq!(s.handle_input(b"\x1b[A"), TreeInput::Render);
        assert_eq!(s.selected_idx, 0);
        assert_eq!(s.handle_input(b"G"), TreeInput::Render);
        assert_eq!(s.selected_idx, 1);

        // Enter selects the current target.
        assert_eq!(
            s.handle_input(b"\r"),
            TreeInput::Select(ChooseTreeTarget::Pane {
                tab_idx: 0,
                pane_id: 1
            })
        );

        // Numeric quick-select maps to a tab; out-of-range digits are swallowed.
        assert_eq!(
            s.handle_input(b"0"),
            TreeInput::Select(ChooseTreeTarget::Tab { tab_idx: 0 })
        );
        assert_eq!(s.handle_input(b"7"), TreeInput::Swallow);

        // Exits.
        assert_eq!(s.handle_input(b"q"), TreeInput::Close);
        assert_eq!(s.handle_input(b"\x03"), TreeInput::Close);
        assert_eq!(s.handle_input(b"\x1b"), TreeInput::Close);
        // Anything else is swallowed while the menu is open.
        assert_eq!(s.handle_input(b"hello"), TreeInput::Swallow);
    }
}
