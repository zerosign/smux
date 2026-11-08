use vte::{Params, Perform};

use crate::cell::TerminalCell;
use crate::compositor::Viewport;
use crate::cursor::CursorStyle;
use crate::osc_7501::{parse_osc_7501, PaneRecordStore};
use crate::pen::Pen;
use crate::ring::Buffer;

#[inline(always)]
pub fn xterm_256_to_rgb(idx: u8) -> u32 {
    if idx < 16 {
        const ANSI16: [u32; 16] = [
            0x000000FF, 0xCC0000FF, 0x4E9A06FF, 0xC4A000FF,
            0x3465A4FF, 0x75507BFF, 0x06989AFF, 0xD3D7CFFF,
            0x555753FF, 0xEF2929FF, 0x8AE234FF, 0xFCE94FFF,
            0x729FCFFF, 0xAD7FA8FF, 0x34E2E2FF, 0xEEEEECFF,
        ];
        return ANSI16[idx as usize];
    }
    if idx < 232 {
        let i = idx - 16;
        let r = (i / 36) % 6;
        let g = (i / 6) % 6;
        let b = i % 6;
        let conv = |v: u8| if v == 0 { 0 } else { 55 + v as u32 * 40 };
        return (conv(r) << 24) | (conv(g) << 16) | (conv(b) << 8) | 0xFF;
    }
    let gray = 8 + (idx - 232) as u32 * 10;
    (gray << 24) | (gray << 16) | (gray << 8) | 0xFF
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charset {
    Ascii,
    DecSpecialGraphics,
}

#[inline(always)]
pub fn map_dec_special_graphics(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'b' => '␉',
        'c' => '␌',
        'd' => '␍',
        'e' => '␊',
        'f' => '°',
        'g' => '±',
        'h' => '␤',
        'i' => '␋',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '•',
        _ => c,
    }
}

pub struct PaneGrid {
    pub cells: Vec<TerminalCell>,
    pub width: usize,
    pub height: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub scroll_top: usize,
    pub scroll_bottom: usize,
    pub pen: Pen,
    pub cursor_style: CursorStyle,
    pub mouse_reporting: bool,
    pub alternate_screen: bool,
    pub title: String,
    pub pty_master_fd: i32,
    pub g0_charset: Charset,
    pub g1_charset: Charset,
    pub active_charset: u8,
    pub cursor_key_mode: bool,
    pub auto_wrap: bool,
    pub bracketed_paste: bool,
    pub focus_reporting: bool,
    pub insert_mode: bool,
    pub saved_primary_cells: Option<Vec<TerminalCell>>,
    pub saved_cursor_pos: (usize, usize),
    pub row_offset: usize,
    pub sync_output: bool,
}

impl PaneGrid {
    pub fn new(width: usize, height: usize, pty_master_fd: i32) -> Self {
        let size = width * height;
        Self {
            cells: vec![TerminalCell::default(); size],
            width,
            height,
            cursor_col: 0,
            cursor_row: 0,
            scroll_top: 0,
            scroll_bottom: height.saturating_sub(1),
            pen: Pen::DEFAULT,
            cursor_style: CursorStyle::DEFAULT,
            mouse_reporting: false,
            alternate_screen: false,
            title: String::new(),
            pty_master_fd,
            g0_charset: Charset::Ascii,
            g1_charset: Charset::Ascii,
            active_charset: 0,
            cursor_key_mode: false,
            auto_wrap: true,
            bracketed_paste: false,
            focus_reporting: false,
            insert_mode: false,
            saved_primary_cells: None,
            saved_cursor_pos: (0, 0),
            row_offset: 0,
            sync_output: false,
        }
    }

    #[inline(always)]
    pub fn row_start(&self, r: usize) -> usize {
        let phys_r = (self.row_offset + r) % self.height;
        phys_r * self.width
    }

    #[inline(always)]
    pub fn row_cells(&self, r: usize) -> &[TerminalCell] {
        let start = self.row_start(r);
        &self.cells[start..start + self.width]
    }

    #[inline(always)]
    pub fn row_cells_mut(&mut self, r: usize) -> &mut [TerminalCell] {
        let start = self.row_start(r);
        &mut self.cells[start..start + self.width]
    }

    #[inline(always)]
    pub fn cell(&self, r: usize, c: usize) -> &TerminalCell {
        let start = self.row_start(r);
        &self.cells[start + c]
    }

    pub fn normalize_rows(&mut self) {
        if self.row_offset == 0 || self.height == 0 {
            return;
        }
        let split = self.row_offset * self.width;
        self.cells.rotate_left(split);
        self.row_offset = 0;
    }

    #[inline(always)]
    pub fn resize(&mut self, new_w: usize, new_h: usize) {
        if new_w == 0 || new_h == 0 {
            return;
        }
        self.normalize_rows();
        let mut new_cells = vec![TerminalCell::default(); new_w * new_h];
        let copy_w = self.width.min(new_w);
        let copy_h = self.height.min(new_h);

        for r in 0..copy_h {
            let src_start = r * self.width;
            let dst_start = r * new_w;
            new_cells[dst_start..dst_start + copy_w]
                .copy_from_slice(&self.cells[src_start..src_start + copy_w]);
        }

        self.cells = new_cells;
        self.width = new_w;
        self.height = new_h;
        self.scroll_top = 0;
        self.scroll_bottom = new_h.saturating_sub(1);
        self.cursor_col = self.cursor_col.min(new_w.saturating_sub(1));
        self.cursor_row = self.cursor_row.min(new_h.saturating_sub(1));
        self.row_offset = 0;
    }

    pub fn reset_to_initial_state(&mut self, viewport: &mut Viewport) {
        self.scroll_top = 0;
        self.scroll_bottom = self.height.saturating_sub(1);
        self.cursor_col = 0;
        self.cursor_row = 0;
        viewport.cursor_col = 0;
        viewport.cursor_row = 0;
        self.saved_cursor_pos = (0, 0);
        self.alternate_screen = false;
        self.saved_primary_cells = None;
        self.row_offset = 0;
        self.sync_output = false;
        for c in &mut self.cells {
            *c = TerminalCell::default();
        }
        self.pen = Pen::DEFAULT;
        self.cursor_style = CursorStyle::DEFAULT;
        self.mouse_reporting = false;
        self.g0_charset = Charset::Ascii;
        self.g1_charset = Charset::Ascii;
        self.active_charset = 0;
        self.cursor_key_mode = false;
        self.auto_wrap = true;
        self.bracketed_paste = false;
        self.focus_reporting = false;
        self.insert_mode = false;
        viewport.damage.mark_all(self.height);
    }

