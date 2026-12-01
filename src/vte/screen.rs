use crate::bsp::{GridPos, GridSize};
use crate::cell::TerminalCell;
use crate::cursor::CursorStyle;
use crate::pen::Pen;
use crate::ring::Buffer;

#[inline(always)]
pub fn fast_char_width(c: char) -> usize {
    let cp = c as u32;
    // Fast-path 1: Standard printable 7-bit ASCII
    if cp >= 0x20 && cp <= 0x7E {
        return 1;
    }
    // Fast-path 2: Box Drawing & Block Elements (0x2500..=0x259F)
    if cp >= 0x2500 && cp <= 0x259F {
        return 1;
    }
    // Fast-path 3: Common CJK Unified Ideographs (0x4E00..=0x9FFF) & Hangul Syllables (0xAC00..=0xD7A3)
    if (cp >= 0x4E00 && cp <= 0x9FFF) || (cp >= 0xAC00 && cp <= 0xD7A3) {
        return 2;
    }
    // Fallback to unicode_width for full East Asian Width tables, combining marks, emojis
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charset {
    Ascii,
    DecSpecialGraphics,
}

#[inline(always)]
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

#[derive(Clone, Debug)]
pub struct SavedPrimaryGrid {
    pub cells: Vec<TerminalCell>,
    pub size: GridSize,
    pub cursor: GridPos,
}

/// Visible cell matrix, scroll region bounds, row indirection, and wide-char row tracking.
pub struct ScreenBuffer {
    pub(super) cells: Vec<TerminalCell>,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) row_map: Vec<usize>,
    pub(super) scroll_top: usize,
    pub(super) scroll_bottom: usize,
    pub(super) has_wide_chars: bool,
    pub(super) wide_row_mask: [u64; 4],
}

impl ScreenBuffer {
    pub fn new(size: GridSize) -> Self {
        Self {
            cells: vec![TerminalCell::default(); size.width * size.height],
            width: size.width,
            height: size.height,
            row_map: (0..size.height).collect(),
            scroll_top: 0,
            scroll_bottom: size.height.saturating_sub(1),
            has_wide_chars: false,
            wide_row_mask: [0; 4],
        }
    }

    #[inline(always)]
    pub fn row_start(&self, r: usize) -> usize {
        self.row_map[r] * self.width
    }

    #[inline(always)]
    pub fn reset_row_map(&mut self) {
        self.row_map.clear();
        self.row_map.extend(0..self.height);
    }

    #[inline(always)]
    pub fn row_cells(&self, r: usize) -> &[TerminalCell] {
        let start = self.row_start(r);
        &self.cells[start..start + self.width]
    }

    #[inline(always)]
    pub fn row_cells_mut(&mut self, r: usize) -> &mut [TerminalCell] {
        let start = self.row_start(r);
        &mut self.cells[start..start + self.width]
    }

    #[inline(always)]
    pub fn cell(&self, r: usize, c: usize) -> &TerminalCell {
        let start = self.row_start(r);
        &self.cells[start + c]
    }

    #[inline(always)]
    pub fn mark_row_wide(&mut self, row: usize) {
        self.has_wide_chars = true;
        if row < 256 {
            self.wide_row_mask[row / 64] |= 1 << (row % 64);
        }
    }

    #[inline(always)]
    pub fn clear_all_wide(&mut self) {
        self.has_wide_chars = false;
        self.wide_row_mask = [0; 4];
    }

    #[inline(always)]
    pub fn clear_row_wide(&mut self, row: usize) {
        if row < 256 {
            self.wide_row_mask[row / 64] &= !(1 << (row % 64));
        }
    }

    #[inline(always)]
    pub fn is_row_wide(&self, row: usize) -> bool {
        if !self.has_wide_chars {
            return false;
        }
        if row < 256 {
            (self.wide_row_mask[row / 64] & (1 << (row % 64))) != 0
        } else {
            true
        }
    }

    pub fn normalize_rows(&mut self) {
        if self.height == 0 || self.row_map.iter().enumerate().all(|(i, &p)| i == p) {
            return;
        }
        let mut sorted = vec![TerminalCell::default(); self.cells.len()];
        for (vis_r, &phys_r) in self.row_map.iter().enumerate() {
            let src = phys_r * self.width;
            let dst = vis_r * self.width;
            sorted[dst..dst + self.width].copy_from_slice(&self.cells[src..src + self.width]);
        }
        self.cells = sorted;
        self.reset_row_map();
    }

