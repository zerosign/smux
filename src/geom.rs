//! Unit-typed geometry primitives (docs/65 Rule 3 for numbers).
//!
//! The bug class this removes: `usize` is simultaneously the currency of
//! device pixels, cell columns, and slice indices, so a px value passed
//! where a column count is expected compiles fine. The rule of the house:
//! **one transparent type per physical unit, converted only at named
//! boundaries** — cells already had `Rect`/`GridSize`/`GridPos`; pixels and
//! row spans did not. `#[repr(transparent)]`-shaped structs with `const fn`
//! constructors and the cast confined to slice indexing: zero runtime cost.

use crate::bsp::{CellPx, GridPos, GridSize, Rect};

/// Width and height in DEVICE PIXELS (raster headers, image extents).
/// The ONLY sanctioned crossing to cell counts is through
/// [`CellPx::cover_rect`], which clamps and rounds up conservatively
/// (docs/63 trust order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxExtent {
    pub w: u32,
    pub h: u32,
}

impl PxExtent {
    #[inline(always)]
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }

    #[inline(always)]
    pub const fn zero() -> Self {
        Self { w: 0, h: 0 }
    }

    /// True when either dimension is zero: nothing to cover.
    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
}

/// A half-open column range `[start, end)` within one screen/row of CELLS.
/// Replaces the `(start_col: usize, end_col: usize)` parameter pairs that
/// made transposed or unclamped ranges legal at call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColSpan {
    pub start: usize,
    pub end: usize,
}

impl ColSpan {
    #[inline(always)]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// The full width of a row: `[0, cols)`.
    #[inline(always)]
    pub const fn across(cols: usize) -> Self {
        Self { start: 0, end: cols }
    }

    #[inline(always)]
    pub const fn len(&self) -> usize {
        if self.end > self.start {
            self.end - self.start
        } else {
            0
        }
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    /// Clamp into `[0, len)` with inversion repair (start <= end).
    /// Total and panic-free: every call site may pass computed bounds.
    #[inline(always)]
    pub const fn clamp_to(self, len: usize) -> Self {
        let end = if self.end > len { len } else { self.end };
        let start = if self.start > end { end } else { self.start };
        Self { start, end }
    }

    /// Shift right by `off`, saturating (for pane-local -> screen mapping of
    /// one-column strips).
    #[inline(always)]
    pub fn shifted(self, off: usize) -> Self {
        Self {
            start: self.start.saturating_add(off),
            end: self.end.saturating_add(off),
        }
    }
}

impl CellPx {
    /// Cell rect a pixel extent starting at `pos` covers, clamped to
    /// `screen`; `None` when empty or fully outside. Rounding is UP on both
    /// axes: the over-count bias of docs/63, codified at the one place px
    /// becomes cells.
    #[inline]
    pub fn cover_rect(self, pos: GridPos, extent: PxExtent, screen: GridSize) -> Option<Rect> {
        if extent.is_empty() || pos.col >= screen.width || pos.row >= screen.height {
            return None;
        }
        let cell_w = self.width.max(1) as u32;
        let cell_h = self.height.max(1) as u32;
        let cols = (extent.w + cell_w - 1) / cell_w;
        let rows = (extent.h + cell_h - 1) / cell_h;
        let cols = cols.min(screen.width as u32 - pos.col as u32);
        let rows = rows.min(screen.height as u32 - pos.row as u32);
        if cols == 0 || rows == 0 {
            return None;
        }
        Some(Rect::new(
            pos.col as u16,
            pos.row as u16,
            cols as u16,
            rows as u16,
        ))
    }
}

// ---------------------------------------------------------------------------
// LAYOUT layer vocabulary (docs/65 Rule 6: State / Layout / View).
//
// Pure cell-space algebra as METHODS on the types themselves, so any feature
// composing a box, a popup, or a row of items reaches for the same
// operations instead of re-deriving `(outer - inner) / 2` folklore.
// No allocation, no state, no painting — const-fn where possible.
// ---------------------------------------------------------------------------

/// A measured size in CELLS: what a LAYOUT layer consumes and a VIEW
/// layer's formatting produces (one content format -> one measure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct CellSize {
    pub cols: usize,
    pub rows: usize,
}

