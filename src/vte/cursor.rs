use crate::layout::bsp::{GridPos, GridSize};
use crate::term::cursor::{CursorShape, CursorStyle};
use crate::term::pen::Pen;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charset {
    Ascii,
    DecSpecialGraphics,
}

#[inline]
#[must_use]
pub fn map_dec_special_graphics(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'b' => '␉',
        'c' => '␌',
        'd' => '␍',
        'e' => '␊',
        'f' => '°',
        'g' => '±',
        'h' => '␤',
        'i' => '␋',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '•',
        _ => c,
    }
}

/// Active cursor coordinates, DECSCUSR style, active SGR pen, and DECSC/DECRC saved state.
pub struct CursorState {
    pos: GridPos,
    style: CursorStyle,
    pen: Pen,
    saved_pos: GridPos,
    saved_pen: Pen,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            pos: GridPos::ZERO,
            style: CursorStyle::DEFAULT,
            pen: Pen::DEFAULT,
            saved_pos: GridPos::ZERO,
            saved_pen: Pen::DEFAULT,
        }
    }
}

impl CursorState {
    #[inline]
    #[must_use]
    pub const fn pos(&self) -> GridPos {
        self.pos
    }

    #[inline]
    #[must_use]
    pub const fn col(&self) -> usize {
        self.pos.col
    }

    #[inline]
    #[must_use]
    pub const fn row(&self) -> usize {
        self.pos.row
    }

    #[inline]
    #[must_use]
    pub const fn style(&self) -> CursorStyle {
        self.style
    }

    #[inline]
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.style.visible
    }

    #[inline]
    #[must_use]
    pub const fn pen(&self) -> Pen {
        self.pen
    }

    #[inline]
    pub fn pen_mut(&mut self) -> &mut Pen {
        &mut self.pen
    }

    #[inline]
    pub fn set_col(&mut self, col: usize) {
        self.pos.col = col;
    }

    #[inline]
    pub fn set_row(&mut self, row: usize) {
        self.pos.row = row;
    }

    #[inline]
    pub fn set_pos(&mut self, pos: GridPos) {
        self.pos = pos;
    }

    #[inline]
    pub fn reset_pos(&mut self) {
        self.pos = GridPos::ZERO;
    }

    #[inline]
    pub fn set_visible(&mut self, visible: bool) {
        self.style.visible = visible;
    }

    #[inline]
    pub fn set_style(&mut self, shape: CursorShape, blink: bool) {
        self.style.shape = shape;
        self.style.deccsusr_blink = blink;
    }

    #[inline]
    pub fn advance_col(&mut self, delta: usize) {
        self.pos.col += delta;
    }

    #[inline]
    pub fn advance_row(&mut self, delta: usize) {
        self.pos.row += delta;
    }

    #[inline]
    pub fn carriage_return(&mut self) {
        self.pos.col = 0;
    }

    #[inline]
    pub fn backspace(&mut self) {
        self.pos.col = self.pos.col.saturating_sub(1);
    }

    #[inline]
    pub fn clamp_row(&mut self, height: usize) {
        if self.pos.row >= height {
            self.pos.row = height.saturating_sub(1);
        }
    }

    #[inline]
    pub fn up(&mut self, n: usize) {
        self.pos.row = self.pos.row.saturating_sub(n.max(1));
    }

    #[inline]
    pub fn down(&mut self, n: usize, last_row: usize) {
        self.pos.row = (self.pos.row + n.max(1)).min(last_row);
    }

    #[inline]
    pub fn forward(&mut self, n: usize, last_col: usize) {
        self.pos.col = (self.pos.col + n.max(1)).min(last_col);
    }

    #[inline]
    pub fn back(&mut self, n: usize, last_col: usize) {
        self.pos.col = self.pos.col.min(last_col).saturating_sub(n.max(1));
    }

    #[inline]
    pub fn tab_forward(&mut self, n: usize, last_col: usize) {
        const TAB_WIDTH: usize = 8;
        for _ in 0..n.max(1) {
            let next = ((self.pos.col / TAB_WIDTH) + 1) * TAB_WIDTH;
            self.pos.col = next.min(last_col);
        }
    }

    #[inline]
    pub fn tab_back(&mut self, n: usize) {
        const TAB_WIDTH: usize = 8;
        for _ in 0..n.max(1) {
            if self.pos.col > 0 {
                self.pos.col = ((self.pos.col - 1) / TAB_WIDTH) * TAB_WIDTH;
            }
        }
    }

    /// 1-based `(row, col)` formatted for CPR (`DSR 6n`).
    #[inline]
    #[must_use]
    pub fn cpr_coords(&self, last_col: usize) -> (usize, usize) {
        (self.pos.row + 1, self.pos.col.min(last_col) + 1)
    }

    pub fn soft_reset(&mut self) {
        // Cursor position is NOT changed by DECSTR per VT510 specification.
        self.saved_pos = GridPos::ZERO;
        self.saved_pen = Pen::DEFAULT;
        self.pen = Pen::DEFAULT;
        self.style = CursorStyle::DEFAULT;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn save(&mut self) {
        self.saved_pos = self.pos;
        self.saved_pen = self.pen;
    }

    #[inline]
    pub fn restore(&mut self, size: GridSize) {
        self.pos = size.clamp_pos(self.saved_pos);
        self.pen = self.saved_pen;
    }
}

/// Active G0/G1 character set selection (`ESC (`, `ESC )`, `SO`/`SI`).
pub struct CharsetState {
    g0: Charset,
    g1: Charset,
    active: u8,
}

impl Default for CharsetState {
    fn default() -> Self {
        Self {
            g0: Charset::Ascii,
            g1: Charset::Ascii,
            active: 0,
        }
    }
}

impl CharsetState {
    #[inline]
    #[must_use]
    pub fn is_ascii(&self) -> bool {
        if self.active == 0 {
            self.g0 == Charset::Ascii
        } else {
            self.g1 == Charset::Ascii
        }
    }

    #[inline]
    #[must_use]
    pub fn map_char(&self, c: char) -> char {
        let active_cs = if self.active == 0 { self.g0 } else { self.g1 };
        if active_cs == Charset::DecSpecialGraphics {
            map_dec_special_graphics(c)
        } else {
            c
        }
    }

    #[inline]
    pub fn set_slot_from_byte(&mut self, slot: u8, byte: u8) {
        let cs = if byte == b'0' {
            Charset::DecSpecialGraphics
        } else {
            Charset::Ascii
        };
        if slot == 0 {
            self.g0 = cs;
        } else {
            self.g1 = cs;
        }
    }

    #[inline]
    pub fn set_active(&mut self, active: u8) {
        self.active = active;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
