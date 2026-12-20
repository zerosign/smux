use crate::layout::bsp::{GridPos, GridSize, Rect, SplitAxis, SplitLine};
use crate::term::cell::TerminalCell;
use crate::term::damage::DamageTracker;
use crate::layout::geom::{cells, param_count};

#[derive(Debug, Clone)]
pub struct Viewport {
    rect: Rect,
    cursor: GridPos,
    scroll_offset: usize,
    damage: DamageTracker,
}

impl Viewport {
    #[must_use]
    pub fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        let mut damage = DamageTracker::new();
        damage.mark_all(height as usize);
        Self {
            rect: Rect::new(x, y, width, height),
            cursor: GridPos::ZERO,
            scroll_offset: 0,
            damage,
        }
    }

    #[inline]
    #[must_use]
    pub const fn bound(&self) -> Rect {
        Rect::new(
            self.rect.x,
            self.rect.y,
            if self.rect.width > 0 { self.rect.width } else { 1 },
            if self.rect.height > 0 { self.rect.height } else { 1 },
        )
    }

    #[inline]
    pub fn resize(&mut self, rect: Rect) {
        self.rect = rect;
        self.damage.mark_all(rect.height as usize);
    }

    #[inline]
    #[must_use]
    pub const fn cursor(&self) -> GridPos {
        self.cursor
    }

    #[inline]
    pub fn sync_cursor(&mut self, pos: GridPos) {
        self.cursor = pos;
    }

    #[inline]
    #[must_use]
    pub const fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    #[inline]
    pub fn scroll_to(&mut self, offset: usize) {
        self.scroll_offset = offset;
    }

    #[inline]
    pub fn clamp_scroll(&mut self, max: usize) {
        self.scroll_offset = self.scroll_offset.min(max);
    }

    #[inline]
    #[must_use]
    pub const fn damage(&self) -> &DamageTracker {
        &self.damage
    }

    #[inline]
    pub fn mark_damaged(&mut self) {
        self.damage.mark_all(self.rect.height as usize);
    }

    #[inline]
    pub fn clear_damage(&mut self) {
        self.damage.clear();
    }
}

impl crate::vte::VteViewport for Viewport {
    #[inline]
    fn mark_row(&mut self, row: usize) {
        self.damage.mark_row(row);
    }

    #[inline]
    fn mark_range(&mut self, rows: std::ops::RangeInclusive<usize>) {
        self.damage.mark_range(rows);
    }

    #[inline]
    fn mark_all(&mut self, rows: usize) {
        self.damage.mark_all(rows);
    }

    #[inline]
    fn sync_cursor(&mut self, pos: GridPos) {
        Viewport::sync_cursor(self, pos);
    }
}

pub struct Compositor {
    front: Vec<TerminalCell>,
    back: Vec<TerminalCell>,
    pub cols: usize,
    pub rows: usize,
    damage: DamageTracker,
    live_pixels: Vec<Rect>,
}

impl Compositor {
    #[must_use]
    pub fn new(cols: usize, rows: usize) -> Self {
        let size = cols * rows;
        let mut damage = DamageTracker::new();
        damage.mark_all(rows);

        Self {
            front: vec![TerminalCell::default(); size],
            back: vec![TerminalCell::SENTINEL; size],
            cols,
            rows,
            damage,
            live_pixels: Vec::new(),
        }
    }

    /// Whether the host currently holds forwarded pixels in any live rect.
    #[inline]
    #[must_use]
    pub fn has_live_pixels(&self) -> bool {
        !self.live_pixels.is_empty()
    }

    /// Forces every previously live pixel rect to re-emit on the next diff.
    pub fn invalidate_pixels(&mut self) {
        for rect in std::mem::take(&mut self.live_pixels) {
            self.force_reemit(rect);
        }
    }

    /// Declaratively reconciles screen rects carrying forwarded host pixels.
    /// Any previously live rect absent from `next` is force-reemitted so the
    /// outer terminal overwrites leftover pixels on the next diff.
    pub fn sync_pixels(&mut self, next: Vec<Rect>) {
        let prev = std::mem::replace(&mut self.live_pixels, next);
        for old in prev {
            if !self.live_pixels.contains(&old) {
                self.force_reemit(old);
            }
        }
    }

