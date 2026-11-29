pub mod dcs_apc;
pub mod extras;
pub mod host;
pub mod modes;
pub mod screen;
pub mod sgr;

#[cfg(test)]
mod tests;

use std::simd::prelude::SimdUint;

use crate::cell::{FLAG_GRAPHEME, FLAG_HYPERLINK, FLAG_UL_COLOR, FLAG_WIDE_SPACER, TerminalCell};
use crate::compositor::Viewport;
use crate::cursor::CursorStyle;
use crate::osc_7501::PaneRecordStore;
use crate::parser::{CsiParams, TerminalHandler};
use crate::pen::Pen;
use crate::ring::Buffer;

pub use host::HostEvent;
use dcs_apc::DcsApcHandler;
use extras::CellExtras;
use host::{HostBridge, OscHandler};
use modes::{ModeHandler, TerminalModes};
use screen::{AltScreenState, Charset, CharsetState, CursorState, ScreenBuffer, fast_char_width, map_dec_special_graphics};
use sgr::SgrHandler;

#[inline(always)]
pub(super) fn write_pty_response(pty_master_fd: i32, data: &[u8]) {
    if pty_master_fd >= 0 {
        unsafe {
            let fd = std::os::fd::BorrowedFd::borrow_raw(pty_master_fd);
            let _ = rustix::io::write(fd, data);
        }
    }
}

pub struct PaneGrid {
    screen: ScreenBuffer,
    cursor: CursorState,
    charset: CharsetState,
    alt: AltScreenState,
    pty_master_fd: i32,
    fast_ascii_eligible: bool,
    last_graphic_char: Option<char>,
    modes: TerminalModes,
    extras: CellExtras,
    host: HostBridge,
}

impl PaneGrid {
    #[inline(always)]
    pub fn width(&self) -> usize { self.screen.width }
    #[inline(always)]
    pub fn height(&self) -> usize { self.screen.height }
    #[inline(always)]
    pub fn cursor_col(&self) -> usize { self.cursor.col }
    #[inline(always)]
    pub fn cursor_row(&self) -> usize { self.cursor.row }
    #[inline(always)]
    pub fn cursor_style(&self) -> CursorStyle { self.cursor.style }
    #[inline(always)]
    pub fn modes(&self) -> &TerminalModes { &self.modes }
    #[inline(always)]
    pub fn host(&self) -> &HostBridge { &self.host }
    #[inline(always)]
    pub fn host_mut(&mut self) -> &mut HostBridge { &mut self.host }
    #[inline(always)]
    pub fn has_extras(&self) -> bool { !self.extras.is_empty() }
    #[inline(always)]
    pub fn grapheme_pool(&self) -> &[String] { self.extras.grapheme_pool() }

    #[cfg(test)]
    pub(crate) fn modes_mut(&mut self) -> &mut TerminalModes { &mut self.modes }