    #[inline(always)]
    pub fn erase_cell(&self) -> TerminalCell {
        TerminalCell {
            codepoint: 0,
            attr: 0,
            width: 0,
            flags: 0,
            fg_color: 0xFFFFFFFF,
            bg_color: self.pen.bg,
        }
    }

    #[inline(always)]
    pub fn scroll_up_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        scrollback: &mut Buffer,
        viewport: &mut Viewport,
    ) {
        if top >= bottom || bottom >= self.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        // O(1) Fast path: Fullscreen scrolling advances row_offset circular ring!
        if top == 0 && bottom == self.height.saturating_sub(1) {
            if !self.alternate_screen {
                for i in 0..n {
                    let r_start = self.row_start(i);
                    let row_cells = &self.cells[r_start..r_start + self.width];
                    scrollback.append_line(row_cells);
                }
            }
            self.row_offset = (self.row_offset + n) % self.height;
            // Clear newly exposed bottom rows
            let empty = self.erase_cell();
            for i in (self.height - n)..self.height {
                let start = self.row_start(i);
                for c in &mut self.cells[start..start + self.width] {
                    *c = empty;
                }
            }
            for r in 0..self.height {
                viewport.damage.mark_row(r);
            }
            return;
        }

        self.normalize_rows();

        let src_start = (top + n) * self.width;
        let dst_start = top * self.width;
        let count = (bottom - top + 1 - n) * self.width;
        if count > 0 {
            self.cells.copy_within(src_start..src_start + count, dst_start);
        }

        let empty = self.erase_cell();
        let clear_start = (bottom + 1 - n) * self.width;
        let clear_end = (bottom + 1) * self.width;
        for c in &mut self.cells[clear_start..clear_end] {
            *c = empty;
        }

        for r in top..=bottom {
            viewport.damage.mark_row(r);
        }
    }

    #[inline(always)]
    pub fn scroll_down_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        viewport: &mut Viewport,
    ) {
        if top >= bottom || bottom >= self.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        // O(1) Fast path: Fullscreen reverse scrolling rotates circular ring back!
        if top == 0 && bottom == self.height.saturating_sub(1) {
            self.row_offset = (self.row_offset + self.height - (n % self.height)) % self.height;
            let empty = self.erase_cell();
            for i in 0..n {
                let start = self.row_start(i);
                for c in &mut self.cells[start..start + self.width] {
                    *c = empty;
                }
            }
            for r in 0..self.height {
                viewport.damage.mark_row(r);
            }
            return;
        }

        self.normalize_rows();

        let src_start = top * self.width;
        let dst_start = (top + n) * self.width;
        let count = (bottom - top + 1 - n) * self.width;
        if count > 0 {
            self.cells.copy_within(src_start..src_start + count, dst_start);
        }

        let empty = self.erase_cell();
        let clear_start = top * self.width;
        let clear_end = (top + n) * self.width;
        for c in &mut self.cells[clear_start..clear_end] {
            *c = empty;
        }

        for r in top..=bottom {
            viewport.damage.mark_row(r);
        }
    }

    #[inline(always)]
    pub fn scroll_up_one_line(&mut self, scrollback: &mut Buffer, viewport: &mut Viewport) {
        let top = self.scroll_top;
        let bot = self.scroll_bottom;
        self.scroll_up_region(top, bot, 1, scrollback, viewport);
    }
}

fn parse_sgr_color<'a, I>(p: &[u16], p_iter: &mut I) -> Option<u32>
where
    I: Iterator<Item = &'a [u16]>,
{
    // 1. Colon-separated syntax (subparameters in p):
    // e.g. 38:2::r:g:b (len 6), 38:2:r:g:b (len 5), 38:5:idx (len 3)
    if p.len() >= 5 && p.get(1) == Some(&2) {
        let (r, g, b) = if p.len() == 5 {
            (p[2] as u32, p[3] as u32, p[4] as u32)
        } else {
            // p[2] is color space ID (usually 0 or omitted in 38:2::r:g:b)
            (p[3] as u32, p[4] as u32, p[5] as u32)
        };
        return Some((r.min(255) << 24) | (g.min(255) << 16) | (b.min(255) << 8) | 0xFF);
    } else if p.len() >= 3 && p.get(1) == Some(&5) {
        return Some(xterm_256_to_rgb(p[2] as u8));
    }

    // 2. Semicolon-separated syntax (next parameters in p_iter):
    // e.g. 38;2;r;g;b or 38;5;idx
    let mode = p_iter.next()?.first().copied()?;
    match mode {
        2 => {
            let r = p_iter.next()?.first().copied().unwrap_or(255) as u32;
            let g = p_iter.next()?.first().copied().unwrap_or(255) as u32;
            let b = p_iter.next()?.first().copied().unwrap_or(255) as u32;
            Some((r.min(255) << 24) | (g.min(255) << 16) | (b.min(255) << 8) | 0xFF)
        }
        5 => {
            let idx = p_iter.next()?.first().copied().unwrap_or(0) as u8;
            Some(xterm_256_to_rgb(idx))
        }
        _ => None,
    }
}

pub struct VteDispatcher<'a> {
    pub grid: &'a mut PaneGrid,
    pub scrollback: &'a mut Buffer,
    pub viewport: &'a mut Viewport,
    pub status_store: &'a mut PaneRecordStore,
}

