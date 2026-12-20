use crate::layout::bsp::{GridPos, GridSize};
use crate::term::cell::{TerminalCell, pair_closed_cols};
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

/// Builds the right-half continuation cell of a 2-column wide pair (see
/// `TerminalCell::spacer_for` — the shared invariant lives in `cell.rs`).
#[inline]
pub(super) fn wide_spacer_for(primary: &TerminalCell) -> TerminalCell {
    TerminalCell::spacer_for(primary)
}

/// VTE-facing name for the one width oracle in `cell.rs`.
pub use crate::term::cell::char_cells as fast_char_width;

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
    start_col: usize,
    end_col: usize,
    anchor_col: usize,
    last_ch: Option<char>,
}

impl WrittenSpan {
    #[inline]
    pub(super) const fn row(&self) -> usize {
        self.row
    }

    #[inline]
    pub(super) const fn range(&self) -> std::ops::Range<usize> {
        self.start_col..self.end_col
    }

    #[inline]
    pub(super) const fn start_col(&self) -> usize {
        self.start_col
    }

    #[inline]
    pub(super) const fn end_col(&self) -> usize {
        self.end_col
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
        self.width.saturating_sub(1)
    }

    #[inline]
    #[must_use]
    pub const fn last_row(&self) -> usize {
        self.height.saturating_sub(1)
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
    pub fn clamp_col(&self, col: usize) -> usize {
        col.min(self.last_col())
    }

    #[inline]
    #[must_use]
    pub fn clamp_row(&self, row: usize) -> usize {
        row.min(self.last_row())
    }

    /// Resolves a 1-based cursor row parameter against active DEC origin mode.
    #[inline]
    #[must_use]
    pub fn resolve_row(&self, row_1based: usize, origin_mode: bool) -> usize {
        let zero_based = row_1based.saturating_sub(1);
        if origin_mode {
            (self.scroll_top + zero_based).min(self.scroll_bottom)
        } else {
            zero_based.min(self.last_row())
        }
    }

    /// Resolves a 1-based cursor column parameter within visible columns.
    #[inline]
    #[must_use]
    pub fn resolve_col(&self, col_1based: usize) -> usize {
        col_1based.saturating_sub(1).min(self.last_col())
    }

    /// Updates DECSTBM scroll bounds from 1-based parameters (`0` bottom resets to last row).
    pub fn set_scroll_region(&mut self, top_1based: usize, bot_1based: usize) {
        let last = self.last_row();
        let top = top_1based.saturating_sub(1).min(last);
        let bot = if bot_1based == 0 {
            last
        } else {
            bot_1based.saturating_sub(1)
        }
        .min(last);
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
        }
        self.reset_row_map();
        self.clear_all_wide();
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
        let start_idx = self.row_start(line.row) + line.col;
        let end_idx = start_idx + to_write;
        let has_wide = self.is_row_wide(line.row) && {
            (start_idx > 0 && self.cells[start_idx].is_wide_spacer())
                || (end_idx < self.cells.len() && self.cells[end_idx - 1].width == 2)
                || self.cells[start_idx..end_idx]
                    .iter()
                    .any(|c| c.flags != 0 || c.width > 1)
        };

        if has_wide {
            for (offset, &b) in chunk.iter().enumerate() {
                let cell_idx = start_idx + offset;
                self.break_pair_at(cell_idx);
                let mut cell = template;
                cell.codepoint = u32::from(b);
                self.cells[cell_idx] = cell;
            }
        } else {
            let mut cell = template;
            for (dst_cell, &b) in self.cells[start_idx..end_idx].iter_mut().zip(chunk) {
                cell.codepoint = u32::from(b);
                *dst_cell = cell;
            }
        }

        let end_col = line.col + to_write;
        (
            WrittenSpan {
                row: line.row,
                start_col: line.col,
                end_col,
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
        mut cell: TerminalCell,
        char_w: usize,
    ) -> WrittenSpan {
        let idx = self.row_start(line.row) + line.col;
        let last_ch = char::from_u32(cell.codepoint);
        if char_w == 2 {
            if self.place_wide_pair(idx, cell) {
                self.mark_row_wide(line.row);
            } else {
                // Degenerate 1-column row: plain overwrite fallback.
                self.break_pair_at(idx);
                cell.width = 1;
                self.cells[idx] = cell;
            }
        } else {
            // Wipe the whole old pair when a wide primary or spacer sits here.
            self.break_pair_at(idx);
            self.cells[idx] = cell;
        }
        WrittenSpan {
            row: line.row,
            start_col: line.col,
            end_col: line.col + char_w,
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
        let mut row_wide = self.is_row_wide(line.row);
        let end_col = line.col + line.avail;
        let mut col = line.col;
        let mut last_ch = None;
        let mut anchor_col = line.col;
        let mut fallback = None;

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
            let placed = if w == 2 {
                cell.width = 2;
                let ok = self.place_wide_pair_at(line.row, col, cell);
                if ok {
                    self.mark_row_wide(line.row);
                    row_wide = true;
                }
                ok
            } else {
                cell.width = 1;
                if row_wide {
                    self.break_pair_at_col(line.row, col);
                }
                let idx = self.row_start(line.row) + col;
                self.cells[idx] = cell;
                true
            };
            if placed {
                last_ch = Some(c);
                anchor_col = col;
                col += w;
            }
        }

        let span = (col > line.col).then_some(WrittenSpan {
            row: line.row,
            start_col: line.col,
            end_col: col,
            anchor_col,
            last_ch,
        });
        (span, fallback)
    }

    /// Clears a single trailing cell left behind when a wide character wraps past the right margin.
    #[inline]
    pub(super) fn clear_cell_if_in_bounds(&mut self, row: usize, col: usize) -> bool {
        if row >= self.height || col >= self.width {
            return false;
        }
        let idx = self.row_start(row) + col;
        if let Some(cell) = self.cells.get_mut(idx) {
            *cell = TerminalCell::default();
            true
        } else {
            false
        }
    }

    /// Widens the base cell at `(row, base_col)` into a 2-column VS16 pair if eligible.
    #[inline]
    pub(super) fn promote_vs16(&mut self, row: usize, base_col: usize) -> bool {
        if row >= self.height {
            return false;
        }
        let idx = self.row_start(row) + base_col;
        if let Some(base) = self.cells.get(idx).copied()
            && vs16_promotes(&base)
            && self.place_wide_pair(idx, base)
        {
            self.mark_row_wide(row);
            true
        } else {
            false
        }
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
        let cur = self.snap_col_to_pair_start(row, start_col);
        if row >= self.height || cur >= self.width {
            return None;
        }
        let row_start = self.row_start(row);
        let mut shift = n.min(self.width - cur);
        if cur + shift < self.width && self.is_spacer_at(row, cur + shift) {
            shift += 1;
        }
        let src = row_start + cur + shift;
        let dst = row_start + cur;
        let count = self.width - cur - shift;
        if count > 0 {
            self.cells.copy_within(src..src + count, dst);
        }
        self.cells[dst + count..row_start + self.width].fill(empty);
        Some(cur)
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
        let cur = self.snap_col_to_pair_start(row, start_col);
        if row >= self.height || cur >= self.width {
            return None;
        }
        let row_start = self.row_start(row);
        let shift = n.min(self.width - cur);
        let count = self.width - cur - shift;
        let src = row_start + cur;
        let dst = row_start + cur + shift;
        if count > 0 {
            self.cells.copy_within(src..src + count, dst);
            self.truncate_row_edge(row);
        }
        self.cells[src..src + shift].fill(empty);
        Some(cur)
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

    #[inline]
    #[must_use]
    pub fn cell(&self, r: usize, c: usize) -> &TerminalCell {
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

    /// Wide-Pair Invariant: clears the whole pair overlapping `(row, col)` without division.
    #[inline]
    pub(super) fn break_pair_at_col(&mut self, row: usize, col: usize) -> bool {
        let idx = self.row_start(row) + col;
        let Some(cell) = self.cells.get(idx) else {
            return false;
        };
        if cell.is_wide_spacer() {
            self.cells[idx] = TerminalCell::default();
            if col > 0 {
                self.cells[idx - 1] = TerminalCell::default();
                return true;
            }
            return false;
        }
        if cell.width == 2 && col + 1 < self.width {
            self.cells[idx + 1] = TerminalCell::default();
            return true;
        }
        false
    }

    /// Wide-Pair Invariant: writes `primary` (width 2) at `(row, col)` plus spacer at `col + 1`.
    #[inline]
    pub(super) fn place_wide_pair_at(
        &mut self,
        row: usize,
        col: usize,
        mut primary: TerminalCell,
    ) -> bool {
        if row >= self.height || col + 1 >= self.width {
            return false;
        }
        if self.is_row_wide(row) {
            self.break_pair_at_col(row, col);
            self.break_pair_at_col(row, col + 1);
        }
        let idx = self.row_start(row) + col;
        primary.width = 2;
        let spacer = wide_spacer_for(&primary);
        self.cells[idx] = primary;
        self.cells[idx + 1] = spacer;
        true
    }

    /// Wide-Pair Invariant: clears the whole pair overlapping `idx` (primary and
    /// its continuation). Returns true when a cell besides `idx` was also wiped
    /// (so the caller extends damage/erasures accordingly).
    #[inline]
    pub(super) fn break_pair_at(&mut self, idx: usize) -> bool {
        let Some(cell) = self.cells.get(idx) else {
            return false;
        };
        if cell.is_wide_spacer() {
            self.cells[idx] = TerminalCell::default();
            if !idx.is_multiple_of(self.width) {
                self.cells[idx - 1] = TerminalCell::default();
                return true;
            }
            return false;
        }
        if cell.width == 2 && idx % self.width + 1 < self.width {
            self.cells[idx + 1] = TerminalCell::default();
            return true;
        }
        false
    }

    /// Wide-Pair Invariant: writes `primary` (forced to `width = 2`) at `idx`
    /// plus a continuation spacer at `idx + 1`, breaking any pair half-covered
    /// by the write. Returns false when the pair would be clipped by the row's
    /// right edge (nothing written then; caller keeps single-width fallback).
    #[inline]
    pub(super) fn place_wide_pair(&mut self, idx: usize, mut primary: TerminalCell) -> bool {
        if idx >= self.cells.len() || idx % self.width + 1 >= self.width {
            return false;
        }
        self.break_pair_at(idx);
        self.break_pair_at(idx + 1);
        primary.width = 2;
        let spacer = wide_spacer_for(&primary);
        self.cells[idx] = primary;
        self.cells[idx + 1] = spacer;
        true
    }

    /// Expands `cols` on both sides so the range never starts on a wide
    /// spacer nor ends on a wide primary (erase operations must wipe whole pairs).
    pub(super) fn pair_closed_range(
        &self,
        row: usize,
        cols: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        let cells = self.row_cells(row);
        let (start, end) = pair_closed_cols(cells, cols.start, cols.end.min(cells.len()));
        start..end
    }

    #[inline]
    pub(super) fn is_spacer_at(&self, row: usize, col: usize) -> bool {
        col < self.width && self.cells[self.row_start(row) + col].is_wide_spacer()
    }

    /// Cell by PHYSICAL row (bypasses `row_map`); anchors that survive scroll
    /// rotation (grapheme pool) address cells this way.
    #[inline]
    pub(super) fn cell_phys(&self, phys_r: usize, col: usize) -> Option<TerminalCell> {
        self.cells.get(phys_r * self.width + col).copied()
    }

    /// If `col` is a wide spacer, snap left to the owning primary; ICH/DCH
    /// boundaries start pair-atomically (docs/60: WPI by construction).
    #[inline]
    pub(super) fn snap_col_to_pair_start(&self, row: usize, col: usize) -> usize {
        if col > 0 && self.is_spacer_at(row, col) {
            col - 1
        } else {
            col
        }
    }

    /// Blank a wide primary left clipped at the row's last column (no spacer
    /// space). Same rule as `resize_matrix`'s sliced-edge clip, applied to the
    /// trailing edge of a rightward cell shift (ICH).
    #[inline]
    pub(super) fn truncate_row_edge(&mut self, row: usize) {
        if self.width == 0 {
            return;
        }
        let idx = self.row_start(row) + self.width - 1;
        if self.cells[idx].width == 2 {
            self.cells[idx] = TerminalCell::default();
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

    #[inline]
    #[must_use]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.width, self.height)
    }

    pub fn resize(
        &mut self,
        new_size: GridSize,
        cursor: &mut CursorState,
        scrollback: Option<&mut Buffer>,
    ) -> usize {
        self.normalize_rows();
        let mut size = self.size();
        let mut pos = cursor.pos();
        let scroll_off =
            Self::resize_matrix(&mut self.cells, &mut size, &mut pos, new_size, scrollback);
        cursor.set_pos(pos);
        self.width = size.width;
        self.height = size.height;
        self.reset_scroll_region();
        self.reset_row_map();
        self.clear_all_wide();
        for r in 0..self.height {
            if self.row_cells(r).iter().any(|c| c.width == 2) {
                self.mark_row_wide(r);
            }
        }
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

    /// Cursor pointer to mutable `pos` isn't needed externally; alt screen resize passes a snapshot cursor.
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
