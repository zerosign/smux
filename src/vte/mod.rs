mod csi;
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
use crate::layout::geom::param_count;
use crate::mux::osc_7501::ProgramStatus;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::ring::Buffer;

use dcs_apc::DcsApcHandler;
use extras::CellExtras;
pub use host::{HostEvent, HostMirrors};
use host::{HostBridge, OscHandler};
use modes::{ModeHandler, TerminalModes};
use screen::{
    Charset, CharsetState, CursorState, ScreenBuffer, ScreenMode, VS16, fast_char_width,
    is_grapheme_extender, map_dec_special_graphics, vs16_promotes,
};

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
        self.cursor.pen.sync_template(self.extras.pen_flags());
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
            let phys_r = self.screen.row_map[r];
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        // Scrolling re-emits every region row with shifted content, which
        // overwrites any host graphics there; the overlay rect's coordinates
        // are stale afterwards, so drop it rather than mis-force (docs/63).
        self.host.disarm_pixels();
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
            let template = self.grid.cursor.pen.cell_template();
            for (offset, &b) in chunk.iter().enumerate() {
                let cell_idx = start_idx + offset;
                self.grid.screen.break_pair_at(cell_idx);
                let mut cell = template;
                cell.codepoint = u32::from(b);
                self.grid.screen.cells[cell_idx] = cell;
            }
        } else {
            let mut cell = self.grid.cursor.pen.cell_template();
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
                    self.grid.host.note_span_write(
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
        let template = self.grid.cursor.pen.cell_template();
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
            self.grid.host.note_span_write(cur_row, start_col, col);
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

                self.grid.host.note_span_write(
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
                    self.grid.screen.cells[idx] = self.grid.cursor.pen.stamp_cell(cp, 1);
                    self.grid.host.note_span_write(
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
            let mut cell = self.grid.cursor.pen.stamp_cell(c as u32, param_count(char_w));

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
            self.grid.host.note_span_write(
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
        self.dcs_apc().dispatch_apc(payload);
    }

    fn dcs_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        action: u8,
        payload: &[u8],
    ) {
        self.dcs_apc()
            .dispatch_dcs(params, intermediates, action, payload);
    }

    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8) {
        self.dispatch_csi(params, intermediates, action);
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], byte: u8) {
        self.dispatch_esc(intermediates, byte);
    }
}

impl<V: VteViewport> VteDispatcher<'_, V> {
    fn dcs_apc(&mut self) -> DcsApcHandler<'_, PtyReplyFd> {
        DcsApcHandler {
            host: &mut self.grid.host,
            reply: PtyReplyFd(self.grid.pty_master_fd),
            cursor_pos: self.grid.cursor.pos,
            kitty_graphics: dcs_apc::host_supports_kitty_graphics(),
            cell_px: self.grid.cell_px,
            screen: self.grid.screen.size(),
        }
    }
}