impl CellSize {
    #[inline(always)]
    pub const fn new(cols: usize, rows: usize) -> Self {
        Self { cols, rows }
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.cols == 0 || self.rows == 0
    }

    /// Componentwise max — the fold for "widest/tallest content wins".
    #[inline(always)]
    pub const fn max(self, other: Self) -> Self {
        Self {
            cols: if self.cols > other.cols { self.cols } else { other.cols },
            rows: if self.rows > other.rows { self.rows } else { other.rows },
        }
    }

    /// Add chrome around content: horizontal pad grows cols, vertical rows.
    #[inline(always)]
    pub const fn padded(self, h_pad: usize, v_pad: usize) -> Self {
        Self {
            cols: self.cols.saturating_add(h_pad),
            rows: self.rows.saturating_add(v_pad),
        }
    }

    /// Componentwise min against available space.
    #[inline(always)]
    pub const fn fit_within(self, avail: Self) -> Self {
        Self {
            cols: if self.cols < avail.cols { self.cols } else { avail.cols },
            rows: if self.rows < avail.rows { self.rows } else { avail.rows },
        }
    }
}

impl Rect {
    /// The classic popup/overlay placement: `size` centered in `outer`,
    /// saturating to the top-left when it does not fit (which `fit_within`
    /// callers are expected to have run first).
    #[inline(always)]
    pub const fn centered_in(outer: GridSize, size: CellSize) -> Rect {
        Rect::new(
            (outer.width.saturating_sub(size.cols)) as u16 / 2,
            (outer.height.saturating_sub(size.rows)) as u16 / 2,
            size.cols as u16,
            size.rows as u16,
        )
    }

    /// Uniform border inset: the content area of a bordered box.
    #[inline(always)]
    pub const fn inset_all(self, n: u16) -> Rect {
        Rect {
            x: self.x.saturating_add(n),
            y: self.y.saturating_add(n),
            width: {
                let w = self.width.saturating_sub(2 * n);
                if w == 0 {
                    1
                } else {
                    w
                }
            },
            height: self.height.saturating_sub(2 * n),
        }
    }
}

/// Left-to-right row distribution with a fixed gap — the shared shape of
/// tab bars, border runs, and any "items across a row" layout. `place`
/// returns typed `ColSpan`s and reports overflow instead of each feature
/// re-looping `cursor += len + gap` with its own clamp.
#[derive(Debug, Clone, Copy)]
pub struct RowFlow {
    cursor: usize,
    gap: usize,
    avail: usize,
}

impl RowFlow {
    #[inline(always)]
    pub const fn new(avail: usize, gap: usize) -> Self {
        Self {
            cursor: 0,
            gap,
            avail,
        }
    }

    /// Start the flow at an offset (e.g. a centering computation).
    #[inline(always)]
    pub const fn with_start(cursor: usize, avail: usize, gap: usize) -> Self {
        Self { cursor, gap, avail }
    }

    /// Total width of `widths` laid out with `gap` between items
    /// (saturating: an over-wide row is handled by `place` overflow).
    #[inline]
    pub const fn total(widths: &[usize], gap: usize) -> usize {
        let mut sum: usize = 0;
        let mut i: usize = 0;
        while i < widths.len() {
            sum = sum.saturating_add(widths[i]);
            if i + 1 < widths.len() {
                sum = sum.saturating_add(gap);
            }
            i += 1;
        }
        sum
    }

    /// Centered start offset for `total` within `avail` (fallback used when
    /// the row does not fit — callers own the fallback policy).
    #[inline(always)]
    pub const fn centered_start(total: usize, avail: usize, fallback: usize) -> usize {
        if avail > total {
            (avail - total) / 2
        } else {
            fallback
        }
    }

