//! Per-pane Sixel graphics lifecycle (docs/63).
//!
//! The grid never models image pixels — sixel DCS streams are captured and
//! forwarded to the host terminal, which then carries pixels under cells our
//! grid believes to be blanks. That asymmetry is only safe while two facts
//! are tracked together, and this struct is their single owner:
//!
//! ```text
//!                         note_image(rect)
//!   Disarmed ─────────────────────────────► Armed{ overlay: Option<Rect> }
//!      ▲                                          │
//!      │ note_screen_clear (ED2 / alt-screen /    │ a grid-damaged row
//!      │ mode switch): latch cleared, overlay     │ crossing the overlay
//!      │ dropped, compositor full-invalidate      │ forces SENTINEL re-emit
//!      └──────────────────────────────────────────┘ disarm() on scroll ops
//! ```
//!
//! The host-terminal-side mirror (`Compositor::sixel_active` + SENTINEL
//! machinery) stays in the compositor: it models "what the outer screen may
//! still hold", this struct models "what this pane caused and covers".

#[cfg(feature = "sixel")]
mod imp {
use crate::layout::bsp::{CellPx, GridPos, GridSize, Rect};
use crate::term::damage::DamageTracker;
use crate::layout::geom::{PxExtent, count};

/// Pane-local Sixel lifecycle: emitted flag and currently-covered cell rect.
#[derive(Default)]
pub struct SixelState {
    /// A live image was forwarded and the host may still show it.
    emitted: bool,
    /// Cell rect (pane-local virtual grid) currently carrying host pixels.
    overlay: Option<Rect>,
    /// Rows where a cell write or erase actually overlapped `overlay` columns.
    touched_rows: DamageTracker,
}

impl SixelState {
    /// A sixel DCS was just forwarded: re-arm the overlay for the covered
    /// rect (None when the extent is unknowable → whole-pane fallback).
    #[inline]
    pub fn note_image(&mut self, covered: Option<Rect>) {
        self.emitted = true;
        self.overlay = covered;
        self.touched_rows.clear();
    }

    /// Drops the live image and overlay tracking (screen clear / alt-screen / resize).
    #[inline]
    pub fn clear(&mut self) {
        self.emitted = false;
        self.overlay = None;
        self.touched_rows.clear();
    }

    #[inline]
    #[must_use]
    pub fn is_unbounded(&self) -> bool {
        self.emitted && self.overlay.is_none()
    }

    /// Cells the host may currently paint pixels over (docs/63 forcing rule:
    /// render re-emits rows whose cells were actually written inside this rect).
    #[inline]
    #[must_use]
    pub fn overlay(&self) -> Option<Rect> {
        self.overlay
    }

    /// Records a cell span write `[start_col, end_col)` on `row` so render
    /// only forces re-emission when the write overlaps the active overlay.
    #[inline]
    pub fn note_span_write(&mut self, row: usize, start_col: usize, end_col: usize) {
        if let Some(ov) = self.overlay
            && crate::vte::host::rect_overlaps_span(ov, row, start_col, end_col)
        {
            self.touched_rows.mark_row(row);
        }
    }

    #[inline]
    pub fn take_touched_rows(&mut self) -> DamageTracker {
        std::mem::take(&mut self.touched_rows)
    }

    /// Content shifted (scroll region ops): coordinates go stale; rows are
    /// re-emitted wholesale by the scroll's damage anyway.
    #[inline]
    pub fn disarm(&mut self) {
        self.overlay = None;
        self.touched_rows.clear();
    }

    /// A new image was forwarded, emitted at `pos`: size it from the stream,
    /// convert to covered cells, and re-arm (the single entry point).
    #[inline]
    pub fn arm_from_payload(
        &mut self,
        payload: &[u8],
        pos: GridPos,
        screen: GridSize,
        cell: CellPx,
    ) {
        let covered = image_pixels(payload).and_then(|extent| cell.cover_rect(pos, extent, screen));
        self.note_image(covered);
    }
}

impl crate::vte::host::PixelSource for SixelState {
    #[inline]
    fn clear(&mut self) {
        SixelState::clear(self);
    }

    #[inline]
    fn disarm(&mut self) {
        SixelState::disarm(self);
    }

