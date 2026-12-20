use crate::layout::geom::param;
use crate::parser::{CsiParams, TerminalHandler};
use crate::term::cursor::CursorShape;

use super::modes::TerminalModes;
use super::sgr::SgrHandler;
use super::{VteDispatcher, VteViewport};

impl<V: VteViewport> VteDispatcher<'_, V> {
    fn cursor_motion(&mut self, params: &CsiParams, action: u8) -> bool {
        match action {
            // Cursor Position (CUP / HVP)
            b'H' | b'f' => self
                .grid
                .move_to(params.get(0, 1) as usize, params.get(1, 1) as usize),
            // Cursor Up (CUU)
            b'A' => self.grid.cursor_up(params.get(0, 1) as usize),
            // Cursor Down (CUD) / VPR
            b'B' | b'e' => self.grid.cursor_down(params.get(0, 1) as usize),
            // Cursor Forward (CUF) / HPR
            b'C' | b'a' => self.grid.cursor_forward(params.get(0, 1) as usize),
            // Cursor Back (CUB)
            b'D' => self.grid.cursor_back(params.get(0, 1) as usize),
            // Cursor Next Line (CNL)
            b'E' => self.grid.next_line(params.get(0, 1) as usize),
            // Cursor Preceding Line (CPL)
            b'F' => self.grid.prev_line(params.get(0, 1) as usize),
            // Cursor Character Absolute (CHA) / HPA
            b'G' | b'\x60' => self.grid.move_to_col(params.get(0, 1) as usize),
            // Line Position Absolute (VPA)
            b'd' => self.grid.move_to_row(params.get(0, 1) as usize),
            // Cursor Forward Tabulation (CHT)
            b'I' => self.grid.tab_forward(params.get(0, 1) as usize),
            // Cursor Backward Tabulation (CBT)
            b'Z' => self.grid.tab_back(params.get(0, 1) as usize),
            _ => return false,
        }
        true
    }

    fn erase_and_scroll(&mut self, params: &CsiParams, is_private: bool, action: u8) -> bool {
        match action {
            // Erase in Display (ED)
            b'J' => self
                .grid
                .erase_display(params.get(0, 0), self.scrollback, self.viewport),
            // Erase in Line (EL)
            b'K' => self.grid.erase_line(params.get(0, 0), self.viewport),
            // Set Scrolling Region (DECSTBM)
            b'r' if !is_private => self
                .grid
                .set_scroll_region(params.get(0, 1) as usize, params.get(1, 0) as usize),
            // Scroll Up (SU)
            b'S' => self
                .grid
                .scroll_up(params.get(0, 1) as usize, self.scrollback, self.viewport),
            // Scroll Down (SD)
            b'T' => self
                .grid
                .scroll_down(params.get(0, 1) as usize, self.viewport),
            // Insert Line (IL)
            b'L' => self
                .grid
                .insert_lines(params.get(0, 1) as usize, self.viewport),
            // Delete Line (DL)
            b'M' => self
                .grid
                .delete_lines(params.get(0, 1) as usize, self.viewport),
            // Erase Character (ECH)
            b'X' => self
                .grid
                .erase_chars(params.get(0, 1) as usize, self.viewport),
            _ => return false,
        }
        true
    }

    fn dch_ich(&mut self, params: &CsiParams, action: u8) -> bool {
        let n = (params.get(0, 1) as usize).max(1);
        match action {
            b'P' => self.grid.delete_chars(n, self.viewport),
            b'@' => self.grid.insert_chars(n, self.viewport),
            _ => return false,
        }
        true
    }

    fn queries(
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
                        let (pw, ph) = self.grid.grid_pixels();
                        let resp = format!("\x1b[4;{ph};{pw}t");
                        self.write_pty_response(resp.as_bytes());
                    }
                    16 => {
                        let px = self.grid.cell_px();
                        let resp = format!("\x1b[6;{};{}t", px.height, px.width);
                        self.write_pty_response(resp.as_bytes());
                    }
                    18 => {
                        let resp =
                            format!("\x1b[8;{};{}t", self.grid.height(), self.grid.width());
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
                    let (row, col) = self.grid.cpr_coords();
                    let response = if is_private {
                        format!("\x1b[?{row};{col}R")
                    } else {
                        format!("\x1b[{row};{col}R")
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

    fn style_and_reset(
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
                    1 => Some((CursorShape::Block, true)),
                    2 => Some((CursorShape::Block, false)),
                    3 => Some((CursorShape::Underline, true)),
                    4 => Some((CursorShape::Underline, false)),
                    5 => Some((CursorShape::Bar, true)),
                    6 => Some((CursorShape::Bar, false)),
                    _ => None,
                } {
                    self.grid.set_cursor_style(shape, blink);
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
                self.grid.soft_reset();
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

    fn modes_and_cursor_stack(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        is_private: bool,
        action: u8,
    ) -> bool {
        match action {
            b's' if !is_private && intermediates.is_empty() => self.grid.save_cursor(),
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
                self.grid.restore_cursor();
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
        if self.cursor_motion(params, action)
            || self.erase_and_scroll(params, is_private, action)
            || self.dch_ich(params, action)
            || self.queries(params, intermediates, is_private, action)
            || self.style_and_reset(params, intermediates, is_private, action)
            || self.modes_and_cursor_stack(params, intermediates, is_private, action)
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
                    pen: self.grid.cursor.pen_mut(),
                    extras: &mut self.grid.extras,
                }
                .apply(params);
            }
            // Repeat Preceding Graphic Character (REP: \x1b[Ps b)
            b'b' => {
                if let Some(ch) = self.grid.last_graphic_char {
                    let count = self
                        .grid
                        .clamp_rep_count(params.get(0, 1).max(1) as usize);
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
            self.grid.set_charset(0, byte);
            return;
        }
        if intermediates.first() == Some(&b')') {
            self.grid.set_charset(1, byte);
            return;
        }

        match byte {
            // RIS - Reset to Initial State (\x1bc)
            b'c' => self.grid.reset_to_initial_state(self.viewport),
            // Index (IND: \x1bD)
            b'D' => self.grid.index_down(false, self.scrollback, self.viewport),
            // Next Line (NEL: \x1bE)
            b'E' => self.grid.index_down(true, self.scrollback, self.viewport),
            // DECKPAM / DECKPNM
            b'=' => self.grid.modes.set_cursor_key_mode(true),
            b'>' => self.grid.modes.set_cursor_key_mode(false),
            // DECSC / DECRC
            b'7' => self.grid.save_cursor(),
            b'8' => self.grid.restore_cursor(),
            // Reverse index (RI): move cursor up, scroll down if at scroll top
            b'M' => self.grid.reverse_index(self.viewport),
            _ => {}
        }
        self.sync_cursor();
    }
}
