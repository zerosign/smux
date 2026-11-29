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
        let max_entry_len = self.entries.iter().map(|e| e.display_len()).max().unwrap_or(30);
        let desired_w = (max_entry_len.max(header_len) + 4).min(screen_cols.saturating_sub(2));
        let box_w = desired_w.max(header_len + 4);

        let max_content_h = screen_rows.saturating_sub(4);
        let content_h = self.entries.len().min(max_content_h).max(1);
        let box_h = content_h + 2;

        let box_x = (screen_cols.saturating_sub(box_w)) / 2;
        let box_y = (screen_rows.saturating_sub(box_h)) / 2;

        self.box_x = box_x;
        self.box_y = box_y;
        self.box_w = box_w;
        self.box_h = box_h;

        // Keep selection inside visible scroll window
        if self.selected_idx < self.scroll_offset {
            self.scroll_offset = self.selected_idx;
        }
        if self.selected_idx >= self.scroll_offset + content_h {
            self.scroll_offset = self.selected_idx.saturating_sub(content_h - 1);
        }

        let border_fg = theme.overlay_border;
        let border_bg = theme.overlay_bg;
        let inner_bg = theme.overlay_inner_bg;
        let select_bg = theme.overlay_selected_bg;

        // 1. Draw Top Border: ┌─ Windows, Panes & Stash [j/k: Move | Enter: Select/Restore | Esc: Exit] ─...─┐
        let top_row = compositor.front_row_mut(box_y);
        for c in box_x..(box_x + box_w).min(screen_cols) {
            top_row[c] = TerminalCell::new('─', border_fg, border_bg);
        }
        top_row[box_x] = TerminalCell::new('┌', border_fg, border_bg);
        if box_x + box_w - 1 < screen_cols {
            top_row[box_x + box_w - 1] = TerminalCell::new('┐', border_fg, border_bg);
        }

        let mut curr_col = box_x + 2;

        for ch in title_prefix.chars() {
            if curr_col < box_x + box_w - 1 && curr_col < screen_cols {
                let mut cell = TerminalCell::new(ch, theme.overlay_title, border_bg);
                cell.attr = crate::pen::attr::BOLD; // bold
                top_row[curr_col] = cell;
                curr_col += 1;
            }
        }
        for ch in shortcuts.chars() {
            if curr_col < box_x + box_w - 1 && curr_col < screen_cols {
                top_row[curr_col] = TerminalCell::new(ch, theme.overlay_shortcuts, border_bg);
                curr_col += 1;
            }
        }

        if self.scroll_offset > 0 && box_x + box_w >= 8 && box_x + box_w - 8 < screen_cols {
            let indicator = "[▲ more]";
            for (offset, ch) in indicator.chars().enumerate() {
                let c_idx = box_x + box_w - 9 + offset;
                if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                    top_row[c_idx] = TerminalCell::new(ch, theme.overlay_more_indicator, border_bg);
                }
            }
        }
        compositor.damage.mark_row(box_y);

        // 2. Draw Entry Rows
        for r in 0..content_h {
            let row_idx = box_y + 1 + r;
            if row_idx >= screen_rows {
                break;
            }
            let entry_idx = self.scroll_offset + r;
            let row_cells = compositor.front_row_mut(row_idx);

            // Left vertical border
            row_cells[box_x] = TerminalCell::new('│', border_fg, border_bg);

            if entry_idx < self.entries.len() {
                let entry = &self.entries[entry_idx];
                let is_selected = entry_idx == self.selected_idx;
                let bg = if is_selected { select_bg } else { inner_bg };

                let prefix = if is_selected { "▶ " } else { "  " };
                let mut c_idx = box_x + 1;

                // Selection indicator
                for ch in prefix.chars() {
                    if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                        let fg = if is_selected {
                            crate::pen::color::rgb(255, 255, 255)
                        } else {
                            theme.overlay_title
                        };
                        let mut cell = TerminalCell::new(ch, fg, bg);
                        if is_selected {
                            cell.attr = crate::pen::attr::BOLD;
                        }
                        row_cells[c_idx] = cell;
                        c_idx += 1;
                    }
                }

                // Title
                let title_fg = if is_selected {
                    crate::pen::color::rgb(255, 255, 255)
                } else if entry.is_stashed {
                    theme.overlay_stashed_badge
                } else if entry.depth == 0 {
                    theme.overlay_border
                } else {
                    theme.overlay_title
                };

                for ch in entry.title.chars() {
                    if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                        let mut cell = TerminalCell::new(ch, title_fg, bg);
                        if is_selected || entry.depth == 0 || entry.is_stashed {
                            cell.attr = crate::pen::attr::BOLD;
                        }
                        row_cells[c_idx] = cell;
                        c_idx += 1;
                    }
                }

                // Space separator
                if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                    row_cells[c_idx] = TerminalCell::new(' ', crate::pen::color::rgb(255, 255, 255), bg);
                    c_idx += 1;
                }

                // Detail (dimensions or parked time)
                let detail_fg = if is_selected {
                    theme.overlay_detail_selected
                } else {
                    theme.overlay_detail
                };

                for ch in entry.detail.chars() {
                    if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                        row_cells[c_idx] = TerminalCell::new(ch, detail_fg, bg);
                        c_idx += 1;
                    }
                }

                // Status Badge (Active or Stashed)
                if entry.is_active {
                    let active_str = " ● active";
                    for ch in active_str.chars() {
                        if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                            let mut cell = TerminalCell::new(ch, theme.overlay_active_badge, bg);
                            cell.attr = crate::pen::attr::BOLD;
                            row_cells[c_idx] = cell;
                            c_idx += 1;
                        }
                    }
                } else if entry.is_stashed {
                    let stashed_str = " ⚑ stashed";
                    for ch in stashed_str.chars() {
                        if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                            let mut cell = TerminalCell::new(ch, theme.overlay_stashed_badge, bg);
                            cell.attr = crate::pen::attr::BOLD;
                            row_cells[c_idx] = cell;
                            c_idx += 1;
                        }
                    }
                }

                // Fill remainder of row with background color
                while c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                    row_cells[c_idx] = TerminalCell::new(' ', crate::pen::color::rgb(255, 255, 255), bg);
                    c_idx += 1;
                }
            } else {
                for c_idx in (box_x + 1)..(box_x + box_w - 1).min(screen_cols) {
                    row_cells[c_idx] = TerminalCell::new(' ', crate::pen::color::rgb(255, 255, 255), inner_bg);
                }
            }

            // Right vertical border
            if box_x + box_w - 1 < screen_cols {
                row_cells[box_x + box_w - 1] = TerminalCell::new('│', border_fg, border_bg);
            }
            compositor.damage.mark_row(row_idx);
        }

        // 3. Draw Bottom Border: └─...─┘
        let bot_y = box_y + box_h - 1;
        if bot_y < screen_rows {
            let bot_row = compositor.front_row_mut(bot_y);
            for c in box_x..(box_x + box_w).min(screen_cols) {
                bot_row[c] = TerminalCell::new('─', border_fg, border_bg);
            }
            bot_row[box_x] = TerminalCell::new('└', border_fg, border_bg);
            if box_x + box_w - 1 < screen_cols {
                bot_row[box_x + box_w - 1] = TerminalCell::new('┘', border_fg, border_bg);
            }

            if self.scroll_offset + content_h < self.entries.len()
                && box_x + box_w >= 8
                && box_x + box_w - 8 < screen_cols
            {
                let indicator = "[▼ more]";
                for (offset, ch) in indicator.chars().enumerate() {
                    let c_idx = box_x + box_w - 9 + offset;
                    if c_idx < box_x + box_w - 1 && c_idx < screen_cols {
                        bot_row[c_idx] = TerminalCell::new(ch, theme.overlay_more_indicator, border_bg);
                    }
                }
            }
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
