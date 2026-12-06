//! Unit-typed geometry primitives (docs/65 Rule 3 for numbers).
//!
//! The bug class this removes: `usize` is simultaneously the currency of
//! device pixels, cell columns, and slice indices, so a px value passed
//! where a column count is expected compiles fine. The rule of the house:
//! **one transparent type per physical unit, converted only at named
//! boundaries** — cells already had `Rect`/`GridSize`/`GridPos`; pixels and
//! row spans did not. `#[repr(transparent)]`-shaped structs with `const fn`
//! constructors and the cast confined to slice indexing: zero runtime cost.

use crate::layout::bsp::{CellPx, GridPos, GridSize, Rect};

// ---------------------------------------------------------------------------
// Unit boundary conversions (docs/65 Rule 3)
//
// The layout/render domain is `usize` (arithmetic that must not overflow in
// debug), while the storage types are narrow on purpose: a screen position
// fits `u16`, a wire index fits `u8`. A raw `as` between them is the bug the
// rule exists to catch — `70_000 as u16` is 4464, not an error. So every
// crossing goes through ONE named, saturating function per unit, and a call
// site that gets a too-big value clamps instead of silently wrapping.
// ---------------------------------------------------------------------------

/// Cell coordinate/count (`usize`) → the `u16` a geometry field stores.
/// Saturates: no screen is 65536 cells wide, so a bigger number means a
/// caller lost a bound, and pinning it to the edge is recoverable — a
/// wrap-around is not.
#[inline]
#[must_use]
pub fn cells(v: usize) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

