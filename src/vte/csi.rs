use crate::layout::geom::{cells, param};
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::cursor::CursorStyle;
use crate::term::pen::Pen;

use super::modes::TerminalModes;
use super::screen::Charset;
use super::sgr::SgrHandler;
use super::{VteDispatcher, VteViewport};

impl<V: VteViewport> VteDispatcher<'_, V> {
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
                self.grid.host.note_span_write(row, cur, w);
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
                self.grid.host.note_span_write(row, cur, w);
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
                    let scheme = self.grid.host.color_scheme() as u8;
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

    pub(super) fn dispatch_csi(&mut self, params: &CsiParams, intermediates: &[u8], action: u8) {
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
                        TerminalHandler::print_char(self, ch);
                    }
                }
            }
            _ => {}
        }
        self.sync_cursor();
    }

    pub(super) fn dispatch_esc(&mut self, intermediates: &[u8], byte: u8) {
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
