mod csi;
mod cursor;
pub mod dcs_apc;
pub mod extras;
pub mod graphics;
pub mod host;
pub mod modes;
pub mod screen;
pub mod sgr;
pub mod sixel;
mod text;

#[cfg(test)]
mod tests;

use crate::layout::bsp::{CellPx, GridPos, GridSize};
use crate::mux::osc_7501::ProgramStatus;
use crate::parser::TerminalHandler;
use crate::term::cell::TerminalCell;
use crate::term::cursor::CursorStyle;
use crate::term::pen::Pen;
use crate::term::ring::Buffer;

use cursor::{CharsetState, CursorState};
use dcs_apc::DcsApcHandler;
use extras::CellExtras;
pub use host::{HostEvent, HostMirrors};
use host::HostBridge;
use modes::{ModeHandler, TerminalModes};
use screen::{ScreenBuffer, ScreenMode, VS16};

/// Zero-overhead static-dispatch sink for terminal query replies (`DSR`, `DA`, `DECRQM`, `OSC 52`, `XTGETTCAP`, Kitty).
pub trait ReplySink {
    fn write_reply(&mut self, data: &[u8]);
}

#[derive(Clone, Copy)]
pub struct PtyReplyFd(pub i32);

impl ReplySink for PtyReplyFd {
    #[inline]
    fn write_reply(&mut self, data: &[u8]) {
        if self.0 >= 0 {
            unsafe {
                let fd = std::os::fd::BorrowedFd::borrow_raw(self.0);
                let _ = rustix::io::write(fd, data);
            }
        }
    }
}

impl ReplySink for Vec<u8> {
    #[inline]
    fn write_reply(&mut self, data: &[u8]) {
        self.extend_from_slice(data);
    }
}

