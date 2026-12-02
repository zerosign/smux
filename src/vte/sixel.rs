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

use crate::bsp::{CellPx, GridPos, GridSize, Rect};

/// Pane-local Sixel lifecycle: emitted/needs-repaint latches and the
/// currently-covered cell rect, with all transitions as methods.
#[derive(Default)]
pub struct SixelState {
    /// A live image was forwarded and the host may still show it.
    emitted: bool,
    /// Edge latch: the screen was wiped while an image was live, so the
    /// compositor must force-overwrite its region (take_cleared consumer).
    cleared_latch: bool,
    /// Cell rect (pane-local virtual grid) currently carrying host pixels.
    overlay: Option<Rect>,
}

impl SixelState {
    /// A sixel DCS was just forwarded: re-arm the overlay for the covered
    /// rect (None when the extent is unknowable → only full-clear safety).
    #[inline(always)]
    pub fn note_image(&mut self, covered: Option<Rect>) {
        self.emitted = true;
        self.overlay = covered;
    }

    /// The pane's screen was cleared while graphics may be live: drop the
    /// overlay, latch for compositor-wide invalidation (take_cleared).
    #[inline(always)]
    pub fn note_screen_clear(&mut self) {
        if self.emitted {
            self.emitted = false;
            self.cleared_latch = true;
            self.overlay = None;
        }
    }

    /// Render-side consumption of the screen-clear latch.
    #[inline(always)]
    pub fn take_cleared(&mut self) -> bool {
        std::mem::take(&mut self.cleared_latch)
    }

    /// Cells the host may currently paint pixels over (docs/63 forcing rule:
    /// render re-emits grid-damaged rows intersecting this rect).
    #[inline(always)]
    pub fn overlay(&self) -> Option<Rect> {
        self.overlay
    }

    /// Content shifted (scroll region ops): coordinates go stale; rows are
    /// re-emitted wholesale by the scroll's damage anyway.
    #[inline(always)]
    pub fn disarm(&mut self) {
        self.overlay = None;
    }

    /// A new image was forwarded, emitted at `pos`: measure it, convert to
    /// covered cells, and re-arm (the single entry point renderers call).
    #[inline(always)]
    pub fn arm_from_payload(
        &mut self,
        payload: &[u8],
        pos: GridPos,
        screen: GridSize,
        cell: CellPx,
    ) {
        let covered =
            image_pixels(payload).and_then(|(w_px, h_px)| cell.cover_rect(pos, w_px, h_px, screen));
        self.note_image(covered);
    }
}

/// Pixel size of a sixel image, from one of two components:
///
/// 1. **Declared**: a DECGCR raster header (`"1;1;<w>;<h>`) states the
///    size directly — chafa/rmpc always emit one. Trust it.
/// 2. **Measured**: otherwise count what the stream *paints* —
///    `(columns, bands)` of sixel graphics — and convert at sixel's fixed
///    raster rate of 6px per column and per band. Over-counting (a coarse
///    measure) is safe: it only forces extra re-emission, never a missed
///    erase. Under-counting is not, hence the conservative rules below.
pub(super) fn image_pixels(payload: &[u8]) -> Option<(usize, usize)> {
    // A raster header is authoritative even when malformed: we cannot know
    // the size, and scanning header bytes as graphics would over-report.
    if payload.first() == Some(&b'"') {
        return declared_raster_size(payload);
    }
    measure_paint_runs(payload).extent_px()
}

/// One sixel graphic column / one band covers exactly 6 pixels.
const SIXEL_COLUMN_PX: usize = 6;
const SIXEL_BAND_PX: usize = 6;

/// The paint envelope of a sixel data stream: tracks the raster cursor and
/// the widest band it reached, without decoding pixel values. Movement rules
/// are Sixel's own: '$' rewinds within a band, '-' stacks the next band,
/// '+' stacks without rewinding, and each graphic char paints one column.
#[derive(Default)]
struct PaintCursor {
    /// Column position inside the current band.
    col: usize,
    /// Highest column reached by any band so far.
    widest: usize,
    /// Extra bands stacked beyond the implicit first one.
    stacked_bands: usize,
}

impl PaintCursor {
    /// Paint `n` graphic columns; tracks the max immediately so `+`
    /// (stack-without-rewind) cannot lose a wide band.
    #[inline(always)]
    fn paint(&mut self, n: usize) {
        self.col += n;
        self.widest = self.widest.max(self.col);
    }

    #[inline(always)]
    fn carriage_return(&mut self) {
        self.col = 0;
    }

    #[inline(always)]
    fn next_band(&mut self) {
        self.col = 0;
        self.stacked_bands += 1;
    }

    #[inline(always)]
    fn stack_band(&mut self) {
        self.stacked_bands += 1;
    }

    /// Fold one lexer token into the envelope. The cursor's movement rules
    /// are DEC's, its counting policy is ours: paint tracks the running max
    /// so `+` (stack-without-rewind) can never lose a wide band.
    fn apply(&mut self, op: SixelOp) {
        match op {
            SixelOp::Paint(n) => self.paint(n),
            SixelOp::CarriageReturn => self.carriage_return(),
            SixelOp::NextBand => self.next_band(),
            SixelOp::StackBand => self.stack_band(),
            SixelOp::Control => {}
        }
    }

    /// Coverage in pixels; `None` when nothing was ever painted. The first
    /// band is implicit, and over-estimating trailing bands is harmless —
    /// the overlay may only ever force redundant re-emission, never miss one.
    fn extent_px(&self) -> Option<(usize, usize)> {
        if self.widest == 0 {
            return None;
        }
        Some((
            self.widest * SIXEL_COLUMN_PX,
            (self.stacked_bands + 1) * SIXEL_BAND_PX,
        ))
    }
}

