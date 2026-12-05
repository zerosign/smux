use crate::bsp::{GridSize, Rect};
use crate::cell::TerminalCell;
use crate::compositor::{Compositor, RowCursor, Widget};
use crate::geom::ColSpan;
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

impl ChooseTreeEntry {
    pub fn display_len(&self) -> usize {
        let badge_len = if self.is_active {
            10 // " ● active"
        } else if self.is_stashed {
            11 // " ⚑ stashed"
        } else {
            0
        };
        // 2 for prefix + title + 1 space + detail + badge
        2 + self.title.chars().count() + 1 + self.detail.chars().count() + badge_len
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

    pub fn current_target(&self) -> Option<ChooseTreeTarget> {
        self.entries.get(self.selected_idx).map(|e| e.target)
    }

    pub fn target_for_tab(&self, tab_num: usize) -> Option<ChooseTreeTarget> {
        self.entries.iter().find_map(|e| {
            if let ChooseTreeTarget::Tab { tab_idx } = e.target {
                if tab_idx == tab_num {
                    return Some(e.target);
                }
            }
            None
        })
    }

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
        if self.bounds.contains(c, r)
            && r > self.bounds.y
            && r < self.bounds.bottom().saturating_sub(1)
        {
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
        let max_entry_len = self
            .entries
            .iter()
            .map(|e| e.display_len())
            .max()
            .unwrap_or(30);
        let desired_w = (max_entry_len.max(header_len) + 4).min(screen.width.saturating_sub(2));
        let box_w = desired_w.max(header_len + 4);

        let max_content_h = screen.height.saturating_sub(4);
        let content_h = self.entries.len().min(max_content_h).max(1);
        let box_h = content_h + 2;

        self.bounds = Rect::new(
            (screen.width.saturating_sub(box_w) / 2) as u16,
            (screen.height.saturating_sub(box_h) / 2) as u16,
            box_w as u16,
            box_h as u16,
        );

        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        }
        if self.selected_idx >= self.scroll_offset + content_h {
            self.scroll_offset = self.selected_idx.saturating_sub(content_h - 1);
        }
        content_h
    }

    fn draw_border_row(
        &self,
        compositor: &mut Compositor,
        row_y: usize,
        screen_cols: usize,
        left_corner: char,
        right_corner: char,
        more_indicator: Option<&str>,
        theme: &Theme,
    ) {
        let border_fg = theme.overlay_border;
        let border_bg = theme.overlay_bg;
        let box_x = self.bounds.x as usize;
        let box_w = self.bounds.width as usize;
        let right_x = box_x + box_w - 1;
        let row = compositor.front_row_mut(row_y);
        for c in box_x..(box_x + box_w).min(screen_cols) {
            row[c] = TerminalCell::new('─', border_fg, border_bg);
        }
        row[box_x] = TerminalCell::new(left_corner, border_fg, border_bg);
        if right_x < screen_cols {
            row[right_x] = TerminalCell::new(right_corner, border_fg, border_bg);
        }
        if let Some(indicator) = more_indicator
            && box_x + box_w >= 8
            && box_x + box_w - 8 < screen_cols
        {
            let mut cursor = RowCursor::new(row, ColSpan::new(box_x + box_w - 9, right_x.min(screen_cols)));
            cursor.write_str(indicator, theme.overlay_more_indicator, border_bg, false);
        }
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

        let prefix = if is_selected { "▶ " } else { "  " };
        let prefix_fg = if is_selected {
            white
        } else {
            theme.overlay_title
        };
        cursor.write_str(prefix, prefix_fg, bg, is_selected);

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
        cursor.write_str(&entry.title, title_fg, bg, title_bold);
        cursor.write_str(" ", white, bg, false);

        let detail_fg = if is_selected {
            theme.overlay_detail_selected
        } else {
            theme.overlay_detail
        };
        cursor.write_str(&entry.detail, detail_fg, bg, false);

        if entry.is_active {
            cursor.write_str(" ● active", theme.overlay_active_badge, bg, true);
        } else if entry.is_stashed {
            cursor.write_str(" ⚑ stashed", theme.overlay_stashed_badge, bg, true);
        }
        cursor.fill(bg);
    }
}

impl Widget for ChooseTreeState {
    #[inline(always)]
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
        let header_len = title_prefix.chars().count() + shortcuts.chars().count();
        let content_h = self.layout_box(screen, header_len);

        let border_fg = theme.overlay_border;
        let border_bg = theme.overlay_bg;
        let box_x = self.bounds.x as usize;
        let box_y = self.bounds.y as usize;
        let box_w = self.bounds.width as usize;
        let box_h = self.bounds.height as usize;
        let right_x = box_x + box_w - 1;
        let inner_end = right_x.min(screen.width);

        // 1. Top border + header + optional "[▲ more]"
        let top_more = (self.scroll_offset > 0).then_some("[▲ more]");
        self.draw_border_row(compositor, box_y, screen.width, '┌', '┐', top_more, theme);
        {
            let top_row = compositor.front_row_mut(box_y);
            let mut cursor = RowCursor::new(top_row, ColSpan::new(box_x + 2, inner_end));
            cursor.write_str(title_prefix, theme.overlay_title, border_bg, true);
            cursor.write_str(shortcuts, theme.overlay_shortcuts, border_bg, false);
        }
        compositor.damage.mark_row(box_y);

        // 2. Entry rows
        for r in 0..content_h {
            let row_idx = box_y + 1 + r;
            if row_idx >= screen.height {
                break;
            }
            let entry_idx = self.scroll_offset + r;
            let row_cells = compositor.front_row_mut(row_idx);
            row_cells[box_x] = TerminalCell::new('│', border_fg, border_bg);
            Self::draw_entry_row(
                row_cells,
                ColSpan::new(box_x + 1, inner_end),
                self.entries.get(entry_idx),
                entry_idx == self.selected_idx,
                theme,
            );
            if right_x < screen.width {
                row_cells[right_x] = TerminalCell::new('│', border_fg, border_bg);
            }
            compositor.damage.mark_row(row_idx);
        }

        // 3. Bottom border + optional "[▼ more]"
        let bot_y = box_y + box_h - 1;
        if bot_y < screen.height {
            let bot_more =
                (self.scroll_offset + content_h < self.entries.len()).then_some("[▼ more]");
            self.draw_border_row(compositor, bot_y, screen.width, '└', '┘', bot_more, theme);
            compositor.damage.mark_row(bot_y);
        }
    }
}

pub fn get_pane_process_name(master_fd: &OwnedFd) -> Option<String> {
    use rustix::termios::tcgetpgrp;
    if let Ok(pgrp) = tcgetpgrp(master_fd) {
        let pgrp_raw: i32 = pgrp.as_raw_pid();
        if pgrp_raw > 0 {
            if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pgrp_raw}/comm")) {
                let trimmed = comm.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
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