#[inline]
pub(super) fn write_pty_response(pty_master_fd: i32, data: &[u8]) {
    PtyReplyFd(pty_master_fd).write_reply(data);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextMode {
    /// US-ASCII active charset and insert mode disabled: contiguous bulk row slicing allowed.
    Bulk,
    /// Non-ASCII G0/G1 charset or insert mode enabled: requires per-character handling.
    PerChar,
}

pub struct PaneGrid {
    screen: ScreenBuffer,
    cursor: CursorState,
    charset: CharsetState,
    alt: ScreenMode,
    pty_master_fd: i32,
    last_graphic_char: Option<char>,
    modes: TerminalModes,
    extras: CellExtras,
    host: HostBridge,
    cell_px: crate::layout::bsp::CellPx,
}

/// Host viewport sink updated by the VTE state machine (row damage and cursor
/// sync) without coupling `vte/` to `ui::compositor::Viewport`.
pub trait VteViewport {
    fn mark_row(&mut self, row: usize);
    fn mark_range(&mut self, rows: std::ops::RangeInclusive<usize>);
    fn mark_all(&mut self, rows: usize);
    fn sync_cursor(&mut self, pos: crate::layout::bsp::GridPos);
}

impl PaneGrid {
    #[inline]
    #[must_use]
    pub fn width(&self) -> usize {
        self.screen.width()
    }
    #[inline]
    #[must_use]
    pub fn height(&self) -> usize {
        self.screen.height()
    }
    #[inline]
    #[must_use]
    pub fn scroll_top(&self) -> usize {
        self.screen.scroll_top()
    }
    #[inline]
    #[must_use]
    pub fn scroll_bottom(&self) -> usize {
        self.screen.scroll_bottom()
    }
    #[inline]
    #[must_use]
    pub fn cursor_pos(&self) -> GridPos {
        self.cursor.pos()
    }
    #[inline]
    #[must_use]
    pub fn cursor_col(&self) -> usize {
        self.cursor.col()
    }
    #[inline]
    #[must_use]
    pub fn cursor_row(&self) -> usize {
        self.cursor.row()
    }
    #[inline]
    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.cursor.style()
    }
    #[inline]
    #[must_use]
    pub fn cursor_pen(&self) -> Pen {
        self.cursor.pen()
    }
    #[cfg(test)]
    pub(super) fn set_cursor_pos(&mut self, col: usize, row: usize) {
        self.cursor.set_pos(GridPos::new(col, row));
    }
    #[inline]
    #[must_use]
    pub fn modes(&self) -> &TerminalModes {
        &self.modes
    }
    #[inline]
    #[must_use]
    pub fn is_alternate_screen(&self) -> bool {
        self.alt.is_alternate()
    }
    #[inline]
    #[must_use]
    pub fn host(&self) -> &HostBridge {
        &self.host
    }
    #[inline]
    pub fn host_mut(&mut self) -> &mut HostBridge {
        &mut self.host
    }
    #[inline]
    #[must_use]
    pub fn has_extras(&self) -> bool {
        !self.extras.is_empty()
    }
    #[inline]
    #[must_use]
    pub fn grapheme_pool(&self) -> &[String] {
        self.extras.grapheme_pool()
    }

    #[cfg(test)]
    pub(crate) fn modes_mut(&mut self) -> &mut TerminalModes {
        &mut self.modes
    }

    pub fn collect_visible_extras<'a>(
        &'a self,
        rect: crate::layout::bsp::Rect,
        screen_ul: &mut std::collections::HashMap<(usize, usize), u32>,
        screen_links: &mut std::collections::HashMap<(usize, usize), &'a str>,
    ) {
        self.extras
            .collect_visible(self.screen.row_map(), rect, screen_ul, screen_links);
    }

    #[must_use]
    pub fn new(size: GridSize, pty_master_fd: i32) -> Self {
        Self {
            screen: ScreenBuffer::new(size),
            cursor: CursorState::default(),
            charset: CharsetState::default(),
            alt: ScreenMode::Primary,
            pty_master_fd,
            last_graphic_char: None,
            modes: TerminalModes::default(),
            extras: CellExtras::default(),
            host: HostBridge::default(),
            cell_px: CellPx::DEFAULT,
        }
    }

    #[inline]
    pub fn set_cell_px(&mut self, cell_px: CellPx) {
        self.cell_px = cell_px;
    }

    #[inline]
    #[must_use]
    pub const fn cell_px(&self) -> CellPx {
        self.cell_px
    }

    #[inline]
    #[must_use]
    pub fn grid_pixels(&self) -> (usize, usize) {
        self.cell_px.grid_pixels(self.screen.size())
    }

    #[inline]
    #[must_use]
    pub fn cpr_coords(&self) -> (usize, usize) {
        self.cursor.cpr_coords(self.screen.last_col())
    }

    #[inline]
    pub fn sync_pen_flags(&mut self) {
        self.cursor.pen_mut().sync_template(self.extras.pen_flags());
    }

    #[inline]
    pub fn clear_row_extras(&mut self, phys_r: usize) {
        self.extras.clear_row(phys_r);
    }

    #[inline]
    pub fn clear_row_extras_range(&mut self, phys_r: usize, range: std::ops::Range<usize>) {
        self.extras.clear_row_range(phys_r, range);
    }

    #[inline]
    #[must_use]
    pub fn needs_cell_extras(&self, phys_r: usize) -> bool {
        self.extras.needs_cell_sync(phys_r)
    }

    #[inline]
    pub fn record_cell_extras(&mut self, phys_r: usize, col: usize) {
        self.extras.record_cell(phys_r, col);
    }

    #[inline]
    pub fn sync_row_extras_range(&mut self, phys_r: usize, range: std::ops::Range<usize>) {
        self.extras.sync_row_range(phys_r, range);
    }

    #[inline]
    #[must_use]
    pub(super) fn text_mode(&self) -> TextMode {
        if self.charset.is_ascii() && !self.modes.blocks_fast_ascii() {
            TextMode::Bulk
        } else {
            TextMode::PerChar
        }
    }

    #[inline]
    pub fn mark_row_wide(&mut self, row: usize) {
        self.screen.mark_row_wide(row);
    }

    #[inline]
    pub fn clear_all_wide(&mut self) {
        self.screen.clear_all_wide();
    }

    #[inline]
    pub fn clear_row_wide(&mut self, row: usize) {
        self.screen.clear_row_wide(row);
    }

    #[inline]
    #[must_use]
    pub fn is_row_wide(&self, row: usize) -> bool {
        self.screen.is_row_wide(row)
    }

    /// Dynamic emoji-presentation promotion (docs/59 §3.1, docs/60 Phases B/C):
    /// widen the promotable base cell at `(row, base_col)` into a wide pair, and
    /// when the cursor sits directly right of it, advance past the spacer so the
    /// grid column matches the host terminal's emoji-presentation advance.
    pub(super) fn promote_vs16(&mut self, row: usize, base_col: usize, viewport: &mut impl VteViewport) {
        if self.screen.promote_vs16(row, base_col) {
            if self.cursor.row() == row && self.cursor.col() == base_col + 1 {
                self.cursor.set_col(base_col + 2);
                viewport.sync_cursor(self.cursor.pos());
            }
            viewport.mark_row(row);
        }
    }

    /// Non-2027 positional entry (docs/60 Phase B): VS16 consumes the cell
    /// directly left of the cursor; column 0 refuses, mirroring tmux `cx == 0`.
    #[inline]
    pub(super) fn promote_vs16_at_cursor(&mut self, viewport: &mut impl VteViewport) {
        if self.cursor.col() == 0 {
            return;
        }
        let (row, base_col) = (self.cursor.row(), self.cursor.col() - 1);
        self.promote_vs16(row, base_col, viewport);
    }

    /// Mode-2027 path (docs/60 Phase C): combine a zero-width extender onto the
    /// anchor cell when the anchor ends exactly at the cursor, and promote the
    /// anchor on VS16 so the pooled cluster's emitted width matches the host.
    /// Returns true when the character was consumed.
    pub(super) fn combine_grapheme(&mut self, c: char, viewport: &mut impl VteViewport) -> bool {
        if self.screen.height() == 0 {
            return false;
        }
        let cur_row = self.screen.clamp_row(self.cursor.row());
        let phys_r = self.screen.phys_row(cur_row);
        let Some(anchor) = self.extras.anchor_pos() else {
            return false;
        };
        // Adjacency guard: never combine onto a stale (off-cursor) anchor.
        let Some(anchor_cell) = self.screen.cell_phys(anchor.row, anchor.col) else {
            return false;
        };
        if anchor.row != phys_r
            || anchor.col + anchor_cell.width.max(1) as usize != self.cursor.col()
        {
            return false;
        }
        if !self.screen.try_append_grapheme(&mut self.extras, c) {
            return false;
        }
        if c == VS16 {
            self.promote_vs16(cur_row, anchor.col, viewport);
        }
        viewport.mark_row(cur_row);
        true
    }

    #[inline]
    #[must_use]
    pub fn row_start(&self, r: usize) -> usize {
        self.screen.row_start(r)
    }

    #[inline]
    pub fn reset_row_map(&mut self) {
        self.screen.reset_row_map();
    }

    #[inline]
    #[must_use]
    pub fn row_cells(&self, r: usize) -> &[TerminalCell] {
        self.screen.row_cells(r)
    }

    #[inline]
    pub fn row_cells_mut(&mut self, r: usize) -> &mut [TerminalCell] {
        self.screen.row_cells_mut(r)
    }

    #[inline]
    #[must_use]
    pub fn cell(&self, r: usize, c: usize) -> &TerminalCell {
        self.screen.cell(r, c)
    }

    pub fn normalize_rows(&mut self) {
        self.screen.normalize_rows();
    }

    pub fn resize(&mut self, new_size: GridSize, scrollback: &mut Buffer) {
        if new_size.is_empty() {
            return;
        }
        if self.alt.is_alternate() {
            self.screen.resize(new_size, &mut self.cursor, None);
            self.alt.resize_saved(new_size, scrollback);
        } else {
            let scroll_off = self
                .screen
                .resize(new_size, &mut self.cursor, Some(scrollback));
            self.extras.shift_rows_up(scroll_off);
        }

        if self.modes.in_band_resize() && self.pty_master_fd >= 0 {
            let seq = format!("\x1b[48;{};{};0;0t", new_size.height, new_size.width);
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.pty_master_fd) };
            let _ = rustix::io::write(fd, seq.as_bytes());
        }
    }

    #[inline]
    #[must_use]
    pub fn has_foreground_child_state(&self) -> bool {
        self.alt.is_alternate()
            || !self.cursor.is_visible()
            || self.modes.has_foreground_child_state()
    }

    /// Clears `ModeScope::ForegroundChild` modes, exits `Alternate` screen, and
    /// restores cursor visibility when a foreground child exits without teardown.
    pub fn on_child_exit(&mut self, viewport: &mut impl VteViewport) {
        if self.alt.is_alternate() {
            ModeHandler {
                modes: &mut self.modes,
                screen: &mut self.screen,
                cursor: &mut self.cursor,
                alt: &mut self.alt,
                viewport,
                host: &mut self.host,
                reply: PtyReplyFd(self.pty_master_fd),
            }
            .exit_alt_screen();
        }
        self.modes.reset_foreground_child();
        self.cursor.set_visible(true);
    }

    pub fn reset_to_initial_state(&mut self, viewport: &mut impl VteViewport) {
        self.screen.reset_scroll_region();
        self.cursor.reset();
        viewport.sync_cursor(self.cursor.pos());
        self.alt = ScreenMode::Primary;
        self.screen.clear(TerminalCell::default());
        self.charset.reset();
        self.modes.reset_hard();
        self.extras.clear_all();
        self.host.clear_on_reset();
        self.last_graphic_char = None;
        viewport.mark_all(self.screen.height());
    }

    pub(super) fn soft_reset(&mut self) {
        self.screen.reset_scroll_region();
        self.cursor.soft_reset();
        self.charset.reset();
        self.modes.reset_soft();
    }

    #[inline]
    #[must_use]
    pub fn erase_cell(&self) -> TerminalCell {
        TerminalCell {
            codepoint: 0,
            attr: 0,
            width: 0,
            flags: 0,
            fg_color: crate::term::pen::color::DEFAULT_FG,
            bg_color: self.cursor.pen().bg,
        }
    }

    #[inline]
    pub fn erase_row_cols(
        &mut self,
        row: usize,
        cols: std::ops::Range<usize>,
        viewport: &mut impl VteViewport,
    ) {
        if row >= self.screen.height() || cols.start >= cols.end {
            return;
        }
        // Wide-Pair Invariant: erasures never split a pair (docs/60 Phase D).
        let cols = self.screen.pair_closed_range(row, cols);
        let end = cols.end.min(self.screen.width());
        let start = cols.start.min(end);
        if start >= end {
            return;
        }
        let empty = self.erase_cell();
        self.screen.row_cells_mut(row)[start..end].fill(empty);
        let phys_r = self.screen.phys_row(row);
        if start == 0 && end == self.screen.width() {
            self.clear_row_extras(phys_r);
            self.screen.clear_row_wide(row);
        } else {
            self.clear_row_extras_range(phys_r, start..end);
        }
        self.host.note_span_write(row, start, end);
        viewport.mark_row(row);
    }

    #[inline]
    fn finish_scroll_damage(
        &mut self,
        top: usize,
        bottom: usize,
        cleared: std::ops::Range<usize>,
        viewport: &mut impl VteViewport,
    ) {
        let empty = self.erase_cell();
        for r in cleared {
            let phys_r = self.screen.phys_row(r);
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        // Scrolling re-emits every region row with shifted content, which
        // overwrites any host graphics there; the overlay rect's coordinates
        // are stale afterwards, so drop it rather than mis-force (docs/63).
        self.host.disarm_pixels();
        if self.screen.has_wide_chars() {
            for r in top..=bottom {
                self.screen.mark_row_wide(r);
            }
        }
        viewport.mark_range(top..=bottom);
    }

    #[inline]
    pub fn scroll_up_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        if top >= bottom || bottom >= self.screen.height() || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        if top == 0 && bottom == self.screen.last_row() && !self.alt.is_alternate() {
            for i in 0..n {
                scrollback.append_line(self.screen.row_cells(i));
            }
        }

        // O(height) row-index rotation for ANY DECSTBM scroll region (no cell memmove!)
        self.screen.rotate_up(top, bottom, n);
        self.finish_scroll_damage(top, bottom, (bottom + 1 - n)..(bottom + 1), viewport);
    }

    #[inline]
    pub fn delete_line_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        viewport: &mut impl VteViewport,
    ) {
        if top >= bottom || bottom >= self.screen.height() || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.rotate_up(top, bottom, n);
        self.finish_scroll_damage(top, bottom, (bottom + 1 - n)..(bottom + 1), viewport);
    }

    #[inline]
    pub fn scroll_down_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        viewport: &mut impl VteViewport,
    ) {
        if top >= bottom || bottom >= self.screen.height() || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.rotate_down(top, bottom, n);
        self.finish_scroll_damage(top, bottom, top..(top + n), viewport);
    }

    #[inline]
    pub fn scroll_up_one_line(&mut self, scrollback: &mut Buffer, viewport: &mut impl VteViewport) {
        let (top, bot) = self.screen.scroll_region();
        self.scroll_up_region(top, bot, 1, scrollback, viewport);
    }

    /// Advances the cursor down one line, scrolling when at `scroll_bottom` (`IND`/`NEL`/`LF`/wrap).
    #[inline]
    pub(super) fn index_down(
        &mut self,
        carriage_return: bool,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        if carriage_return {
            self.cursor.carriage_return();
        }
        if self.cursor.row() == self.screen.scroll_bottom() {
            self.scroll_up_one_line(scrollback, viewport);
        } else if self.cursor.row() + 1 < self.screen.height() {
            self.cursor.advance_row(1);
        }
    }
}

