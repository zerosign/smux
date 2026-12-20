use crate::layout::bsp::{GridPos, GridSize};
use crate::layout::geom::ColSpan;
use crate::term::cell::{TerminalCell, pair_closed_cols, pair_start_at};
use crate::term::ring::Buffer;

use super::cursor::CursorState;

/// Variation Selector 16: requests emoji presentation (docs/59 §2.1).
pub const VS16: char = '\u{FE0F}';

/// Characters that carry no advance of their own but modify the preceding
/// grapheme (VS, ZWJ, emoji skin-tone modifiers). Sibling policy of
/// `fast_char_width`; callers combine this with `char_w == 0`.
#[inline]
#[must_use]
pub fn is_grapheme_extender(c: char) -> bool {
    c == '\u{200D}'
        || matches!(
            c,
            '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' | '\u{1F3FB}'..='\u{1F3FF}'
        )
}

/// Single seam for the VS16 promotion rule (docs/60 §C2, matching `tmux`
/// `variation-selector-always-wide`): a width-1 graphic cell (or an existing
/// grapheme-cluster pool cell) absorbs VS16 and becomes a wide pair.
#[inline]
#[must_use]
pub fn vs16_promotes(base: &TerminalCell) -> bool {
    base.width == 1
        && !base.is_wide_spacer()
        && (base.codepoint > 32 || base.is_grapheme_cluster())
}

/// VTE-facing name for the one width oracle in `cell.rs`.
pub use crate::term::cell::char_cells as fast_char_width;

/// Blanks a width-2 primary cell left without room for its continuation spacer
/// at the trailing edge of a row (`ICH` or `resize` horizontal shrink).
#[inline]
fn clip_trailing_wide(row: &mut [TerminalCell]) {
    if let Some(last) = row.last_mut()
        && last.width == 2
    {
        *last = TerminalCell::default();
    }
}

/// Row-scoped mutable view over a contiguous slice of `width` [`TerminalCell`]s.
/// Owns all Wide-Pair Invariants on a row so flat 2D indexing cannot drift into
/// neighboring rows or duplicate `(row, col)` vs flat-`idx` pair helpers.
struct RowMut<'a> {
    cells: &'a mut [TerminalCell],
    wide: bool,
}