    /// Occupy the next `width` columns; `None` once the cursor is past the
    /// row (the old `if curr_col >= screen_cols { break }`, absorbed).
    #[inline]
    pub fn place(&mut self, width: usize) -> Option<ColSpan> {
        if self.cursor >= self.avail {
            return None;
        }
        let span = ColSpan::new(self.cursor, self.cursor.saturating_add(width)).clamp_to(self.avail);
        self.cursor = span.end.saturating_add(self.gap);
        Some(span)
    }

    #[inline(always)]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn col_span_clamp_and_len() {
        assert_eq!(ColSpan::across(80).len(), 80);
        assert_eq!(ColSpan::new(5, 5).len(), 0);
        assert!(ColSpan::new(9, 3).is_empty());
        // Over-end clamps; an inverted span degenerates at (clamped) end.
        let c = ColSpan::new(70, 200).clamp_to(80);
        assert_eq!((c.start, c.end), (70, 80));
        let c = ColSpan::new(90, 10).clamp_to(80);
        assert_eq!((c.start, c.end), (10, 10));
        assert_eq!(ColSpan::new(2, 4).shifted(3), ColSpan::new(5, 7));
    }

    #[test]
    fn cell_size_algebra() {
        let c = CellSize::new(10, 3);
        assert_eq!(c.padded(4, 2), CellSize::new(14, 5));
        assert_eq!(c.fit_within(CellSize::new(12, 1)), CellSize::new(10, 1));
        assert_eq!(c.max(CellSize::new(2, 9)), CellSize::new(10, 9));
    }

    #[test]
    fn centered_and_inset() {
        let r = Rect::centered_in(GridSize::new(80, 24), CellSize::new(30, 8));
        assert_eq!((r.x, r.y, r.width, r.height), (25, 8, 30, 8));
        // Does not fit: saturates to origin, never negative.
        let big = Rect::centered_in(GridSize::new(10, 5), CellSize::new(30, 8));
        assert_eq!((big.x, big.y), (0, 0));
        let inner = Rect::new(0, 0, 12, 6).inset_all(1);
        assert_eq!((inner.x, inner.y, inner.width, inner.height), (1, 1, 10, 4));
        // Degenerate box keeps at least one content column.
        assert_eq!(Rect::new(0, 0, 2, 2).inset_all(1).width, 1);
    }

    #[test]
    fn row_flow_places_and_overflows() {
        let widths = [10usize, 20, 5];
        let total = RowFlow::total(&widths, 2);
        assert_eq!(total, 10 + 2 + 20 + 2 + 5);
        let start = RowFlow::centered_start(total, 80, 2);
        assert_eq!(start, (80 - total) / 2);
        let mut f = RowFlow::with_start(start, 80, 2);
        let s0 = f.place(10).unwrap();
        assert_eq!((s0.start, s0.end), (start, start + 10));
        assert_eq!(f.place(20).unwrap().start, start + 12);
        assert_eq!(f.place(5).unwrap().start, start + 34);
        // Wide item clamps into the row, following items overflow-stop.
        assert_eq!(f.place(200).unwrap().end, 80);
        assert_eq!(f.place(1), None);
        // Fallback start when the row cannot center.
        assert_eq!(RowFlow::centered_start(100, 80, 2), 2);
    }

    #[test]
    fn cover_rect_ceil_bias_and_clamp() {
        let cell = CellPx::new(8, 16);
        let screen = GridSize::new(20, 10);
        // 84px wide -> ceil(84/8) = 11 cols (never 10: docs/63 over-count).
        let r = cell
            .cover_rect(GridPos::new(0, 0), PxExtent::new(84, 16), screen)
            .unwrap();
        assert_eq!((r.width, r.height), (11, 1));
        // Clamped to the screen edge.
        let r = cell
            .cover_rect(GridPos::new(15, 0), PxExtent::new(800, 800), screen)
            .unwrap();
        assert_eq!((r.x, r.width), (15, 5));
        // Fully outside / empty -> None.
        assert!(cell.cover_rect(GridPos::new(20, 0), PxExtent::new(8, 8), screen).is_none());
        assert!(cell.cover_rect(GridPos::new(0, 0), PxExtent::zero(), screen).is_none());
    }
}
