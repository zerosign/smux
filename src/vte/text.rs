use crate::layout::geom::param_count;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::ring::Buffer;

use super::host::OscHandler;
use super::screen::{VS16, fast_char_width, is_grapheme_extender};
use super::{PaneGrid, PtyReplyFd, VteDispatcher, VteViewport};

impl PaneGrid {
    #[inline]
    pub(super) fn carriage_return(&mut self) {
        self.cursor.carriage_return();
    }

    #[inline]
    pub(super) fn backspace(&mut self) {
        self.cursor.backspace();
    }

    #[inline]
    pub(super) fn set_last_graphic_char(&mut self, ch: Option<char>) {
        self.last_graphic_char = ch;
    }

    #[inline]
    pub(super) fn select_charset(&mut self, active: u8) {
        self.charset.set_active(active);
        self.update_fast_ascii_flag();
    }

    /// Clamps row and wraps/scrolls on the fast path when `min_w` won't fit on the line.
    /// Returns remaining columns available at the cursor.
    pub(super) fn prepare_fast_wrap(
        &mut self,
        min_w: usize,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) -> usize {
        self.cursor.clamp_row(self.screen.height());
        let width = self.screen.width();
        if self.cursor.col() >= width || (min_w == 2 && self.cursor.col() + 1 >= width) {
            self.index_down(true, scrollback, viewport);
        }
        width.saturating_sub(self.cursor.col())
    }

    /// Clamps and wraps/scrolls the cursor before placing a `char_w`-wide character.
    pub(super) fn prepare_char_wrap(
        &mut self,
        char_w: usize,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        self.cursor.clamp_row(self.screen.height());
        let width = self.screen.width();
        let col = self.cursor.col();
        if col >= width || (char_w == 2 && col + 1 >= width) {
            if char_w == 2 && col + 1 == width {
                let row = self.cursor.row();
                if self.screen.clear_cell_if_in_bounds(row, col) {
                    self.host.note_span_write(row, col, col + char_w);
                    viewport.mark_row(row);
                }
            }
            if self.modes.auto_wrap() {
                self.index_down(true, scrollback, viewport);
            } else {
                self.cursor.set_col(width.saturating_sub(char_w));
            }
        }
    }

    pub(super) fn write_ascii_chunk(
        &mut self,
        chunk: &[u8],
        viewport: &mut impl VteViewport,
    ) -> bool {
        let cur_row = self.cursor.row();
        let start_col = self.cursor.col();
        let to_write = chunk.len();
        let template = self.cursor.pen().cell_template();
        if !self
            .screen
            .write_ascii_slice(cur_row, start_col, chunk, template)
        {
            return false;
        }
        self.host
            .note_span_write(cur_row, start_col, start_col + to_write);
        viewport.mark_row(cur_row);
        let phys_r = self.screen.phys_row(cur_row);
        if self.needs_cell_extras(phys_r) {
            self.sync_row_extras_range(phys_r, start_col..start_col + to_write);
        }
        self.cursor.advance_col(to_write);
        self.last_graphic_char = Some(chunk[to_write - 1] as char);
        if self.modes.grapheme_clustering() {
            self.extras
                .note_grapheme_anchor(phys_r, self.cursor.col().saturating_sub(1));
        }
        true
    }

    pub(super) fn write_utf8_row_chunk(
        &mut self,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        viewport: &mut impl VteViewport,
    ) -> Option<char> {
        let cur_row = self.cursor.row();
        let width = self.screen.width();
        let start_col = self.cursor.col();
        if cur_row >= self.screen.height() || start_col >= width {
            return None;
        }

        let phys_r = self.screen.phys_row(cur_row);
        let check_extras = self.needs_cell_extras(phys_r);
        let mut row_wide = self.screen.is_row_wide(cur_row);
        let template = self.cursor.pen().cell_template();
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
            if w == 2 && col + 1 >= width {
                break;
            }
            chars.next();
            let mut cell = template;
            cell.codepoint = c as u32;
            if self
                .screen
                .write_utf8_cell(cur_row, col, cell, w == 2, &mut row_wide)
            {
                if check_extras {
                    self.record_cell_extras(phys_r, col);
                }
                last_ch = Some(c);
                last_anchor_col = col;
                col += w;
            }
        }

