use crate::parser::{CsiParams, TerminalHandler};

use super::host::OscHandler;
use super::screen::{VS16, fast_char_width, is_grapheme_extender};
use super::{PtyReplyFd, VteDispatcher, VteViewport};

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