impl RowMut<'_> {
    #[inline]
    fn break_pair(&mut self, col: usize) -> bool {
        let Some(&cell) = self.cells.get(col) else {
            return false;
        };
        if cell.is_wide_spacer() {
            self.cells[col] = TerminalCell::default();
            if col > 0 {
                self.cells[col - 1] = TerminalCell::default();
                return true;
            }
            return false;
        }
        if cell.width == 2 && col + 1 < self.cells.len() {
            self.cells[col + 1] = TerminalCell::default();
            return true;
        }
        false
    }

    #[inline]
    fn place_wide_pair(&mut self, col: usize, mut primary: TerminalCell) -> bool {
        if col + 1 >= self.cells.len() {
            return false;
        }
        if self.wide {
            self.break_pair(col);
            self.break_pair(col + 1);
        }
        primary.width = 2;
        let spacer = TerminalCell::spacer_for(&primary);
        self.cells[col] = primary;
        self.cells[col + 1] = spacer;
        self.wide = true;
        true
    }

    #[inline]
    fn write_cell(&mut self, col: usize, mut cell: TerminalCell, char_w: usize) -> bool {
        if char_w == 2 {
            if self.place_wide_pair(col, cell) {
                return true;
            }
            // Degenerate 1-column row: plain overwrite fallback.
            if self.wide {
                self.break_pair(col);
            }
            cell.width = 1;
            self.cells[col] = cell;
            return false;
        }
        if self.wide {
            self.break_pair(col);
        }
        cell.width = 1;
        self.cells[col] = cell;
        true
    }

    fn write_ascii(&mut self, col: usize, chunk: &[u8], template: TerminalCell) {
        let end = col + chunk.len();
        let has_wide = self.wide && {
            (col > 0 && self.cells[col].is_wide_spacer())
                || (end < self.cells.len() && self.cells[end - 1].width == 2)
                || self.cells[col..end]
                    .iter()
                    .any(|c| c.flags != 0 || c.width > 1)
        };

        if has_wide {
            for (offset, &b) in chunk.iter().enumerate() {
                let c = col + offset;
                self.break_pair(c);
                let mut cell = template;
                cell.codepoint = u32::from(b);
                self.cells[c] = cell;
            }
        } else {
            let mut cell = template;
            for (dst_cell, &b) in self.cells[col..end].iter_mut().zip(chunk) {
                cell.codepoint = u32::from(b);
                *dst_cell = cell;
            }
        }
    }

    fn erase_span(&mut self, span: ColSpan, empty: TerminalCell) -> Option<ColSpan> {
        let (start, end) = pair_closed_cols(self.cells, span.start, span.end);
        let repaired = ColSpan::new(start, end).clamp_to(self.cells.len());
        if repaired.is_empty() {
            return None;
        }
        self.cells[repaired.range()].fill(empty);
        Some(repaired)
    }

    fn delete_chars(&mut self, start_col: usize, n: usize, empty: TerminalCell) -> Option<usize> {
        let w = self.cells.len();
        let cur = pair_start_at(self.cells, start_col);
        if cur >= w {
            return None;
        }
        let mut shift = n.min(w - cur);
        if cur + shift < w && self.cells[cur + shift].is_wide_spacer() {
            shift += 1;
        }
        let count = w - cur - shift;
        if count > 0 {
            self.cells.copy_within(cur + shift..w, cur);
        }
        self.cells[cur + count..w].fill(empty);
        Some(cur)
    }

    fn insert_chars(&mut self, start_col: usize, n: usize, empty: TerminalCell) -> Option<usize> {
        let w = self.cells.len();
        let cur = pair_start_at(self.cells, start_col);
        if cur >= w {
            return None;
        }
        let shift = n.min(w - cur);
        let count = w - cur - shift;
        if count > 0 {
            self.cells.copy_within(cur..cur + count, cur + shift);
            clip_trailing_wide(self.cells);
        }
        self.cells[cur..cur + shift].fill(empty);
        Some(cur)
    }
}

/// Non-empty row slice ready to accept printable cells at `(row, col)` with `avail > 0`.
#[derive(Clone, Copy)]
pub(super) struct ReadyLine {
    row: usize,
    col: usize,
    avail: usize,
}

impl ReadyLine {
    #[inline]
    pub(super) const fn avail(self) -> usize {
        self.avail
    }
}

/// Non-empty written cell span on `row` whose post-write side effects (`extras`, `cursor`, `host`,
/// `viewport`) must be committed.
pub(super) struct WrittenSpan {
    row: usize,
    cols: ColSpan,
    anchor_col: usize,
    last_ch: Option<char>,
}

impl WrittenSpan {
    #[inline]
    pub(super) const fn row(&self) -> usize {
        self.row
    }

    #[inline]
    pub(super) const fn cols(&self) -> ColSpan {
        self.cols
    }

    #[inline]
    pub(super) const fn anchor_col(&self) -> usize {
        self.anchor_col
    }

    #[inline]
    pub(super) const fn last_ch(&self) -> Option<char> {
        self.last_ch
    }
}

#[derive(Clone, Debug)]
pub struct SavedPrimaryGrid {
    cells: Vec<TerminalCell>,
    size: GridSize,
    cursor: GridPos,
}

impl SavedPrimaryGrid {
    fn resize(&mut self, new_size: GridSize, scrollback: &mut Buffer) -> usize {
        let (cells, scroll_off) = ScreenBuffer::resize_cells(
            &self.cells,
            self.size,
            &mut self.cursor,
            new_size,
            Some(scrollback),
        );
        self.cells = cells;
        self.size = new_size;
        scroll_off
    }
}

/// Visible cell matrix, scroll region bounds, row indirection, and wide-char row tracking.
pub struct ScreenBuffer {
    cells: Vec<TerminalCell>,
    width: usize,
    height: usize,
    row_map: Vec<usize>,
    scroll_top: usize,
    scroll_bottom: usize,
    has_wide_chars: bool,
    wide_row_mask: [u64; 4],
}