impl<'a> Perform for VteDispatcher<'a> {
    #[inline(always)]
    fn print(&mut self, c: char) {
        let active_cs = if self.grid.active_charset == 0 {
            self.grid.g0_charset
        } else {
            self.grid.g1_charset
        };
        let c = if active_cs == Charset::DecSpecialGraphics {
            map_dec_special_graphics(c)
        } else {
            c
        };

        let char_w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
        if char_w == 0 {
            return;
        }

        if self.grid.cursor_row >= self.grid.height {
            self.grid.cursor_row = self.grid.height.saturating_sub(1);
        }
        if self.grid.cursor_col >= self.grid.width
            || (char_w == 2 && self.grid.cursor_col + 1 >= self.grid.width)
        {
            if char_w == 2 && self.grid.cursor_col + 1 == self.grid.width {
                // Wide char cannot fit in the final column; blank it out before wrapping
                let pad_idx = self.grid.row_start(self.grid.cursor_row) + self.grid.cursor_col;
                if pad_idx < self.grid.cells.len() {
                    self.grid.cells[pad_idx] = TerminalCell::default();
                    self.viewport.damage.mark_row(self.grid.cursor_row);
                }
            }
            if self.grid.auto_wrap {
                // Auto-wrap to next line
                self.grid.cursor_col = 0;
                if self.grid.cursor_row == self.grid.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor_row + 1 < self.grid.height {
                    self.grid.cursor_row += 1;
                }
            } else {
                self.grid.cursor_col = self.grid.width.saturating_sub(char_w);
            }
        }

        let r_start = self.grid.row_start(self.grid.cursor_row);
        let idx = r_start + self.grid.cursor_col;
        if idx < self.grid.cells.len() {
            // If the cell being overwritten was a wide char spacer (flags == 1),
            // clear the preceding primary cell so it doesn't leave an orphaned wide char.
            if self.grid.cells[idx].flags == 1 && self.grid.cursor_col > 0 {
                self.grid.cells[idx - 1] = TerminalCell::default();
            }

            let was_wide = self.grid.cells[idx].width == 2;

            let mut cell = TerminalCell::new(c, self.grid.pen.fg, self.grid.pen.bg);
            cell.attr = self.grid.pen.attr;
            cell.width = char_w as u8;
            self.grid.cells[idx] = cell;

            if char_w == 2 {
                if idx + 1 < self.grid.cells.len() {
                    let mut spacer = TerminalCell::new(' ', self.grid.pen.fg, self.grid.pen.bg);
                    spacer.attr = self.grid.pen.attr;
                    spacer.width = 0;
                    spacer.flags = 1; // Wide character continuation spacer
                    self.grid.cells[idx + 1] = spacer;
                }
            } else if was_wide && idx + 1 < self.grid.cells.len() {
                // Was previously a wide character, now replaced by single-width:
                // Clear the following spacer cell!
                self.grid.cells[idx + 1] = TerminalCell::default();
            }
            self.viewport.damage.mark_row(self.grid.cursor_row);
        }

        self.grid.cursor_col += char_w;
        self.viewport.cursor_col = self.grid.cursor_col as u16;
        self.viewport.cursor_row = self.grid.cursor_row as u16;
    }