/// Byte/string length (`usize`) → the `u32` a record or wire field stores.
#[inline]
#[must_use]
pub fn count(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// A `u32` extent (pixel math, image sizes) → the `u16` a cell-space rect
/// field stores.
#[inline]
#[must_use]
pub fn cells32(v: u32) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

/// `u16` CSI/SGR parameter → the `u8` the protocol encodes. An out-of-range
/// parameter saturates rather than aliasing to a different color/attribute
/// (xterm tolerance: `38;2;999;0;0` is bright red, not black).
#[inline]
#[must_use]
pub fn param(v: u16) -> u8 {
    u8::try_from(v).unwrap_or(u8::MAX)
}

/// Same as [`param`] for a value that already widened to `u32` (color packs,
/// stored ids).
#[inline]
#[must_use]
pub fn param32(v: u32) -> u8 {
    u8::try_from(v).unwrap_or(u8::MAX)
}

/// Item count (`usize`) → the `u8` a compact record header stores (e.g. how
/// many slots of a fixed pool are live). Saturates at the pool's capacity.
#[inline]
#[must_use]
pub fn param_count(v: usize) -> u8 {
    u8::try_from(v).unwrap_or(u8::MAX)
}

/// A value that is a count by contract but arrives signed (parsed kitty
/// frame parameters, IPC deltas, `libc` returns) → `u32`. Negative is "no
/// extent" (0), oversized is the largest representable extent: both readings
/// keep the consumer inside the grid instead of acting on a wrapped value.
#[inline]
#[must_use]
pub fn nonneg_u32(v: i64) -> u32 {
    if v < 0 {
        return 0;
    }
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Signed value → the `u8` a small wire field holds; negative and oversized
/// both read as "unset" (0), which is the domain these flags use.
#[inline]
#[must_use]
pub fn nonneg_u8(v: i64) -> u8 {
    u8::try_from(v).unwrap_or(0)
}

/// Signed cell delta → the `i8` a signed wire field holds.
#[inline]
#[must_use]
pub fn signed_u8(v: i64) -> i8 {
    i8::try_from(v).unwrap_or(i8::MAX)
}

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
    #[inline]
    #[must_use]
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }

    #[inline]
    #[must_use]
    pub const fn zero() -> Self {
        Self { w: 0, h: 0 }
    }

    /// True when either dimension is zero: nothing to cover.
    #[inline]
    #[must_use]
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
    #[inline]
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// The full width of a row: `[0, cols)`.
    #[inline]
    #[must_use]
    pub const fn across(cols: usize) -> Self {
        Self {
            start: 0,
            end: cols,
        }
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    /// Clamp into `[0, len)` with inversion repair (start <= end).
    /// Total and panic-free: every call site may pass computed bounds.
    #[inline]
    #[must_use]
    pub const fn clamp_to(self, len: usize) -> Self {
        let end = if self.end > len { len } else { self.end };
        let start = if self.start > end { end } else { self.start };
        Self { start, end }
    }

    /// Shift right by `off`, saturating (for pane-local -> screen mapping of
    /// one-column strips).
    #[inline]
    #[must_use]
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
    #[must_use]
    pub fn cover_rect(self, pos: GridPos, extent: PxExtent, screen: GridSize) -> Option<Rect> {
        if extent.is_empty() || pos.col >= screen.width || pos.row >= screen.height {
            return None;
        }
        let cell_w = u32::from(self.width.max(1));
        let cell_h = u32::from(self.height.max(1));
        let cols = extent.w.div_ceil(cell_w);
        let rows = extent.h.div_ceil(cell_h);
        // The guard above proves `pos.col < screen.width`, so the remaining
        // extent is a plain (never wrapping) `usize` count.
        let cols = cols.min(count(screen.width - pos.col));
        let rows = rows.min(count(screen.height - pos.row));
        if cols == 0 || rows == 0 {
            return None;
        }
        Some(Rect::new(
            cells(pos.col),
            cells(pos.row),
            cells32(cols),
            cells32(rows),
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
    #[inline]
    #[must_use]
    pub const fn new(cols: usize, rows: usize) -> Self {
        Self { cols, rows }
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.cols == 0 || self.rows == 0
    }

    /// The measured size as a box at the origin; callers move it with
    /// `Rect::translated` or `Rect::centered_in`.
    #[inline]
    #[must_use]
    pub fn as_rect(self) -> Rect {
        Rect::from_cells(0, 0, self.cols, self.rows)
    }

    /// Componentwise max — the fold for "widest/tallest content wins".
    #[inline]
    #[must_use]
    pub const fn max(self, other: Self) -> Self {
        Self {
            cols: if self.cols > other.cols {
                self.cols
            } else {
                other.cols
            },
            rows: if self.rows > other.rows {
                self.rows
            } else {
                other.rows
            },
        }
    }

    /// Add chrome around content: horizontal pad grows cols, vertical rows.
    #[inline]
    #[must_use]
    pub const fn padded(self, h_pad: usize, v_pad: usize) -> Self {
        Self {
            cols: self.cols.saturating_add(h_pad),
            rows: self.rows.saturating_add(v_pad),
        }
    }

    /// Componentwise min against available space.
    #[inline]
    #[must_use]
    pub const fn fit_within(self, avail: Self) -> Self {
        Self {
            cols: if self.cols < avail.cols {
                self.cols
            } else {
                avail.cols
            },
            rows: if self.rows < avail.rows {
                self.rows
            } else {
                avail.rows
            },
        }
    }
}

impl Rect {
    /// The named crossing for a rect built from `usize` cell arithmetic:
    /// `Rect::new(0, 0, screen.width as u16, screen.height as u16)` and its
    /// four silent truncations become one saturating constructor.
    #[inline]
    #[must_use]
    pub fn from_cells(x: usize, y: usize, width: usize, height: usize) -> Rect {
        Rect::new(cells(x), cells(y), cells(width), cells(height))
    }

    /// The classic popup/overlay placement: `size` centered in `outer`,
    /// saturating to the top-left when it does not fit (which `fit_within`
    /// callers are expected to have run first).
    #[inline]
    #[must_use]
    pub fn centered_in(outer: GridSize, size: CellSize) -> Rect {
        let x = (outer.width.saturating_sub(size.cols)) / 2;
        let y = (outer.height.saturating_sub(size.rows)) / 2;
        Rect::new(cells(x), cells(y), cells(size.cols), cells(size.rows))
    }

    /// Uniform border inset: the content area of a bordered box.
    #[inline]
    #[must_use]
    pub const fn inset_all(self, n: u16) -> Rect {
        Rect {
            x: self.x.saturating_add(n),
            y: self.y.saturating_add(n),
            width: {
                let w = self.width.saturating_sub(2 * n);
                if w == 0 { 1 } else { w }
            },
            height: self.height.saturating_sub(2 * n),
        }
    }
}

/// Cell-space box model: the gutter between a box and its content, or
/// between two sibling boxes. Deliberately the *whole* of our CSS
/// vocabulary — no nesting algorithm, no percentages, no cascade. Compose
/// by insetting a `Rect` or by adding a `RowFlow` gap; anything that needs
/// more is a layout feature that should own that math, not a call site
/// re-deriving `x + 1 .. right - 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Insets {
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
    pub left: u16,
}

impl Insets {
    pub const ZERO: Self = Self {
        top: 0,
        right: 0,
        bottom: 0,
        left: 0,
    };

    #[inline]
    #[must_use]
    pub const fn all(n: u16) -> Self {
        Self {
            top: n,
            right: n,
            bottom: n,
            left: n,
        }
    }

    #[inline]
    #[must_use]
    pub const fn symmetric(vertical: u16, horizontal: u16) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    /// Total columns consumed by left + right.
    #[inline]
    #[must_use]
    pub const fn cols(self) -> u16 {
        self.left.saturating_add(self.right)
    }

    /// Total rows consumed by top + bottom.
    #[inline]
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.top.saturating_add(self.bottom)
    }
}

impl Rect {
    /// The content box of `self`: shrink by padding, saturating to empty
    /// (an over-padded box yields a zero-area rect, never a wrapped negative).
    #[inline]
    #[must_use]
    pub const fn inset(self, padding: Insets) -> Rect {
        Rect::new(
            self.x.saturating_add(padding.left),
            self.y.saturating_add(padding.top),
            self.width.saturating_sub(padding.cols()),
            self.height.saturating_sub(padding.rows()),
        )
    }

    /// The margin box of `self`: grow by the outer gutter. `inset` is the
    /// exact inverse whenever the box has room.
    #[inline]
    #[must_use]
    pub const fn margin(self, gutter: Insets) -> Rect {
        Rect::new(
            self.x.saturating_sub(gutter.left),
            self.y.saturating_sub(gutter.top),
            self.width.saturating_add(gutter.cols()),
            self.height.saturating_add(gutter.rows()),
        )
    }

    /// One-row compositing span, derived from the box instead of each
    /// caller passing `x .. right`.
    #[inline]
    #[must_use]
    pub const fn content_span(self) -> ColSpan {
        ColSpan::new(self.x as usize, self.right() as usize)
    }
}

/// Which edge a fixed chrome band occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
}

/// The screen divided into its chrome band (tab bar, status line) and the
/// content area that remains. THE owner of the `rows - 1` / `base_y`
/// arithmetic: every feature that needs pane space asks this, so the
/// reservation can never be recomputed with a different case in mind (the
/// stray-glyph class came from panes and the bar disagreeing about which
/// row is the bar's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenLayout {
    pub screen: Rect,
    pub chrome: Rect,
    pub content: Rect,
}