impl ScreenBuffer {
    #[must_use]
    pub fn new(size: GridSize) -> Self {
        Self {
            cells: vec![TerminalCell::default(); size.area()],
            width: size.width,
            height: size.height,
            row_map: (0..size.height).collect(),
            scroll_top: 0,
            scroll_bottom: size.max_row(),
            has_wide_chars: false,
            wide_row_mask: [0; 4],
        }
    }

    #[inline]
    #[must_use]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.width, self.height)
    }

    #[inline]
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    #[inline]
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    #[inline]
    #[must_use]
    pub const fn last_col(&self) -> usize {
        self.size().max_col()
    }

    #[inline]
    #[must_use]
    pub const fn last_row(&self) -> usize {
        self.size().max_row()
    }

    #[inline]
    #[must_use]
    pub const fn scroll_top(&self) -> usize {
        self.scroll_top
    }

    #[inline]
    #[must_use]
    pub const fn scroll_bottom(&self) -> usize {
        self.scroll_bottom
    }

    #[inline]
    #[must_use]
    pub const fn scroll_region(&self) -> (usize, usize) {
        (self.scroll_top, self.scroll_bottom)
    }

    #[inline]
    #[must_use]
    pub const fn has_wide_chars(&self) -> bool {
        self.has_wide_chars
    }

    #[inline]
    #[must_use]
    pub fn phys_row(&self, row: usize) -> usize {
        self.row_map[row]
    }

    #[inline]
    #[must_use]
    pub fn row_map(&self) -> &[usize] {
        &self.row_map
    }

    #[inline]
    #[must_use]
    pub const fn clamp_col(&self, col: usize) -> usize {
        self.size().clamp_col(col)
    }

    #[inline]
    #[must_use]
    pub const fn clamp_row(&self, row: usize) -> usize {
        self.size().clamp_row(row)
    }

    /// Resolves a 1-based cursor row parameter against active DEC origin mode.
    #[inline]
    #[must_use]
    pub fn resolve_row(&self, row_1based: usize, origin_mode: bool) -> usize {
        let zero_based = row_1based.saturating_sub(1);
        if origin_mode {
            (self.scroll_top + zero_based).min(self.scroll_bottom)
        } else {
            self.clamp_row(zero_based)
        }
    }

    /// Resolves a 1-based cursor column parameter within visible columns.
    #[inline]
    #[must_use]
    pub const fn resolve_col(&self, col_1based: usize) -> usize {
        self.clamp_col(col_1based.saturating_sub(1))
    }

    /// Updates DECSTBM scroll bounds from 1-based parameters (`0` bottom resets to last row).
    pub fn set_scroll_region(&mut self, top_1based: usize, bot_1based: usize) {
        let top = self.clamp_row(top_1based.saturating_sub(1));
        let bot = if bot_1based == 0 {
            self.last_row()
        } else {
            self.clamp_row(bot_1based.saturating_sub(1))
        };
        if top < bot {
            self.scroll_top = top;
            self.scroll_bottom = bot;
        } else {
            self.reset_scroll_region();
        }
    }

    #[inline]
    pub fn reset_scroll_region(&mut self) {
        self.scroll_top = 0;
        self.scroll_bottom = self.last_row();
    }

    #[inline]
    pub(super) fn rotate_up(&mut self, top: usize, bottom: usize, n: usize) {
        self.row_map[top..=bottom].rotate_left(n);
    }

    #[inline]
    pub(super) fn rotate_down(&mut self, top: usize, bottom: usize, n: usize) {
        self.row_map[top..=bottom].rotate_right(n);
    }

    #[inline]
    pub fn clear(&mut self, fill: TerminalCell) {
        self.cells.fill(fill);
        self.reset_row_map();
        self.clear_all_wide();
    }

    pub(super) fn snapshot(&mut self, cursor: GridPos) -> SavedPrimaryGrid {
        self.normalize_rows();
        SavedPrimaryGrid {
            cells: self.cells.clone(),
            size: self.size(),
            cursor,
        }
    }

    pub(super) fn restore_snapshot(&mut self, primary: &SavedPrimaryGrid) -> GridPos {
        self.cells.fill(TerminalCell::default());
        let copy_w = primary.size.width.min(self.width);
        let copy_h = primary.size.height.min(self.height);
        for r in 0..copy_h {
            let src_start = r * primary.size.width;
            let dst_start = r * self.width;
            self.cells[dst_start..dst_start + copy_w]
                .copy_from_slice(&primary.cells[src_start..src_start + copy_w]);
            clip_trailing_wide(&mut self.cells[dst_start..dst_start + copy_w]);
        }
        self.reset_row_map();
        self.rebuild_wide_mask();
        self.size().clamp_pos(primary.cursor)
    }

    #[inline]
    pub(super) fn try_append_grapheme(
        &mut self,
        extras: &mut super::extras::CellExtras,
        c: char,
    ) -> bool {
        extras.try_append_grapheme(&mut self.cells, self.width, c)
    }

    #[inline]
    fn with_row_mut<T>(&mut self, row: usize, f: impl FnOnce(&mut RowMut<'_>) -> T) -> Option<T> {
        if row >= self.height {
            return None;
        }
        let wide = self.is_row_wide(row);
        let start = self.row_start(row);
        let end = start + self.width;
        let mut view = RowMut {
            cells: &mut self.cells[start..end],
            wide,
        };
        let out = f(&mut view);
        if view.wide {
            self.mark_row_wide(row);
        }
        Some(out)
    }

    /// Proves `(row, col)` is strictly inside visible bounds with `avail > 0` columns remaining.
    #[inline]
    pub(super) fn ready_line(&self, row: usize, col: usize) -> Option<ReadyLine> {
        if row < self.height && col < self.width {
            Some(ReadyLine {
                row,
                col,
                avail: self.width - col,
            })
        } else {
            None
        }
    }

    /// Writes up to `line.avail` bytes of printable 7-bit ASCII onto `line.row`, returning
    /// the resulting [`WrittenSpan`] and the byte count consumed.
    pub(super) fn write_ascii(
        &mut self,
        line: ReadyLine,
        text: &[u8],
        template: TerminalCell,
    ) -> (WrittenSpan, usize) {
        let to_write = text.len().min(line.avail);
        debug_assert!(to_write > 0);
        let chunk = &text[..to_write];
        let _ = self.with_row_mut(line.row, |row| row.write_ascii(line.col, chunk, template));

        let end_col = line.col + to_write;
        (
            WrittenSpan {
                row: line.row,
                cols: ColSpan::new(line.col, end_col),
                anchor_col: end_col - 1,
                last_ch: Some(chunk[to_write - 1] as char),
            },
            to_write,
        )
    }

    /// Writes one printable cell (single-width or 2-column wide pair) onto `line`.
    #[inline]
    pub(super) fn write_cell(
        &mut self,
        line: ReadyLine,
        cell: TerminalCell,
        char_w: usize,
    ) -> WrittenSpan {
        let last_ch = char::from_u32(cell.codepoint);
        let _ = self.with_row_mut(line.row, |row| row.write_cell(line.col, cell, char_w));
        WrittenSpan {
            row: line.row,
            cols: ColSpan::new(line.col, line.col + char_w),
            anchor_col: line.col,
            last_ch,
        }
    }

    /// Consumes a prefix of `chars` onto `line` until hitting an extender, width-0 char, or right margin.
    pub(super) fn write_utf8_row(
        &mut self,
        line: ReadyLine,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        template: TerminalCell,
    ) -> (Option<WrittenSpan>, Option<char>) {
        let end_col = line.col + line.avail;
        let mut col = line.col;
        let mut last_ch = None;
        let mut anchor_col = line.col;
        let mut fallback = None;

        let _ = self.with_row_mut(line.row, |row| {
            while col < end_col {
                let Some(&c) = chars.peek() else {
                    break;
                };
                if c == VS16 || is_grapheme_extender(c) {
                    fallback = chars.next();
                    break;
                }
                let w = fast_char_width(c);
                if w == 0 {
                    fallback = chars.next();
                    break;
                }
                if w == 2 && col + 1 >= end_col {
                    break;
                }
                chars.next();
                let mut cell = template;
                cell.codepoint = c as u32;
                if row.write_cell(col, cell, w) {
                    last_ch = Some(c);
                    anchor_col = col;
                    col += w;
                }
            }
        });

        let span = (col > line.col).then_some(WrittenSpan {
            row: line.row,
            cols: ColSpan::new(line.col, col),
            anchor_col,
            last_ch,
        });
        (span, fallback)
    }

    /// Clears a single trailing cell left behind when a wide character wraps past the right margin.
    #[inline]
    pub(super) fn clear_cell_if_in_bounds(&mut self, row: usize, col: usize) -> bool {
        self.with_row_mut(row, |r| {
            if let Some(cell) = r.cells.get_mut(col) {
                *cell = TerminalCell::default();
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    }

    /// Widens the base cell at `(row, base_col)` into a 2-column VS16 pair if eligible.
    #[inline]
    pub(super) fn promote_vs16(&mut self, row: usize, base_col: usize) -> bool {
        self.with_row_mut(row, |r| {
            if let Some(base) = r.cells.get(base_col).copied()
                && vs16_promotes(&base)
            {
                r.place_wide_pair(base_col, base)
            } else {
                false
            }
        })
        .unwrap_or(false)
    }

    #[inline]
    pub(super) fn erase_row_span(
        &mut self,
        row: usize,
        span: ColSpan,
        empty: TerminalCell,
    ) -> Option<ColSpan> {
        self.with_row_mut(row, |r| r.erase_span(span, empty))
            .flatten()
    }

    /// Deletes `n` pair-aligned characters starting at `start_col` (`DCH`), returning
    /// the pair-snapped column if within row bounds.
    pub(super) fn delete_chars(
        &mut self,
        row: usize,
        start_col: usize,
        n: usize,
        empty: TerminalCell,
    ) -> Option<usize> {
        self.with_row_mut(row, |r| r.delete_chars(start_col, n, empty))
            .flatten()
    }

    /// Inserts `n` pair-aligned blank characters starting at `start_col` (`ICH`),
    /// returning the pair-snapped column if within row bounds.
    pub(super) fn insert_chars(
        &mut self,
        row: usize,
        start_col: usize,
        n: usize,
        empty: TerminalCell,
    ) -> Option<usize> {
        self.with_row_mut(row, |r| r.insert_chars(start_col, n, empty))
            .flatten()
    }

    #[inline]
    #[must_use]
    pub fn row_start(&self, r: usize) -> usize {
        self.row_map[r] * self.width
    }

    #[inline]
    pub fn reset_row_map(&mut self) {
        self.row_map.clear();
        self.row_map.extend(0..self.height);
    }

    #[inline]
    #[must_use]
    pub fn row_cells(&self, r: usize) -> &[TerminalCell] {
        let start = self.row_start(r);
        &self.cells[start..start + self.width]
    }

    #[inline]
    pub fn row_cells_mut(&mut self, r: usize) -> &mut [TerminalCell] {
        let start = self.row_start(r);
        &mut self.cells[start..start + self.width]
    }

    #[cfg(test)]
    #[inline]
    #[must_use]
    pub(super) fn cell(&self, r: usize, c: usize) -> &TerminalCell {
        let start = self.row_start(r);
        &self.cells[start + c]
    }

    #[inline]
    pub fn mark_row_wide(&mut self, row: usize) {
        self.has_wide_chars = true;
        if row < 256 {
            self.wide_row_mask[row / 64] |= 1 << (row % 64);
        }
    }

    #[inline]
    pub fn clear_all_wide(&mut self) {
        self.has_wide_chars = false;
        self.wide_row_mask = [0; 4];
    }

    #[inline]
    pub fn clear_row_wide(&mut self, row: usize) {
        if row < 256 {
            self.wide_row_mask[row / 64] &= !(1 << (row % 64));
        }
    }

    #[inline]
    #[must_use]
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

    fn rebuild_wide_mask(&mut self) {
        self.clear_all_wide();
        for r in 0..self.height {
            if self.row_cells(r).iter().any(|c| c.width == 2) {
                self.mark_row_wide(r);
            }
        }
    }

    /// Cell by PHYSICAL row (bypasses `row_map`); anchors that survive scroll
    /// rotation (grapheme pool) address cells this way.
    #[inline]
    pub(super) fn cell_phys(&self, phys_r: usize, col: usize) -> Option<TerminalCell> {
        self.cells.get(phys_r * self.width + col).copied()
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

    fn flush_overflow_rows(
        cells: &[TerminalCell],
        old_size: GridSize,
        cursor_row: usize,
        new_height: usize,
        scrollback: &mut Buffer,
    ) -> usize {
        if new_height >= old_size.height {
            return 0;
        }
        let last_non_empty = (0..old_size.height)
            .rev()
            .find(|&r| {
                cells[r * old_size.width..(r + 1) * old_size.width]
                    .iter()
                    .any(|c| c.codepoint != 0)
            })
            .unwrap_or(0);
        let active_bottom = cursor_row.max(last_non_empty).min(old_size.max_row());
        let off = (active_bottom + 1)
            .saturating_sub(new_height)
            .min(old_size.height - new_height);
        for r in 0..off {
            scrollback.append_line(&cells[r * old_size.width..(r + 1) * old_size.width]);
        }
        off
    }

    /// Resizes a normalized cell matrix, flushing top overflow rows to `scrollback`
    /// (when provided) and blanking any 2-column wide character sliced at the right edge.
    fn resize_cells(
        cells: &[TerminalCell],
        old_size: GridSize,
        cursor: &mut GridPos,
        new_size: GridSize,
        scrollback: Option<&mut Buffer>,
    ) -> (Vec<TerminalCell>, usize) {
        let copy_w = old_size.width.min(new_size.width);
        let scroll_off = scrollback.map_or(0, |sb| {
            Self::flush_overflow_rows(cells, old_size, cursor.row, new_size.height, sb)
        });

        let mut new_cells = vec![TerminalCell::default(); new_size.area()];
        let copy_h = old_size
            .height
            .saturating_sub(scroll_off)
            .min(new_size.height);
        for r in 0..copy_h {
            let src_start = (r + scroll_off) * old_size.width;
            let dst_start = r * new_size.width;
            new_cells[dst_start..dst_start + copy_w]
                .copy_from_slice(&cells[src_start..src_start + copy_w]);
            if new_size.width < old_size.width {
                clip_trailing_wide(&mut new_cells[dst_start..dst_start + copy_w]);
            }
        }

        *cursor = new_size.clamp_pos(GridPos::new(
            cursor.col,
            cursor.row.saturating_sub(scroll_off),
        ));
        (new_cells, scroll_off)
    }

    pub fn resize(
        &mut self,
        new_size: GridSize,
        cursor: &mut CursorState,
        scrollback: Option<&mut Buffer>,
    ) -> usize {
        if self.size() == new_size {
            self.reset_scroll_region();
            return 0;
        }
        self.normalize_rows();
        let mut pos = cursor.pos();
        let (new_cells, scroll_off) =
            Self::resize_cells(&self.cells, self.size(), &mut pos, new_size, scrollback);
        cursor.set_pos(pos);
        self.cells = new_cells;
        self.width = new_size.width;
        self.height = new_size.height;
        self.reset_scroll_region();
        self.reset_row_map();
        self.rebuild_wide_mask();
        scroll_off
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
    #[inline]
    #[must_use]
    pub fn is_alternate(&self) -> bool {
        matches!(self, Self::Alternate(_))
    }

    pub(super) fn resize(
        &mut self,
        screen: &mut ScreenBuffer,
        cursor: &mut CursorState,
        new_size: GridSize,
        scrollback: &mut Buffer,
    ) -> usize {
        match self {
            Self::Primary => screen.resize(new_size, cursor, Some(scrollback)),
            Self::Alternate(primary) => {
                screen.resize(new_size, cursor, None);
                primary.resize(new_size, scrollback)
            }
        }
    }
}