    /// Marks one screen rect as "host content unknown" so the next diff
    /// re-emits those cells even if the grid thinks they are unchanged —
    /// overwriting forwarded host pixels when cleared, resized, or overwritten.
    pub fn force_reemit(&mut self, rect: Rect) {
        let last_row = rect.bottom().min(cells(self.rows));
        let c0 = (rect.x as usize).min(self.cols);
        let c1 = (rect.right() as usize).min(self.cols);
        if c0 >= c1 {
            return;
        }
        for r in (rect.y as usize).min(self.rows)..last_row as usize {
            let row = &mut self.back[r * self.cols..(r + 1) * self.cols];
            row[c0..c1].fill(TerminalCell::SENTINEL);
            self.damage.mark_row(r);
        }
    }

    #[inline]
    #[must_use]
    pub const fn size(&self) -> GridSize {
        GridSize::new(self.cols, self.rows)
    }

    #[inline]
    #[must_use]
    pub fn front_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.front[start..start + self.cols]
    }

    #[inline]
    pub fn front_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.front[start..start + self.cols]
    }

    /// Returns a mutable slice of a front-buffer row and marks that row dirty in `damage`.
    #[inline]
    pub fn front_row_dirty_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        self.damage.mark_row(row);
        let start = row * self.cols;
        &mut self.front[start..start + self.cols]
    }

    /// Marks every row dirty so the next frame re-diffs the full screen.
    #[inline]
    pub fn mark_all_dirty(&mut self) {
        self.damage.mark_all(self.rows);
    }

    /// Marks the entire backing mirror as unknown and dirties all rows.
    #[inline]
    pub fn force_full_redraw(&mut self) {
        self.back.fill(TerminalCell::SENTINEL);
        self.damage.mark_all(self.rows);
    }

    /// Diffs damaged front-buffer rows against the backing mirror into `scope`.
    pub fn diff_to(
        &mut self,
        scope: &mut crate::ui::sink::FrameScope<'_>,
        extras: Option<&crate::ui::simd::RenderExtras>,
    ) {
        crate::ui::simd::diff_and_render_rows_with_extras(
            &self.front,
            &mut self.back,
            &self.damage,
            self.cols,
            scope,
            extras,
        );
    }

    /// Clears all accumulated row damage after a frame has been flushed.
    #[inline]
    pub fn clear_damage(&mut self) {
        self.damage.clear();
    }

    /// Starts an E2E render transaction backed by [`FrameTx`] with RAII abort-on-drop.
    pub fn begin_render_tx<'a, S: crate::ui::sink::FrameSink>(
        &'a mut self,
        display: &'a mut crate::ui::sink::Display<S>,
    ) -> impl FrameTx + 'a {
        display.buf.clear();
        RenderTx {
            compositor: self,
            display,
            sync_started: false,
            frame_finished: false,
            committed: false,
        }
    }

    #[inline]
    #[must_use]
    pub fn back_row(&self, row: usize) -> &[TerminalCell] {
        let start = row * self.cols;
        &self.back[start..start + self.cols]
    }

    #[inline]
    pub fn back_row_mut(&mut self, row: usize) -> &mut [TerminalCell] {
        let start = row * self.cols;
        &mut self.back[start..start + self.cols]
    }

    /// Copies one pane-grid row into `clipped` at `row_offset`, padding the
    /// remainder with blanks and guarding against clipped wide primaries.
    #[inline]
    pub fn blit_row(&mut self, clipped: Rect, row_offset: usize, src_cells: &[TerminalCell]) {
        let screen_r = clipped.y as usize + row_offset;
        if screen_r >= clipped.bottom() as usize {
            return;
        }
        let x0 = clipped.x as usize;
        let avail = clipped.width as usize;
        let n = src_cells.len().min(avail);
        let front_row = self.front_row_mut(screen_r);
        front_row[x0..x0 + n].copy_from_slice(&src_cells[..n]);
        if n > 0 && front_row[x0 + n - 1].width == 2 {
            front_row[x0 + n - 1] = TerminalCell::default();
        }
        if n < avail {
            front_row[x0 + n..x0 + avail].fill(TerminalCell::default());
        }
        self.damage.mark_row(screen_r);
    }

    /// Applies reverse-video selection colors to `cols` on `screen_r`.
    #[inline]
    pub fn highlight_span(
        &mut self,
        screen_r: usize,
        cols: std::ops::Range<usize>,
        bg: u32,
        fg: u32,
    ) {
        let front_row = self.front_row_mut(screen_r);
        for cell in &mut front_row[cols] {
            cell.attr |= crate::term::pen::attr::REVERSE;
            cell.bg_color = bg;
            cell.fg_color = fg;
        }
        self.damage.mark_row(screen_r);
    }

    /// Fills `rect` (clipped to the screen) with `cell`, marking only rows that changed.
    pub fn fill_rect_diff(&mut self, rect: Rect, cell: TerminalCell) {
        let screen = Rect::new(0, 0, cells(self.cols), cells(self.rows));
        let clipped = rect.clip(screen);
        for r in clipped.y as usize..clipped.bottom() as usize {
            let c0 = clipped.x as usize;
            let c1 = clipped.right() as usize;
            let row = &mut self.front_row_mut(r)[c0..c1];
            let mut row_dirty = false;
            for dst in row {
                if *dst != cell {
                    *dst = cell;
                    row_dirty = true;
                }
            }
            if row_dirty {
                self.damage.mark_row(r);
            }
        }
    }
}