    #[inline]
    fn note_span_write(&mut self, row: usize, start_col: usize, end_col: usize) {
        SixelState::note_span_write(self, row, start_col, end_col);
    }

    #[inline]
    fn take_layer(&mut self) -> (crate::vte::host::OverlayLayer, bool) {
        let mut rects = crate::vte::graphics::RectList::default();
        if let Some(ov) = self.overlay {
            rects.push(ov);
        }
        (
            crate::vte::host::OverlayLayer::new(rects, self.take_touched_rows()),
            self.is_unbounded(),
        )
    }
}

/// One sixel graphic column / one band covers exactly 6 pixels.
const SIXEL_COLUMN_PX: usize = 6;
const SIXEL_BAND_PX: usize = 6;

/// Pixel extent of a sixel image: one fold pass over the data stream.
/// A declared raster header (`"…`, DEC's DECGCR) wins when present — it is
/// exact — otherwise the paint runs are measured (conservative, see
/// `PaintCursor`). Grammar is DEC's; the trust order is ours.
pub(super) fn image_pixels(payload: &[u8]) -> Option<PxExtent> {
    let mut envelope = PaintCursor::default();
    for op in (SixelLexer { rest: payload }) {
        envelope.apply(op);
    }
    envelope
        .extent_px()
        .map(|(w, h)| PxExtent::new(count(w), count(h)))
}

/// DEC data-stream grammar position. Every byte resolves to exactly one op;
/// parameter bytes (`!N<char>`, `#reg[;comp…]`, `"a;b;c;d`) are consumed by
/// the lexer, so `PaintCursor` never sees raw digits it could misread.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum SixelOp {
    Paint(usize),
    CarriageReturn,
    NextBand,
    StackBand,
    /// DECGCR `"nx;ny;wpx;hpx`: authoritative declared image size.
    Raster {
        width_px: usize,
        height_px: usize,
    },
    /// Color controls / unrecognized bytes: no envelope effect.
    Control,
}

/// DEC's shared numeric-parameter grammar: the longest leading run of
/// `digit[;digit]*`. One rule, two callers — the `"` arm parses those fields
/// as raster sizes, the `#` arm skips them as color parameters.
fn numeric_field_span(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|&b| !(b.is_ascii_digit() || b == b';'))
        .unwrap_or(bytes.len());
    &bytes[..end]
}

/// Sixel graphic chars are the range 0x3F–0x7A (`?`, `@`, `A`–`Z`,
/// ``[ \ ] ^ _ ` ``, `a`–`z`); the bitmap bits ride their ASCII value.
/// Digits are *parameter-only* — never standalone graphics.
#[inline]
fn is_graphic(b: u8) -> bool {
    matches!(b, 0x3F..=0x7A)
}

/// Borrowed token stream over the payload: iteration shrinks a slice, so no
/// index bookkeeping and no peek-clone gymnastics.
struct SixelLexer<'a> {
    rest: &'a [u8],
}

impl Iterator for SixelLexer<'_> {
    type Item = SixelOp;

    fn next(&mut self) -> Option<SixelOp> {
        let (b, tail) = self.rest.split_first()?;
        self.rest = tail;
        let op = match *b {
            b'$' => SixelOp::CarriageReturn,
            b'-' => SixelOp::NextBand,
            b'+' => SixelOp::StackBand,
            b'"' => self.raster_op(),
            b'#' => {
                self.skip_numeric_params();
                SixelOp::Control
            }
            b'!' => self.repeat_op(),
            b if is_graphic(b) => SixelOp::Paint(1),
            _ => SixelOp::Control, // ESC, ST, digits-as-strays, ';'...
        };
        Some(op)
    }
}

