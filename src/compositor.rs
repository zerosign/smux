use crate::bsp::{BspArena, BspNode, GridSize, NULL_NODE, NodeId, Rect, SplitAxis};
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
    sixel_active: bool,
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
            sixel_active: false,
        }
    }

    #[inline(always)]
    pub fn mark_sixel_active(&mut self) {
        self.sixel_active = true;
    }

    /// Invalidates the outer-terminal backing buffer if Sixel pixels are active,
    /// forcing blank cells to overwrite leftover Sixel graphics on the next diff.
    #[inline(always)]
    pub fn invalidate_sixel(&mut self) {
        if self.sixel_active {
            self.back.fill(TerminalCell::SENTINEL);
            self.sixel_active = false;
        }
    }

    /// Surgical sibling of `invalidate_sixel` (docs/63): marks one screen rect
    /// as "host content unknown" so the next diff re-emits those cells even if
    /// the grid thinks they are unchanged — how forwarded Sixel pixels get
    /// deleted when an app overwrites the area with the same blanks it had
    /// before the image was drawn.
    pub fn force_reemit(&mut self, rect: Rect) {
        let last_row = rect.bottom().min(self.rows as u16);
        for r in (rect.y as usize).min(self.rows)..last_row as usize {
            let row = &mut self.back[r * self.cols..(r + 1) * self.cols];
            let c0 = (rect.x as usize).min(self.cols);
            let c1 = (rect.right() as usize).min(self.cols);
            if c0 < c1 {
                row[c0..c1].fill(TerminalCell::SENTINEL);
            }
        }
    }

    #[inline(always)]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.cols, self.rows)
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

    pub fn draw_split_dividers(
        &mut self,
        bsp: &BspArena,
        active_pane_id: u32,
        theme: &crate::theme::Theme,
    ) {
        if bsp.root == NULL_NODE {
            return;
        }
        self.draw_split_node(bsp, bsp.root, active_pane_id, theme);
    }

    fn draw_split_node(
        &mut self,
        bsp: &BspArena,
        node_id: NodeId,
        active_pane_id: u32,
        theme: &crate::theme::Theme,
    ) {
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

                #[inline(always)]
                fn put_divider_cell(
                    row: &mut [TerminalCell],
                    col: usize,
                    glyph: char,
                    cross_with: char,
                    fg: u32,
                    bg: u32,
                ) {
                    let ch = if row[col].codepoint == cross_with as u32 {
                        '┼'
                    } else {
                        glyph
                    };
                    row[col] = TerminalCell::new(ch, fg, bg);
                }

                match split_axis {
                    SplitAxis::Vertical => {
                        let col = left_rect.right() as usize;
                        let y_start = split_rect.y as usize;
                        let y_end = (split_rect.bottom() as usize).min(screen_rows);
                        if col < screen_cols {
                            for r in y_start..y_end {
                                put_divider_cell(self.front_row_mut(r), col, '│', '─', fg, bg);
                                self.damage.mark_row(r);
                            }
                        }
                    }
                    SplitAxis::Horizontal => {
                        let row_idx = left_rect.bottom() as usize;
                        let x_start = split_rect.x as usize;
                        let x_end = (split_rect.right() as usize).min(screen_cols);
                        if row_idx < screen_rows {
                            let row = self.front_row_mut(row_idx);
                            for c in x_start..x_end {
                                put_divider_cell(row, c, '─', '│', fg, bg);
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

/// Zero-overhead static-dispatch interface for UI widgets rendered onto the compositor.
pub trait Widget {
    fn bounds(&self) -> Rect;
    fn draw(&mut self, compositor: &mut Compositor, theme: &crate::theme::Theme);
}

/// Clipped horizontal cell cursor for writing styled spans inside a single compositor row.
pub struct RowCursor<'a> {
    row: &'a mut [TerminalCell],
    col: usize,
    end_col: usize,
}

impl<'a> RowCursor<'a> {
    #[inline(always)]
    pub fn new(row: &'a mut [TerminalCell], start_col: usize, end_col: usize) -> Self {
        let clamped_end = end_col.min(row.len());
        Self {
            row,
            col: start_col.min(clamped_end),
            end_col: clamped_end,
        }
    }

    #[inline]
    pub fn write_str(&mut self, text: &str, fg: u32, bg: u32, bold: bool) {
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

    #[inline]
    pub fn fill(&mut self, bg: u32) {
        let white = crate::pen::color::rgb(255, 255, 255);
        while self.col < self.end_col {
            self.row[self.col] = TerminalCell::new(' ', white, bg);
            self.col += 1;
        }
    }
}