/// One semantic position of the sixel data stream. Every byte resolves to
/// exactly one op; parameter bytes (`!N`, `#P;P;P`) are consumed by the
/// lexer, so `PaintCursor` never sees raw digits it could misread.
#[derive(Debug, PartialEq, Eq)]
enum SixelOp {
    Paint(usize),
    CarriageReturn,
    NextBand,
    StackBand,
    /// Color/terminator controls: no envelope effect.
    Control,
}

/// Borrowed token stream over the payload — no index bookkeeping.
/// `!` runs and `#` GCO parameters (including `;digit` continuations) are
/// absorbed here, keeping DEC's grammar knowledge out of the cursor.
fn sixel_ops(payload: &[u8]) -> impl Iterator<Item = SixelOp> + '_ {
    let mut it = payload.iter().copied().peekable();
    std::iter::from_fn(move || {
        let b = it.next()?;
        let op = match b {
            b'$' => SixelOp::CarriageReturn,
            b'-' => SixelOp::NextBand,
            b'+' => SixelOp::StackBand,
            b'?' | b'0'..=b'9' => SixelOp::Paint(1),
            b'!' => {
                let mut n = 0usize;
                while it.peek().is_some_and(|d| d.is_ascii_digit()) {
                    n = n * 10 + (it.next().unwrap() - b'0') as usize;
                }
                // Only a real graphic char after the count repeats; anything
                // else ($, -, ESC, end) stays for its own token.
                if it.peek().is_some_and(|c| matches!(c, b'?' | b'0'..=b'9')) {
                    it.next();
                    SixelOp::Paint(n)
                } else {
                    SixelOp::Control
                }
            }
            b'#' => {
                // GCO parameters: digits, continued by ';'-digit runs.
                loop {
                    while it.peek().is_some_and(|d| d.is_ascii_digit()) {
                        it.next();
                    }
                    if it.peek() == Some(&b';')
                        && it.clone().nth(1).is_some_and(|d| d.is_ascii_digit())
                    {
                        it.next();
                    } else {
                        break;
                    }
                }
                SixelOp::Control
            }
            _ => SixelOp::Control, // ESC, ST, whitespace, ';'...
        };
        Some(op)
    })
}

/// Fold the token stream into the paint envelope.
fn measure_paint_runs(payload: &[u8]) -> PaintCursor {
    let mut cur = PaintCursor::default();
    for op in sixel_ops(payload) {
        cur.apply(op);
    }
    cur
}

fn declared_raster_size(payload: &[u8]) -> Option<(usize, usize)> {
    let rest = payload.strip_prefix(b"\"".as_slice())?;
    let head_end = rest
        .iter()
        .position(|&b| !(b.is_ascii_digit() || b == b';'))
        .unwrap_or(rest.len());
    let mut fields = rest[..head_end]
        .split(|&b| b == b';')
        .map(|part| std::str::from_utf8(part).ok()?.parse::<usize>().ok());
    let _origin_x = fields.next()??;
    let _origin_y = fields.next()??;
    let width = fields.next()??;
    let height = fields.next()??;
    Some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_raster_size_is_trusted() {
        // chafa/rmpc style DECGCR header.
        assert_eq!(image_pixels(b"\"1;1;480;360#0~..."), Some((480, 360)));
        assert_eq!(image_pixels(b"\"1;1;80;64"), Some((80, 64)));
        // Fewer than four fields: not a raster header, falls through.
        assert_eq!(image_pixels(b"\"1;1"), None);
    }

    #[test]
    fn measured_runs_convert_at_the_sixel_raster_rate() {
        // 3 bands of 10 columns => 10*6 x 3*6 px.
        assert_eq!(
            image_pixels(b"??????????-??????????-??????????"),
            Some((60, 18))
        );
        // !N repeat: 100 columns, one band.
        assert_eq!(image_pixels(b"!100?"), Some((600, 6)));
        // '#' GCO parameter digits are not graphics — including ';'-continued
        // palette params (`#1;3;5;6`), which the old loop over-counted.
        assert_eq!(image_pixels(b"#0???"), Some((18, 6)));
        assert_eq!(image_pixels(b"#1;3;5;6??"), Some((12, 6)));
        // A repeat count is only a repeat if a graphic char follows it;
        // `!5` or `!12$` paints nothing (and `$` keeps its own meaning).
        assert_eq!(image_pixels(b"!5"), None);
        assert_eq!(image_pixels(b"!12?"), Some((72, 6)));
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

        // Screen clear: overlay gone, cleared latch raised exactly once.
        s.note_screen_clear();
        assert_eq!(s.overlay(), None);
        assert!(s.take_cleared());
        assert!(!s.take_cleared(), "latch is edge-triggered");

        // Re-arm by a new image, then scroll: overlay drops without a
        // screen-clear latch (scroll damage re-emits rows itself).
        s.arm_from_payload(b"\"1;1;16;16", GridPos::new(0, 0), screen, cell);
        s.disarm();
        assert_eq!(s.overlay(), None);
        assert!(!s.take_cleared(), "disarm is not a screen clear");

        // Cursor already off-screen: no overlay (nothing to force).
        s.arm_from_payload(b"\"1;1;16;16", GridPos::new(25, 1), screen, cell);
        assert_eq!(s.overlay(), None);
    }
}
