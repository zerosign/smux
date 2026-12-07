use bytemuck::{Pod, Zeroable};

pub const FLAG_WIDE_SPACER: u8 = 1;
pub const FLAG_UL_COLOR: u8 = 2;
pub const FLAG_HYPERLINK: u8 = 4;
pub const FLAG_GRAPHEME: u8 = 8;

/// 16-byte cache-aligned `TerminalCell`.
/// Exactly 4 cells fit into a single 64-byte L1 CPU cache line.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Zeroable, Pod)]
pub struct TerminalCell {
    pub codepoint: u32,
    pub attr: u16,
    pub width: u8,
    pub flags: u8,
    pub fg_color: u32,
    pub bg_color: u32,
}

const _: () = assert!(std::mem::size_of::<TerminalCell>() == 16);
const _: () = assert!(std::mem::align_of::<TerminalCell>() == 16);

/// Decoded payload of a [`TerminalCell`]: either an inline Unicode scalar, an
/// index into the pane's grapheme-cluster pool, or an invalid/empty scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellContent {
    Empty,
    Char(char),
    GraphemePoolId(usize),
}

impl TerminalCell {
    pub const SENTINEL: Self = Self {
        codepoint: u32::MAX,
        attr: u16::MAX,
        width: 255,
        flags: 255,
        fg_color: u32::MAX,
        bg_color: u32::MAX,
    };

    pub const SPACE: Self = Self {
        codepoint: ' ' as u32,
        attr: 0,
        width: 1,
        flags: 0,
        fg_color: crate::term::pen::color::DEFAULT_FG_UI,
        bg_color: crate::term::pen::color::DEFAULT_BG,
    };

    #[must_use]
    pub fn new(codepoint: char, fg_color: u32, bg_color: u32) -> Self {
        Self {
            codepoint: codepoint as u32,
            attr: 0,
            width: 1,
            flags: 0,
            fg_color,
            bg_color,
        }
    }

    /// The right-half continuation of a wide pair. ONE definition of the
    /// wide-pair invariant: the VTE grid and every UI row writer (tab bar,
    /// popups) must produce the same spacer or the compositor's column model
    /// drifts from the host terminal's and stale cells survive redraws.
    #[inline]
    #[must_use]
    pub fn spacer_for(primary: &Self) -> Self {
        let mut spacer = Self::new(' ', primary.fg_color, primary.bg_color);
        spacer.attr = primary.attr;
        spacer.width = 0;
        spacer.flags = FLAG_WIDE_SPACER;
        spacer
    }

    #[inline]
    #[must_use]
    pub const fn is_wide_spacer(&self) -> bool {
        (self.flags & FLAG_WIDE_SPACER) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_blank(&self) -> bool {
        (self.codepoint == 0 || self.codepoint == 32) && self.flags == 0
    }

    #[inline]
    #[must_use]
    pub const fn is_grapheme_cluster(&self) -> bool {
        (self.flags & FLAG_GRAPHEME) != 0
    }

    #[inline]
    #[must_use]
    pub const fn has_ul_color(&self) -> bool {
        (self.flags & FLAG_UL_COLOR) != 0
    }

    #[inline]
    #[must_use]
    pub const fn has_hyperlink(&self) -> bool {
        (self.flags & FLAG_HYPERLINK) != 0
    }

    /// Decodes `self.codepoint` according to `FLAG_GRAPHEME` (inline `char` vs.
    /// grapheme pool index) so callers never inspect the raw bitfield directly.
    #[inline]
    #[must_use]
    pub const fn content(&self) -> CellContent {
        if self.is_grapheme_cluster() {
            CellContent::GraphemePoolId(self.codepoint as usize)
        } else if let Some(ch) = char::from_u32(self.codepoint) {
            CellContent::Char(ch)
        } else {
            CellContent::Empty
        }
    }

    #[inline]
    pub const fn set_grapheme_pool_id(&mut self, pool_id: u32) {
        self.codepoint = pool_id;
        self.flags |= FLAG_GRAPHEME;
    }
}

/// Display width of one char in CELLS (`0` combining, `2` wide/fullwidth).
/// The single width oracle: the VTE parser, the row writers, and the layout
/// measurement all call it, so "how many columns is this string?" has one
/// answer instead of a byte-length approximation.
#[inline]
#[must_use]
pub fn char_cells(c: char) -> usize {
    let cp = c as u32;
    // Fast-path 1: Standard printable 7-bit ASCII
    if (0x20..=0x7E).contains(&cp) {
        return 1;
    }
    // C1 control characters are non-printing (0 cells).
    if (0x80..=0x9F).contains(&cp) {
        return 0;
    }
    // Fast-path 2: Common width-1 blocks (Latin-1/Ext, Cyrillic letters, Box/Block, Braille)
    if (0x00A1..=0x00AC).contains(&cp)
        || (0x00AE..=0x024F).contains(&cp)
        || (0x0400..=0x0482).contains(&cp)
        || (0x048A..=0x04FF).contains(&cp)
        || (0x2500..=0x259F).contains(&cp)
        || (0x2800..=0x28FF).contains(&cp)
    {
        return 1;
    }
    // Fast-path 3: Common CJK Unified Ideographs + Hangul syllables
    if (0x4E00..=0x9FFF).contains(&cp) || (0xAC00..=0xD7A3).contains(&cp) {
        return 2;
    }
    // Fallback to unicode_width for full East Asian Width tables,
    // combining marks, emojis.
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Display width of a whole string in CELLS. Never `str::len()` (bytes) —
/// that under- or over-reserves for every non-ASCII label and is how a
/// "one column off" artifact is born.
#[inline]
#[must_use]
pub fn text_cells(text: &str) -> usize {
    text.chars().map(char_cells).sum()
}

/// Leftmost cell of the wide pair covering `col` (or `col` when standalone).
#[inline]
#[must_use]
pub fn pair_start_at(cells: &[TerminalCell], col: usize) -> usize {
    if col > 0
        && cells
            .get(col)
            .is_some_and(|c| (c.flags & FLAG_WIDE_SPACER) != 0)
    {
        col - 1
    } else {
        col
    }
}

/// Expands `[start, end)` so it never begins on a wide spacer nor ends on a
/// wide primary — selections and yank ranges must cover whole pairs. Slice
/// twin of `ScreenBuffer::pair_closed_range` (works on scrollback lines too).
#[inline]
#[must_use]
pub fn pair_closed_cols(cells: &[TerminalCell], start: usize, end: usize) -> (usize, usize) {
    let s = pair_start_at(cells, start);
    let mut e = end.min(cells.len());
    if e > s && e < cells.len() && cells[e - 1].width == 2 {
        e += 1;
    }
    (s, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cell_memory_layout() {
        assert_eq!(std::mem::size_of::<TerminalCell>(), 16);
        assert_eq!(std::mem::align_of::<TerminalCell>(), 16);
    }
}