impl SixelLexer<'_> {
    /// DECGCR: `"nx;ny;wpx;hpx`. The numeric span is consumed either way —
    /// those bytes are parameters, never graphics; an unparseable header just
    /// loses the declaration (measurement may still cover it).
    fn raster_op(&mut self) -> SixelOp {
        let span = numeric_field_span(self.rest);
        self.rest = &self.rest[span.len()..];
        let mut fields = span
            .split(|&b| b == b';')
            .map(|part| std::str::from_utf8(part).ok()?.parse::<usize>().ok());
        match (
            fields.next().flatten(),
            fields.next().flatten(),
            fields.next().flatten(),
            fields.next().flatten(),
        ) {
            (Some(_nx), Some(_ny), Some(width_px), Some(height_px)) => SixelOp::Raster {
                width_px,
                height_px,
            },
            _ => SixelOp::Control,
        }
    }

    /// GCO `#reg[;comp…]` parameter list, same numeric span grammar.
    fn skip_numeric_params(&mut self) {
        let span = numeric_field_span(self.rest);
        self.rest = &self.rest[span.len()..];
    }

    /// Repeat introducer `!N<char>`: a run only counts if a real graphic
    /// char follows the count, so `!12$` keeps its carriage return.
    fn repeat_op(&mut self) -> SixelOp {
        let mut n = 0usize;
        while let Some((&d, tail)) = self.rest.split_first() {
            if !d.is_ascii_digit() {
                break;
            }
            n = n * 10 + (d - b'0') as usize;
            self.rest = tail;
        }
        match self.rest.split_first() {
            Some((&c, tail)) if is_graphic(c) => {
                self.rest = tail;
                SixelOp::Paint(n)
            }
            _ => SixelOp::Control,
        }
    }
}

/// The envelope of a sixel data stream: the raster cursor, the widest band
/// reached, and any declared size. Movement rules are DEC's (`$` rewinds
/// within a band, `-` stacks the next band, `+` stacks without rewinding);
/// the counting policy is ours, so `apply`/`extent_px` own the trust order.
#[derive(Default)]
struct PaintCursor {
    /// Column position inside the current band.
    col: usize,
    /// Highest column reached by any band so far.
    widest: usize,
    /// Extra bands stacked beyond the implicit first one.
    stacked_bands: usize,
    /// Declared raster size, if the stream stated one.
    declared: Option<(usize, usize)>,
}

impl PaintCursor {
    /// Paint `n` graphic columns; tracks the max immediately so `+`
    /// (stack-without-rewind) cannot lose a wide band.
    #[inline]
    fn paint(&mut self, n: usize) {
        self.col += n;
        self.widest = self.widest.max(self.col);
    }

    #[inline]
    fn carriage_return(&mut self) {
        self.col = 0;
    }

    #[inline]
    fn next_band(&mut self) {
        self.col = 0;
        self.stacked_bands += 1;
    }

    #[inline]
    fn stack_band(&mut self) {
        self.stacked_bands += 1;
    }

    /// Fold one lexer token into the envelope.
    fn apply(&mut self, op: SixelOp) {
        match op {
            SixelOp::Paint(n) => self.paint(n),
            SixelOp::CarriageReturn => self.carriage_return(),
            SixelOp::NextBand => self.next_band(),
            SixelOp::StackBand => self.stack_band(),
            SixelOp::Raster {
                width_px,
                height_px,
            } => self.declared = Some((width_px, height_px)),
            SixelOp::Control => {}
        }
    }