    #[inline(always)]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                if self.grid.cursor_row == self.grid.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor_row + 1 < self.grid.height {
                    self.grid.cursor_row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
            }
            b'\r' => {
                self.grid.cursor_col = 0;
            }
            b'\x08' => {
                if self.grid.cursor_col > 0 {
                    self.grid.cursor_col -= 1;
                }
            }
            b'\t' => {
                self.grid.cursor_col = ((self.grid.cursor_col / 8) + 1) * 8;
                if self.grid.cursor_col >= self.grid.width {
                    self.grid.cursor_col = self.grid.width.saturating_sub(1);
                }
            }
            b'\x0e' => {
                self.grid.active_charset = 1; // Shift Out (SO) -> Switch to G1
            }
            b'\x0f' => {
                self.grid.active_charset = 0; // Shift In (SI) -> Switch to G0
            }
            b'\x07' => {} // Bell
            _ => {}
        }
        self.viewport.cursor_col = self.grid.cursor_col as u16;
        self.viewport.cursor_row = self.grid.cursor_row as u16;
    }

    fn hook(&mut self, _params: &Params, _intermediates: &[u8], _ignore: bool, _action: char) {}
    fn put(&mut self, _byte: u8) {}
    fn unhook(&mut self) {}

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if params.is_empty() {
            return;
        }

        if params[0] == b"7501" && params.len() > 1 {
            // Mitchell Hashimoto Program Status Protocol
            if let Some(cmd) = parse_osc_7501(params[1]) {
                self.status_store.apply(cmd);
            }
            return;
        }

        if (params[0] == b"0" || params[0] == b"2") && params.len() > 1 {
            // Set Window Title
            if let Ok(title) = std::str::from_utf8(params[1]) {
                self.grid.title = title.to_string();
            }
        }

        // OSC 10: Foreground color query (e.g. \x1b]10;?\x1b\)
        if params[0] == b"10" && params.get(1) == Some(&b"?".as_slice()) {
            let response = b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\";
            let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
        }

        // OSC 11: Background color query (e.g. \x1b]11;?\x1b\)
        if params[0] == b"11" && params.get(1) == Some(&b"?".as_slice()) {
            let response = b"\x1b]11;rgb:0000/0000/0000\x1b\\";
            let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        let is_private = intermediates.first() == Some(&b'?');

        match action {
            // Cursor Position (CUP / HVP)
            'H' | 'f' => {
                let row = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1);
                let col = params.iter().nth(1).and_then(|p| p.first()).copied().unwrap_or(1);
                self.grid.cursor_row = (row.saturating_sub(1) as usize).min(self.grid.height.saturating_sub(1));
                self.grid.cursor_col = (col.saturating_sub(1) as usize).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Up (CUU)
            'A' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_row = self.grid.cursor_row.saturating_sub(n.max(1));
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Down (CUD)
            'B' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_row = (self.grid.cursor_row + n.max(1)).min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Forward (CUF)
            'C' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_col = (self.grid.cursor_col + n.max(1)).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Cursor Back (CUB)
            'D' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_col = self.grid.cursor_col.saturating_sub(n.max(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Erase in Display (ED)
            'J' => {
                let mode = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(0);
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
                        // Clear from cursor to end of screen
                        let cur_row = self.grid.cursor_row;
                        let r_start = self.grid.row_start(cur_row);
                        let start = r_start + self.grid.cursor_col;
                        let end = r_start + self.grid.width;
                        if start < end && end <= self.grid.cells.len() {
                            for c in &mut self.grid.cells[start..end] {
                                *c = empty;
                            }
                        }
                        self.viewport.damage.mark_row(cur_row);
                        for r in (cur_row + 1)..self.grid.height {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.cells[rs..rs + self.grid.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                        }
                    }
                    1 => {
                        // Clear from start to cursor
                        let cur_row = self.grid.cursor_row;
                        for r in 0..cur_row {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.cells[rs..rs + self.grid.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                        }
                        let r_start = self.grid.row_start(cur_row);
                        let end = (r_start + self.grid.cursor_col + 1).min(r_start + self.grid.width);
                        for c in &mut self.grid.cells[r_start..end] {
                            *c = empty;
                        }
                        self.viewport.damage.mark_row(cur_row);
                    }
                    2 | 3 => {
                        // Clear entire screen
                        self.grid.row_offset = 0;
                        for c in &mut self.grid.cells {
                            *c = empty;
                        }
                        self.viewport.damage.mark_all(self.grid.height);
                    }
                    _ => {}
                }
            }
            // Erase in Line (EL)
            'K' => {
                let mode = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(0);
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
                        // Cursor to end of line
                        let start = row_start + self.grid.cursor_col;
                        let end = row_start + self.grid.width;
                        if start < end && end <= self.grid.cells.len() {
                            for c in &mut self.grid.cells[start..end] {
                                *c = empty;
                            }
                        }
                    }
                    1 => {
                        // Start of line to cursor
                        let start = row_start;
                        let end = (row_start + self.grid.cursor_col + 1).min(row_start + self.grid.width);
                        for c in &mut self.grid.cells[start..end] {
                            *c = empty;
                        }
                    }
                    2 => {
                        // Entire line
                        let start = row_start;
                        let end = row_start + self.grid.width;
                        if end <= self.grid.cells.len() {
                            for c in &mut self.grid.cells[start..end] {
                                *c = empty;
                            }
                        }
                    }
                    _ => {}
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
            }
            // Cursor Character Absolute (CHA)
            'G' => {
                let col = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_col = col.saturating_sub(1).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Line Position Absolute (VPA)
            'd' => {
                let row = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                self.grid.cursor_row = row.saturating_sub(1).min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Set Scrolling Region (DECSTBM)
            'r' => {
                let top = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                let bot = params.iter().nth(1).and_then(|p| p.first()).copied().unwrap_or(self.grid.height as u16) as usize;
                let top = if top == 0 { 0 } else { top.saturating_sub(1) }.min(self.grid.height.saturating_sub(1));
                let bot = if bot == 0 { self.grid.height.saturating_sub(1) } else { bot.saturating_sub(1) }.min(self.grid.height.saturating_sub(1));
                if top < bot {
                    self.grid.scroll_top = top;
                    self.grid.scroll_bottom = bot;
                } else {
                    self.grid.scroll_top = 0;
                    self.grid.scroll_bottom = self.grid.height.saturating_sub(1);
                }
                self.grid.cursor_row = 0;
                self.grid.cursor_col = 0;
                self.viewport.cursor_row = 0;
                self.viewport.cursor_col = 0;
            }
            // Scroll Up (SU)
            'S' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                let top = self.grid.scroll_top;
                let bot = self.grid.scroll_bottom;
                self.grid.scroll_up_region(top, bot, n.max(1), self.scrollback, self.viewport);
            }
            // Scroll Down (SD)
            'T' => {
                let n = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
                let top = self.grid.scroll_top;
                let bot = self.grid.scroll_bottom;
                self.grid.scroll_down_region(top, bot, n.max(1), self.viewport);
            }
            // Insert Line (IL)
            'L' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let top = self.grid.cursor_row;
                let bot = self.grid.scroll_bottom;
                if top <= bot {
                    self.grid.scroll_down_region(top, bot, n, self.viewport);
                }
            }
            // Delete Line (DL)
            'M' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let top = self.grid.cursor_row;
                let bot = self.grid.scroll_bottom;
                if top <= bot {
                    self.grid.scroll_up_region(top, bot, n, self.scrollback, self.viewport);
                }
            }
            // Erase Character (ECH)
            'X' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let start = row_start + self.grid.cursor_col;
                let end = (start + n).min(row_start + self.grid.width);
                let empty = self.grid.erase_cell();
                if start < end && end <= self.grid.cells.len() {
                    for c in &mut self.grid.cells[start..end] {
                        *c = empty;
                    }
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
            }
            // Cursor Backward Tabulation (CBT)
            'Z' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor_col;
                    if cur > 0 {
                        self.grid.cursor_col = ((cur - 1) / tab_stops) * tab_stops;
                    }
                }
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // XTWINOPS - Window Operations
            't' => {
                let code = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(0);
                match code {
                    14 => {
                        let resp = format!("\x1b[4;{};{}t", self.grid.height * 16, self.grid.width * 8);
                        let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, resp.as_bytes());
                    }
                    18 => {
                        let resp = format!("\x1b[8;{};{}t", self.grid.height, self.grid.width);
                        let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, resp.as_bytes());
                    }
                    _ => {}
                }
            }
            // Delete Character (DCH)
            'P' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let cur = self.grid.cursor_col;
                let w = self.grid.width;
                if cur < w {
                    let shift = n.min(w - cur);
                    let src = row_start + cur + shift;
                    let dst = row_start + cur;
                    let count = w - cur - shift;
                    if count > 0 {
                        self.grid.cells.copy_within(src..src + count, dst);
                    }
                    let empty = self.grid.erase_cell();
                    for c in &mut self.grid.cells[dst + count..row_start + w] {
                        *c = empty;
                    }
                    self.viewport.damage.mark_row(self.grid.cursor_row);
                }
            }
            // Insert Character (ICH)
            '@' => {
                let n = (params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let cur = self.grid.cursor_col;
                let w = self.grid.width;
                if cur < w {
                    let shift = n.min(w - cur);
                    let count = w - cur - shift;
                    let src = row_start + cur;
                    let dst = row_start + cur + shift;
                    if count > 0 {
                        self.grid.cells.copy_within(src..src + count, dst);
                    }
                    let empty = self.grid.erase_cell();
                    for c in &mut self.grid.cells[src..src + shift] {
                        *c = empty;
                    }
                    self.viewport.damage.mark_row(self.grid.cursor_row);
                }
            }
            // SGR (Select Graphic Rendition) - Colors & Attributes
            'm' => {
                if params.is_empty() {
                    self.grid.pen = Pen::DEFAULT;
                    return;
                }

                let mut p_iter = params.iter();
                let mut any = false;
                while let Some(p) = p_iter.next() {
                    any = true;
                    let code = p.first().copied().unwrap_or(0);
                    match code {
                        0 => {
                            self.grid.pen = Pen::DEFAULT;
                        }
                        1 => self.grid.pen.attr |= 1, // Bold
                        4 => self.grid.pen.attr |= 2, // Underline
                        7 => self.grid.pen.attr |= 4, // Reverse video
                        22 => self.grid.pen.attr &= !1, // Normal intensity
                        24 => self.grid.pen.attr &= !2, // Not underlined
                        27 => self.grid.pen.attr &= !4, // Positive image (Reverse off)
                        // Standard FG
                        30 => self.grid.pen.fg = 0x000000FF,
                        31 => self.grid.pen.fg = 0xCC0000FF,
                        32 => self.grid.pen.fg = 0x4E9A06FF,
                        33 => self.grid.pen.fg = 0xC4A000FF,
                        34 => self.grid.pen.fg = 0x3465A4FF,
                        35 => self.grid.pen.fg = 0x75507BFF,
                        36 => self.grid.pen.fg = 0x06989AFF,
                        37 => self.grid.pen.fg = 0xD3D7CFFF,
                        39 => self.grid.pen.fg = 0xFFFFFFFF, // Default FG
                        // Standard BG
                        40 => self.grid.pen.bg = 0x00000000,
                        41 => self.grid.pen.bg = 0xCC0000FF,
                        42 => self.grid.pen.bg = 0x4E9A06FF,
                        43 => self.grid.pen.bg = 0xC4A000FF,
                        44 => self.grid.pen.bg = 0x3465A4FF,
                        45 => self.grid.pen.bg = 0x75507BFF,
                        46 => self.grid.pen.bg = 0x06989AFF,
                        47 => self.grid.pen.bg = 0xD3D7CFFF,
                        49 => self.grid.pen.bg = 0x00000000, // Default BG
                        // Bright FG
                        90 => self.grid.pen.fg = 0x555753FF,
                        91 => self.grid.pen.fg = 0xEF2929FF,
                        92 => self.grid.pen.fg = 0x8AE234FF,
                        93 => self.grid.pen.fg = 0xFCE94FFF,
                        94 => self.grid.pen.fg = 0x729FCFFF,
                        95 => self.grid.pen.fg = 0xAD7FA8FF,
                        96 => self.grid.pen.fg = 0x34E2E2FF,
                        97 => self.grid.pen.fg = 0xEEEEECFF,
                        // Bright BG
                        100 => self.grid.pen.bg = 0x555753FF,
                        101 => self.grid.pen.bg = 0xEF2929FF,
                        102 => self.grid.pen.bg = 0x8AE234FF,
                        103 => self.grid.pen.bg = 0xFCE94FFF,
                        104 => self.grid.pen.bg = 0x729FCFFF,
                        105 => self.grid.pen.bg = 0xAD7FA8FF,
                        106 => self.grid.pen.bg = 0x34E2E2FF,
                        107 => self.grid.pen.bg = 0xEEEEECFF,
                        // 24-bit TrueColor FG (38:2::r:g:b or 38;2;r;g;b) or 256-color FG (38:5:idx or 38;5;idx)
                        38 => {
                            if let Some(color) = parse_sgr_color(p, &mut p_iter) {
                                self.grid.pen.fg = color;
                            }
                        }
                        // 24-bit TrueColor BG (48:2::r:g:b or 48;2;r;g;b) or 256-color BG (48:5:idx or 48;5;idx)
                        48 => {
                            if let Some(color) = parse_sgr_color(p, &mut p_iter) {
                                self.grid.pen.bg = color;
                            }
                        }
                        _ => {}
                    }
                }
                if !any {
                    self.grid.pen = Pen::DEFAULT;
                }
            }
            // Primary / Secondary Device Attributes (DA1 / DA2 - \x1b[c, \x1b[0c, \x1b[>0c)
            'c' => {
                if intermediates.first() == Some(&b'>') {
                    // Secondary Device Attributes (DA2) -> VT220: type 0, firmware 10, rom 0
                    let response = b"\x1b[>0;10;0c";
                    let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
                    crate::log!("Replied to DA2 query from PTY fd {}", self.grid.pty_master_fd);
                } else {
                    // Primary Device Attributes (DA1) -> VT220 compatible with ANSI
                    let response = b"\x1b[?62;1;2;4;6;9;15;22c";
                    let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
                    crate::log!("Replied to DA1 query from PTY fd {}", self.grid.pty_master_fd);
                }
            }
            // Device Status Report (DSR / CPR - \x1b[5n, \x1b[6n)
            'n' => {
                let code = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(0);
                if code == 5 {
                    // Neovim DSR status query (\x1b[5n) -> Response: \x1b[0n (Terminal OK)
                    let response = b"\x1b[0n";
                    let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
                    crate::log!("Replied to DSR 5n status query from PTY fd {}", self.grid.pty_master_fd);
                } else if code == 6 {
                    // Neovim, Fish, Bash asking for cursor coordinates!
                    // Respond with pane-relative coordinates!
                    let response = if is_private {
                        format!("\x1b[?{};{}R", self.grid.cursor_row + 1, self.grid.cursor_col + 1)
                    } else {
                        format!("\x1b[{};{}R", self.grid.cursor_row + 1, self.grid.cursor_col + 1)
                    };
                    let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response.as_bytes());
                    crate::log!("Replied to CPR query from PTY fd {}: {}", self.grid.pty_master_fd, response);
                }
            }
            // Save Cursor (ANSI.SYS / SCO: \x1b[s)
            's' if intermediates.is_empty() => {
                self.grid.saved_cursor_pos = (self.grid.cursor_col, self.grid.cursor_row);
            }
            // Restore Cursor (ANSI.SYS / SCO: \x1b[u)
            'u' if intermediates.is_empty() => {
                self.grid.cursor_col = self.grid.saved_cursor_pos.0.min(self.grid.width.saturating_sub(1));
                self.grid.cursor_row = self.grid.saved_cursor_pos.1.min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Kitty keyboard protocol query (\x1b[?u)
            'u' if is_private => {
                let response = b"\x1b[?0u";
                let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
                crate::log!("Replied to Kitty keyboard query from PTY fd {}", self.grid.pty_master_fd);
            }
            // Kitty keyboard protocol flags (\x1b[=5u, \x1b[=0u, \x1b[>1u, etc.)
            'u' if intermediates.first() == Some(&b'=') || intermediates.first() == Some(&b'>') || intermediates.first() == Some(&b'<') => {
                // Progressive enhancement flags: acknowledge or ignore; DO NOT restore cursor!
            }
            // Mode Set/Reset (DECSET / DECRST)
            'h' if is_private => {
                for param in params.iter().flat_map(|p| p.iter().copied()) {
                    match param {
                        1 => self.grid.cursor_key_mode = true, // DECCKM (Application Cursor Keys)
                        7 => self.grid.auto_wrap = true, // DECAWM (Auto-wrap Mode)
                        25 => self.grid.cursor_style.visible = true,
                        1000 | 1002 | 1003 | 1006 => self.grid.mouse_reporting = true,
                        1004 => self.grid.focus_reporting = true,
                        2004 => self.grid.bracketed_paste = true,
                        2026 => self.grid.sync_output = true, // Begin Synchronized Output
                        1049 | 1047 | 47 => {
                            if !self.grid.alternate_screen {
                                self.grid.normalize_rows();
                                self.grid.saved_primary_cells = Some(self.grid.cells.clone());
                                self.grid.saved_cursor_pos = (self.grid.cursor_col, self.grid.cursor_row);
                                for c in &mut self.grid.cells {
                                    *c = TerminalCell::default();
                                }
                                self.grid.row_offset = 0;
                                self.grid.alternate_screen = true;
                                self.viewport.damage.mark_all(self.grid.height);
                            }
                        }
                        _ => {}
                    }
                }
            }
            'l' if is_private => {
                for param in params.iter().flat_map(|p| p.iter().copied()) {
                    match param {
                        1 => self.grid.cursor_key_mode = false, // DECCKM (Normal Cursor Keys)
                        7 => self.grid.auto_wrap = false, // DECAWM (Auto-wrap Off)
                        25 => self.grid.cursor_style.visible = false,
                        1000 | 1002 | 1003 | 1006 => self.grid.mouse_reporting = false,
                        1004 => self.grid.focus_reporting = false,
                        2004 => self.grid.bracketed_paste = false,
                        2026 => self.grid.sync_output = false, // End Synchronized Output
                        1049 | 1047 | 47 => {
                            if self.grid.alternate_screen {
                                if let Some(saved) = self.grid.saved_primary_cells.take() {
                                    let copy_len = self.grid.cells.len().min(saved.len());
                                    self.grid.cells[..copy_len].copy_from_slice(&saved[..copy_len]);
                                    self.grid.cursor_col = self.grid.saved_cursor_pos.0.min(self.grid.width.saturating_sub(1));
                                    self.grid.cursor_row = self.grid.saved_cursor_pos.1.min(self.grid.height.saturating_sub(1));
                                    self.viewport.cursor_col = self.grid.cursor_col as u16;
                                    self.viewport.cursor_row = self.grid.cursor_row as u16;
                                }
                                self.grid.row_offset = 0;
                                self.grid.alternate_screen = false;
                                self.viewport.damage.mark_all(self.grid.height);
                            }
                        }
                        _ => {}
                    }
                }
            }
            // Standard Modes (SM / RM)
            'h' if !is_private => {
                for param in params.iter().flat_map(|p| p.iter().copied()) {
                    match param {
                        4 => self.grid.insert_mode = true, // IRM (Insert Mode)
                        _ => {}
                    }
                }
            }
            'l' if !is_private => {
                for param in params.iter().flat_map(|p| p.iter().copied()) {
                    match param {
                        4 => self.grid.insert_mode = false, // IRM (Replace Mode)
                        _ => {}
                    }
                }
            }
            // DECSCUSR - Set Cursor Style (\x1b[n q)
            'q' if intermediates.first() == Some(&b' ') => {
                let code = params.iter().next().and_then(|p| p.first()).copied().unwrap_or(1);
                match code {
                    1 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Block;
                        self.grid.cursor_style.deccsusr_blink = true;
                    }
                    2 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Block;
                        self.grid.cursor_style.deccsusr_blink = false;
                    }
                    3 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Underline;
                        self.grid.cursor_style.deccsusr_blink = true;
                    }
                    4 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Underline;
                        self.grid.cursor_style.deccsusr_blink = false;
                    }
                    5 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Bar;
                        self.grid.cursor_style.deccsusr_blink = true;
                    }
                    6 => {
                        self.grid.cursor_style.shape = crate::cursor::CursorShape::Bar;
                        self.grid.cursor_style.deccsusr_blink = false;
                    }
                    _ => {}
                }
            }
            // XTVERSION (\x1b[>0q)
            'q' if intermediates.first() == Some(&b'>') => {
                let response = b"\x1bP>|smux(0.1)\x1b\\";
                let _ = nix::unistd::write(&unsafe { std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd) }, response);
            }
            // Soft Terminal Reset (DECSTR: \x1b[!p)
            'p' if intermediates.first() == Some(&b'!') => {
                self.grid.scroll_top = 0;
                self.grid.scroll_bottom = self.grid.height.saturating_sub(1);
                self.grid.cursor_col = 0;
                self.grid.cursor_row = 0;
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = 0;
                self.grid.saved_cursor_pos = (0, 0);
                self.grid.pen = Pen::DEFAULT;
                self.grid.cursor_style = CursorStyle::DEFAULT;
                self.grid.mouse_reporting = false;
                self.grid.g0_charset = Charset::Ascii;
                self.grid.g1_charset = Charset::Ascii;
                self.grid.active_charset = 0;
                self.grid.cursor_key_mode = false;
                self.grid.auto_wrap = true;
                self.grid.bracketed_paste = false;
                self.grid.focus_reporting = false;
                self.grid.insert_mode = false;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if intermediates.first() == Some(&b'(') {
            // Designate G0 Character Set
            match byte {
                b'0' => self.grid.g0_charset = Charset::DecSpecialGraphics,
                _ => self.grid.g0_charset = Charset::Ascii,
            }
            return;
        }

        if intermediates.first() == Some(&b')') {
            // Designate G1 Character Set
            match byte {
                b'0' => self.grid.g1_charset = Charset::DecSpecialGraphics,
                _ => self.grid.g1_charset = Charset::Ascii,
            }
            return;
        }

        match byte {
            // RIS - Reset to Initial State (\x1bc)
            b'c' => {
                self.grid.reset_to_initial_state(self.viewport);
            }
            // Index (IND: \x1bD)
            b'D' => {
                if self.grid.cursor_row == self.grid.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor_row + 1 < self.grid.height {
                    self.grid.cursor_row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Next Line (NEL: \x1bE)
            b'E' => {
                self.grid.cursor_col = 0;
                self.viewport.cursor_col = 0;
                if self.grid.cursor_row == self.grid.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor_row + 1 < self.grid.height {
                    self.grid.cursor_row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // DECKPAM - Keypad Application Mode
            b'=' => {
                self.grid.cursor_key_mode = true;
            }
            // DECKPNM - Keypad Numeric Mode
            b'>' => {
                self.grid.cursor_key_mode = false;
            }
            // DECSC - Save Cursor
            b'7' => {
                self.grid.saved_cursor_pos = (self.grid.cursor_col, self.grid.cursor_row);
            }
            // DECRC - Restore Cursor
            b'8' => {
                self.grid.cursor_col = self.grid.saved_cursor_pos.0.min(self.grid.width.saturating_sub(1));
                self.grid.cursor_row = self.grid.saved_cursor_pos.1.min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Reverse index (RI): move cursor up, scroll down if at scroll top
            b'M' => {
                if self.grid.cursor_row == self.grid.scroll_top {
                    let top = self.grid.scroll_top;
                    let bot = self.grid.scroll_bottom;
                    self.grid.scroll_down_region(top, bot, 1, self.viewport);
                } else if self.grid.cursor_row > 0 {
                    self.grid.cursor_row -= 1;
                }
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_xterm_256_colors() {
        assert_eq!(xterm_256_to_rgb(0), 0x000000FF);
        assert_eq!(xterm_256_to_rgb(1), 0xCC0000FF);
        assert_eq!(xterm_256_to_rgb(15), 0xEEEEECFF);
        // Test color cube and grayscale
        assert_ne!(xterm_256_to_rgb(16), 0);
        assert_ne!(xterm_256_to_rgb(232), 0);
    }

    #[test]
    fn test_vte_scrolling_and_margins() {
        let mut grid = PaneGrid::new(20, 10, -1);
        let mut scrollback = Buffer::new(100, 20).unwrap();
        let mut viewport = Viewport::new(0, 0, 20, 10);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Write line 0, 1, 2
        parser.advance(&mut dispatcher, b"Line 0\r\nLine 1\r\nLine 2");
        assert_eq!(dispatcher.grid.cursor_row, 2);

        // Set scroll region rows 1 to 5 (1-based: \x1b[2;6r)
        parser.advance(&mut dispatcher, b"\x1b[2;6r");
        assert_eq!(dispatcher.grid.scroll_top, 1);
        assert_eq!(dispatcher.grid.scroll_bottom, 5);

        // Reverse Index at top of region should scroll region down
        dispatcher.grid.cursor_row = 1;
        parser.advance(&mut dispatcher, b"\x1bM");
        // Row 1 should now be cleared
        let cell = dispatcher.grid.cells[1 * 20];
        assert_eq!(cell.codepoint, 0);

        // Reset scroll region (\x1b[r)
        parser.advance(&mut dispatcher, b"\x1b[r");
        assert_eq!(dispatcher.grid.scroll_top, 0);
        assert_eq!(dispatcher.grid.scroll_bottom, 9);
    }

    #[test]
    fn test_vte_cursor_addressing() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Move to row 5, col 12 (1-based: \x1b[5;12H)
        parser.advance(&mut dispatcher, b"\x1b[5;12H");
        assert_eq!(dispatcher.grid.cursor_row, 4);
        assert_eq!(dispatcher.grid.cursor_col, 11);

        // CHA (move to column 25: \x1b[25G)
        parser.advance(&mut dispatcher, b"\x1b[25G");
        assert_eq!(dispatcher.grid.cursor_col, 24);

        // VPA (move to row 8: \x1b[8d)
        parser.advance(&mut dispatcher, b"\x1b[8d");
        assert_eq!(dispatcher.grid.cursor_row, 7);
    }

    #[test]
    fn test_vte_dsr_and_color_queries() {
        use std::os::fd::AsRawFd;
        use nix::unistd::pipe;
        let (pipe_r, pipe_w) = pipe().unwrap();
        let pipe_w_fd = pipe_w.as_raw_fd();

        let mut grid = PaneGrid::new(40, 20, pipe_w_fd);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Query DSR 5n (\x1b[5n)
        parser.advance(&mut dispatcher, b"\x1b[5n");

        let mut buf = [0u8; 32];
        let n = nix::unistd::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[0n");

        // Query OSC 11 (\x1b]11;?\x1b\)
        parser.advance(&mut dispatcher, b"\x1b]11;?\x1b\\");
        let n = nix::unistd::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b]11;rgb:0000/0000/0000\x1b\\");
    }

    #[test]
    fn test_vte_dec_line_drawing() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Switch to DEC Line Drawing: \x1b(0
        parser.advance(&mut dispatcher, b"\x1b(0lqqk\r\nx  x\r\nmqqj");
        assert_eq!(dispatcher.grid.cells[0].codepoint, '┌' as u32);
        assert_eq!(dispatcher.grid.cells[1].codepoint, '─' as u32);
        assert_eq!(dispatcher.grid.cells[2].codepoint, '─' as u32);
        assert_eq!(dispatcher.grid.cells[3].codepoint, '┐' as u32);

        // Switch back to US-ASCII: \x1b(B
        parser.advance(&mut dispatcher, b"\x1b(B");
        parser.advance(&mut dispatcher, b"\r\nlqqk");
        let start = 3 * 40;
        assert_eq!(dispatcher.grid.cells[start].codepoint, 'l' as u32);
        assert_eq!(dispatcher.grid.cells[start + 1].codepoint, 'q' as u32);
    }

    #[test]
    fn test_vte_ris_and_decstr() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Set alternate screen, restrict margins, write some text, move cursor
        parser.advance(&mut dispatcher, b"\x1b[?1049h\x1b[2;10r\x1b[5;5HHello");
        assert!(dispatcher.grid.alternate_screen);
        assert_eq!(dispatcher.grid.scroll_top, 1);
        assert_eq!(dispatcher.grid.scroll_bottom, 9);
        assert_eq!(dispatcher.grid.cells[4 * 40 + 4].codepoint, 'H' as u32);

        // Send RIS (\x1bc)
        parser.advance(&mut dispatcher, b"\x1bc");
        assert!(!dispatcher.grid.alternate_screen);
        assert_eq!(dispatcher.grid.scroll_top, 0);
        assert_eq!(dispatcher.grid.scroll_bottom, 19);
        assert_eq!(dispatcher.grid.cursor_col, 0);
        assert_eq!(dispatcher.grid.cursor_row, 0);
        // Cells should be cleared
        assert_eq!(dispatcher.grid.cells[4 * 40 + 4].codepoint, 0);

        // Test DECSTR (\x1b[!p)
        parser.advance(&mut dispatcher, b"\x1b[3;8r\x1b[?1h");
        assert_eq!(dispatcher.grid.scroll_top, 2);
        assert_eq!(dispatcher.grid.scroll_bottom, 7);
        assert!(dispatcher.grid.cursor_key_mode);

        parser.advance(&mut dispatcher, b"\x1b[!p");
        assert_eq!(dispatcher.grid.scroll_top, 0);
        assert_eq!(dispatcher.grid.scroll_bottom, 19);
        assert!(!dispatcher.grid.cursor_key_mode);
    }

    #[test]
    fn test_vte_wide_char_overwrite() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Print a wide char at col 0: Korean '가' (codepoint 0xAC00)
        parser.advance(&mut dispatcher, "가".as_bytes());
        assert_eq!(dispatcher.grid.cells[0].codepoint, 0xAC00);
        assert_eq!(dispatcher.grid.cells[0].width, 2);
        assert_eq!(dispatcher.grid.cells[1].width, 0);
        assert_eq!(dispatcher.grid.cells[1].flags, 1); // Spacer

        // Overwrite col 0 with single char 'X'
        parser.advance(&mut dispatcher, b"\rX");
        assert_eq!(dispatcher.grid.cells[0].codepoint, 'X' as u32);
        assert_eq!(dispatcher.grid.cells[0].width, 1);
        // Spacer at col 1 must have been cleared!
        assert_eq!(dispatcher.grid.cells[1].flags, 0);
        assert_eq!(dispatcher.grid.cells[1].codepoint, 0);
    }

    #[test]
    fn test_vte_sgr_empty_param_reset_and_bce() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Set TrueColor BG (e.g. #27272E) and reverse video
        parser.advance(&mut dispatcher, b"\x1b[7;48;2;39;39;46m");
        assert_eq!(dispatcher.grid.pen.attr & 4, 4);
        assert_eq!(dispatcher.grid.pen.bg, (39 << 24) | (39 << 16) | (46 << 8) | 0xFF);

        // 2. Erase line (EL 0) should erase with active pen bg (BCE)
        parser.advance(&mut dispatcher, b"\x1b[K");
        let erased_cell = dispatcher.grid.cells[0];
        assert_eq!(erased_cell.bg_color, (39 << 24) | (39 << 16) | (46 << 8) | 0xFF);

        // 3. Reset via empty \x1b[m (omitted parameter)
        parser.advance(&mut dispatcher, b"\x1b[m");
        assert_eq!(dispatcher.grid.pen, Pen::DEFAULT);
        assert_eq!(dispatcher.grid.pen.bg, 0x00000000);
        assert_eq!(dispatcher.grid.pen.attr, 0);

        // 4. Following EL should erase with default background (0)
        dispatcher.grid.cursor_col = 5;
        parser.advance(&mut dispatcher, b"\x1b[K");
        let reset_cell = dispatcher.grid.cells[5];
        assert_eq!(reset_cell.bg_color, 0x00000000);
    }

    #[test]
    fn test_vte_truecolor_colon_and_semicolon_syntax() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = vte::Parser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Semicolon TrueColor FG (38;2;r;g;b)
        parser.advance(&mut dispatcher, b"\x1b[38;2;100;150;200m");
        assert_eq!(dispatcher.grid.pen.fg, (100 << 24) | (150 << 16) | (200 << 8) | 0xFF);

        // 2. Colon TrueColor FG with empty color space: 38:2::r:g:b (ITU T.416)
        parser.advance(&mut dispatcher, b"\x1b[38:2::10:20:30m");
        assert_eq!(dispatcher.grid.pen.fg, (10 << 24) | (20 << 16) | (30 << 8) | 0xFF);

        // 3. Colon TrueColor FG without color space: 38:2:r:g:b
        parser.advance(&mut dispatcher, b"\x1b[38:2:50:60:70m");
        assert_eq!(dispatcher.grid.pen.fg, (50 << 24) | (60 << 16) | (70 << 8) | 0xFF);

        // 4. Colon TrueColor BG: 48:2::r:g:b
        parser.advance(&mut dispatcher, b"\x1b[48:2::80:90:100m");
        assert_eq!(dispatcher.grid.pen.bg, (80 << 24) | (90 << 16) | (100 << 8) | 0xFF);

        // 5. Colon 256-color FG: 38:5:idx
        parser.advance(&mut dispatcher, b"\x1b[38:5:196m");
        assert_eq!(dispatcher.grid.pen.fg, xterm_256_to_rgb(196));
    }
}