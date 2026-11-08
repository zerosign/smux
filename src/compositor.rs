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
            back: vec![TerminalCell::default(); size],
            cols,
            rows,
            damage,
        }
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

    pub fn draw_box_border(&mut self, x: u16, y: u16, width: u16, height: u16, is_active: bool) {
        let x0 = x as usize;
        let y0 = y as usize;
        let w = width as usize;
        let h = height as usize;

        if w < 2 || h < 2 || x0 + w > self.cols || y0 + h > self.rows {
            return;
        }

        // Active pane gets clean bright green border (tmux style), inactive gets muted dark gray
        let fg = if is_active {
            0x50FA7BFF
        } else {
            0x555555FF
        };
        let bg = 0x00000000;

        // Top border
        let top_row = self.front_row_mut(y0);
        top_row[x0] = TerminalCell::new('┌', fg, bg);
        for col in x0 + 1..x0 + w - 1 {
            top_row[col] = TerminalCell::new('─', fg, bg);
        }
        top_row[x0 + w - 1] = TerminalCell::new('┐', fg, bg);
        self.damage.mark_row(y0);

        // Sides
        for row in y0 + 1..y0 + h - 1 {
            let r = self.front_row_mut(row);
            r[x0] = TerminalCell::new('│', fg, bg);
            r[x0 + w - 1] = TerminalCell::new('│', fg, bg);
            self.damage.mark_row(row);
        }

        // Bottom border
        let bottom_row = self.front_row_mut(y0 + h - 1);
        bottom_row[x0] = TerminalCell::new('└', fg, bg);
        for col in x0 + 1..x0 + w - 1 {
            bottom_row[col] = TerminalCell::new('─', fg, bg);
        }
        bottom_row[x0 + w - 1] = TerminalCell::new('┘', fg, bg);
        self.damage.mark_row(y0 + h - 1);
    }
}