    pub fn collect_visible_extras<'a>(
        &'a self,
        inner_x: usize,
        inner_y: usize,
        inner_w: usize,
        inner_h: usize,
        screen_ul: &mut std::collections::HashMap<(usize, usize), u32>,
        screen_links: &mut std::collections::HashMap<(usize, usize), &'a str>,
    ) {
        for (&(phys_r, c), &ul) in &self.extras.ul_colors {
            if c >= inner_w {
                continue;
            }
            let Some(vis_r) = self.screen.row_map.iter().position(|&pr| pr == phys_r) else {
                continue;
            };
            if vis_r < inner_h {
                screen_ul.insert((inner_y + vis_r, inner_x + c), ul);
            }
        }
        for (&(phys_r, c), &link_id) in &self.extras.hyperlink_cells {
            if c >= inner_w {
                continue;
            }
            let Some(vis_r) = self.screen.row_map.iter().position(|&pr| pr == phys_r) else {
                continue;
            };
            if vis_r >= inner_h {
                continue;
            }
            if let Some(url) = self.extras.hyperlinks.get(link_id as usize) {
                screen_links.insert((inner_y + vis_r, inner_x + c), url.as_str());
            }
        }
    }

    pub fn new(width: usize, height: usize, pty_master_fd: i32) -> Self {
        Self {
            screen: ScreenBuffer::new(width, height),
            cursor: CursorState::default(),
            charset: CharsetState::default(),
            alt: AltScreenState::default(),
            pty_master_fd,
            fast_ascii_eligible: true,
            last_graphic_char: None,
            modes: TerminalModes::default(),
            extras: CellExtras::default(),
            host: HostBridge::default(),
        }
    }

    #[inline(always)]
    pub fn sync_pen_flags(&mut self) {
        self.cursor.pen.update_template();
        let mut flags = 0u8;
        if self.extras.ul_color != 0 {
            flags |= FLAG_UL_COLOR;
        }
        if self.extras.active_hyperlink.is_some() {
            flags |= FLAG_HYPERLINK;
        }
        self.cursor.pen.ascii_template.flags = flags;
    }

    #[inline(always)]
    pub fn clear_row_extras(&mut self, phys_r: usize) {
        self.extras.clear_row(phys_r);
    }

    #[inline(always)]
    pub fn record_cell_extras(&mut self, phys_r: usize, col: usize) {
        self.extras.record_cell(phys_r, col);
    }

    #[inline(always)]
    pub fn update_fast_ascii_flag(&mut self) {
        let is_ascii_cs = self.charset.is_ascii();
        self.fast_ascii_eligible = is_ascii_cs && !self.modes.insert_mode;
    }

    #[inline(always)]
    pub fn mark_row_wide(&mut self, row: usize) {
        self.screen.mark_row_wide(row);
    }

    #[inline(always)]
    pub fn clear_all_wide(&mut self) {
        self.screen.clear_all_wide();
    }

    #[inline(always)]
    pub fn clear_row_wide(&mut self, row: usize) {
        self.screen.clear_row_wide(row);
    }

    #[inline(always)]
    pub fn is_row_wide(&self, row: usize) -> bool {
        self.screen.is_row_wide(row)
    }

    #[inline(always)]
    pub fn row_start(&self, r: usize) -> usize {
        self.screen.row_start(r)
    }

    #[inline(always)]
    pub fn reset_row_map(&mut self) {
        self.screen.reset_row_map();
    }

    #[inline(always)]
    pub fn row_cells(&self, r: usize) -> &[TerminalCell] {
        self.screen.row_cells(r)
    }

    #[inline(always)]
    pub fn row_cells_mut(&mut self, r: usize) -> &mut [TerminalCell] {
        self.screen.row_cells_mut(r)
    }

    #[inline(always)]
    pub fn cell(&self, r: usize, c: usize) -> &TerminalCell {
        self.screen.cell(r, c)
    }

    pub fn normalize_rows(&mut self) {
        self.screen.normalize_rows();
    }

    #[inline(always)]
    pub fn resize(&mut self, new_w: usize, new_h: usize) {
        if new_w == 0 || new_h == 0 {
            return;
        }
        self.screen.resize(new_w, new_h);
        self.cursor.col = self.cursor.col.min(new_w.saturating_sub(1));
        self.cursor.row = self.cursor.row.min(new_h.saturating_sub(1));

        // Also resize saved primary buffer if currently in alternate screen
        if self.modes.in_band_resize && self.pty_master_fd >= 0 {
            let seq = format!("\x1b[48;{};{};0;0t", new_h, new_w);
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.pty_master_fd) };
            let _ = rustix::io::write(fd, seq.as_bytes());
        }

        self.alt.resize_saved(new_w, new_h);
    }

    pub fn reset_to_initial_state(&mut self, viewport: &mut Viewport) {
        self.screen.scroll_top = 0;
        self.screen.scroll_bottom = self.screen.height.saturating_sub(1);
        self.cursor.reset();
        viewport.cursor_col = 0;
        viewport.cursor_row = 0;
        self.alt.saved_primary = None;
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
        viewport.damage.mark_all(self.screen.height);
    }

    #[inline(always)]
    pub fn erase_cell(&self) -> TerminalCell {
        TerminalCell {
            codepoint: 0,
            attr: 0,
            width: 0,
            flags: 0,
            fg_color: crate::pen::color::DEFAULT_FG,
            bg_color: self.cursor.pen.bg,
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
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        if top == 0 && bottom == self.screen.height.saturating_sub(1) && !self.modes.alternate_screen {
            for i in 0..n {
                let r_start = self.screen.row_start(i);
                let row_cells = &self.screen.cells[r_start..r_start + self.screen.width];
                scrollback.append_line(row_cells);
            }
        }

        // O(height) row-index rotation for ANY DECSTBM scroll region (no cell memmove!)
        self.screen.row_map[top..=bottom].rotate_left(n);
        let empty = self.erase_cell();
        for r in (bottom + 1 - n)..=bottom {
            let phys_r = self.screen.row_map[r];
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        if self.screen.has_wide_chars {
            for r in top..=bottom {
                self.screen.mark_row_wide(r);
            }
        }
        for r in top..=bottom {
            viewport.damage.mark_row(r);
        }
    }

    #[inline(always)]
    pub fn delete_line_region(
        &mut self,
        top: usize,
        bottom: usize,
        n: usize,
        viewport: &mut Viewport,
    ) {
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.row_map[top..=bottom].rotate_left(n);
        let empty = self.erase_cell();
        for r in (bottom + 1 - n)..=bottom {
            let phys_r = self.screen.row_map[r];
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        if self.screen.has_wide_chars {
            for r in top..=bottom {
                self.screen.mark_row_wide(r);
            }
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
        if top >= bottom || bottom >= self.screen.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.screen.row_map[top..=bottom].rotate_right(n);
        let empty = self.erase_cell();
        for r in top..(top + n) {
            let phys_r = self.screen.row_map[r];
            self.clear_row_extras(phys_r);
            self.screen.row_cells_mut(r).fill(empty);
        }
        if self.screen.has_wide_chars {
            for r in top..=bottom {
                self.screen.mark_row_wide(r);
            }
        }
        for r in top..=bottom {
            viewport.damage.mark_row(r);
        }
    }

    #[inline(always)]
    pub fn scroll_up_one_line(&mut self, scrollback: &mut Buffer, viewport: &mut Viewport) {
        let top = self.screen.scroll_top;
        let bot = self.screen.scroll_bottom;
        self.scroll_up_region(top, bot, 1, scrollback, viewport);
    }
}

pub struct VteDispatcher<'a> {
    pub grid: &'a mut PaneGrid,
    pub scrollback: &'a mut Buffer,
    pub viewport: &'a mut Viewport,
    pub status_store: &'a mut PaneRecordStore,
}

impl<'a> VteDispatcher<'a> {
    #[inline(always)]
    fn write_pty_response(&self, data: &[u8]) {
        write_pty_response(self.grid.pty_master_fd, data);
    }

    #[inline(always)]
    pub fn print(&mut self, c: char) {
        self.print_char(c);
    }

    #[inline(always)]
    pub fn sync_cursor(&mut self) {
        self.viewport.cursor_col = self.grid.cursor.col as u16;
        self.viewport.cursor_row = self.grid.cursor.row as u16;
    }

    #[inline(always)]
    fn mode_handler(&mut self) -> ModeHandler<'_> {
        ModeHandler {
            modes: &mut self.grid.modes,
            screen: &mut self.grid.screen,
            cursor: &mut self.grid.cursor,
            alt: &mut self.grid.alt,
            viewport: self.viewport,
            pty_master_fd: self.grid.pty_master_fd,
        }
    }

    /// Current value of a tracked DEC private mode (XTSAVE reads this).
    pub fn dec_mode_value(&self, mode: u16) -> bool {
        match mode {
            1 => self.grid.modes.cursor_key_mode,
            6 => self.grid.modes.origin_mode,
            7 => self.grid.modes.auto_wrap,
            25 => self.grid.cursor.style.visible,
            1000 | 1002 | 1003 | 1006 => self.grid.modes.mouse_reporting,
            1004 => self.grid.modes.focus_reporting,
            2004 => self.grid.modes.bracketed_paste,
            2026 => self.grid.modes.sync_output,
            2031 => self.grid.modes.color_scheme_reporting,
            2048 => self.grid.modes.in_band_resize,
            2027 => self.grid.modes.grapheme_clustering,
            1049 | 1047 | 47 => self.grid.modes.alternate_screen,
            _ => false,
        }
    }

    pub fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        self.mode_handler().set_dec_mode(mode, enable);
        self.sync_cursor();
    }
}

