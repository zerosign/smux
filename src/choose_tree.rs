use std::os::fd::OwnedFd;
use crate::cell::TerminalCell;
use crate::compositor::Compositor;
use crate::theme::Theme;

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
    pub box_x: usize,
    pub box_y: usize,
    pub box_w: usize,
    pub box_h: usize,
}

impl ChooseTreeState {
    pub fn new(entries: Vec<ChooseTreeEntry>, initial_selected: usize) -> Self {
        let selected_idx = initial_selected.min(entries.len().saturating_sub(1));
        Self {
            selected_idx,
            scroll_offset: 0,
            entries,
            box_x: 0,
            box_y: 0,
            box_w: 0,
            box_h: 0,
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
        let c = col_1based.saturating_sub(1) as usize;
        let r = row_1based.saturating_sub(1) as usize;
        c >= self.box_x && c < self.box_x + self.box_w && r >= self.box_y && r < self.box_y + self.box_h
    }

    pub fn handle_mouse_click(&mut self, col_1based: u16, row_1based: u16) -> Option<ChooseTreeTarget> {
        let c = col_1based.saturating_sub(1) as usize;
        let r = row_1based.saturating_sub(1) as usize;

        if c >= self.box_x && c < self.box_x + self.box_w && r > self.box_y && r < self.box_y + self.box_h.saturating_sub(1) {
            let row_offset = r - (self.box_y + 1);
            let target_idx = self.scroll_offset + row_offset;
            if target_idx < self.entries.len() {
                self.selected_idx = target_idx;
                return Some(self.entries[target_idx].target);
            }
        }
        None
    }
}

/// Clipped horizontal cell cursor for writing styled spans inside a single row slice.
struct RowCursor<'a> {
    row: &'a mut [TerminalCell],
    col: usize,
    end_col: usize,
}

impl<'a> RowCursor<'a> {
    #[inline(always)]
    fn new(row: &'a mut [TerminalCell], start_col: usize, end_col: usize) -> Self {
        let clamped_end = end_col.min(row.len());
        Self {
            row,
            col: start_col.min(clamped_end),
            end_col: clamped_end,
        }
    }

    fn write_str(&mut self, text: &str, fg: u32, bg: u32, bold: bool) {
        for ch in text.chars() {
            if self.col >= self.end_col {
                break;
            }
            let mut cell = TerminalCell::new(ch, fg, bg);
            if bold {
                cell.attr = crate::pen::attr::BOLD;
            }
            self.row[self.col] = cell;
            self.col += 1;
        }
    }

    fn fill(&mut self, bg: u32) {
        let white = crate::pen::color::rgb(255, 255, 255);
        while self.col < self.end_col {
            self.row[self.col] = TerminalCell::new(' ', white, bg);
            self.col += 1;
        }
    }
}

impl ChooseTreeState {
    fn layout_box(&mut self, screen_cols: usize, screen_rows: usize, header_len: usize) -> usize {
        let max_entry_len = self.entries.iter().map(|e| e.display_len()).max().unwrap_or(30);
        let desired_w = (max_entry_len.max(header_len) + 4).min(screen_cols.saturating_sub(2));
        let box_w = desired_w.max(header_len + 4);

        let max_content_h = screen_rows.saturating_sub(4);
        let content_h = self.entries.len().min(max_content_h).max(1);
        let box_h = content_h + 2;

        self.box_x = screen_cols.saturating_sub(box_w) / 2;
        self.box_y = screen_rows.saturating_sub(box_h) / 2;
        self.box_w = box_w;
        self.box_h = box_h;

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
    ) -> usize {
        let border_fg = theme.overlay_border;
        let border_bg = theme.overlay_bg;
        let row = compositor.front_row_mut(row_y);
        let right_x = self.box_x + self.box_w - 1;
        for c in self.box_x..(self.box_x + self.box_w).min(screen_cols) {
            row[c] = TerminalCell::new('─', border_fg, border_bg);
        }
        row[self.box_x] = TerminalCell::new(left_corner, border_fg, border_bg);
        if right_x < screen_cols {
            row[right_x] = TerminalCell::new(right_corner, border_fg, border_bg);
        }
        if let Some(indicator) = more_indicator
            && self.box_x + self.box_w >= 8
            && self.box_x + self.box_w - 8 < screen_cols
        {
            let mut cursor = RowCursor::new(row, self.box_x + self.box_w - 9, right_x.min(screen_cols));
            cursor.write_str(indicator, theme.overlay_more_indicator, border_bg, false);
        }
        right_x.min(screen_cols)
    }