impl SplitLine {
    /// Renders this split border line into `compositor` using `theme` colors.
    pub fn draw(&self, compositor: &mut Compositor, theme: &crate::ui::theme::Theme) {
        let fg = if self.is_active {
            theme.border_active
        } else {
            theme.border_inactive
        };
        let glyph = match self.axis {
            SplitAxis::Vertical => '│',
            SplitAxis::Horizontal => '─',
        };
        let cell = TerminalCell::new(glyph, fg, crate::term::pen::color::DEFAULT_BG);
        compositor.fill_rect_diff(self.rect, cell);
    }
}

/// Zero-overhead static-dispatch interface for UI widgets rendered onto the compositor.
pub trait Widget {
    fn bound(&self) -> Rect;

    /// Recomputes layout bounds for `screen`; docked chrome returns reserved [`Insets`].
    fn layout(&mut self, _screen: GridSize) -> crate::layout::geom::Insets {
        crate::layout::geom::Insets::ZERO
    }

    /// Whether internal state, theme, or bounds changed since the last draw.
    fn is_dirty(&self) -> bool {
        true
    }

    fn draw(&mut self, compositor: &mut Compositor, theme: &crate::ui::theme::Theme);
}

/// Clipped horizontal cell cursor for writing styled spans inside a single compositor row.
pub struct RowCursor<'a> {
    row: &'a mut [TerminalCell],
    col: usize,
    end_col: usize,
}

impl<'a> RowCursor<'a> {
    #[inline]
    pub fn new(row: &'a mut [TerminalCell], span: crate::layout::geom::ColSpan) -> Self {
        let span = span.clamp_to(row.len());
        Self {
            row,
            col: span.start,
            end_col: span.end,
        }
    }

    #[inline]
    pub fn write_str(&mut self, text: &str, fg: u32, bg: u32, bold: bool) {
        for ch in text.chars() {
            // Display cells, not chars: a wide glyph claims its spacer column
            // here, exactly like the VTE grid does, so the compositor's column
            // model and the host terminal's agree. A width-0 (combining) char
            // is kept at one cell — labels are not grapheme-cluster renderers.
            let cells = crate::term::cell::char_cells(ch).max(1);
            if self.col + cells > self.end_col {
                break;
            }
            let mut cell = TerminalCell::new(ch, fg, bg);
            if bold {
                cell.attr = crate::term::pen::attr::BOLD;
            }
            cell.width = param_count(cells);
            self.row[self.col] = cell;
            if cells == 2 {
                self.row[self.col + 1] = TerminalCell::spacer_for(&cell);
            }
            self.col += cells;
        }
    }

    #[inline]
    pub fn fill(&mut self, bg: u32) {
        if self.col < self.end_col {
            let white = crate::term::pen::color::rgb(255, 255, 255);
            self.row[self.col..self.end_col].fill(TerminalCell::new(' ', white, bg));
            self.col = self.end_col;
        }
    }
}

/// Zero-cost E2E frame transaction contract: diff, append overlays/events, then commit.
///
/// Dropping without calling [`FrameTx::commit`] aborts the uncommitted frame cleanly,
/// discarding partial frame bytes and preserving [`Compositor`] damage for retry.
#[must_use = "call .commit(...) to flush the frame, or drop to abort"]
pub trait FrameTx {
    /// Diffs damaged front-buffer rows against the backing mirror into the frame buffer.
    fn diff(&mut self, extras: Option<&crate::ui::simd::RenderExtras>);

    /// Emits a Sixel image at `pos` and latches Sixel-active state on the compositor.
    fn write_sixel(&mut self, pos: crate::layout::bsp::Pos, data: &[u8]);

    /// Closes synchronized-update framing and updates the tracked cursor before post-frame events.
    fn finish_frame(&mut self, cursor: crate::layout::bsp::Pos, style: crate::term::cursor::CursorStyle);

