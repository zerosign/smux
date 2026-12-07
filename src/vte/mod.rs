pub mod dcs_apc;
pub mod extras;
pub mod graphics;
pub mod host;
pub mod modes;
pub mod screen;
pub mod sgr;
pub mod sixel;

#[cfg(test)]
mod tests;

use std::simd::prelude::SimdUint;

use crate::term::cell::TerminalCell;
use crate::term::cursor::CursorStyle;
use crate::layout::geom::{cells, param, param_count};
use crate::mux::osc_7501::PaneRecordStore;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::pen::Pen;
use crate::term::ring::Buffer;

use dcs_apc::DcsApcHandler;
use extras::CellExtras;
pub use host::HostEvent;
use host::{HostBridge, OscHandler};
use modes::{ModeHandler, TerminalModes};
use screen::{
    Charset, CharsetState, CursorState, ScreenBuffer, ScreenMode, VS16, fast_char_width,
    is_grapheme_extender, map_dec_special_graphics, vs16_promotes,
};
use sgr::SgrHandler;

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

pub struct PaneGrid {
    screen: ScreenBuffer,
    cursor: CursorState,
    charset: CharsetState,
    alt: ScreenMode,
    pty_master_fd: i32,
    fast_ascii_eligible: bool,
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
        self.screen.width
    }
    #[inline]
    #[must_use]
    pub fn height(&self) -> usize {
        self.screen.height
    }
    #[inline]
    #[must_use]
    pub fn cursor_pos(&self) -> crate::layout::bsp::GridPos {
        self.cursor.pos
    }
    #[inline]
    #[must_use]
    pub fn cursor_col(&self) -> usize {
        self.cursor.pos.col
    }
    #[inline]
    #[must_use]
    pub fn cursor_row(&self) -> usize {
        self.cursor.pos.row
    }
    #[inline]
    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.cursor.style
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
            .collect_visible(&self.screen.row_map, rect, screen_ul, screen_links);
    }

    #[must_use]
    pub fn new(size: crate::layout::bsp::GridSize, pty_master_fd: i32) -> Self {
        Self {
            screen: ScreenBuffer::new(size),
            cursor: CursorState::default(),
            charset: CharsetState::default(),
            alt: ScreenMode::Primary,
            pty_master_fd,
            fast_ascii_eligible: true,
            last_graphic_char: None,
            modes: TerminalModes::default(),
            extras: CellExtras::default(),
            host: HostBridge::default(),
            cell_px: crate::layout::bsp::CellPx::DEFAULT,
        }
    }

    #[inline]
    pub fn set_cell_px(&mut self, cell_px: crate::layout::bsp::CellPx) {
        self.cell_px = cell_px;
    }

    #[inline]
    pub fn sync_pen_flags(&mut self) {
        self.cursor.pen.update_template();
        self.cursor.pen.ascii_template.flags = self.extras.pen_flags();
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
    pub fn update_fast_ascii_flag(&mut self) {
        self.fast_ascii_eligible = self.charset.is_ascii() && !self.modes.blocks_fast_ascii();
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
        if row >= self.screen.height {
            return;
        }
        let idx = self.row_start(row) + base_col;
        if let Some(base) = self.screen.cells.get(idx).copied()
            && vs16_promotes(&base)
            && self.screen.place_wide_pair(idx, base)
        {
            self.screen.mark_row_wide(row);
            if self.cursor.pos.row == row && self.cursor.pos.col == base_col + 1 {
                self.cursor.pos.col = base_col + 2;
                viewport.sync_cursor(self.cursor.pos);
            }
            viewport.mark_row(row);
        }
    }

    /// Non-2027 positional entry (docs/60 Phase B): VS16 consumes the cell
    /// directly left of the cursor; column 0 refuses, mirroring tmux `cx == 0`.
    #[inline]
    pub(super) fn promote_vs16_at_cursor(&mut self, viewport: &mut impl VteViewport) {
        if self.cursor.pos.col == 0 {
            return;
        }
        let (row, base_col) = (self.cursor.pos.row, self.cursor.pos.col - 1);
        self.promote_vs16(row, base_col, viewport);
    }

    /// Mode-2027 path (docs/60 Phase C): combine a zero-width extender onto the
    /// anchor cell when the anchor ends exactly at the cursor, and promote the
    /// anchor on VS16 so the pooled cluster's emitted width matches the host.
    /// Returns true when the character was consumed.
    pub(super) fn combine_grapheme(&mut self, c: char, viewport: &mut impl VteViewport) -> bool {
        if self.screen.height == 0 {
            return false;
        }
        let cur_row = self.cursor.pos.row.min(self.screen.height - 1);
        let phys_r = self.screen.row_map[cur_row];
        let Some(anchor) = self.extras.anchor_pos() else {
            return false;
        };
        // Adjacency guard: never combine onto a stale (off-cursor) anchor.
        let Some(anchor_cell) = self.screen.cell_phys(anchor.row, anchor.col) else {
            return false;
        };
        if anchor.row != phys_r
            || anchor.col + anchor_cell.width.max(1) as usize != self.cursor.pos.col
        {
            return false;
        }
        if !self
            .extras
            .try_append_grapheme(&mut self.screen.cells, self.screen.width, c)
        {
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

    pub fn resize(&mut self, new_size: crate::layout::bsp::GridSize, scrollback: &mut Buffer) {
        if new_size.is_empty() {
            return;
        }
        if self.alt.is_alternate() {
            self.screen.resize(new_size, &mut self.cursor.pos, None);
            self.alt.resize_saved(new_size, scrollback);
        } else {
            let scroll_off = self
                .screen
                .resize(new_size, &mut self.cursor.pos, Some(scrollback));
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
            || !self.cursor.style.visible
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
        self.cursor.style.visible = true;
        self.update_fast_ascii_flag();
    }

    pub fn reset_to_initial_state(&mut self, viewport: &mut impl VteViewport) {
        self.screen.scroll_top = 0;
        self.screen.scroll_bottom = self.screen.height.saturating_sub(1);
        self.cursor.reset();
        viewport.sync_cursor(self.cursor.pos);
        self.alt = ScreenMode::Primary;
        self.screen.reset_row_map();
        for c in &mut self.screen.cells {
            *c = TerminalCell::default();
        }
        self.charset.reset();
        self.modes.reset_hard();
        self.extras.clear_all();
        self.host.clear_on_reset();
        self.last_graphic_char = None;
        self.update_fast_ascii_flag();
        self.screen.clear_all_wide();
        viewport.mark_all(self.screen.height);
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
            bg_color: self.cursor.pen.bg,
        }
    }

    #[inline]
    pub fn erase_row_cols(
        &mut self,
        row: usize,
        cols: std::ops::Range<usize>,
        viewport: &mut impl VteViewport,
    ) {
        if row >= self.screen.height || cols.start >= cols.end {
            return;
        }
        // Wide-Pair Invariant: erasures never split a pair (docs/60 Phase D).
        let cols = self.screen.pair_closed_range(row, cols);
        let end = cols.end.min(self.screen.width);
        let start = cols.start.min(end);
        if start >= end {
            return;
        }
        let empty = self.erase_cell();
        self.screen.row_cells_mut(row)[start..end].fill(empty);
        let phys_r = self.screen.row_map[row];
        if start == 0 && end == self.screen.width {
            self.clear_row_extras(phys_r);
            self.screen.clear_row_wide(row);
        } else {
            self.clear_row_extras_range(phys_r, start..end);
        }
        self.host.note_sixel_span_write(row, start, end);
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
            let phys_r = self.screen.row_map[r];
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        // Scrolling re-emits every region row with shifted content, which
        // overwrites any host graphics there; the overlay rect's coordinates
        // are stale afterwards, so drop it rather than mis-force (docs/63).
        self.host.disarm_sixel_overlay();
        if self.screen.has_wide_chars {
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
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        if top == 0 && bottom == self.screen.height.saturating_sub(1) && !self.alt.is_alternate() {
            for i in 0..n {
                scrollback.append_line(self.screen.row_cells(i));
            }
        }

        // O(height) row-index rotation for ANY DECSTBM scroll region (no cell memmove!)
        self.screen.row_map[top..=bottom].rotate_left(n);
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
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.row_map[top..=bottom].rotate_left(n);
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
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.row_map[top..=bottom].rotate_right(n);
        self.finish_scroll_damage(top, bottom, top..(top + n), viewport);
    }

    #[inline]
    pub fn scroll_up_one_line(&mut self, scrollback: &mut Buffer, viewport: &mut impl VteViewport) {
        let top = self.screen.scroll_top;
        let bot = self.screen.scroll_bottom;
        self.scroll_up_region(top, bot, 1, scrollback, viewport);
    }
}

pub struct VteDispatcher<'a, V: VteViewport> {
    pub grid: &'a mut PaneGrid,
    pub scrollback: &'a mut Buffer,
    pub viewport: &'a mut V,
    pub status_store: &'a mut PaneRecordStore,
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
        self.viewport.sync_cursor(self.grid.cursor.pos);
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
            25 => self.grid.cursor.style.visible,
            47 | 1047 | 1049 => self.grid.alt.is_alternate(),
            _ => TerminalModes::dec_mode_bit(mode).is_some_and(|bit| self.grid.modes.has(bit)),
        }
    }

    pub fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        self.mode_handler().set_dec_mode(mode, enable);
        self.sync_cursor();
    }
}