    fn draw_entry_row(
        row_cells: &mut [TerminalCell],
        start_col: usize,
        end_col: usize,
        entry: Option<&ChooseTreeEntry>,
        is_selected: bool,
        theme: &Theme,
    ) {
        let mut cursor = RowCursor::new(row_cells, start_col, end_col);
        let Some(entry) = entry else {
            cursor.fill(theme.overlay_inner_bg);
            return;
        };

        let bg = if is_selected { theme.overlay_selected_bg } else { theme.overlay_inner_bg };
        let white = crate::pen::color::rgb(255, 255, 255);

        let prefix = if is_selected { "▶ " } else { "  " };
        let prefix_fg = if is_selected { white } else { theme.overlay_title };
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

        let detail_fg = if is_selected { theme.overlay_detail_selected } else { theme.overlay_detail };
        cursor.write_str(&entry.detail, detail_fg, bg, false);

        if entry.is_active {
            cursor.write_str(" ● active", theme.overlay_active_badge, bg, true);
        } else if entry.is_stashed {
            cursor.write_str(" ⚑ stashed", theme.overlay_stashed_badge, bg, true);
        }
        cursor.fill(bg);
    }

    pub fn draw(
        &mut self,
        compositor: &mut Compositor,
        screen_cols: usize,
        screen_rows: usize,
        theme: &Theme,
    ) {
        if screen_cols < 20 || screen_rows < 5 || self.entries.is_empty() {
            return;
        }

        let title_prefix = " Windows, Panes & Stash ";
        let shortcuts = "[j/k: Move | Enter: Select/Restore | Esc: Exit]";
        let header_len = title_prefix.chars().count() + shortcuts.chars().count();
        let content_h = self.layout_box(screen_cols, screen_rows, header_len);

        let border_fg = theme.overlay_border;
        let border_bg = theme.overlay_bg;
        let right_x = self.box_x + self.box_w - 1;
        let inner_end = right_x.min(screen_cols);

        // 1. Top border + header + optional "[▲ more]"
        let top_more = (self.scroll_offset > 0).then_some("[▲ more]");
        self.draw_border_row(compositor, self.box_y, screen_cols, '┌', '┐', top_more, theme);
        {
            let top_row = compositor.front_row_mut(self.box_y);
            let mut cursor = RowCursor::new(top_row, self.box_x + 2, inner_end);
            cursor.write_str(title_prefix, theme.overlay_title, border_bg, true);
            cursor.write_str(shortcuts, theme.overlay_shortcuts, border_bg, false);
        }
        compositor.damage.mark_row(self.box_y);

        // 2. Entry rows
        for r in 0..content_h {
            let row_idx = self.box_y + 1 + r;
            if row_idx >= screen_rows {
                break;
            }
            let entry_idx = self.scroll_offset + r;
            let row_cells = compositor.front_row_mut(row_idx);
            row_cells[self.box_x] = TerminalCell::new('│', border_fg, border_bg);
            Self::draw_entry_row(
                row_cells,
                self.box_x + 1,
                inner_end,
                self.entries.get(entry_idx),
                entry_idx == self.selected_idx,
                theme,
            );
            if right_x < screen_cols {
                row_cells[right_x] = TerminalCell::new('│', border_fg, border_bg);
            }
            compositor.damage.mark_row(row_idx);
        }

        // 3. Bottom border + optional "[▼ more]"
        let bot_y = self.box_y + self.box_h - 1;
        if bot_y < screen_rows {
            let bot_more = (self.scroll_offset + content_h < self.entries.len()).then_some("[▼ more]");
            self.draw_border_row(compositor, bot_y, screen_cols, '└', '┘', bot_more, theme);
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
                target: ChooseTreeTarget::Pane { tab_idx: 0, pane_id: 1 },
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
        assert_eq!(state.current_target(), Some(ChooseTreeTarget::Pane { tab_idx: 0, pane_id: 1 }));

        state.move_down();
        assert_eq!(state.selected_idx, 2);
        assert_eq!(state.current_target(), Some(ChooseTreeTarget::StashedPane { pane_id: 2 }));

        state.move_bottom();
        assert_eq!(state.selected_idx, 2);

        state.move_top();
        assert_eq!(state.selected_idx, 0);
    }
}
