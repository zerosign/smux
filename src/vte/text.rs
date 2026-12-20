use std::simd::prelude::SimdUint;

use crate::layout::geom::param_count;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::cell::TerminalCell;

use super::host::OscHandler;
use super::screen::{
    Charset, VS16, fast_char_width, is_grapheme_extender, map_dec_special_graphics,
};
use super::{PtyReplyFd, VteDispatcher, VteViewport};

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