impl<'a> TerminalHandler for VteDispatcher<'a> {
    #[inline(always)]
    fn print_ascii_run(&mut self, mut text: &[u8]) {
        if !self.grid.fast_ascii_eligible {
            for &b in text {
                self.print_char(b as char);
            }
            return;
        }

        while !text.is_empty() {
            if self.grid.cursor.row >= self.grid.screen.height {
                self.grid.cursor.row = self.grid.screen.height.saturating_sub(1);
            }

            if self.grid.cursor.col >= self.grid.screen.width {
                self.grid.cursor.col = 0;
                if self.grid.cursor.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.row + 1 < self.grid.screen.height {
                    self.grid.cursor.row += 1;
                }
            }

            let avail = self.grid.screen.width.saturating_sub(self.grid.cursor.col);
            if avail == 0 {
                break;
            }

            let to_write = text.len().min(avail);
            let chunk = &text[..to_write];
            text = &text[to_write..];

            let cur_row = self.grid.cursor.row;
            let r_start = self.grid.row_start(cur_row);
            let start_idx = r_start + self.grid.cursor.col;
            let end_idx = start_idx + to_write;

            if end_idx <= self.grid.screen.cells.len() {
                // Ahead-of-time check: does this row contain any wide characters?
                let has_wide = self.grid.is_row_wide(cur_row) && {
                    if (start_idx > 0 && self.grid.screen.cells[start_idx].flags == 1)
                        || (end_idx < self.grid.screen.cells.len() && self.grid.screen.cells[end_idx - 1].width == 2)
                    {
                        true
                    } else {
                        self.grid.screen.cells[start_idx..end_idx].iter().any(|c| c.flags != 0 || c.width > 1)
                    }
                };

                if !has_wide {
                    // Explicit std::simd 4-lane u8 -> u32 widening into pre-computed Pen template
                    let mut cell = self.grid.cursor.pen.ascii_template;
                    let mut offset = 0;
                    let dst = &mut self.grid.screen.cells[start_idx..end_idx];
                    while offset + 4 <= to_write {
                        let cps = std::simd::Simd::<u8, 4>::from_slice(&chunk[offset..offset + 4]).cast::<u32>();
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
                        cell.codepoint = chunk[offset] as u32;
                        dst[offset] = cell;
                        offset += 1;
                    }
                } else {
                    // Safe fallback for wide-character overwrites
                    let template = self.grid.cursor.pen.ascii_template;
                    for (offset, &b) in chunk.iter().enumerate() {
                        let cell_idx = start_idx + offset;
                        if self.grid.screen.cells[cell_idx].flags == 1 && (self.grid.cursor.col + offset) > 0 {
                            self.grid.screen.cells[cell_idx - 1] = TerminalCell::default();
                        }
                        let was_wide = self.grid.screen.cells[cell_idx].width == 2;
                        let mut cell = template;
                        cell.codepoint = b as u32;
                        self.grid.screen.cells[cell_idx] = cell;
                        if was_wide && cell_idx + 1 < self.grid.screen.cells.len() {
                            self.grid.screen.cells[cell_idx + 1] = TerminalCell::default();
                        }
                    }
                }

                self.viewport.damage.mark_row(cur_row);
                if (self.grid.cursor.pen.ascii_template.flags & (FLAG_UL_COLOR | FLAG_HYPERLINK)) != 0 {
                    let phys_r = self.grid.screen.row_map[cur_row];
                    let base_col = self.grid.cursor.col;
                    for offset in 0..to_write {
                        self.grid.record_cell_extras(phys_r, base_col + offset);
                    }
                } else if !self.grid.extras.ul_colors.is_empty() || !self.grid.extras.hyperlink_cells.is_empty() {
                    let phys_r = self.grid.screen.row_map[cur_row];
                    let base_col = self.grid.cursor.col;
                    for offset in 0..to_write {
                        self.grid.record_cell_extras(phys_r, base_col + offset);
                    }
                }
                self.grid.cursor.col += to_write;
                self.grid.last_graphic_char = Some(chunk[to_write - 1] as char);
                if self.grid.modes.grapheme_clustering {
                    let g = self.grid.extras.graphemes_mut();
                    g.last_cell_pos = Some((self.grid.screen.row_map[cur_row], self.grid.cursor.col.saturating_sub(1)));
                    g.pending_zwj = false;
                }
                self.viewport.cursor_col = self.grid.cursor.col as u16;
                self.viewport.cursor_row = cur_row as u16;
            }
        }
    }