pub struct VteDispatcher<'a, V: VteViewport> {
    pub grid: &'a mut PaneGrid,
    pub scrollback: &'a mut Buffer,
    pub viewport: &'a mut V,
    pub status_store: &'a mut ProgramStatus,
}

impl<V: VteViewport> VteDispatcher<'_, V> {
    #[inline]
    fn write_pty_response(&self, data: &[u8]) {
        write_pty_response(self.grid.pty_master_fd, data);
    }

    #[inline]
    pub fn print(&mut self, c: char) {
        self.print_char(c);
    }

    #[inline]
    pub fn sync_cursor(&mut self) {
        self.viewport.sync_cursor(self.grid.cursor.pos());
    }

    #[inline]
    fn mode_handler(&mut self) -> ModeHandler<'_, PtyReplyFd, V> {
        ModeHandler {
            modes: &mut self.grid.modes,
            screen: &mut self.grid.screen,
            cursor: &mut self.grid.cursor,
            alt: &mut self.grid.alt,
            viewport: self.viewport,
            host: &mut self.grid.host,
            reply: PtyReplyFd(self.grid.pty_master_fd),
        }
    }

    /// Current value of a tracked DEC private mode (XTSAVE reads this).
    #[must_use]
    pub fn dec_mode_value(&self, mode: u16) -> bool {
        match mode {
            25 => self.grid.cursor.is_visible(),
            47 | 1047 | 1049 => self.grid.alt.is_alternate(),
            _ => TerminalModes::dec_mode_bit(mode).is_some_and(|bit| self.grid.modes.has(bit)),
        }
    }

    pub fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        self.mode_handler().set_dec_mode(mode, enable);
        self.sync_cursor();
    }

    fn dcs_apc(&mut self) -> DcsApcHandler<'_, PtyReplyFd> {
        DcsApcHandler {
            host: &mut self.grid.host,
            reply: PtyReplyFd(self.grid.pty_master_fd),
            cursor_pos: self.grid.cursor.pos(),
            kitty_graphics: dcs_apc::host_supports_kitty_graphics(),
            cell_px: self.grid.cell_px,
            screen: self.grid.screen.size(),
        }
    }
}