    /// Syncs all sticky out-of-grid host mirrors into the pending frame buffer.
    fn sync_mirrors(&mut self, mirrors: crate::vte::HostMirrors<'_>);

    /// Appends raw pre-formatted escape sequences into the pending frame buffer.
    fn write_raw(&mut self, s: &str);

    /// Appends a Kitty/APC passthrough sequence (`ESC _ <payload> ESC \`).
    fn write_apc(&mut self, payload: &[u8]);

    /// Mutable access to the underlying frame buffer for attention/custom writers.
    fn frame_buf_mut(&mut self) -> &mut crate::ui::sink::FrameBuffer;

    /// Commits the frame: finishes cursor/sync if needed, flushes to the host sink,
    /// and clears compositor damage.
    ///
    /// # Errors
    /// Returns an `io::Error` if flushing the underlying [`FrameSink`](crate::ui::sink::FrameSink) fails.
    fn commit(
        self,
        cursor: crate::layout::bsp::Pos,
        style: crate::term::cursor::CursorStyle,
    ) -> std::io::Result<usize>;
}

pub struct RenderTx<'a, S: crate::ui::sink::FrameSink> {
    compositor: &'a mut Compositor,
    display: &'a mut crate::ui::sink::Display<S>,
    sync_started: bool,
    frame_finished: bool,
    committed: bool,
}

impl<S: crate::ui::sink::FrameSink> FrameTx for RenderTx<'_, S> {
    fn diff(&mut self, extras: Option<&crate::ui::simd::RenderExtras>) {
        let mut scope = crate::ui::sink::FrameScope::resume(
            &mut self.display.buf,
            &mut self.display.cursor,
            &mut self.display.pen,
            self.sync_started,
        );
        self.compositor.diff_to(&mut scope, extras);
        self.sync_started = scope.into_sync_started();
    }

    fn write_sixel(&mut self, pos: crate::layout::bsp::Pos, data: &[u8]) {
        let mut scope = crate::ui::sink::FrameScope::resume(
            &mut self.display.buf,
            &mut self.display.cursor,
            &mut self.display.pen,
            self.sync_started,
        );
        scope.write_sixel(pos, data);
        self.sync_started = scope.into_sync_started();
    }

    fn finish_frame(
        &mut self,
        cursor: crate::layout::bsp::Pos,
        style: crate::term::cursor::CursorStyle,
    ) {
        if self.frame_finished {
            return;
        }
        let scope = crate::ui::sink::FrameScope::resume(
            &mut self.display.buf,
            &mut self.display.cursor,
            &mut self.display.pen,
            self.sync_started,
        );
        scope.finish(cursor, style);
        self.frame_finished = true;
    }

    fn sync_mirrors(&mut self, mirrors: crate::vte::HostMirrors<'_>) {
        self.display.sync_mirrors(mirrors);
    }

    fn write_raw(&mut self, s: &str) {
        self.display.write_raw(s);
    }

    fn write_apc(&mut self, payload: &[u8]) {
        self.display.write_apc(payload);
    }

    fn frame_buf_mut(&mut self) -> &mut crate::ui::sink::FrameBuffer {
        &mut self.display.buf
    }

    fn commit(
        mut self,
        cursor: crate::layout::bsp::Pos,
        style: crate::term::cursor::CursorStyle,
    ) -> std::io::Result<usize> {
        self.finish_frame(cursor, style);
        let written = self.display.flush()?;
        self.compositor.clear_damage();
        self.committed = true;
        Ok(written)
    }
}

impl<S: crate::ui::sink::FrameSink> Drop for RenderTx<'_, S> {
    fn drop(&mut self) {
        if !self.committed {
            self.display.buf.clear();
            if self.sync_started {
                self.display.cursor.invalidate();
            }
        }
    }
}

/// Backend-agnostic rendering contract using a GAT frame transaction (`type Tx<'a>: FrameTx`).
///
/// Allows callers to drive outer-PTY terminals (`PtyBackend<HostStdout>`), in-memory test
/// captures (`PtyBackend<Vec<u8>>`), or future native window backends with static dispatch.
pub trait RenderBackend {
    type Tx<'a>: FrameTx
    where
        Self: 'a;

    fn size(&self) -> GridSize;
    fn invalidate_pixels(&mut self);
    fn force_full_redraw(&mut self);
    fn clear_screen(&mut self);
    fn emit(&mut self, bytes: &[u8]);
    fn set_title(&mut self, title: &str, tty: Option<&str>);
    fn begin_tx(&mut self) -> Self::Tx<'_>;
}

/// Standard outer-terminal rendering backend pairing [`Compositor`] with [`Display`].
pub struct PtyBackend<S: crate::ui::sink::FrameSink = crate::ui::sink::HostStdout> {
    pub compositor: Compositor,
    pub display: crate::ui::sink::Display<S>,
}

