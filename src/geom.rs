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
