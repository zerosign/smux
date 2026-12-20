use std::simd::prelude::SimdUint;

use crate::layout::bsp::{GridPos, GridSize};
use crate::term::cell::{TerminalCell, pair_closed_cols};
use crate::term::cursor::{CursorShape, CursorStyle};
use crate::term::pen::Pen;
use crate::term::ring::Buffer;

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

    /// Writes `chunk` of 7-bit ASCII bytes starting at `(row, start_col)`, breaking
    /// wide pairs only when the target span overlaps existing wide cells/extras.
    pub(super) fn write_ascii_slice(
        &mut self,
        row: usize,
        start_col: usize,
        chunk: &[u8],
        template: TerminalCell,
    ) -> bool {
        let start_idx = self.row_start(row) + start_col;
        let to_write = chunk.len();
        let end_idx = start_idx + to_write;
        if end_idx > self.cells.len() {
            return false;
        }
        let has_wide = self.is_row_wide(row) && {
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
            let mut offset = 0;
            let dst = &mut self.cells[start_idx..end_idx];
            while offset + 4 <= to_write {
                let cps =
                    std::simd::Simd::<u8, 4>::from_slice(&chunk[offset..offset + 4]).cast::<u32>();
                let mut c0 = cell;
                let mut c1 = cell;
                let mut c2 = cell;
                let mut c3 = cell;
                c0.codepoint = cps[0];
                c1.codepoint = cps[1];
                c2.codepoint = cps[2];
                c3.codepoint = cps[3];
                dst[offset] = c0;
                dst[offset + 1] = c1;
                dst[offset + 2] = c2;
                dst[offset + 3] = c3;
                offset += 4;
            }
            while offset < to_write {
                cell.codepoint = u32::from(chunk[offset]);
                dst[offset] = cell;
                offset += 1;
            }
        }
        true
    }

    #[inline]
    pub(super) fn stamp_ascii_if_plain(
        &mut self,
        row: usize,
        col: usize,
        cell: TerminalCell,
    ) -> bool {
        if row >= self.height || col + 1 >= self.width {
            return false;
        }
        let idx = self.row_start(row) + col;
        let Some(existing) = self.cells.get(idx) else {
            return false;
        };
        if existing.flags == 0 && existing.width <= 1 {
            self.cells[idx] = cell;
            true
        } else {
            false
        }
    }

    /// Writes one printable cell (single-width or 2-column wide pair) at `(row, col)`.
    #[inline]
    pub(super) fn write_printed_cell(
        &mut self,
        row: usize,
        col: usize,
        mut cell: TerminalCell,
        char_w: usize,
    ) -> bool {
        if row >= self.height || col >= self.width {
            return false;
        }
        let idx = self.row_start(row) + col;
        if idx >= self.cells.len() {
            return false;
        }
        if char_w == 2 {
            if self.place_wide_pair(idx, cell) {
                self.mark_row_wide(row);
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
        true
    }

    /// Writes one single-width or 2-column wide pair inside a UTF-8 row chunk.
    #[inline]
    pub(super) fn write_utf8_cell(
        &mut self,
        row: usize,
        col: usize,
        mut cell: TerminalCell,
        wide: bool,
        row_wide: &mut bool,
    ) -> bool {
        if wide {
            cell.width = 2;
            if self.place_wide_pair_at(row, col, cell) {
                self.mark_row_wide(row);
                *row_wide = true;
                return true;
            }
            return false;
        }
        cell.width = 1;
        if *row_wide {
            self.break_pair_at_col(row, col);
        }
        let idx = self.row_start(row) + col;
        self.cells[idx] = cell;
        true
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