    /// Resizes a normalized cell matrix, flushing top overflow rows to `scrollback`
    /// (when provided) and blanking any 2-column wide character sliced at the right edge.
    pub(super) fn resize_matrix(
        cells: &mut Vec<TerminalCell>,
        size: &mut GridSize,
        cursor: &mut GridPos,
        new_size: GridSize,
        scrollback: Option<&mut Buffer>,
    ) -> usize {
        let old_w = size.width;
        let old_h = size.height;
        let copy_w = old_w.min(new_size.width);

        let scroll_off = if let Some(sb) = scrollback
            && new_size.height < old_h
        {
            let last_non_empty = (0..old_h)
                .rev()
                .find(|&r| {
                    cells[r * old_w..(r + 1) * old_w]
                        .iter()
                        .any(|c| c.codepoint != 0)
                })
                .unwrap_or(0);
            let active_bottom = cursor.row.max(last_non_empty).min(old_h.saturating_sub(1));
            let off = (active_bottom + 1)
                .saturating_sub(new_size.height)
                .min(old_h - new_size.height);
            for r in 0..off {
                sb.append_line(&cells[r * old_w..(r + 1) * old_w]);
            }
            off
        } else {
            0
        };

        let mut new_cells = vec![TerminalCell::default(); new_size.area()];
        let copy_h = old_h.saturating_sub(scroll_off).min(new_size.height);
        for r in 0..copy_h {
            let src_start = (r + scroll_off) * old_w;
            let dst_start = r * new_size.width;
            new_cells[dst_start..dst_start + copy_w]
                .copy_from_slice(&cells[src_start..src_start + copy_w]);
            if new_size.width < old_w && copy_w > 0 && new_cells[dst_start + copy_w - 1].width == 2
            {
                new_cells[dst_start + copy_w - 1] = TerminalCell::default();
            }
        }

        *cells = new_cells;
        *size = new_size;
        *cursor = new_size.clamp_pos(GridPos::new(
            cursor.col,
            cursor.row.saturating_sub(scroll_off),
        ));
        scroll_off
    }

    #[inline(always)]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.width, self.height)
    }

    pub fn resize(
        &mut self,
        new_size: GridSize,
        cursor: &mut GridPos,
        scrollback: Option<&mut Buffer>,
    ) -> usize {
        self.normalize_rows();
        let mut size = self.size();
        let scroll_off =
            Self::resize_matrix(&mut self.cells, &mut size, cursor, new_size, scrollback);
        self.width = size.width;
        self.height = size.height;
        self.scroll_top = 0;
        self.scroll_bottom = size.height.saturating_sub(1);
        self.reset_row_map();
        self.clear_all_wide();
        scroll_off
    }
}

/// Active cursor coordinates, DECSCUSR style, active SGR pen, and DECSC/DECRC saved state.
pub struct CursorState {
    pub(super) pos: GridPos,
    pub(super) style: CursorStyle,
    pub(super) pen: Pen,
    pub(super) saved_pos: GridPos,
    pub(super) saved_pen: Pen,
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
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline(always)]
    pub fn save(&mut self) {
        self.saved_pos = self.pos;
        self.saved_pen = self.pen;
    }

    #[inline(always)]
    pub fn restore(&mut self, size: GridSize) {
        self.pos = size.clamp_pos(self.saved_pos);
        self.pen = self.saved_pen;
    }
}

/// Active G0/G1 character set selection (`ESC (`, `ESC )`, `SO`/`SI`).
pub struct CharsetState {
    pub(super) g0: Charset,
    pub(super) g1: Charset,
    pub(super) active: u8,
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
    #[inline(always)]
    pub fn is_ascii(&self) -> bool {
        if self.active == 0 {
            self.g0 == Charset::Ascii
        } else {
            self.g1 == Charset::Ascii
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Mutually exclusive primary vs. alternate screen state (`Mode 47 / 1047 / 1049`).
/// Storing the saved primary grid inside `Alternate(Box<...>)` makes mismatched
/// `alternate_screen` flags unrepresentable and keeps `Primary` at a single pointer width.
#[derive(Default)]
pub enum ScreenMode {
    #[default]
    Primary,
    Alternate(Box<SavedPrimaryGrid>),
}

impl ScreenMode {
    #[inline(always)]
    pub fn is_alternate(&self) -> bool {
        matches!(self, Self::Alternate(_))
    }

    pub fn resize_saved(&mut self, new_size: GridSize, scrollback: &mut Buffer) {
        if let Self::Alternate(primary) = self {
            ScreenBuffer::resize_matrix(
                &mut primary.cells,
                &mut primary.size,
                &mut primary.cursor,
                new_size,
                Some(scrollback),
            );
        }
    }
}