        if col > start_col {
            self.host.note_span_write(cur_row, start_col, col);
            viewport.mark_row(cur_row);
            self.cursor.set_col(col);
            self.last_graphic_char = last_ch;
            if self.modes.grapheme_clustering() {
                self.extras.note_grapheme_anchor(phys_r, last_anchor_col);
            }
            viewport.sync_cursor(self.cursor.pos());
        }
        fallback
    }

    #[inline]
    pub(super) fn try_fast_ascii_char(
        &mut self,
        c: char,
        viewport: &mut impl VteViewport,
    ) -> bool {
        let cp = c as u32;
        if !self.fast_ascii_eligible || cp.wrapping_sub(0x20) > (0x7E - 0x20) {
            return false;
        }
        let row = self.cursor.row();
        let col = self.cursor.col();
        let cell = self.cursor.pen().stamp_cell(cp, 1);
        if !self.screen.stamp_ascii_if_plain(row, col, cell) {
            return false;
        }
        self.host.note_span_write(row, col, col + 1);
        viewport.mark_row(row);
        self.cursor.advance_col(1);
        self.last_graphic_char = Some(c);
        viewport.sync_cursor(self.cursor.pos());
        true
    }

    pub(super) fn write_printed_char(
        &mut self,
        c: char,
        char_w: usize,
        viewport: &mut impl VteViewport,
    ) {
        let row = self.cursor.row();
        let col = self.cursor.col();
        let cell = self.cursor.pen().stamp_cell(c as u32, param_count(char_w));
        if self.screen.write_printed_cell(row, col, cell, char_w) {
            let phys_r = self.screen.phys_row(row);
            if self.needs_cell_extras(phys_r) {
                self.record_cell_extras(phys_r, col);
            }
            if self.modes.grapheme_clustering() {
                self.extras.note_grapheme_anchor(phys_r, col);
            }
            self.host.note_span_write(row, col, col + char_w);
            viewport.mark_row(row);
        }
        self.cursor.advance_col(char_w);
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
            let avail = self.grid.prepare_fast_wrap(1, self.scrollback, self.viewport);
            if avail == 0 {
                break;
            }
            let to_write = text.len().min(avail);
            let (chunk, rest) = text.split_at(to_write);
            text = rest;

            if self.grid.write_ascii_chunk(chunk, self.viewport) {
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
            if next_w == 0 || (next_w == 2 && self.grid.width() < 2) {
                chars.next();
                self.print_char(next_c);
                continue;
            }
            self.grid
                .prepare_fast_wrap(next_w, self.scrollback, self.viewport);
            if let Some(c) = self.grid.write_utf8_row_chunk(&mut chars, self.viewport) {
                self.print_char(c);
            }
        }
    }

    #[inline]
    fn print_char(&mut self, c: char) {
        if self.grid.try_fast_ascii_char(c, self.viewport) {
            return;
        }

        let c = self.grid.charset.map_char(c);
        self.grid.set_last_graphic_char(Some(c));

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
        self.grid
            .prepare_char_wrap(char_w, self.scrollback, self.viewport);
        self.grid.write_printed_char(c, char_w, self.viewport);
        self.sync_cursor();
    }

    #[inline]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => self.grid.index_down(false, self.scrollback, self.viewport),
            b'\r' => self.grid.carriage_return(),
            b'\x08' => self.grid.backspace(),
            b'\t' => self.grid.tab_forward(1),
            b'\x0e' => self.grid.select_charset(1),
            b'\x0f' => self.grid.select_charset(0),
            b'\x07' => self.grid.host_mut().note_bell(),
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