    #[inline(always)]
    fn print_char(&mut self, c: char) {
        let cp = c as u32;
        // Fast-path: Standard 7-bit ASCII character in normal mode
        if self.grid.fast_ascii_eligible
            && (cp.wrapping_sub(0x20) <= (0x7E - 0x20))
            && self.grid.cursor.row < self.grid.screen.height
            && self.grid.cursor.col + 1 < self.grid.screen.width
        {
            let r_start = self.grid.row_start(self.grid.cursor.row);
            let idx = r_start + self.grid.cursor.col;
            if idx < self.grid.screen.cells.len() {
                let prev_flags = self.grid.screen.cells[idx].flags;
                let prev_width = self.grid.screen.cells[idx].width;
                if prev_flags == 0 && prev_width <= 1 {
                    let mut cell = self.grid.cursor.pen.ascii_template;
                    cell.codepoint = cp;
                    self.grid.screen.cells[idx] = cell;
                    self.viewport.damage.mark_row(self.grid.cursor.row);
                    self.grid.cursor.col += 1;
                    self.grid.last_graphic_char = Some(c);
                    self.viewport.cursor_col = self.grid.cursor.col as u16;
                    self.viewport.cursor_row = self.grid.cursor.row as u16;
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
        let is_extender = c == '\u{200D}'
            || matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' | '\u{1F3FB}'..='\u{1F3FF}')
            || char_w == 0;
        let pending_zwj = self.grid.modes.grapheme_clustering
            && self.grid.extras.graphemes.as_ref().map_or(false, |g| g.pending_zwj);
        if self.grid.modes.grapheme_clustering && (is_extender || pending_zwj) {
            if let Some((phys_r, col)) = self.grid.extras.graphemes.as_ref().and_then(|g| g.last_cell_pos) {
                let idx = phys_r * self.grid.screen.width + col;
                if idx < self.grid.screen.cells.len() {
                    let existing = &mut self.grid.screen.cells[idx];
                    let g = self.grid.extras.graphemes_mut();
                    if (existing.flags & FLAG_GRAPHEME) != 0 {
                        if let Some(s) = g.pool.get_mut(existing.codepoint as usize) {
                            s.push(c);
                        }
                    } else if let Some(base_ch) = char::from_u32(existing.codepoint) {
                        let mut cluster = String::with_capacity(8);
                        cluster.push(base_ch);
                        cluster.push(c);
                        let pool_id = g.pool.len() as u32;
                        g.pool.push(cluster);
                        existing.codepoint = pool_id;
                        existing.flags |= FLAG_GRAPHEME;
                    }
                    g.pending_zwj = c == '\u{200D}';
                    self.viewport.damage.mark_row(self.grid.cursor.row.min(self.grid.screen.height.saturating_sub(1)));
                    return;
                }
            }
            if char_w == 0 {
                return;
            }
        } else if char_w == 0 {
            return;
        }
        if let Some(ref mut g) = self.grid.extras.graphemes {
            g.pending_zwj = false;
        }

        if self.grid.cursor.row >= self.grid.screen.height {
            self.grid.cursor.row = self.grid.screen.height.saturating_sub(1);
        }
        if self.grid.cursor.col >= self.grid.screen.width
            || (char_w == 2 && self.grid.cursor.col + 1 >= self.grid.screen.width)
        {
            if char_w == 2 && self.grid.cursor.col + 1 == self.grid.screen.width {
                // Wide char cannot fit in the final column; blank it out before wrapping
                let pad_idx = self.grid.row_start(self.grid.cursor.row) + self.grid.cursor.col;
                if pad_idx < self.grid.screen.cells.len() {
                    self.grid.screen.cells[pad_idx] = TerminalCell::default();
                    self.viewport.damage.mark_row(self.grid.cursor.row);
                }
            }
            if self.grid.modes.auto_wrap {
                // Auto-wrap to next line
                self.grid.cursor.col = 0;
                if self.grid.cursor.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.row + 1 < self.grid.screen.height {
                    self.grid.cursor.row += 1;
                }
            } else {
                self.grid.cursor.col = self.grid.screen.width.saturating_sub(char_w);
            }
        }

        let r_start = self.grid.row_start(self.grid.cursor.row);
        let idx = r_start + self.grid.cursor.col;
        if idx < self.grid.screen.cells.len() {
            // If the cell being overwritten was a wide char spacer (flags == 1),
            // clear the preceding primary cell so it doesn't leave an orphaned wide char.
            if self.grid.screen.cells[idx].flags == FLAG_WIDE_SPACER && self.grid.cursor.col > 0 {
                self.grid.screen.cells[idx - 1] = TerminalCell::default();
            }

            let was_wide = self.grid.screen.cells[idx].width == 2;

            let mut cell = TerminalCell::new(c, self.grid.cursor.pen.fg, self.grid.cursor.pen.bg);
            cell.attr = self.grid.cursor.pen.attr;
            cell.flags = self.grid.cursor.pen.ascii_template.flags;
            cell.width = char_w as u8;
            self.grid.screen.cells[idx] = cell;
            let phys_r = self.grid.screen.row_map[self.grid.cursor.row];
            self.grid.record_cell_extras(phys_r, self.grid.cursor.col);
            if self.grid.modes.grapheme_clustering {
                self.grid.extras.graphemes_mut().last_cell_pos = Some((phys_r, self.grid.cursor.col));
            }

            if char_w == 2 {
                self.grid.mark_row_wide(self.grid.cursor.row);
                if idx + 1 < self.grid.screen.cells.len() {
                    let mut spacer = TerminalCell::new(' ', self.grid.cursor.pen.fg, self.grid.cursor.pen.bg);
                    spacer.attr = self.grid.cursor.pen.attr;
                    spacer.width = 0;
                    spacer.flags = 1; // Wide character continuation spacer
                    self.grid.screen.cells[idx + 1] = spacer;
                }
            } else if was_wide && idx + 1 < self.grid.screen.cells.len() {
                // Was previously a wide character, now replaced by single-width:
                // Clear the following spacer cell!
                self.grid.screen.cells[idx + 1] = TerminalCell::default();
            }
            self.viewport.damage.mark_row(self.grid.cursor.row);
        }

        self.grid.cursor.col += char_w;
        self.viewport.cursor_col = self.grid.cursor.col as u16;
        self.viewport.cursor_row = self.grid.cursor.row as u16;
    }

    #[inline(always)]
    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                if self.grid.cursor.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.row + 1 < self.grid.screen.height {
                    self.grid.cursor.row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor.row);
            }
            b'\r' => {
                self.grid.cursor.col = 0;
            }
            b'\x08' => {
                if self.grid.cursor.col > 0 {
                    self.grid.cursor.col -= 1;
                }
            }
            b'\t' => {
                self.grid.cursor.col = ((self.grid.cursor.col / 8) + 1) * 8;
                if self.grid.cursor.col >= self.grid.screen.width {
                    self.grid.cursor.col = self.grid.screen.width.saturating_sub(1);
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
            b'\x07' => {} // Bell
            _ => {}
        }
        self.viewport.cursor_col = self.grid.cursor.col as u16;
        self.viewport.cursor_row = self.grid.cursor.row as u16;
    }

    fn osc_dispatch(&mut self, osc_num: u32, payload: &[u8]) {
        OscHandler {
            host: &mut self.grid.host,
            extras: &mut self.grid.extras,
            cursor: &mut self.grid.cursor,
            scrollback_head: self.scrollback.head(),
            status_store: self.status_store,
            pty_master_fd: self.grid.pty_master_fd,
        }
        .dispatch(osc_num, payload);
        self.sync_cursor();
    }

    fn apc_dispatch(&mut self, payload: &[u8]) {
        DcsApcHandler {
            host: &mut self.grid.host,
            pty_master_fd: self.grid.pty_master_fd,
        }
        .dispatch_apc(payload);
    }

    fn dcs_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8, payload: &[u8]) {
        DcsApcHandler {
            host: &mut self.grid.host,
            pty_master_fd: self.grid.pty_master_fd,
        }
        .dispatch_dcs(params, intermediates, action, payload);
    }

    fn csi_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        action: u8,
    ) {
        let is_private = params.has_prefix_question || intermediates.first() == Some(&b'?');

        match action {
            // Cursor Position (CUP / HVP)
            b'H' | b'f' => {
                let row = params.get(0, 1) as usize;
                let col = params.get(1, 1) as usize;
                self.grid.cursor.row = if self.grid.modes.origin_mode {
                    (self.grid.screen.scroll_top + row.saturating_sub(1)).min(self.grid.screen.scroll_bottom)
                } else {
                    (row.saturating_sub(1)).min(self.grid.screen.height.saturating_sub(1))
                };
                self.grid.cursor.col = (col.saturating_sub(1)).min(self.grid.screen.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor.col as u16;
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Cursor Up (CUU)
            b'A' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.row = self.grid.cursor.row.saturating_sub(n.max(1));
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Cursor Down (CUD) / VPR
            b'B' | b'e' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.row = (self.grid.cursor.row + n.max(1)).min(self.grid.screen.height.saturating_sub(1));
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Cursor Forward (CUF) / HPR
            b'C' | b'a' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.col = (self.grid.cursor.col + n.max(1)).min(self.grid.screen.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor.col as u16;
            }
            // Cursor Back (CUB)
            b'D' => {
                let n = params.get(0, 1) as usize;
                let clamped = self.grid.cursor.col.min(self.grid.screen.width.saturating_sub(1));
                self.grid.cursor.col = clamped.saturating_sub(n.max(1));
                self.viewport.cursor_col = self.grid.cursor.col as u16;
            }
            // Cursor Next Line (CNL)
            b'E' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.col = 0;
                self.grid.cursor.row = (self.grid.cursor.row + n.max(1)).min(self.grid.screen.height.saturating_sub(1));
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Cursor Preceding Line (CPL)
            b'F' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor.col = 0;
                self.grid.cursor.row = self.grid.cursor.row.saturating_sub(n.max(1));
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Erase in Display (ED)
            b'J' => {
                let mode = params.get(0, 0);
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
                        let cur_row = self.grid.cursor.row;
                        let r_start = self.grid.row_start(cur_row);
                        let start = r_start + self.grid.cursor.col;
                        let end = r_start + self.grid.screen.width;
                        if start < end && end <= self.grid.screen.cells.len() {
                            for c in &mut self.grid.screen.cells[start..end] {
                                *c = empty;
                            }
                        }
                        self.viewport.damage.mark_row(cur_row);
                        self.grid.clear_row_wide(cur_row);
                        for r in (cur_row + 1)..self.grid.screen.height {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.screen.cells[rs..rs + self.grid.screen.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                            self.grid.clear_row_wide(r);
                        }
                    }
                    1 => {
                        let cur_row = self.grid.cursor.row;
                        for r in 0..cur_row {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.screen.cells[rs..rs + self.grid.screen.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                            self.grid.clear_row_wide(r);
                        }
                        let r_start = self.grid.row_start(cur_row);
                        let end = (r_start + self.grid.cursor.col + 1).min(r_start + self.grid.screen.width);
                        for c in &mut self.grid.screen.cells[r_start..end] {
                            *c = empty;
                        }
                        self.viewport.damage.mark_row(cur_row);
                        self.grid.clear_row_wide(cur_row);
                    }
                    2 => {
                        self.grid.reset_row_map();
                        for c in &mut self.grid.screen.cells {
                            *c = empty;
                        }
                        self.grid.clear_all_wide();
                        self.viewport.damage.mark_all(self.grid.screen.height);
                    }
                    3 => {
                        self.scrollback.clear();
                    }
                    _ => {}
                }
            }
            // Erase in Line (EL)
            b'K' => {
                let mode = params.get(0, 0);
                let row_start = self.grid.row_start(self.grid.cursor.row);
                let cur_col = self.grid.cursor.col.min(self.grid.screen.width.saturating_sub(1));
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
                        let start = row_start + cur_col;
                        let end = row_start + self.grid.screen.width;
                        if start < end && end <= self.grid.screen.cells.len() {
                            for c in &mut self.grid.screen.cells[start..end] {
                                *c = empty;
                            }
                        }
                    }
                    1 => {
                        let start = row_start;
                        let end = (row_start + cur_col + 1).min(row_start + self.grid.screen.width);
                        for c in &mut self.grid.screen.cells[start..end] {
                            *c = empty;
                        }
                    }
                    2 => {
                        let start = row_start;
                        let end = row_start + self.grid.screen.width;
                        if end <= self.grid.screen.cells.len() {
                            for c in &mut self.grid.screen.cells[start..end] {
                                *c = empty;
                            }
                        }
                        self.grid.clear_row_wide(self.grid.cursor.row);
                    }
                    _ => {}
                }
                self.viewport.damage.mark_row(self.grid.cursor.row);
            }
            // Cursor Character Absolute (CHA) / HPA
            b'G' | b'\x60' => {
                let col = params.get(0, 1) as usize;
                self.grid.cursor.col = col.saturating_sub(1).min(self.grid.screen.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor.col as u16;
            }
            // Line Position Absolute (VPA)
            b'd' => {
                let row = params.get(0, 1) as usize;
                self.grid.cursor.row = if self.grid.modes.origin_mode {
                    (self.grid.screen.scroll_top + row.saturating_sub(1)).min(self.grid.screen.scroll_bottom)
                } else {
                    row.saturating_sub(1).min(self.grid.screen.height.saturating_sub(1))
                };
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Set Scrolling Region (DECSTBM)
            b'r' if !is_private => {
                let top = params.get(0, 1) as usize;
                let bot = params.get(1, self.grid.screen.height as u16) as usize;
                let top = if top == 0 { 0 } else { top.saturating_sub(1) }.min(self.grid.screen.height.saturating_sub(1));
                let bot = if bot == 0 { self.grid.screen.height.saturating_sub(1) } else { bot.saturating_sub(1) }.min(self.grid.screen.height.saturating_sub(1));
                if top < bot {
                    self.grid.screen.scroll_top = top;
                    self.grid.screen.scroll_bottom = bot;
                } else {
                    self.grid.screen.scroll_top = 0;
                    self.grid.screen.scroll_bottom = self.grid.screen.height.saturating_sub(1);
                }
                self.grid.cursor.row = 0;
                self.grid.cursor.col = 0;
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = 0;
            }
            // Scroll Up (SU)
            b'S' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.screen.scroll_top;
                let bot = self.grid.screen.scroll_bottom;
                self.grid.scroll_up_region(top, bot, n.max(1), self.scrollback, self.viewport);
            }
            // Scroll Down (SD)
            b'T' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.screen.scroll_top;
                let bot = self.grid.screen.scroll_bottom;
                self.grid.scroll_down_region(top, bot, n.max(1), self.viewport);
            }
            // Insert Line (IL)
            b'L' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor.row;
                if cur >= self.grid.screen.scroll_top && cur <= self.grid.screen.scroll_bottom {
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.scroll_down_region(cur, bot, n, self.viewport);
                }
            }
            // Delete Line (DL)
            b'M' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor.row;
                if cur >= self.grid.screen.scroll_top && cur <= self.grid.screen.scroll_bottom {
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.delete_line_region(cur, bot, n, self.viewport);
                }
            }
            // Erase Character (ECH)
            b'X' => {
                let n = (params.get(0, 1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor.row);
                let cur = self.grid.cursor.col;
                let empty = self.grid.erase_cell();
                let end = (cur + n).min(self.grid.screen.width);
                for col in cur..end {
                    let idx = row_start + col;
                    if idx < self.grid.screen.cells.len() {
                        self.grid.screen.cells[idx] = empty;
                    }
                }
                self.viewport.damage.mark_row(self.grid.cursor.row);
            }
            // Cursor Forward Tabulation (CHT)
            b'I' => {
                let n = (params.get(0, 1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor.col;
                    let next = ((cur / tab_stops) + 1) * tab_stops;
                    self.grid.cursor.col = next.min(self.grid.screen.width.saturating_sub(1));
                }
                self.viewport.cursor_col = self.grid.cursor.col as u16;
            }
            // Cursor Backward Tabulation (CBT)
            b'Z' => {
                let n = (params.get(0, 1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor.col;
                    if cur > 0 {
                        self.grid.cursor.col = ((cur - 1) / tab_stops) * tab_stops;
                    }
                }
                self.viewport.cursor_col = self.grid.cursor.col as u16;
            }
            // XTWINOPS - Window Operations
            b't' => {
                let code = params.get(0, 0);
                match code {
                    14 => {
                        let resp = format!("\x1b[4;{};{}t", self.grid.screen.height * 16, self.grid.screen.width * 8);
                        self.write_pty_response(resp.as_bytes());
                    }
                    18 => {
                        let resp = format!("\x1b[8;{};{}t", self.grid.screen.height, self.grid.screen.width);
                        self.write_pty_response(resp.as_bytes());
                    }
                    _ => {}
                }
            }
            // Delete Character (DCH)
            b'P' => {
                let n = (params.get(0, 1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor.row);
                let cur = self.grid.cursor.col;
                let w = self.grid.screen.width;
                if cur < w {
                    let shift = n.min(w - cur);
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
                    self.viewport.damage.mark_row(self.grid.cursor.row);
                }
            }
            // Insert Character (ICH)
            b'@' => {
                let n = (params.get(0, 1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor.row);
                let cur = self.grid.cursor.col;
                let w = self.grid.screen.width;
                if cur < w {
                    let shift = n.min(w - cur);
                    let count = w - cur - shift;
                    let src = row_start + cur;
                    let dst = row_start + cur + shift;
                    if count > 0 {
                        self.grid.screen.cells.copy_within(src..src + count, dst);
                    }
                    let empty = self.grid.erase_cell();
                    for c in &mut self.grid.screen.cells[src..src + shift] {
                        *c = empty;
                    }
                    self.viewport.damage.mark_row(self.grid.cursor.row);
                }
            }
            // SGR (Select Graphic Rendition) - Colors & Attributes
            b'm' if params.has_prefix_greater => {
                // xterm modifyOtherKeys: CSI > 4 ; <mode> m
                if params.get(0, 0) == 4 {
                    self.grid.modes.modify_other_keys = params.get(1, 0) as u8;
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
                    let count = (params.get(0, 1).max(1) as usize).min(self.grid.screen.width * self.grid.screen.height);
                    for _ in 0..count {
                        self.print_char(ch);
                    }
                }
            }
            // Primary / Secondary Device Attributes (DA1 / DA2)
            b'c' => {
                if params.has_prefix_greater || intermediates.first() == Some(&b'>') {
                    let response = b"\x1b[>0;10;0c";
                    self.write_pty_response(response);
                    log::trace!("Replied to DA2 query from PTY fd {}", self.grid.pty_master_fd);
                } else {
                    let response = b"\x1b[?62;1;2;4;6;9;15;22c";
                    self.write_pty_response(response);
                    log::trace!("Replied to DA1 query from PTY fd {}", self.grid.pty_master_fd);
                }
            }
            // Device Status Report (DSR / CPR - \x1b[5n, \x1b[6n, \x1b[?996n)
            b'n' => {
                let code = params.get(0, 0);
                if is_private && code == 996 {
                    let scheme = if self.grid.host.is_light_theme { 2 } else { 1 };
                    let response = format!("\x1b[?997;{}n", scheme);
                    self.write_pty_response(response.as_bytes());
                } else if code == 5 {
                    let response = b"\x1b[0n";
                    self.write_pty_response(response);
                    log::trace!("Replied to DSR 5n status query from PTY fd {}", self.grid.pty_master_fd);
                } else if code == 6 {
                    let col = self.grid.cursor.col.min(self.grid.screen.width.saturating_sub(1)) + 1;
                    let response = if is_private {
                        format!("\x1b[?{};{}R", self.grid.cursor.row + 1, col)
                    } else {
                        format!("\x1b[{};{}R", self.grid.cursor.row + 1, col)
                    };
                    self.write_pty_response(response.as_bytes());
                    log::trace!("Replied to CPR query from PTY fd {}: {}", self.grid.pty_master_fd, response);
                }
            }
            // Save Cursor (ANSI.SYS / SCO: \x1b[s)
            b's' if !is_private && intermediates.is_empty() => {
                self.grid.cursor.saved_pos = (self.grid.cursor.col, self.grid.cursor.row);
            }
            // XTSAVE (\x1b[? Ps s): save current DEC private mode values
            b's' if is_private => {
                for idx in 0..params.len() {
                    let mode = params.values[idx];
                    let value = self.dec_mode_value(mode);
                    match self.grid.modes.xtsaved_dec.iter_mut().find(|(m, _)| *m == mode) {
                        Some(entry) => entry.1 = value,
                        None => self.grid.modes.xtsaved_dec.push((mode, value)),
                    }
                }
            }
            // Restore Cursor (ANSI.SYS / SCO: \x1b[u)
            b'u' if !is_private
                && !params.has_prefix_greater
                && !params.has_prefix_less
                && !params.has_prefix_equals
                && intermediates.is_empty() => {
                self.grid.cursor.col = self.grid.cursor.saved_pos.0.min(self.grid.screen.width.saturating_sub(1));
                self.grid.cursor.row = self.grid.cursor.saved_pos.1.min(self.grid.screen.height.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor.col as u16;
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Kitty keyboard protocol query (\x1b[?u — no parameters)
            b'u' if is_private && params.len() == 0 => {
                let flags = self.grid.modes.kitty_kbd_stack.last().copied().unwrap_or(0);
                let response = format!("\x1b[?{}u", flags);
                self.write_pty_response(response.as_bytes());
                log::trace!("Replied to Kitty keyboard query from PTY fd {}: {}", self.grid.pty_master_fd, response);
            }
            // XTRESTORE (\x1b[? Ps u): restore saved DEC private mode values
            b'u' if is_private => {
                for idx in 0..params.len() {
                    let mode = params.values[idx];
                    if let Some((_, saved)) = self
                        .grid
                        .modes
                        .xtsaved_dec
                        .iter()
                        .rev()
                        .find(|(m, _)| *m == mode)
                        .copied()
                    {
                        self.set_dec_mode(mode, saved);
                    }
                }
            }
            // Kitty keyboard protocol stack push/pop/set (CSI > flags u | CSI < n u | CSI = flags ; mode u)
            b'u' if params.has_prefix_greater || intermediates.first() == Some(&b'>') => {
                let flags = params.get(0, 0) as u8;
                if self.grid.modes.kitty_kbd_stack.len() >= 8 {
                    self.grid.modes.kitty_kbd_stack.remove(0);
                }
                self.grid.modes.kitty_kbd_stack.push(flags);
            }
            b'u' if params.has_prefix_less || intermediates.first() == Some(&b'<') => {
                let count = params.get(0, 1).max(1) as usize;
                let keep = self.grid.modes.kitty_kbd_stack.len().saturating_sub(count);
                self.grid.modes.kitty_kbd_stack.truncate(keep);
            }
            b'u' if params.has_prefix_equals || intermediates.first() == Some(&b'=') => {
                let flags = params.get(0, 0) as u8;
                let mode = params.get(1, 1);
                let top = self.grid.modes.kitty_kbd_stack.last().copied().unwrap_or(0);
                let new_flags = match mode {
                    2 => top | flags,
                    3 => top & !flags,
                    _ => flags,
                };
                if let Some(last) = self.grid.modes.kitty_kbd_stack.last_mut() {
                    *last = new_flags;
                } else {
                    self.grid.modes.kitty_kbd_stack.push(new_flags);
                }
            }
            // Mode Set/Reset (DECSET / DECRST)
            b'h' if is_private => {
                for idx in 0..params.len() {
                    self.set_dec_mode(params.values[idx], true);
                }
            }
            b'l' if is_private => {
                for idx in 0..params.len() {
                    self.set_dec_mode(params.values[idx], false);
                }
            }
            // Standard Modes (SM / RM)
            b'h' if !is_private => {
                for idx in 0..params.len() {
                    if params.values[idx] == 4 {
                        self.grid.modes.insert_mode = true;
                        self.grid.update_fast_ascii_flag();
                    }
                }
            }
            b'l' if !is_private => {
                for idx in 0..params.len() {
                    if params.values[idx] == 4 {
                        self.grid.modes.insert_mode = false;
                        self.grid.update_fast_ascii_flag();
                    }
                }
            }
            // DECSCUSR - Set Cursor Style (\x1b[n q)
            b'q' if intermediates.first() == Some(&b' ') => {
                let code = params.get(0, 1);
                match code {
                    1 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Block;
                        self.grid.cursor.style.deccsusr_blink = true;
                    }
                    2 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Block;
                        self.grid.cursor.style.deccsusr_blink = false;
                    }
                    3 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Underline;
                        self.grid.cursor.style.deccsusr_blink = true;
                    }
                    4 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Underline;
                        self.grid.cursor.style.deccsusr_blink = false;
                    }
                    5 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Bar;
                        self.grid.cursor.style.deccsusr_blink = true;
                    }
                    6 => {
                        self.grid.cursor.style.shape = crate::cursor::CursorShape::Bar;
                        self.grid.cursor.style.deccsusr_blink = false;
                    }
                    _ => {}
                }
            }
            // XTVERSION (\x1b[>0q)
            b'q' if intermediates.first() == Some(&b'>') => {
                let response = b"\x1bP>|smux(0.1)\x1b\\";
                self.write_pty_response(response);
            }
            // Soft Terminal Reset (DECSTR: \x1b[!p)
            b'p' if intermediates.first() == Some(&b'!') || params.has_prefix_bang => {
                self.grid.screen.scroll_top = 0;
                self.grid.screen.scroll_bottom = self.grid.screen.height.saturating_sub(1);
                // Cursor position is NOT changed by DECSTR per VT510 specification.
                self.grid.cursor.saved_pos = (0, 0);
                self.grid.cursor.saved_pen = Pen::DEFAULT;
                self.grid.cursor.pen = Pen::DEFAULT;
                self.grid.cursor.style = CursorStyle::DEFAULT;
                self.grid.modes.mouse_reporting = false;
                self.grid.charset.g0 = Charset::Ascii;
                self.grid.charset.g1 = Charset::Ascii;
                self.grid.charset.active = 0;
                self.grid.modes.cursor_key_mode = false;
                self.grid.modes.auto_wrap = true;
                self.grid.modes.bracketed_paste = false;
                self.grid.modes.focus_reporting = false;
                self.grid.modes.insert_mode = false;
                self.grid.modes.origin_mode = false;
                self.grid.modes.in_band_resize = false;
                self.grid.modes.color_scheme_reporting = false;
                self.grid.modes.grapheme_clustering = false;
                self.grid.modes.modify_other_keys = 0;
                self.grid.update_fast_ascii_flag();
            }
            // DECRQM — Request Mode (DEC Private Mode: \x1b[? Ps $ p)
            // Used by Neovim 0.10+ to probe Synchronized Output (Mode 2026),
            // Bracketed Paste (2004), and Focus Reporting (1004).
            b'p' if intermediates.first() == Some(&b'$') => {
                if is_private {
                    let mode = params.get(0, 0);
                    let is_known = matches!(
                        mode,
                        1 | 6 | 7 | 25 | 1000 | 1002 | 1003 | 1004 | 1006 | 1047 | 1049 | 2004 | 2026 | 2027 | 2031 | 2048
                    );
                    let state = if is_known {
                        if self.dec_mode_value(mode) { 1 } else { 2 } // 1 = set, 2 = reset
                    } else {
                        0 // not recognized
                    };
                    let response = format!("\x1b[?{};{}$y", mode, state);
                    self.write_pty_response(response.as_bytes());
                    log::trace!("Replied to DECRQM query for mode {} -> state {}", mode, state);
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
                if self.grid.cursor.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.row + 1 < self.grid.screen.height {
                    self.grid.cursor.row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor.row);
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Next Line (NEL: \x1bE)
            b'E' => {
                self.grid.cursor.col = 0;
                self.viewport.cursor_col = 0;
                if self.grid.cursor.row == self.grid.screen.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor.row + 1 < self.grid.screen.height {
                    self.grid.cursor.row += 1;
                }
                self.viewport.damage.mark_row(self.grid.cursor.row);
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // DECKPAM - Keypad Application Mode
            b'=' => {
                self.grid.modes.cursor_key_mode = true;
            }
            // DECKPNM - Keypad Numeric Mode
            b'>' => {
                self.grid.modes.cursor_key_mode = false;
            }
            // DECSC - Save Cursor
            b'7' => {
                self.grid.cursor.saved_pos = (self.grid.cursor.col, self.grid.cursor.row);
                self.grid.cursor.saved_pen = self.grid.cursor.pen;
            }
            // DECRC - Restore Cursor
            b'8' => {
                self.grid.cursor.col = self.grid.cursor.saved_pos.0.min(self.grid.screen.width.saturating_sub(1));
                self.grid.cursor.row = self.grid.cursor.saved_pos.1.min(self.grid.screen.height.saturating_sub(1));
                self.grid.cursor.pen = self.grid.cursor.saved_pen;
                self.viewport.cursor_col = self.grid.cursor.col as u16;
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            // Reverse index (RI): move cursor up, scroll down if at scroll top
            b'M' => {
                if self.grid.cursor.row == self.grid.screen.scroll_top {
                    let top = self.grid.screen.scroll_top;
                    let bot = self.grid.screen.scroll_bottom;
                    self.grid.scroll_down_region(top, bot, 1, self.viewport);
                } else if self.grid.cursor.row > 0 {
                    self.grid.cursor.row -= 1;
                }
                self.viewport.cursor_row = self.grid.cursor.row as u16;
            }
            _ => {}
        }
        self.sync_cursor();
    }
}