    /// Coverage in pixels. Declared wins when present — it is exact;
    /// measurement is the fallback. Over-estimating via measurement is
    /// harmless (redundant re-emission); under-estimating would miss an
    /// erase, so the measured branch keeps trailing bands and maxes early.
    fn extent_px(&self) -> Option<(usize, usize)> {
        self.declared.or_else(|| {
            if self.widest == 0 {
                return None;
            }
            Some((
                self.widest * SIXEL_COLUMN_PX,
                (self.stacked_bands + 1) * SIXEL_BAND_PX,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_raster_wins_and_malformed_falls_back_to_measurement() {
        // chafa/rmpc style DECGCR header.
        assert_eq!(
            image_pixels(b"\"1;1;480;360#0????"),
            Some(PxExtent::new(480, 360))
        );
        assert_eq!(image_pixels(b"\"1;1;80;64"), Some(PxExtent::new(80, 64)));
        // Malformed header: the declaration is dropped, but the paint runs
        // still measure — better than knowing nothing.
        assert_eq!(image_pixels(b"\"1;1????"), Some(PxExtent::new(24, 6)));
        // Malformed header, no graphics: no extent.
        assert_eq!(image_pixels(b"\"1;1"), None);
    }

    #[test]
    fn measured_runs_convert_at_the_sixel_raster_rate() {
        // 3 bands of 10 columns => 10*6 x 3*6 px.
        assert_eq!(
            image_pixels(b"??????????-??????????-??????????"),
            Some(PxExtent::new(60, 18))
        );
        // Graphic chars are the full 0x3F–0x7A range: chafa bitmap digits
        // are ASCII letters, not '?'.
        assert_eq!(image_pixels(b"abcdefghij"), Some(PxExtent::new(60, 6)));
        // Bare digits are parameter material, never standalone graphics.
        assert_eq!(image_pixels(b"123"), None);
        // !N repeat: 100 columns, one band.
        assert_eq!(image_pixels(b"!100?"), Some(PxExtent::new(600, 6)));
        // '#' GCO parameter digits are not graphics — including ';'-continued
        // palette params (`#1;3;5;6`).
        assert_eq!(image_pixels(b"#0???"), Some(PxExtent::new(18, 6)));
        assert_eq!(image_pixels(b"#1;3;5;6??"), Some(PxExtent::new(12, 6)));
        // A repeat count is only a repeat if a graphic char follows it;
        // `!5` or `!12$` paints nothing (and `$` keeps its own meaning).
        assert_eq!(image_pixels(b"!5"), None);
        assert_eq!(image_pixels(b"!12?"), Some(PxExtent::new(72, 6)));
    }

    #[test]
    fn arm_from_payload_produces_covered_cells() {
        // 40x64px at (9,2) with 8x16 cells => 5x4 covered cells.
        let mut s = SixelState::default();
        s.arm_from_payload(
            b"\"1;1;40;64#0~",
            GridPos::new(9, 2),
            GridSize::new(40, 10),
            CellPx::new(8, 16),
        );
        assert_eq!(
            s.overlay().map(|r| (r.x, r.y, r.width, r.height)),
            Some((9, 2, 5, 4))
        );
    }

    #[test]
    fn state_machine_transitions() {
        let screen = GridSize::new(20, 10);
        let cell = CellPx::new(8, 16);
        let mut s = SixelState::default();
        assert_eq!(s.overlay(), None);

        // Arm near the right/bottom edge: clamped to cells remaining.
        // 32x32px = 4x2 cells; at (16,8) of a 20x10 screen both fit exactly.
        s.arm_from_payload(b"\"1;1;32;32", GridPos::new(16, 8), screen, cell);
        assert_eq!(s.overlay().map(|r| (r.width, r.height)), Some((4, 2)));

        // Clear drops both emitted flag and overlay.
        s.clear();
        assert_eq!(s.overlay(), None);
        assert!(!s.emitted);

        // Re-arm by a new image, then scroll: overlay drops while emitted remains.
        s.arm_from_payload(b"\"1;1;16;16", GridPos::new(0, 0), screen, cell);
        s.disarm();
        assert_eq!(s.overlay(), None);
        assert!(s.is_unbounded());

        // Cursor already off-screen: no overlay (nothing to force).
        s.clear();
        s.arm_from_payload(b"\"1;1;16;16", GridPos::new(25, 1), screen, cell);
        assert_eq!(s.overlay(), None);
    }
}
}

#[cfg(feature = "sixel")]
pub use imp::SixelState;

#[cfg(not(feature = "sixel"))]
mod noop {
    use crate::layout::bsp::{CellPx, GridPos, GridSize, Rect};
    use crate::vte::host::{OverlayLayer, PixelSource};

    /// Zero-sized no-op Sixel owner when compiled without `sixel`.
    #[derive(Default)]
    pub struct SixelState;

    impl SixelState {
        #[inline]
        pub fn clear(&mut self) {}

        #[inline]
        #[must_use]
        pub const fn overlay(&self) -> Option<Rect> {
            None
        }

        #[inline]
        pub(crate) fn arm_from_payload(&mut self, _: &[u8], _: GridPos, _: GridSize, _: CellPx) {}
    }

    impl PixelSource for SixelState {
        #[inline]
        fn clear(&mut self) {}

        #[inline]
        fn disarm(&mut self) {}

        #[inline]
        fn note_span_write(&mut self, _: usize, _: usize, _: usize) {}

        #[inline]
        fn take_layer(&mut self) -> (OverlayLayer, bool) {
            (OverlayLayer::default(), false)
        }
    }
}

#[cfg(not(feature = "sixel"))]
pub use noop::SixelState;