impl ScreenLayout {
    /// No chrome: content is the whole screen, chrome is an empty band on
    /// `edge` (so `chrome.y` is still a valid row for callers that read it).
    #[inline]
    #[must_use]
    pub fn full(screen: Rect) -> Self {
        Self::with_chrome(screen, Edge::Bottom, 0)
    }

    /// Split `screen` into a `band`-row chrome rect on `edge` and the
    /// remaining content. A band taller than the screen takes everything.
    #[inline]
    #[must_use]
    pub fn with_chrome(screen: Rect, edge: Edge, band: u16) -> Self {
        let band = band.min(screen.height);
        let content_h = screen.height.saturating_sub(band);
        let (chrome_y, content_y) = match edge {
            Edge::Top => (screen.y, screen.y.saturating_add(band)),
            Edge::Bottom => (screen.y.saturating_add(content_h), screen.y),
        };
        Self {
            screen,
            chrome: Rect::new(screen.x, chrome_y, screen.width, band),
            content: Rect::new(screen.x, content_y, screen.width, content_h),
        }
    }

    /// Rows a feature may paint pane content into.
    #[inline]
    #[must_use]
    pub const fn content_rows(self) -> std::ops::Range<usize> {
        let start = self.content.y as usize;
        start..self.content.bottom() as usize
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
    #[inline]
    #[must_use]
    pub const fn new(avail: usize, gap: usize) -> Self {
        Self {
            cursor: 0,
            gap,
            avail,
        }
    }

    /// Start the flow at an offset (e.g. a centering computation).
    #[inline]
    #[must_use]
    pub const fn with_start(cursor: usize, avail: usize, gap: usize) -> Self {
        Self { cursor, gap, avail }
    }

    /// Total width of `widths` laid out with `gap` between items
    /// (saturating: an over-wide row is handled by `place` overflow).
    #[inline]
    #[must_use]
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
    #[inline]
    #[must_use]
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
        let span =
            ColSpan::new(self.cursor, self.cursor.saturating_add(width)).clamp_to(self.avail);
        self.cursor = span.end.saturating_add(self.gap);
        Some(span)
    }

