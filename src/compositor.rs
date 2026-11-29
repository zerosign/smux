use crate::bsp::{BspArena, BspNode, NodeId, NULL_NODE, Rect, SplitAxis};
use crate::cell::TerminalCell;
use crate::damage::DamageTracker;

#[derive(Debug, Clone)]
pub struct Viewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub scroll_offset: usize,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub damage: DamageTracker,
}

impl Viewport {
    pub fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        let mut damage = DamageTracker::new();
        damage.mark_all(height as usize);
        Self {
            x,
            y,
            width,
            height,
            scroll_offset: 0,
            cursor_col: 0,
            cursor_row: 0,
            damage,
        }
    }

    #[inline(always)]
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.width.max(1), self.height.max(1))
    }

    #[inline(always)]
    pub fn set_rect(&mut self, rect: Rect) {
        self.x = rect.x;
        self.y = rect.y;
        self.width = rect.width;
        self.height = rect.height;
        self.damage.mark_all(rect.height as usize);
    }

    #[inline(always)]
    pub fn sync_cursor(&mut self, pos: crate::bsp::GridPos) {
        self.cursor_col = pos.col as u16;
        self.cursor_row = pos.row as u16;
    }
}

pub struct Compositor {
    pub front: Vec<TerminalCell>,
    pub back: Vec<TerminalCell>,
    pub cols: usize,
    pub rows: usize,
    pub damage: DamageTracker,
}

impl Compositor {
    pub fn new(cols: usize, rows: usize) -> Self {
        let size = cols * rows;
        let mut damage = DamageTracker::new();
        damage.mark_all(rows);

        Self {
            front: vec![TerminalCell::default(); size],
            back: vec![TerminalCell::SENTINEL; size],
            cols,
            rows,
            damage,
        }
    }

    #[inline(always)]
    pub fn front_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.front[start..start + self.cols]
    }

    #[inline(always)]
    pub fn front_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.front[start..start + self.cols]
    }

    #[inline(always)]
    pub fn back_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.back[start..start + self.cols]
    }

    #[inline(always)]
    pub fn back_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.back[start..start + self.cols]
    }

    pub fn draw_split_dividers(&mut self, bsp: &BspArena, active_pane_id: u32, theme: &crate::theme::Theme) {
        if bsp.root == NULL_NODE {
            return;
        }
        self.draw_split_node(bsp, bsp.root, active_pane_id, theme);
    }

    fn draw_split_node(&mut self, bsp: &BspArena, node_id: NodeId, active_pane_id: u32, theme: &crate::theme::Theme) {
        if node_id >= bsp.nodes.len() {
            return;
        }
        match &bsp.nodes[node_id] {
            BspNode::Empty | BspNode::Leaf { .. } => {}
            BspNode::Split {
                axis,
                left,
                right,
                rect,
                ..
            } => {
                let left_id = *left;
                let right_id = *right;
                let split_axis = *axis;
                let split_rect = *rect;

                let left_rect = bsp.nodes[left_id].rect();
                let is_active = bsp.contains_pane(left_id, active_pane_id)
                    || bsp.contains_pane(right_id, active_pane_id);
                let fg = if is_active {
                    theme.border_active
                } else {
                    theme.border_inactive
                };
                let bg = 0x00000000;

                let screen_cols = self.cols;
                let screen_rows = self.rows;

                match split_axis {
                    SplitAxis::Vertical => {
                        let col = (left_rect.x + left_rect.width) as usize;
                        let y_start = split_rect.y as usize;
                        let y_end = (split_rect.y + split_rect.height) as usize;
                        if col < screen_cols {
                            for r in y_start..y_end.min(screen_rows) {
                                let row = self.front_row_mut(r);
                                let current_ch = row[col].codepoint;
                                let ch = if current_ch == '─' as u32 {
                                    '┼'
                                } else {
                                    '│'
                                };
                                row[col] = TerminalCell::new(ch, fg, bg);
                                self.damage.mark_row(r);
                            }
                        }
                    }
                    SplitAxis::Horizontal => {
                        let row_idx = (left_rect.y + left_rect.height) as usize;
                        let x_start = split_rect.x as usize;
                        let x_end = (split_rect.x + split_rect.width) as usize;
                        if row_idx < screen_rows {
                            let end_col = x_end.min(screen_cols);
                            let row = self.front_row_mut(row_idx);
                            for c in x_start..end_col {
                                let current_ch = row[c].codepoint;
                                let ch = if current_ch == '│' as u32 {
                                    '┼'
                                } else {
                                    '─'
                                };
                                row[c] = TerminalCell::new(ch, fg, bg);
                            }
                            self.damage.mark_row(row_idx);
                        }
                    }
                }

                self.draw_split_node(bsp, left_id, active_pane_id, theme);
                self.draw_split_node(bsp, right_id, active_pane_id, theme);
            }
        }
    }
}