impl<S: crate::ui::sink::FrameSink> PtyBackend<S> {
    /// Creates a `PtyBackend` of dimensions `cols × rows` backed by `sink`.
    #[must_use]
    pub fn with_sink(cols: usize, rows: usize, sink: S) -> Self {
        Self {
            compositor: Compositor::new(cols, rows),
            display: crate::ui::sink::Display::with_sink(sink),
        }
    }
}

impl<S: crate::ui::sink::FrameSink> RenderBackend for PtyBackend<S> {
    type Tx<'a>
        = RenderTx<'a, S>
    where
        S: 'a;

    #[inline]
    fn size(&self) -> GridSize {
        self.compositor.size()
    }

    #[inline]
    fn invalidate_pixels(&mut self) {
        self.compositor.invalidate_pixels();
    }

    #[inline]
    fn force_full_redraw(&mut self) {
        self.compositor.force_full_redraw();
    }

    #[inline]
    fn clear_screen(&mut self) {
        self.display.clear_screen();
    }

    #[inline]
    fn emit(&mut self, bytes: &[u8]) {
        self.display.emit(bytes);
    }

    #[inline]
    fn set_title(&mut self, title: &str, tty: Option<&str>) {
        self.display.set_title(title, tty);
    }

    #[inline]
    fn begin_tx(&mut self) -> Self::Tx<'_> {
        self.display.buf.clear();
        RenderTx {
            compositor: &mut self.compositor,
            display: &mut self.display,
            sync_started: false,
            frame_finished: false,
            committed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::bsp::Pos;
    use crate::term::cursor::CursorStyle;
    use crate::ui::sink::Display;

    #[test]
    fn render_tx_commit_flushes_and_clears_damage() {
        let mut comp = Compositor::new(4, 2);
        let mut display = Display::with_sink(Vec::new());
        comp.front_row_dirty_mut(0)[0] = TerminalCell::new('A', 0, 0);

        let mut tx = comp.begin_render_tx(&mut display);
        tx.diff(None);
        let written = tx.commit(Pos::ZERO, CursorStyle::DEFAULT).unwrap();
        assert!(written > 0);
        assert_ne!(display.stdout, [] as [u8; 0]);
        assert_eq!(comp.damage.mask, [0; 4]);
    }

    #[test]
    fn render_tx_drop_aborts_cleanly_and_preserves_damage() {
        let mut comp = Compositor::new(4, 2);
        let mut display = Display::with_sink(Vec::new());
        comp.front_row_dirty_mut(0)[0] = TerminalCell::new('B', 0, 0);

        {
            let mut tx = comp.begin_render_tx(&mut display);
            tx.diff(None);
            // Drop without commit
        }
        assert_eq!(display.stdout, [] as [u8; 0]);
        assert_eq!(display.buf.as_bytes(), []);
        assert_ne!(comp.damage.mask, [0; 4]);
    }

    fn drive_backend<B: RenderBackend>(backend: &mut B) -> usize {
        backend.force_full_redraw();
        let mut tx = backend.begin_tx();
        tx.diff(None);
        tx.write_raw("ok");
        tx.commit(Pos::ZERO, CursorStyle::DEFAULT).unwrap()
    }

    #[test]
    fn render_backend_drives_generic_flow() {
        let mut backend = PtyBackend::with_sink(4, 2, Vec::new());
        backend.compositor.front_row_dirty_mut(0)[0] = TerminalCell::new('Z', 0, 0);
        let n = drive_backend(&mut backend);
        assert!(n > 0);
        let wire = String::from_utf8_lossy(&backend.display.stdout);
        assert!(wire.contains('Z'));
        assert!(wire.contains("ok"));
    }

    #[test]
    fn draw_split_dividers_skips_damage_when_unchanged() {
        let mut bsp = crate::layout::bsp::BspArena::new(1, Rect::new(0, 0, 11, 4));
        bsp.split(
            1,
            2,
            SplitAxis::Vertical,
            crate::layout::bsp::SplitRatio::HALF,
        )
        .unwrap();
        let theme = crate::ui::theme::Theme::default();

        let mut comp = Compositor::new(11, 4);
        comp.clear_damage();
        bsp.for_each_split_line(1, |line| line.draw(&mut comp, &theme));
        assert_ne!(comp.damage.mask, [0; 4]);

        comp.clear_damage();
        bsp.for_each_split_line(1, |line| line.draw(&mut comp, &theme));
        assert_eq!(comp.damage.mask, [0; 4]);
    }
}