    #[inline]
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }
}

/// Orders two 2D `(col, row)` grid coordinates in reading order (`start <= end`).
#[inline]
#[must_use]
pub const fn order_grid_points(
    a: (usize, usize),
    b: (usize, usize),
) -> ((usize, usize), (usize, usize)) {
    if a.1 < b.1 || (a.1 == b.1 && a.0 <= b.0) {
        (a, b)
    } else {
        (b, a)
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
    fn insets_compose_as_inverse_boxes() {
        let outer = Rect::new(3, 2, 20, 10);
        let content = outer.inset(Insets::symmetric(1, 2));
        assert_eq!(
            (content.x, content.y, content.width, content.height),
            (5, 3, 16, 8)
        );
        assert_eq!(content.margin(Insets::symmetric(1, 2)), outer);
        // Over-padding saturates to an empty box instead of wrapping.
        let tiny = Rect::new(0, 0, 2, 1).inset(Insets::all(5));
        assert_eq!((tiny.width, tiny.height), (0, 0));
        assert_eq!(Insets::all(2).cols(), 4);
        assert_eq!(Insets::symmetric(1, 3).rows(), 2);
        assert_eq!(Rect::new(4, 0, 6, 1).content_span(), ColSpan::new(4, 10));
    }

    #[test]
    fn screen_layout_tiles_without_overlap() {
        for rows in 0..6u16 {
            for edge in [Edge::Top, Edge::Bottom] {
                let screen = Rect::new(0, 0, 80, rows);
                let layout = ScreenLayout::with_chrome(screen, edge, 1);
                // The two regions never overlap and together fill the screen.
                assert_eq!(layout.chrome.clip(layout.content).grid_size().area(), 0);
                assert_eq!(layout.content.height + layout.chrome.height, rows);
                assert_eq!(layout.content.width, layout.screen.width);
                match edge {
                    Edge::Top => assert_eq!(layout.content.y, layout.chrome.bottom()),
                    Edge::Bottom => assert_eq!(layout.chrome.y, layout.content.bottom()),
                }
                // A band taller than the screen consumes it entirely.
                let huge = ScreenLayout::with_chrome(screen, edge, 99);
                assert_eq!(huge.content.height, 0);
                assert_eq!(huge.chrome.grid_size(), screen.grid_size());
            }
        }
        // Row 0 is the bar for Top; the last row for Bottom — the two
        // conventions that used to be re-derived at six call sites.
        let g = Rect::new(0, 0, 80, 24);
        assert_eq!(ScreenLayout::with_chrome(g, Edge::Top, 1).chrome.y, 0);
        assert_eq!(ScreenLayout::with_chrome(g, Edge::Bottom, 1).chrome.y, 23);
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
        assert!(
            cell.cover_rect(GridPos::new(20, 0), PxExtent::new(8, 8), screen)
                .is_none()
        );
        assert!(
            cell.cover_rect(GridPos::new(0, 0), PxExtent::zero(), screen)
                .is_none()
        );
    }
}
