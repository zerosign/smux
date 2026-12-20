use crate::layout::geom::param_count;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::ring::Buffer;

use super::host::OscHandler;
use super::screen::{ReadyLine, VS16, WrittenSpan, fast_char_width, is_grapheme_extender};
use super::{PaneGrid, PtyReplyFd, TextMode, VteDispatcher, VteViewport};

enum CharOp {
    /// Combining grapheme extender or continuation onto an active ZWJ sequence.
    Cluster(char),
    /// Standalone VS16 promoting the cell left of cursor (when mode 2027 is off).
    PromoteVs16,
    /// Unmapped zero-width codepoint.
    Skip,
    /// Printable graphic character occupying 1 or 2 grid columns.
    Graphic(usize),
}

impl PaneGrid {
    #[inline]
    fn classify_raw_char(&self, c: char) -> CharOp {
        let width = fast_char_width(c);
        let grapheme_mode = self.modes.grapheme_clustering();
        if grapheme_mode
            && (c == VS16
                || is_grapheme_extender(c)
                || width == 0
                || self.extras.has_pending_zwj())
        {
            return CharOp::Cluster(c);
        }
        if c == VS16 {
            return CharOp::PromoteVs16;
        }
        if width == 0 {
            return CharOp::Skip;
        }
        CharOp::Graphic(width)
    }

    #[inline]
    fn commit(&mut self, span: WrittenSpan, viewport: &mut impl VteViewport) {
        let row = span.row();
        let phys_r = self.screen.phys_row(row);
        if self.needs_cell_extras(phys_r) {
            self.sync_row_extras_range(phys_r, span.range());
        }
        self.cursor.set_col(span.end_col());
        self.last_graphic_char = span.last_ch();
        if self.modes.grapheme_clustering() {
            self.extras.note_grapheme_anchor(phys_r, span.anchor_col());
        }
        self.host
            .note_span_write(row, span.start_col(), span.end_col());
        viewport.mark_row(row);
        viewport.sync_cursor(self.cursor.pos());
    }

    /// Clamps/wraps the cursor so at least `need` columns (clamped to screen width) remain on
    /// the current row, returning a [`ReadyLine`] typestate token or `None` for an empty grid.
    fn prepare_line(
        &mut self,
        req_width: usize,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) -> Option<ReadyLine> {
        let width = self.screen.width();
        let height = self.screen.height();
        if width == 0 || height == 0 {
            return None;
        }

        self.cursor.clamp_row(height);
        let need = req_width.min(width);
        let col = self.cursor.col();
        if col >= width || (need == 2 && col + 1 >= width) {
            if need == 2 && col + 1 == width {
                let row = self.cursor.row();
                if self.screen.clear_cell_if_in_bounds(row, col) {
                    self.host.note_span_write(row, col, col + 2);
                    viewport.mark_row(row);
                }
            }
            if self.modes.auto_wrap() {
                self.index_down(true, scrollback, viewport);
            } else {
                self.cursor.set_col(width - need);
            }
        }
        self.screen
            .ready_line(self.cursor.row(), self.cursor.col())
    }

    pub(super) fn write_ascii(
        &mut self,
        mut text: &[u8],
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        if self.text_mode() != TextMode::Bulk {
            for &b in text {
                self.put_char(b as char, scrollback, viewport);
            }
            return;
        }

        while !text.is_empty() {
            let Some(line) = self.prepare_line(1, scrollback, viewport) else {
                break;
            };
            let template = self.cursor.pen().cell_template();
            let (written, consumed) = self.screen.write_ascii(line, text, template);
            text = &text[consumed..];
            self.commit(written, viewport);
        }
    }

    pub(super) fn write_utf8(
        &mut self,
        text: &str,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        if self.text_mode() != TextMode::Bulk || self.extras.has_pending_zwj() || text.is_empty() {
            for c in text.chars() {
                self.put_char(c, scrollback, viewport);
            }
            return;
        }

        let screen_w = self.screen.width();
        let mut chars = text.chars().peekable();
        while let Some(&next_c) = chars.peek() {
            let CharOp::Graphic(width) = self.classify_raw_char(next_c) else {
                chars.next();
                self.put_char(next_c, scrollback, viewport);
                continue;
            };
            if width > screen_w {
                chars.next();
                self.put_char(next_c, scrollback, viewport);
                continue;
            }
            let Some(line) = self.prepare_line(width, scrollback, viewport) else {
                break;
            };
            if line.avail() < width {
                chars.next();
                self.put_char(next_c, scrollback, viewport);
                continue;
            }
            let template = self.cursor.pen().cell_template();
            let (written, fallback) = self.screen.write_utf8_row(line, &mut chars, template);
            if let Some(span) = written {
                self.commit(span, viewport);
            }
            if let Some(ch) = fallback {
                self.put_char(ch, scrollback, viewport);
            }
        }
    }

    #[inline]
    pub(super) fn put_char(
        &mut self,
        raw: char,
        scrollback: &mut Buffer,
        viewport: &mut impl VteViewport,
    ) {
        let mapped = self.charset.map_char(raw);
        self.last_graphic_char = Some(mapped);

        let char_w = match self.classify_raw_char(mapped) {
            CharOp::Cluster(ch) => {
                let w = fast_char_width(ch);
                if self.combine_grapheme(ch, viewport) || w == 0 {
                    return;
                }
                w
            }
            CharOp::PromoteVs16 => {
                self.promote_vs16_at_cursor(viewport);
                return;
            }
            CharOp::Skip => return,
            CharOp::Graphic(width) => width,
        };

        self.extras.clear_pending_zwj();
        let Some(line) = self.prepare_line(char_w, scrollback, viewport) else {
            return;
        };
        let cell = self
            .cursor
            .pen()
            .stamp_cell(mapped as u32, param_count(char_w));
        let span = self.screen.write_cell(line, cell, char_w);
        self.commit(span, viewport);
    }

    #[inline]
    fn select_charset(&mut self, active: u8) {
        self.charset.set_active(active);
    }
}

impl<V: VteViewport> TerminalHandler for VteDispatcher<'_, V> {
    #[inline]
    fn print_ascii_run(&mut self, text: &[u8]) {
        self.grid.write_ascii(text, self.scrollback, self.viewport);
    }

    fn print_utf8_run(&mut self, text: &str) {
        self.grid.write_utf8(text, self.scrollback, self.viewport);
    }

    #[inline]
    fn print_char(&mut self, c: char) {
        self.grid.put_char(c, self.scrollback, self.viewport);
    }

    #[inline]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => self.grid.index_down(false, self.scrollback, self.viewport),
            b'\r' => self.grid.cursor.carriage_return(),
            b'\x08' => self.grid.cursor.backspace(),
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