impl<V: VteViewport> VteDispatcher<'_, V> {
    fn write_ascii_chunk_to_row(&mut self, cur_row: usize, start_idx: usize, chunk: &[u8]) {
        let to_write = chunk.len();
        let end_idx = start_idx + to_write;
        let has_wide = self.grid.is_row_wide(cur_row) && {
            (start_idx > 0 && self.grid.screen.cells[start_idx].is_wide_spacer())
                || (end_idx < self.grid.screen.cells.len()
                    && self.grid.screen.cells[end_idx - 1].width == 2)
                || self.grid.screen.cells[start_idx..end_idx]
                    .iter()
                    .any(|c| c.flags != 0 || c.width > 1)
        };

        if has_wide {
            let template = self.grid.cursor.pen.ascii_template;
            for (offset, &b) in chunk.iter().enumerate() {
                let cell_idx = start_idx + offset;
                self.grid.screen.break_pair_at(cell_idx);
                let mut cell = template;
                cell.codepoint = u32::from(b);
                self.grid.screen.cells[cell_idx] = cell;
            }
        } else {
            let mut cell = self.grid.cursor.pen.ascii_template;
            let mut offset = 0;
            let dst = &mut self.grid.screen.cells[start_idx..end_idx];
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
    }

    fn wrap_cursor_for_width(&mut self, char_w: usize) {
        if self.grid.cursor.pos.row >= self.grid.screen.height {
            self.grid.cursor.pos.row = self.grid.screen.height.saturating_sub(1);
        }
        if self.grid.cursor.pos.col >= self.grid.screen.width
            || (char_w == 2 && self.grid.cursor.pos.col + 1 >= self.grid.screen.width)
        {
            if char_w == 2 && self.grid.cursor.pos.col + 1 == self.grid.screen.width {
                let pad_idx =
                    self.grid.row_start(self.grid.cursor.pos.row) + self.grid.cursor.pos.col;
                if pad_idx < self.grid.screen.cells.len() {
                    self.grid.screen.cells[pad_idx] = TerminalCell::default();
                    self.grid.host.note_sixel_span_write(
                        self.grid.cursor.pos.row,
                        self.grid.cursor.pos.col,
                        self.grid.cursor.pos.col + char_w,
                    );
                    self.viewport.mark_row(self.grid.cursor.pos.row);
                }
            }
            if self.grid.modes.auto_wrap() {
                self.grid.cursor.pos.col = 0;
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
            } else {
                self.grid.cursor.pos.col = self.grid.screen.width.saturating_sub(char_w);
            }
        }
    }

    fn csi_cursor_motion(&mut self, params: &CsiParams, action: u8) -> bool {
        match action {
            // Cursor Position (CUP / HVP)
            b'H' | b'f' => {
                let row = params.get(0, 1) as usize;
                let col = params.get(1, 1) as usize;
                self.grid.cursor.pos.row = if self.grid.modes.origin_mode() {
                    (self.grid.screen.scroll_top + row.saturating_sub(1))
                        .min(self.grid.screen.scroll_bottom)
                } else {
                    (row.saturating_sub(1)).min(self.grid.screen.height.saturating_sub(1))
                };
                self.grid.cursor.pos.col =
                    (col.saturating_sub(1)).min(self.grid.screen.width.saturating_sub(1));
                self.sync_cursor();
            }
            // Cursor Up (CUU)
            b'A' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.pos.row = self.grid.cursor.pos.row.saturating_sub(n.max(1));
                self.sync_cursor();
            }
            // Cursor Down (CUD) / VPR
            b'B' | b'e' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.pos.row = (self.grid.cursor.pos.row + n.max(1))
                    .min(self.grid.screen.height.saturating_sub(1));
                self.sync_cursor();
            }
            // Cursor Forward (CUF) / HPR
            b'C' | b'a' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.pos.col = (self.grid.cursor.pos.col + n.max(1))
                    .min(self.grid.screen.width.saturating_sub(1));
                self.sync_cursor();
            }
            // Cursor Back (CUB)
            b'D' => {
                let n = params.get(0, 1) as usize;
                let clamped = self
                    .grid
                    .cursor
                    .pos
                    .col
                    .min(self.grid.screen.width.saturating_sub(1));
                self.grid.cursor.pos.col = clamped.saturating_sub(n.max(1));
                self.sync_cursor();
            }
            // Cursor Next Line (CNL)
            b'E' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.pos.col = 0;
                self.grid.cursor.pos.row = (self.grid.cursor.pos.row + n.max(1))
                    .min(self.grid.screen.height.saturating_sub(1));
                self.sync_cursor();
            }
            // Cursor Preceding Line (CPL)
            b'F' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.pos.col = 0;
                self.grid.cursor.pos.row = self.grid.cursor.pos.row.saturating_sub(n.max(1));
                self.sync_cursor();
            }
            // Cursor Character Absolute (CHA) / HPA
            b'G' | b'\x60' => {
                let col = params.get(0, 1) as usize;
                self.grid.cursor.pos.col = col
                    .saturating_sub(1)
                    .min(self.grid.screen.width.saturating_sub(1));
                self.sync_cursor();
            }
            // Line Position Absolute (VPA)
            b'd' => {
                let row = params.get(0, 1) as usize;
                self.grid.cursor.pos.row = if self.grid.modes.origin_mode() {
                    (self.grid.screen.scroll_top + row.saturating_sub(1))
                        .min(self.grid.screen.scroll_bottom)
                } else {
                    row.saturating_sub(1)
                        .min(self.grid.screen.height.saturating_sub(1))
                };
                self.sync_cursor();
            }
            // Cursor Forward Tabulation (CHT)
            b'I' => {
                let n = (params.get(0, 1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor.pos.col;
                    let next = ((cur / tab_stops) + 1) * tab_stops;
                    self.grid.cursor.pos.col = next.min(self.grid.screen.width.saturating_sub(1));
                }
                self.sync_cursor();
            }
            // Cursor Backward Tabulation (CBT)
            b'Z' => {
                let n = (params.get(0, 1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor.pos.col;
                    if cur > 0 {
                        self.grid.cursor.pos.col = ((cur - 1) / tab_stops) * tab_stops;
                    }
                }
                self.sync_cursor();
            }
            _ => return false,
        }
        true
    }

    fn erase_in_display(&mut self, mode: u16) {
        let w = self.grid.screen.width;
        let h = self.grid.screen.height;
        let cur_row = self.grid.cursor.pos.row;
        let cur_col = self.grid.cursor.pos.col;
        match mode {
            0 => {
                self.grid.erase_row_cols(cur_row, cur_col..w, self.viewport);
                for r in (cur_row + 1)..h {
                    self.grid.erase_row_cols(r, 0..w, self.viewport);
                }
            }
            1 => {
                for r in 0..cur_row {
                    self.grid.erase_row_cols(r, 0..w, self.viewport);
                }
                self.grid
                    .erase_row_cols(cur_row, 0..(cur_col + 1), self.viewport);
            }
            2 => {
                let empty = self.grid.erase_cell();
                self.grid.reset_row_map();
                self.grid.screen.cells.fill(empty);
                self.grid.extras.clear_screen_cells();
                self.grid.clear_all_wide();
                self.viewport.mark_all(h);
            }
            3 => self.scrollback.clear(),
            _ => {}
        }
    }

    fn csi_erase_and_scroll(&mut self, params: &CsiParams, is_private: bool, action: u8) -> bool {
        match action {
            // Erase in Display (ED)
            b'J' => self.erase_in_display(params.get(0, 0)),
            // Erase in Line (EL)
            b'K' => {
                let w = self.grid.screen.width;
                let cur_row = self.grid.cursor.pos.row;
                let cur_col = self.grid.cursor.pos.col.min(w.saturating_sub(1));
                match params.get(0, 0) {
                    0 => self.grid.erase_row_cols(cur_row, cur_col..w, self.viewport),
                    1 => self
                        .grid
                        .erase_row_cols(cur_row, 0..(cur_col + 1), self.viewport),
                    2 => self.grid.erase_row_cols(cur_row, 0..w, self.viewport),
                    _ => {}
                }
            }
            // Set Scrolling Region (DECSTBM)
            b'r' if !is_private => {
                let top = params.get(0, 1) as usize;
                let bot = params.get(1, cells(self.grid.screen.height)) as usize;
                let top = if top == 0 { 0 } else { top.saturating_sub(1) }
                    .min(self.grid.screen.height.saturating_sub(1));
                let bot = if bot == 0 {
                    self.grid.screen.height.saturating_sub(1)
                } else {
                    bot.saturating_sub(1)
                }
                .min(self.grid.screen.height.saturating_sub(1));
                if top < bot {
                    self.grid.screen.scroll_top = top;
                    self.grid.screen.scroll_bottom = bot;
                } else {
                    self.grid.screen.scroll_top = 0;
                    self.grid.screen.scroll_bottom = self.grid.screen.height.saturating_sub(1);
                }
                self.grid.cursor.pos.row = 0;
                self.grid.cursor.pos.col = 0;
                self.sync_cursor();
            }
            // Scroll Up (SU)
            b'S' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.screen.scroll_top;
                let bot = self.grid.screen.scroll_bottom;
                self.grid
                    .scroll_up_region(top, bot, n.max(1), self.scrollback, self.viewport);
            }
            // Scroll Down (SD)
            b'T' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.screen.scroll_top;
                let bot = self.grid.screen.scroll_bottom;
                self.grid
                    .scroll_down_region(top, bot, n.max(1), self.viewport);
            }
            // Insert Line (IL)
            b'L' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor.pos.row;
                if cur >= self.grid.screen.scroll_top && cur <= self.grid.screen.scroll_bottom {
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.scroll_down_region(cur, bot, n, self.viewport);
                }
            }
            // Delete Line (DL)
            b'M' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor.pos.row;
                if cur >= self.grid.screen.scroll_top && cur <= self.grid.screen.scroll_bottom {
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.delete_line_region(cur, bot, n, self.viewport);
                }
            }
            // Erase Character (ECH)
            b'X' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor.pos.col;
                let end = (cur + n).min(self.grid.screen.width);
                self.grid
                    .erase_row_cols(self.grid.cursor.pos.row, cur..end, self.viewport);
            }
            _ => return false,
        }
        true
    }

    fn csi_dch_ich(&mut self, params: &CsiParams, action: u8) -> bool {
        let n = (params.get(0, 1) as usize).max(1);
        let row = self.grid.cursor.pos.row;
        let row_start = self.grid.row_start(row);
        let cur = self
            .grid
            .screen
            .snap_col_to_pair_start(row, self.grid.cursor.pos.col);
        let w = self.grid.screen.width;
        if cur >= w {
            return matches!(action, b'P' | b'@');
        }
        match action {
            b'P' => {
                let mut shift = n.min(w - cur);
                if cur + shift < w && self.grid.screen.is_spacer_at(row, cur + shift) {
                    shift += 1;
                }
                let src = row_start + cur + shift;
                let dst = row_start + cur;
                let count = w - cur - shift;
                if count > 0 {
                    self.grid.screen.cells.copy_within(src..src + count, dst);
                }
                let empty = self.grid.erase_cell();
                for c in &mut self.grid.screen.cells[dst + count..row_start + w] {
                    *c = empty;
                }
                self.grid.host.note_sixel_span_write(row, cur, w);
                self.viewport.mark_row(row);
                true
            }
            b'@' => {
                let shift = n.min(w - cur);
                let count = w - cur - shift;
                let src = row_start + cur;
                let dst = row_start + cur + shift;
                if count > 0 {
                    self.grid.screen.cells.copy_within(src..src + count, dst);
                    self.grid.screen.truncate_row_edge(row);
                }
                let empty = self.grid.erase_cell();
                for c in &mut self.grid.screen.cells[src..src + shift] {
                    *c = empty;
                }
                self.grid.host.note_sixel_span_write(row, cur, w);
                self.viewport.mark_row(row);
                true
            }
            _ => false,
        }
    }

    fn csi_queries(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        is_private: bool,
        action: u8,
    ) -> bool {
        match action {
            // XTWINOPS - Window Operations
            b't' => {
                match params.get(0, 0) {
                    14 => {
                        let (pw, ph) = self.grid.cell_px.grid_pixels(self.grid.screen.size());
                        let resp = format!("\x1b[4;{ph};{pw}t");
                        self.write_pty_response(resp.as_bytes());
                    }
                    16 => {
                        let resp = format!(
                            "\x1b[6;{};{}t",
                            self.grid.cell_px.height, self.grid.cell_px.width
                        );
                        self.write_pty_response(resp.as_bytes());
                    }
                    18 => {
                        let resp = format!(
                            "\x1b[8;{};{}t",
                            self.grid.screen.height, self.grid.screen.width
                        );
                        self.write_pty_response(resp.as_bytes());
                    }
                    _ => {}
                }
                true
            }
            // Primary / Secondary Device Attributes (DA1 / DA2)
            b'c' => {
                if params.has_prefix(b'>') || intermediates.first() == Some(&b'>') {
                    self.write_pty_response(b"\x1b[>0;10;0c");
                    log::trace!(
                        "Replied to DA2 query from PTY fd {}",
                        self.grid.pty_master_fd
                    );
                } else {
                    self.write_pty_response(b"\x1b[?62;1;2;4;6;9;15;22c");
                    log::trace!(
                        "Replied to DA1 query from PTY fd {}",
                        self.grid.pty_master_fd
                    );
                }
                true
            }
            // Device Status Report (DSR / CPR - \x1b[5n, \x1b[6n, \x1b[?996n)
            b'n' => {
                let code = params.get(0, 0);
                if is_private && code == 996 {
                    let scheme = if self.grid.host.is_light_theme() {
                        2
                    } else {
                        1
                    };
                    let response = format!("\x1b[?997;{scheme}n");
                    self.write_pty_response(response.as_bytes());
                } else if code == 5 {
                    self.write_pty_response(b"\x1b[0n");
                    log::trace!(
                        "Replied to DSR 5n status query from PTY fd {}",
                        self.grid.pty_master_fd
                    );
                } else if code == 6 {
                    let col = self
                        .grid
                        .cursor
                        .pos
                        .col
                        .min(self.grid.screen.width.saturating_sub(1))
                        + 1;
                    let response = if is_private {
                        format!("\x1b[?{};{}R", self.grid.cursor.pos.row + 1, col)
                    } else {
                        format!("\x1b[{};{}R", self.grid.cursor.pos.row + 1, col)
                    };
                    self.write_pty_response(response.as_bytes());
                    log::trace!(
                        "Replied to CPR query from PTY fd {}: {}",
                        self.grid.pty_master_fd,
                        response
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn csi_style_and_reset(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        is_private: bool,
        action: u8,
    ) -> bool {
        match action {
            // DECSCUSR - Set Cursor Style (\x1b[n q)
            b'q' if intermediates.first() == Some(&b' ') => {
                if let Some((shape, blink)) = match params.get(0, 1) {
                    1 => Some((crate::term::cursor::CursorShape::Block, true)),
                    2 => Some((crate::term::cursor::CursorShape::Block, false)),
                    3 => Some((crate::term::cursor::CursorShape::Underline, true)),
                    4 => Some((crate::term::cursor::CursorShape::Underline, false)),
                    5 => Some((crate::term::cursor::CursorShape::Bar, true)),
                    6 => Some((crate::term::cursor::CursorShape::Bar, false)),
                    _ => None,
                } {
                    self.grid.cursor.style.shape = shape;
                    self.grid.cursor.style.deccsusr_blink = blink;
                }
                true
            }
            // XTVERSION (\x1b[>0q)
            b'q' if intermediates.first() == Some(&b'>') => {
                self.write_pty_response(b"\x1bP>|smux(0.1)\x1b\\");
                true
            }
            // Soft Terminal Reset (DECSTR: \x1b[!p)
            b'p' if intermediates.first() == Some(&b'!') || params.has_prefix(b'!') => {
                self.grid.screen.scroll_top = 0;
                self.grid.screen.scroll_bottom = self.grid.screen.height.saturating_sub(1);
                // Cursor position is NOT changed by DECSTR per VT510 specification.
                self.grid.cursor.saved_pos = crate::layout::bsp::GridPos::ZERO;
                self.grid.cursor.saved_pen = Pen::DEFAULT;
                self.grid.cursor.pen = Pen::DEFAULT;
                self.grid.cursor.style = CursorStyle::DEFAULT;
                self.grid.charset.reset();
                self.grid.modes.reset_soft();
                self.grid.update_fast_ascii_flag();
                true
            }
            // DECRQM — Request Mode (DEC Private Mode: \x1b[? Ps $ p)
            b'p' if intermediates.first() == Some(&b'$') && is_private => {
                let mode = params.get(0, 0);
                let is_known = matches!(mode, 25 | 47 | 1047 | 1049)
                    || TerminalModes::dec_mode_bit(mode).is_some();
                let state = if is_known {
                    if self.dec_mode_value(mode) { 1 } else { 2 }
                } else {
                    0
                };
                let response = format!("\x1b[?{mode};{state}$y");
                self.write_pty_response(response.as_bytes());
                log::trace!("Replied to DECRQM query for mode {mode} -> state {state}");
                true
            }
            _ => false,
        }
    }

    fn csi_modes_and_cursor_stack(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        is_private: bool,
        action: u8,
    ) -> bool {
        match action {
            b's' if !is_private && intermediates.is_empty() => self.grid.cursor.save(),
            b's' if is_private => {
                for &mode in params.used() {
                    let value = self.dec_mode_value(mode);
                    self.grid.modes.xtsave(mode, value);
                }
            }
            b'u' if !is_private
                && !params.has_prefix(b'>')
                && !params.has_prefix(b'<')
                && !params.has_prefix(b'=')
                && intermediates.is_empty() =>
            {
                self.grid.cursor.restore(self.grid.screen.size());
                self.viewport.sync_cursor(self.grid.cursor.pos);
            }
            b'u' if is_private && params.is_empty() => {
                let flags = self.grid.modes.kitty_query_flags();
                let response = format!("\x1b[?{flags}u");
                self.write_pty_response(response.as_bytes());
                log::trace!(
                    "Replied to Kitty keyboard query from PTY fd {}: {}",
                    self.grid.pty_master_fd,
                    response
                );
            }
            b'u' if is_private => {
                for &mode in params.used() {
                    if let Some(saved) = self.grid.modes.xtrestore(mode) {
                        self.set_dec_mode(mode, saved);
                    }
                }
            }
            b'u' if params.has_prefix(b'>') || intermediates.first() == Some(&b'>') => {
                self.grid.modes.kitty_push(param(params.get(0, 0)));
            }
            b'u' if params.has_prefix(b'<') || intermediates.first() == Some(&b'<') => {
                self.grid.modes.kitty_pop(params.get(0, 1).max(1) as usize);
            }
            b'u' if params.has_prefix(b'=') || intermediates.first() == Some(&b'=') => {
                self.grid
                    .modes
                    .kitty_set(param(params.get(0, 0)), params.get(1, 1));
            }
            b'h' | b'l' if is_private => {
                let set = action == b'h';
                for &mode in params.used() {
                    self.set_dec_mode(mode, set);
                }
            }
            b'h' | b'l' if !is_private => {
                if params.used().contains(&4) {
                    self.grid.modes.set_insert_mode(action == b'h');
                    self.grid.update_fast_ascii_flag();
                }
            }
            _ => return false,
        }
        true
    }

    fn write_utf8_row_chunk(
        &mut self,
        cur_row: usize,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    ) -> Option<char> {
        let width = self.grid.screen.width;
        let start_col = self.grid.cursor.pos.col;
        if start_col >= width || self.grid.row_start(cur_row) + width > self.grid.screen.cells.len()
        {
            return None;
        }

        let r_start = self.grid.row_start(cur_row);
        let phys_r = self.grid.screen.row_map[cur_row];
        let check_extras = self.grid.needs_cell_extras(phys_r);
        let mut row_wide = self.grid.screen.is_row_wide(cur_row);
        let template = self.grid.cursor.pen.ascii_template;
        let mut col = start_col;
        let mut last_ch = None;
        let mut last_anchor_col = start_col;
        let mut fallback = None;

        while col < width {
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
            if w == 2 {
                if col + 1 >= width {
                    break;
                }
                chars.next();
                let mut cell = template;
                cell.codepoint = c as u32;
                cell.width = 2;
                if self.grid.screen.place_wide_pair_at(cur_row, col, cell) {
                    self.grid.mark_row_wide(cur_row);
                    row_wide = true;
                    if check_extras {
                        self.grid.record_cell_extras(phys_r, col);
                    }
                    last_ch = Some(c);
                    last_anchor_col = col;
                    col += 2;
                }
                continue;
            }
            chars.next();
            let mut cell = template;
            cell.codepoint = c as u32;
            cell.width = 1;
            if row_wide {
                self.grid.screen.break_pair_at_col(cur_row, col);
            }
            self.grid.screen.cells[r_start + col] = cell;
            if check_extras {
                self.grid.record_cell_extras(phys_r, col);
            }
            last_ch = Some(c);
            last_anchor_col = col;
            col += 1;
        }

        if col > start_col {
            self.grid.host.note_sixel_span_write(cur_row, start_col, col);
            self.viewport.mark_row(cur_row);
            self.grid.cursor.pos.col = col;
            self.grid.last_graphic_char = last_ch;
            if self.grid.modes.grapheme_clustering() {
                self.grid
                    .extras
                    .note_grapheme_anchor(phys_r, last_anchor_col);
            }
            self.sync_cursor();
        }
        fallback
    }
}

impl<V: VteViewport> TerminalHandler for VteDispatcher<'_, V> {
    #[inline]
    fn print_ascii_run(&mut self, mut text: &[u8]) {
        if !self.grid.fast_ascii_eligible {
            for &b in text {
                self.print_char(b as char);
            }
            return;
        }

        while !text.is_empty() {
            if self.grid.cursor.pos.row >= self.grid.screen.height {
                self.grid.cursor.pos.row = self.grid.screen.height.saturating_sub(1);
            }

            if self.grid.cursor.pos.col >= self.grid.screen.width {
                self.grid.cursor.pos.col = 0;
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
            }

            let avail = self
                .grid
                .screen
                .width
                .saturating_sub(self.grid.cursor.pos.col);
            if avail == 0 {
                break;
            }

            let to_write = text.len().min(avail);
            let chunk = &text[..to_write];
            text = &text[to_write..];

            let cur_row = self.grid.cursor.pos.row;
            let start_idx = self.grid.row_start(cur_row) + self.grid.cursor.pos.col;
            if start_idx + to_write <= self.grid.screen.cells.len() {
                self.write_ascii_chunk_to_row(cur_row, start_idx, chunk);

                self.grid.host.note_sixel_span_write(
                    cur_row,
                    self.grid.cursor.pos.col,
                    self.grid.cursor.pos.col + to_write,
                );
                self.viewport.mark_row(cur_row);
                let phys_r = self.grid.screen.row_map[cur_row];
                if self.grid.needs_cell_extras(phys_r) {
                    let base_col = self.grid.cursor.pos.col;
                    self.grid
                        .sync_row_extras_range(phys_r, base_col..base_col + to_write);
                }
                self.grid.cursor.pos.col += to_write;
                self.grid.last_graphic_char = Some(chunk[to_write - 1] as char);
                if self.grid.modes.grapheme_clustering() {
                    let phys_r = self.grid.screen.row_map[cur_row];
                    self.grid
                        .extras
                        .note_grapheme_anchor(phys_r, self.grid.cursor.pos.col.saturating_sub(1));
                }
                self.sync_cursor();
            }
        }
    }

    fn print_utf8_run(&mut self, text: &str) {
        if !self.grid.fast_ascii_eligible
            || self.grid.extras.has_pending_zwj()
            || text.is_empty()
        {
            for c in text.chars() {
                self.print_char(c);
            }
            return;
        }

        let mut chars = text.chars().peekable();
        while let Some(&next_c) = chars.peek() {
            if next_c == VS16
                || is_grapheme_extender(next_c)
                || (self.grid.modes.grapheme_clustering() && self.grid.extras.has_pending_zwj())
            {
                chars.next();
                self.print_char(next_c);
                continue;
            }
            let next_w = fast_char_width(next_c);
            if next_w == 0 || (next_w == 2 && self.grid.screen.width < 2) {
                chars.next();
                self.print_char(next_c);
                continue;
            }
            if self.grid.cursor.pos.row >= self.grid.screen.height {
                self.grid.cursor.pos.row = self.grid.screen.height.saturating_sub(1);
            }
            if self.grid.cursor.pos.col >= self.grid.screen.width
                || (next_w == 2 && self.grid.cursor.pos.col + 1 >= self.grid.screen.width)
            {
                self.grid.cursor.pos.col = 0;
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
            }

            let cur_row = self.grid.cursor.pos.row;
            if let Some(c) = self.write_utf8_row_chunk(cur_row, &mut chars) {
                self.print_char(c);
            }
        }
    }

    #[inline]
    fn print_char(&mut self, c: char) {
        let cp = c as u32;
        // Fast-path: Standard 7-bit ASCII character in normal mode
        if self.grid.fast_ascii_eligible
            && (cp.wrapping_sub(0x20) <= (0x7E - 0x20))
            && self.grid.cursor.pos.row < self.grid.screen.height
            && self.grid.cursor.pos.col + 1 < self.grid.screen.width
        {
            let r_start = self.grid.row_start(self.grid.cursor.pos.row);
            let idx = r_start + self.grid.cursor.pos.col;
            if idx < self.grid.screen.cells.len() {
                let prev_flags = self.grid.screen.cells[idx].flags;
                let prev_width = self.grid.screen.cells[idx].width;
                if prev_flags == 0 && prev_width <= 1 {
                    let mut cell = self.grid.cursor.pen.ascii_template;
                    cell.codepoint = cp;
                    self.grid.screen.cells[idx] = cell;
                    self.grid.host.note_sixel_span_write(
                        self.grid.cursor.pos.row,
                        self.grid.cursor.pos.col,
                        self.grid.cursor.pos.col + 1,
                    );
                    self.viewport.mark_row(self.grid.cursor.pos.row);
                    self.grid.cursor.pos.col += 1;
                    self.grid.last_graphic_char = Some(c);
                    self.sync_cursor();
                    return;
                }
            }
        }

        let active_cs = if self.grid.charset.active == 0 {
            self.grid.charset.g0
        } else {
            self.grid.charset.g1
        };
        let c = if active_cs == Charset::DecSpecialGraphics {
            map_dec_special_graphics(c)
        } else {
            c
        };
        self.grid.last_graphic_char = Some(c);

        let char_w = fast_char_width(c);
        let is_extender = is_grapheme_extender(c) || char_w == 0;
        let pending_zwj =
            self.grid.modes.grapheme_clustering() && self.grid.extras.has_pending_zwj();
        if self.grid.modes.grapheme_clustering() && (is_extender || pending_zwj) {
            if self.grid.combine_grapheme(c, self.viewport) {
                return;
            }
            if char_w == 0 {
                return;
            }
        } else if c == VS16 {
            self.grid.promote_vs16_at_cursor(self.viewport);
            return;
        } else if char_w == 0 {
            return;
        }
        self.grid.extras.clear_pending_zwj();
        self.wrap_cursor_for_width(char_w);

        let r_start = self.grid.row_start(self.grid.cursor.pos.row);
        let idx = r_start + self.grid.cursor.pos.col;
        if idx < self.grid.screen.cells.len() {
            let mut cell = TerminalCell::new(c, self.grid.cursor.pen.fg, self.grid.cursor.pen.bg);
            cell.attr = self.grid.cursor.pen.attr;
            cell.flags = self.grid.cursor.pen.ascii_template.flags;
            cell.width = param_count(char_w);

            if char_w == 2 {
                if self.grid.screen.place_wide_pair(idx, cell) {
                    self.grid.mark_row_wide(self.grid.cursor.pos.row);
                } else {
                    // Degenerate 1-column row: plain overwrite fallback.
                    self.grid.screen.break_pair_at(idx);
                    cell.width = 1;
                    self.grid.screen.cells[idx] = cell;
                }
            } else {
                // Wipe the whole old pair when a wide primary or spacer sits here.
                self.grid.screen.break_pair_at(idx);
                self.grid.screen.cells[idx] = cell;
            }

            let phys_r = self.grid.screen.row_map[self.grid.cursor.pos.row];
            if self.grid.needs_cell_extras(phys_r) {
                self.grid
                    .record_cell_extras(phys_r, self.grid.cursor.pos.col);
            }
            if self.grid.modes.grapheme_clustering() {
                self.grid
                    .extras
                    .note_grapheme_anchor(phys_r, self.grid.cursor.pos.col);
            }
            self.grid.host.note_sixel_span_write(
                self.grid.cursor.pos.row,
                self.grid.cursor.pos.col,
                self.grid.cursor.pos.col + char_w,
            );
            self.viewport.mark_row(self.grid.cursor.pos.row);
        }

        self.grid.cursor.pos.col += char_w;
        self.sync_cursor();
    }

    #[inline]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
                self.viewport.mark_row(self.grid.cursor.pos.row);
            }
            b'\r' => {
                self.grid.cursor.pos.col = 0;
            }
            b'\x08' => {
                if self.grid.cursor.pos.col > 0 {
                    self.grid.cursor.pos.col -= 1;
                }
            }
            b'\t' => {
                self.grid.cursor.pos.col = ((self.grid.cursor.pos.col / 8) + 1) * 8;
                if self.grid.cursor.pos.col >= self.grid.screen.width {
                    self.grid.cursor.pos.col = self.grid.screen.width.saturating_sub(1);
                }
            }
            b'\x0e' => {
                self.grid.charset.active = 1; // Shift Out (SO) -> Switch to G1
                self.grid.update_fast_ascii_flag();
            }
            b'\x0f' => {
                self.grid.charset.active = 0; // Shift In (SI) -> Switch to G0
                self.grid.update_fast_ascii_flag();
            }
            b'\x07' => self.grid.host_mut().note_bell(), // Bell: latch for Session attention drain
            _ => {}
        }
        self.sync_cursor();
    }

    fn osc_dispatch(&mut self, osc_num: u32, payload: &[u8]) {
        OscHandler {
            host: &mut self.grid.host,
            extras: &mut self.grid.extras,
            cursor: &mut self.grid.cursor,
            scrollback_head: self.scrollback.head(),
            status_store: self.status_store,
            reply: PtyReplyFd(self.grid.pty_master_fd),
        }
        .dispatch(osc_num, payload);
        self.sync_cursor();
    }

    fn apc_dispatch(&mut self, payload: &[u8]) {
        DcsApcHandler {
            host: &mut self.grid.host,
            reply: PtyReplyFd(self.grid.pty_master_fd),
            cursor_pos: self.grid.cursor.pos,
            kitty_graphics: dcs_apc::host_supports_kitty_graphics(),
            cell_px: self.grid.cell_px,
            screen: self.grid.screen.size(),
        }
        .dispatch_apc(payload);
    }

    fn dcs_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        action: u8,
        payload: &[u8],
    ) {
        DcsApcHandler {
            host: &mut self.grid.host,
            reply: PtyReplyFd(self.grid.pty_master_fd),
            cursor_pos: self.grid.cursor.pos,
            kitty_graphics: dcs_apc::host_supports_kitty_graphics(),
            cell_px: self.grid.cell_px,
            screen: self.grid.screen.size(),
        }
        .dispatch_dcs(params, intermediates, action, payload);
    }

    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8) {
        let is_private = params.has_prefix(b'?') || intermediates.first() == Some(&b'?');
        if self.csi_cursor_motion(params, action)
            || self.csi_erase_and_scroll(params, is_private, action)
            || self.csi_dch_ich(params, action)
            || self.csi_queries(params, intermediates, is_private, action)
            || self.csi_style_and_reset(params, intermediates, is_private, action)
            || self.csi_modes_and_cursor_stack(params, intermediates, is_private, action)
        {
            self.sync_cursor();
            return;
        }

        match action {
            // SGR (Select Graphic Rendition) - Colors & Attributes
            b'm' if params.has_prefix(b'>') => {
                // xterm modifyOtherKeys: CSI > 4 ; <mode> m
                if params.get(0, 0) == 4 {
                    self.grid
                        .modes
                        .set_modify_other_keys(param(params.get(1, 0)));
                }
            }
            b'm' => {
                SgrHandler {
                    pen: &mut self.grid.cursor.pen,
                    extras: &mut self.grid.extras,
                }
                .apply(params);
            }
            // Repeat Preceding Graphic Character (REP: \x1b[Ps b)
            b'b' => {
                if let Some(ch) = self.grid.last_graphic_char {
                    let count = (params.get(0, 1).max(1) as usize)
                        .min(self.grid.screen.width * self.grid.screen.height);
                    for _ in 0..count {
                        self.print_char(ch);
                    }
                }
            }
            _ => {}
        }
        self.sync_cursor();
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], byte: u8) {
        if intermediates.first() == Some(&b'(') {
            match byte {
                b'0' => self.grid.charset.g0 = Charset::DecSpecialGraphics,
                _ => self.grid.charset.g0 = Charset::Ascii,
            }
            self.grid.update_fast_ascii_flag();
            return;
        }

        if intermediates.first() == Some(&b')') {
            match byte {
                b'0' => self.grid.charset.g1 = Charset::DecSpecialGraphics,
                _ => self.grid.charset.g1 = Charset::Ascii,
            }
            self.grid.update_fast_ascii_flag();
            return;
        }

        match byte {
            // RIS - Reset to Initial State (\x1bc)
            b'c' => {
                self.grid.reset_to_initial_state(self.viewport);
            }
            // Index (IND: \x1bD)
            b'D' => {
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
                self.viewport.mark_row(self.grid.cursor.pos.row);
                self.sync_cursor();
            }
            // Next Line (NEL: \x1bE)
            b'E' => {
                self.grid.cursor.pos.col = 0;
                self.sync_cursor();
                if self.grid.cursor.pos.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.pos.row + 1 < self.grid.screen.height {
                    self.grid.cursor.pos.row += 1;
                }
                self.viewport.mark_row(self.grid.cursor.pos.row);
                self.sync_cursor();
            }
            // DECKPAM - Keypad Application Mode
            b'=' => {
                self.grid.modes.set_cursor_key_mode(true);
            }
            // DECKPNM - Keypad Numeric Mode
            b'>' => {
                self.grid.modes.set_cursor_key_mode(false);
            }
            // DECSC - Save Cursor
            b'7' => {
                self.grid.cursor.save();
            }
            // DECRC - Restore Cursor
            b'8' => {
                self.grid.cursor.restore(self.grid.screen.size());
                self.viewport.sync_cursor(self.grid.cursor.pos);
            }
            // Reverse index (RI): move cursor up, scroll down if at scroll top
            b'M' => {
                if self.grid.cursor.pos.row == self.grid.screen.scroll_top {
                    let top = self.grid.screen.scroll_top;
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.scroll_down_region(top, bot, 1, self.viewport);
                } else if self.grid.cursor.pos.row > 0 {
                    self.grid.cursor.pos.row -= 1;
                }
                self.sync_cursor();
            }
            _ => {}
        }
        self.sync_cursor();
    }
}
