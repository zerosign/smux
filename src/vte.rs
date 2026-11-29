use std::simd::prelude::SimdUint;

use crate::parser::{CsiParams, TerminalHandler};

use crate::cell::{FLAG_GRAPHEME, FLAG_HYPERLINK, FLAG_UL_COLOR, FLAG_WIDE_SPACER, TerminalCell};
use crate::compositor::Viewport;
use crate::cursor::CursorStyle;
use crate::osc_7501::{parse_osc_7501, PaneRecordStore};
use crate::pen::Pen;
use crate::ring::Buffer;

#[inline(always)]
pub fn fast_char_width(c: char) -> usize {
    let cp = c as u32;
    // Fast-path 1: Standard printable 7-bit ASCII
    if cp >= 0x20 && cp <= 0x7E {
        return 1;
    }
    // Fast-path 2: Box Drawing & Block Elements (0x2500..=0x259F)
    if cp >= 0x2500 && cp <= 0x259F {
        return 1;
    }
    // Fast-path 3: Common CJK Unified Ideographs (0x4E00..=0x9FFF) & Hangul Syllables (0xAC00..=0xD7A3)
    if (cp >= 0x4E00 && cp <= 0x9FFF) || (cp >= 0xAC00 && cp <= 0xD7A3) {
        return 2;
    }
    // Fallback to unicode_width for full East Asian Width tables, combining marks, emojis
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(1)
}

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

#[derive(Clone, Debug)]
pub struct SavedPrimaryGrid {
    pub cells: Vec<TerminalCell>,
    pub width: usize,
    pub height: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
}

/// Grouped DEC / xterm / Kitty terminal mode flags and stacks for a pane.
pub struct TerminalModes {
    mouse_reporting: bool,
    alternate_screen: bool,
    cursor_key_mode: bool,
    auto_wrap: bool,
    bracketed_paste: bool,
    focus_reporting: bool,
    insert_mode: bool,
    origin_mode: bool,
    sync_output: bool,
    in_band_resize: bool,
    color_scheme_reporting: bool,
    grapheme_clustering: bool,
    modify_other_keys: u8,
    /// XTSAVE (`CSI ? P s s`): last saved value per DEC private mode.
    xtsaved_dec: Vec<(u16, bool)>,
    kitty_kbd_stack: Vec<u8>,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            mouse_reporting: false,
            alternate_screen: false,
            cursor_key_mode: false,
            auto_wrap: true,
            bracketed_paste: false,
            focus_reporting: false,
            insert_mode: false,
            origin_mode: false,
            sync_output: false,
            in_band_resize: false,
            color_scheme_reporting: false,
            grapheme_clustering: false,
            modify_other_keys: 0,
            xtsaved_dec: Vec::new(),
            kitty_kbd_stack: Vec::new(),
        }
    }
}

impl TerminalModes {
    #[inline(always)]
    pub fn mouse_reporting(&self) -> bool { self.mouse_reporting }
    #[inline(always)]
    pub fn alternate_screen(&self) -> bool { self.alternate_screen }
    #[inline(always)]
    pub fn cursor_key_mode(&self) -> bool { self.cursor_key_mode }
    #[inline(always)]
    pub fn bracketed_paste(&self) -> bool { self.bracketed_paste }
    #[inline(always)]
    pub fn focus_reporting(&self) -> bool { self.focus_reporting }
    #[inline(always)]
    pub fn sync_output(&self) -> bool { self.sync_output }
    #[inline(always)]
    pub fn color_scheme_reporting(&self) -> bool { self.color_scheme_reporting }

    #[cfg(test)]
    pub(crate) fn set_focus_reporting(&mut self, enable: bool) {
        self.focus_reporting = enable;
    }
    #[cfg(test)]
    pub(crate) fn set_bracketed_paste(&mut self, enable: bool) {
        self.bracketed_paste = enable;
    }

    /// Resets modes affected by `DECSTR` (`CSI ! p`) without touching `alternate_screen` or `xtsaved_dec`.
    pub fn reset_soft(&mut self) {
        self.mouse_reporting = false;
        self.cursor_key_mode = false;
        self.auto_wrap = true;
        self.bracketed_paste = false;
        self.focus_reporting = false;
        self.insert_mode = false;
        self.origin_mode = false;
        self.in_band_resize = false;
        self.color_scheme_reporting = false;
        self.grapheme_clustering = false;
        self.modify_other_keys = 0;
    }

    /// Full reset for `RIS` (`ESC c`).
    pub fn reset_hard(&mut self) {
        *self = Self::default();
    }
}

/// Sparse sidecar storage for `SGR 58`, `OSC 8` hyperlinks, and `Mode 2027` grapheme clusters.
#[derive(Default)]
pub struct CellExtras {
    ul_color: u32,
    ul_colors: std::collections::HashMap<(usize, usize), u32>,
    hyperlinks: Vec<String>,
    active_hyperlink: Option<u16>,
    hyperlink_cells: std::collections::HashMap<(usize, usize), u16>,
    grapheme_pool: Vec<String>,
    last_cell_pos: Option<(usize, usize)>,
    pending_zwj: bool,
}

impl CellExtras {
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.ul_colors.is_empty() && self.hyperlink_cells.is_empty() && self.grapheme_pool.is_empty()
    }

    #[inline(always)]
    pub fn clear_row(&mut self, phys_r: usize) {
        if !self.ul_colors.is_empty() {
            self.ul_colors.retain(|&(r, _), _| r != phys_r);
        }
        if !self.hyperlink_cells.is_empty() {
            self.hyperlink_cells.retain(|&(r, _), _| r != phys_r);
        }
    }

    #[inline(always)]
    pub fn record_cell(&mut self, phys_r: usize, col: usize) {
        if self.ul_color != 0 {
            self.ul_colors.insert((phys_r, col), self.ul_color);
        } else if !self.ul_colors.is_empty() {
            self.ul_colors.remove(&(phys_r, col));
        }
        if let Some(id) = self.active_hyperlink {
            self.hyperlink_cells.insert((phys_r, col), id);
        } else if !self.hyperlink_cells.is_empty() {
            self.hyperlink_cells.remove(&(phys_r, col));
        }
    }

    pub fn clear_all(&mut self) {
        self.ul_color = 0;
        self.ul_colors.clear();
        self.hyperlinks.clear();
        self.active_hyperlink = None;
        self.hyperlink_cells.clear();
        self.grapheme_pool.clear();
        self.last_cell_pos = None;
        self.pending_zwj = false;
    }
}

/// Host-terminal & UI metadata emitted/tracked per pane (OSC titles, CWD, progress, Sixel, APC).
#[derive(Default)]
pub struct HostBridge {
    title: String,
    cwd: Option<std::path::PathBuf>,
    semantic_prompts: Vec<(usize, u8, Option<i32>)>,
    osc9_progress: Option<(u8, u8)>,
    pending_notifications: Vec<(String, String)>,
    pending_apc_forwards: Vec<Vec<u8>>,
    pointer_shape: Option<String>,
    pending_pointer_shape: Option<String>,
    pending_sixels: Vec<Vec<u8>>,
    is_light_theme: bool,
}

impl HostBridge {
    #[inline(always)]
    pub fn cwd(&self) -> Option<&std::path::PathBuf> { self.cwd.as_ref() }
    #[inline(always)]
    pub fn osc9_progress(&self) -> Option<(u8, u8)> { self.osc9_progress }
    #[inline(always)]
    pub fn set_light_theme(&mut self, is_light: bool) { self.is_light_theme = is_light; }
    #[inline(always)]
    pub fn drain_notifications(&mut self) -> std::vec::Drain<'_, (String, String)> {
        self.pending_notifications.drain(..)
    }
    #[inline(always)]
    pub fn drain_apc_forwards(&mut self) -> std::vec::Drain<'_, Vec<u8>> {
        self.pending_apc_forwards.drain(..)
    }
    #[inline(always)]
    pub fn take_pointer_shape(&mut self) -> Option<String> {
        self.pending_pointer_shape.take()
    }
    #[inline(always)]
    pub fn has_pending_sixels(&self) -> bool { !self.pending_sixels.is_empty() }
    #[inline(always)]
    pub fn drain_sixels(&mut self) -> std::vec::Drain<'_, Vec<u8>> {
        self.pending_sixels.drain(..)
    }

    #[cfg(test)]
    pub(crate) fn set_cwd(&mut self, cwd: Option<std::path::PathBuf>) {
        self.cwd = cwd;
    }

    pub fn clear_on_reset(&mut self) {
        let is_light = self.is_light_theme;
        *self = Self::default();
        self.is_light_theme = is_light;
    }
}

pub struct PaneGrid {
    cells: Vec<TerminalCell>,
    width: usize,
    height: usize,
    cursor_col: usize,
    cursor_row: usize,
    scroll_top: usize,
    scroll_bottom: usize,
    pen: Pen,
    cursor_style: CursorStyle,
    pty_master_fd: i32,
    g0_charset: Charset,
    g1_charset: Charset,
    active_charset: u8,
    saved_primary: Option<SavedPrimaryGrid>,
    saved_cursor_pos: (usize, usize),
    saved_pen: Pen,
    row_map: Vec<usize>,
    is_ascii_active: bool,
    fast_ascii_eligible: bool,
    has_wide_chars: bool,
    wide_row_mask: [u64; 4],
    last_graphic_char: Option<char>,
    modes: TerminalModes,
    extras: CellExtras,
    host: HostBridge,
}

impl PaneGrid {
    #[inline(always)]
    pub fn width(&self) -> usize { self.width }
    #[inline(always)]
    pub fn height(&self) -> usize { self.height }
    #[inline(always)]
    pub fn cursor_col(&self) -> usize { self.cursor_col }
    #[inline(always)]
    pub fn cursor_row(&self) -> usize { self.cursor_row }
    #[inline(always)]
    pub fn cursor_style(&self) -> CursorStyle { self.cursor_style }
    #[inline(always)]
    pub fn modes(&self) -> &TerminalModes { &self.modes }
    #[inline(always)]
    pub fn host(&self) -> &HostBridge { &self.host }
    #[inline(always)]
    pub fn host_mut(&mut self) -> &mut HostBridge { &mut self.host }
    #[inline(always)]
    pub fn has_extras(&self) -> bool { !self.extras.is_empty() }
    #[inline(always)]
    pub fn grapheme_pool(&self) -> &[String] { self.extras.grapheme_pool.as_slice() }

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
            if c < inner_w {
                if let Some(vis_r) = self.row_map.iter().position(|&pr| pr == phys_r) {
                    if vis_r < inner_h {
                        screen_ul.insert((inner_y + vis_r, inner_x + c), ul);
                    }
                }
            }
        }
        for (&(phys_r, c), &link_id) in &self.extras.hyperlink_cells {
            if c < inner_w {
                if let Some(vis_r) = self.row_map.iter().position(|&pr| pr == phys_r) {
                    if vis_r < inner_h {
                        if let Some(url) = self.extras.hyperlinks.get(link_id as usize) {
                            screen_links.insert((inner_y + vis_r, inner_x + c), url.as_str());
                        }
                    }
                }
            }
        }
    }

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
            pty_master_fd,
            g0_charset: Charset::Ascii,
            g1_charset: Charset::Ascii,
            active_charset: 0,
            saved_primary: None,
            saved_cursor_pos: (0, 0),
            saved_pen: Pen::DEFAULT,
            row_map: (0..height).collect(),
            is_ascii_active: true,
            fast_ascii_eligible: true,
            has_wide_chars: false,
            wide_row_mask: [0; 4],
            last_graphic_char: None,
            modes: TerminalModes::default(),
            extras: CellExtras::default(),
            host: HostBridge::default(),
        }
    }

    #[inline(always)]
    pub fn sync_pen_flags(&mut self) {
        self.pen.update_template();
        let mut flags = 0u8;
        if self.extras.ul_color != 0 {
            flags |= FLAG_UL_COLOR;
        }
        if self.extras.active_hyperlink.is_some() {
            flags |= FLAG_HYPERLINK;
        }
        self.pen.ascii_template.flags = flags;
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
        let is_ascii_cs = if self.active_charset == 0 {
            self.g0_charset == Charset::Ascii
        } else {
            self.g1_charset == Charset::Ascii
        };
        self.is_ascii_active = is_ascii_cs;
        self.fast_ascii_eligible = is_ascii_cs && !self.modes.insert_mode;
    }

    #[inline(always)]
    pub fn mark_row_wide(&mut self, row: usize) {
        self.has_wide_chars = true;
        if row < 256 {
            self.wide_row_mask[row / 64] |= 1 << (row % 64);
        }
    }

    #[inline(always)]
    pub fn clear_all_wide(&mut self) {
        self.has_wide_chars = false;
        self.wide_row_mask = [0; 4];
    }

    #[inline(always)]
    pub fn clear_row_wide(&mut self, row: usize) {
        if row < 256 {
            self.wide_row_mask[row / 64] &= !(1 << (row % 64));
        }
    }

    #[inline(always)]
    pub fn is_row_wide(&self, row: usize) -> bool {
        if !self.has_wide_chars {
            return false;
        }
        if row < 256 {
            (self.wide_row_mask[row / 64] & (1 << (row % 64))) != 0
        } else {
            true
        }
    }

    #[inline(always)]
    pub fn row_start(&self, r: usize) -> usize {
        self.row_map[r] * self.width
    }

    #[inline(always)]
    pub fn reset_row_map(&mut self) {
        self.row_map.clear();
        self.row_map.extend(0..self.height);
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
        if self.height == 0 || self.row_map.iter().enumerate().all(|(i, &p)| i == p) {
            return;
        }
        let mut sorted = vec![TerminalCell::default(); self.cells.len()];
        for (vis_r, &phys_r) in self.row_map.iter().enumerate() {
            let src = phys_r * self.width;
            let dst = vis_r * self.width;
            sorted[dst..dst + self.width].copy_from_slice(&self.cells[src..src + self.width]);
        }
        self.cells = sorted;
        self.reset_row_map();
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
        self.reset_row_map();
        self.clear_all_wide();

        // Also resize saved primary buffer if currently in alternate screen
        if self.modes.in_band_resize && self.pty_master_fd >= 0 {
            let seq = format!("\x1b[48;{};{};0;0t", new_h, new_w);
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.pty_master_fd) };
            let _ = rustix::io::write(fd, seq.as_bytes());
        }

        if let Some(ref mut primary) = self.saved_primary {
            let mut new_primary = vec![TerminalCell::default(); new_w * new_h];
            let p_copy_w = primary.width.min(new_w);
            let p_copy_h = primary.height.min(new_h);

            for r in 0..p_copy_h {
                let src_start = r * primary.width;
                let dst_start = r * new_w;
                new_primary[dst_start..dst_start + p_copy_w]
                    .copy_from_slice(&primary.cells[src_start..src_start + p_copy_w]);
            }

            primary.cells = new_primary;
            primary.width = new_w;
            primary.height = new_h;
            primary.cursor_col = primary.cursor_col.min(new_w.saturating_sub(1));
            primary.cursor_row = primary.cursor_row.min(new_h.saturating_sub(1));
        }
    }

    pub fn reset_to_initial_state(&mut self, viewport: &mut Viewport) {
        self.scroll_top = 0;
        self.scroll_bottom = self.height.saturating_sub(1);
        self.cursor_col = 0;
        self.cursor_row = 0;
        viewport.cursor_col = 0;
        viewport.cursor_row = 0;
        self.saved_cursor_pos = (0, 0);
        self.saved_pen = Pen::DEFAULT;
        self.modes.alternate_screen = false;
        self.saved_primary = None;
        self.reset_row_map();
        self.modes.sync_output = false;
        for c in &mut self.cells {
            *c = TerminalCell::default();
        }
        self.pen = Pen::DEFAULT;
        self.cursor_style = CursorStyle::DEFAULT;
        self.modes.mouse_reporting = false;
        self.g0_charset = Charset::Ascii;
        self.g1_charset = Charset::Ascii;
        self.active_charset = 0;
        self.modes.cursor_key_mode = false;
        self.modes.auto_wrap = true;
        self.modes.bracketed_paste = false;
        self.modes.focus_reporting = false;
        self.modes.insert_mode = false;
        self.modes.origin_mode = false;
        self.host.cwd = None;
        self.modes.xtsaved_dec.clear();
        self.last_graphic_char = None;
        self.extras.ul_color = 0;
        self.extras.ul_colors.clear();
        self.extras.hyperlinks.clear();
        self.extras.active_hyperlink = None;
        self.extras.hyperlink_cells.clear();
        self.host.semantic_prompts.clear();
        self.host.osc9_progress = None;
        self.host.pending_notifications.clear();
        self.modes.kitty_kbd_stack.clear();
        self.host.pending_apc_forwards.clear();
        self.modes.in_band_resize = false;
        self.modes.color_scheme_reporting = false;
        self.modes.modify_other_keys = 0;
        self.host.pointer_shape = None;
        self.host.pending_pointer_shape = None;
        self.host.pending_sixels.clear();
        self.modes.grapheme_clustering = false;
        self.extras.grapheme_pool.clear();
        self.extras.last_cell_pos = None;
        self.extras.pending_zwj = false;
        self.update_fast_ascii_flag();
        self.clear_all_wide();
        viewport.damage.mark_all(self.height);
    }

    #[inline(always)]
    pub fn erase_cell(&self) -> TerminalCell {
        TerminalCell {
            codepoint: 0,
            attr: 0,
            width: 0,
            flags: 0,
            fg_color: crate::pen::color::DEFAULT_FG,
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

        if top == 0 && bottom == self.height.saturating_sub(1) && !self.modes.alternate_screen {
            for i in 0..n {
                let r_start = self.row_start(i);
                let row_cells = &self.cells[r_start..r_start + self.width];
                scrollback.append_line(row_cells);
            }
        }

        // O(height) row-index rotation for ANY DECSTBM scroll region (no cell memmove!)
        self.row_map[top..=bottom].rotate_left(n);
        let empty = self.erase_cell();
        for r in (bottom + 1 - n)..=bottom {
            let phys_r = self.row_map[r];
            self.clear_row_extras(phys_r);
            self.row_cells_mut(r).fill(empty);
        }
        if self.has_wide_chars {
            for r in top..=bottom {
                self.mark_row_wide(r);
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
        if top >= bottom || bottom >= self.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.row_map[top..=bottom].rotate_left(n);
        let empty = self.erase_cell();
        for r in (bottom + 1 - n)..=bottom {
            let phys_r = self.row_map[r];
            self.clear_row_extras(phys_r);
            self.row_cells_mut(r).fill(empty);
        }
        if self.has_wide_chars {
            for r in top..=bottom {
                self.mark_row_wide(r);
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
        if top >= bottom || bottom >= self.height || n == 0 {
            return;
        }
        let n = n.min(bottom - top + 1);

        self.row_map[top..=bottom].rotate_right(n);
        let empty = self.erase_cell();
        for r in top..(top + n) {
            let phys_r = self.row_map[r];
            self.clear_row_extras(phys_r);
            self.row_cells_mut(r).fill(empty);
        }
        if self.has_wide_chars {
            for r in top..=bottom {
                self.mark_row_wide(r);
            }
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

fn decode_hex_bytes(hex: &[u8]) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn encode_hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn parse_sgr_color(params: &CsiParams, start_idx: usize) -> Option<(u32, usize)> {
    if start_idx + 1 >= params.len() {
        return None;
    }
    let mode = params.values[start_idx + 1];
    if mode == 2 {
        if params.is_subparam(start_idx + 1) {
            if start_idx + 5 < params.len() && params.is_subparam(start_idx + 3) {
                let r = params.values[start_idx + 3] as u8;
                let g = params.values[start_idx + 4] as u8;
                let b = params.values[start_idx + 5] as u8;
                return Some((crate::pen::color::rgb(r, g, b), 5));
            } else if start_idx + 4 < params.len() && params.is_subparam(start_idx + 2) {
                let r = params.values[start_idx + 2] as u8;
                let g = params.values[start_idx + 3] as u8;
                let b = params.values[start_idx + 4] as u8;
                return Some((crate::pen::color::rgb(r, g, b), 4));
            }
        }
        if start_idx + 4 < params.len() {
            let r = params.values[start_idx + 2] as u8;
            let g = params.values[start_idx + 3] as u8;
            let b = params.values[start_idx + 4] as u8;
            return Some((crate::pen::color::rgb(r, g, b), 4));
        }
    } else if mode == 5 {
        if start_idx + 2 < params.len() {
            let idx = params.values[start_idx + 2] as u8;
            return Some((crate::pen::color::indexed256(idx), 2));
        }
    }
    None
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
        if self.grid.pty_master_fd >= 0 {
            unsafe {
                let fd = std::os::fd::BorrowedFd::borrow_raw(self.grid.pty_master_fd);
                let _ = rustix::io::write(fd, data);
            }
        }
    }

    #[inline(always)]
    pub fn print(&mut self, c: char) {
        self.print_char(c);
    }

    #[inline(always)]
    pub fn sync_cursor(&mut self) {
        self.viewport.cursor_col = self.grid.cursor_col as u16;
        self.viewport.cursor_row = self.grid.cursor_row as u16;
    }

    /// Current value of a tracked DEC private mode (XTSAVE reads this).
    pub fn dec_mode_value(&self, mode: u16) -> bool {
        match mode {
            1 => self.grid.modes.cursor_key_mode,
            6 => self.grid.modes.origin_mode,
            7 => self.grid.modes.auto_wrap,
            25 => self.grid.cursor_style.visible,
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
        match mode {
            1 => self.grid.modes.cursor_key_mode = enable,
            6 => {
                self.grid.modes.origin_mode = enable;
                self.grid.cursor_col = 0;
                self.grid.cursor_row = if enable { self.grid.scroll_top } else { 0 };
            }
            7 => self.grid.modes.auto_wrap = enable,
            25 => self.grid.cursor_style.visible = enable,
            1000 | 1002 | 1003 | 1006 => self.grid.modes.mouse_reporting = enable,
            1004 => self.grid.modes.focus_reporting = enable,
            2004 => self.grid.modes.bracketed_paste = enable,
            2026 => self.grid.modes.sync_output = enable,
            2027 => self.grid.modes.grapheme_clustering = enable,
            2031 => self.grid.modes.color_scheme_reporting = enable,
            2048 => {
                self.grid.modes.in_band_resize = enable;
                if enable {
                    let seq = format!("\x1b[48;{};{};0;0t", self.grid.height, self.grid.width);
                    self.write_pty_response(seq.as_bytes());
                }
            }
            1049 | 1047 | 47 => {
                if enable {
                    if !self.grid.modes.alternate_screen {
                        self.grid.normalize_rows();
                        self.grid.saved_primary = Some(SavedPrimaryGrid {
                            cells: self.grid.cells.clone(),
                            width: self.grid.width,
                            height: self.grid.height,
                            cursor_col: self.grid.cursor_col,
                            cursor_row: self.grid.cursor_row,
                        });
                        for c in &mut self.grid.cells {
                            *c = TerminalCell::default();
                        }
                        self.grid.cursor_col = 0;
                        self.grid.cursor_row = 0;
                        self.grid.reset_row_map();
                        self.grid.modes.alternate_screen = true;
                        self.grid.clear_all_wide();
                        self.viewport.damage.mark_all(self.grid.height);
                    } else if mode == 1049 {
                        for c in &mut self.grid.cells {
                            *c = TerminalCell::default();
                        }
                        self.grid.cursor_col = 0;
                        self.grid.cursor_row = 0;
                        self.grid.reset_row_map();
                        self.grid.clear_all_wide();
                        self.viewport.damage.mark_all(self.grid.height);
                    }
                } else if self.grid.modes.alternate_screen {
                    if let Some(primary) = self.grid.saved_primary.take() {
                        let target_w = self.grid.width;
                        let target_h = self.grid.height;
                        for c in &mut self.grid.cells {
                            *c = TerminalCell::default();
                        }
                        let copy_w = primary.width.min(target_w);
                        let copy_h = primary.height.min(target_h);
                        for r in 0..copy_h {
                            let src_start = r * primary.width;
                            let dst_start = r * target_w;
                            self.grid.cells[dst_start..dst_start + copy_w]
                                .copy_from_slice(&primary.cells[src_start..src_start + copy_w]);
                        }
                        self.grid.cursor_col = primary.cursor_col.min(target_w.saturating_sub(1));
                        self.grid.cursor_row = primary.cursor_row.min(target_h.saturating_sub(1));
                        self.sync_cursor();
                    }
                    self.grid.reset_row_map();
                    self.grid.modes.alternate_screen = false;
                    self.grid.clear_all_wide();
                    self.viewport.damage.mark_all(self.grid.height);
                }
            }
            _ => {}
        }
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
            if self.grid.cursor_row >= self.grid.height {
                self.grid.cursor_row = self.grid.height.saturating_sub(1);
            }

            if self.grid.cursor_col >= self.grid.width {
                self.grid.cursor_col = 0;
                if self.grid.cursor_row == self.grid.scroll_bottom {
                    self.grid.scroll_up_one_line(self.scrollback, self.viewport);
                } else if self.grid.cursor_row + 1 < self.grid.height {
                    self.grid.cursor_row += 1;
                }
            }

            let avail = self.grid.width.saturating_sub(self.grid.cursor_col);
            if avail == 0 {
                break;
            }

            let to_write = text.len().min(avail);
            let chunk = &text[..to_write];
            text = &text[to_write..];

            let cur_row = self.grid.cursor_row;
            let r_start = self.grid.row_start(cur_row);
            let start_idx = r_start + self.grid.cursor_col;
            let end_idx = start_idx + to_write;

            if end_idx <= self.grid.cells.len() {
                // Ahead-of-time check: does this row contain any wide characters?
                let has_wide = self.grid.is_row_wide(cur_row) && {
                    if (start_idx > 0 && self.grid.cells[start_idx].flags == 1)
                        || (end_idx < self.grid.cells.len() && self.grid.cells[end_idx - 1].width == 2)
                    {
                        true
                    } else {
                        self.grid.cells[start_idx..end_idx].iter().any(|c| c.flags != 0 || c.width > 1)
                    }
                };

                if !has_wide {
                    // Explicit std::simd 4-lane u8 -> u32 widening into pre-computed Pen template
                    let mut cell = self.grid.pen.ascii_template;
                    let mut offset = 0;
                    let dst = &mut self.grid.cells[start_idx..end_idx];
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
                    let template = self.grid.pen.ascii_template;
                    for (offset, &b) in chunk.iter().enumerate() {
                        let cell_idx = start_idx + offset;
                        if self.grid.cells[cell_idx].flags == 1 && (self.grid.cursor_col + offset) > 0 {
                            self.grid.cells[cell_idx - 1] = TerminalCell::default();
                        }
                        let was_wide = self.grid.cells[cell_idx].width == 2;
                        let mut cell = template;
                        cell.codepoint = b as u32;
                        self.grid.cells[cell_idx] = cell;
                        if was_wide && cell_idx + 1 < self.grid.cells.len() {
                            self.grid.cells[cell_idx + 1] = TerminalCell::default();
                        }
                    }
                }

                self.viewport.damage.mark_row(cur_row);
                if (self.grid.pen.ascii_template.flags & (FLAG_UL_COLOR | FLAG_HYPERLINK)) != 0 {
                    let phys_r = self.grid.row_map[cur_row];
                    let base_col = self.grid.cursor_col;
                    for offset in 0..to_write {
                        self.grid.record_cell_extras(phys_r, base_col + offset);
                    }
                } else if !self.grid.extras.ul_colors.is_empty() || !self.grid.extras.hyperlink_cells.is_empty() {
                    let phys_r = self.grid.row_map[cur_row];
                    let base_col = self.grid.cursor_col;
                    for offset in 0..to_write {
                        self.grid.record_cell_extras(phys_r, base_col + offset);
                    }
                }
                self.grid.cursor_col += to_write;
                self.grid.last_graphic_char = Some(chunk[to_write - 1] as char);
                self.grid.extras.last_cell_pos = Some((self.grid.row_map[cur_row], self.grid.cursor_col.saturating_sub(1)));
                self.grid.extras.pending_zwj = false;
                self.viewport.cursor_col = self.grid.cursor_col as u16;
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
            && self.grid.cursor_row < self.grid.height
            && self.grid.cursor_col + 1 < self.grid.width
        {
            let r_start = self.grid.row_start(self.grid.cursor_row);
            let idx = r_start + self.grid.cursor_col;
            if idx < self.grid.cells.len() {
                let prev_flags = self.grid.cells[idx].flags;
                let prev_width = self.grid.cells[idx].width;
                if prev_flags == 0 && prev_width <= 1 {
                    let mut cell = self.grid.pen.ascii_template;
                    cell.codepoint = cp;
                    self.grid.cells[idx] = cell;
                    self.viewport.damage.mark_row(self.grid.cursor_row);
                    self.grid.cursor_col += 1;
                    self.grid.last_graphic_char = Some(c);
                    self.viewport.cursor_col = self.grid.cursor_col as u16;
                    self.viewport.cursor_row = self.grid.cursor_row as u16;
                    return;
                }
            }
        }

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
        self.grid.last_graphic_char = Some(c);

        let char_w = fast_char_width(c);
        let is_extender = c == '\u{200D}'
            || matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' | '\u{1F3FB}'..='\u{1F3FF}')
            || char_w == 0;
        if self.grid.modes.grapheme_clustering && (is_extender || self.grid.extras.pending_zwj) {
            if let Some((phys_r, col)) = self.grid.extras.last_cell_pos {
                let idx = phys_r * self.grid.width + col;
                if idx < self.grid.cells.len() {
                    let existing = &mut self.grid.cells[idx];
                    if (existing.flags & FLAG_GRAPHEME) != 0 {
                        if let Some(s) = self.grid.extras.grapheme_pool.get_mut(existing.codepoint as usize) {
                            s.push(c);
                        }
                    } else if let Some(base_ch) = char::from_u32(existing.codepoint) {
                        let mut cluster = String::with_capacity(8);
                        cluster.push(base_ch);
                        cluster.push(c);
                        let pool_id = self.grid.extras.grapheme_pool.len() as u32;
                        self.grid.extras.grapheme_pool.push(cluster);
                        existing.codepoint = pool_id;
                        existing.flags |= FLAG_GRAPHEME;
                    }
                    self.grid.extras.pending_zwj = c == '\u{200D}';
                    self.viewport.damage.mark_row(self.grid.cursor_row.min(self.grid.height.saturating_sub(1)));
                    return;
                }
            }
            if char_w == 0 {
                return;
            }
        } else if char_w == 0 {
            return;
        }
        self.grid.extras.pending_zwj = false;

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
            if self.grid.modes.auto_wrap {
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
            if self.grid.cells[idx].flags == FLAG_WIDE_SPACER && self.grid.cursor_col > 0 {
                self.grid.cells[idx - 1] = TerminalCell::default();
            }

            let was_wide = self.grid.cells[idx].width == 2;

            let mut cell = TerminalCell::new(c, self.grid.pen.fg, self.grid.pen.bg);
            cell.attr = self.grid.pen.attr;
            cell.flags = self.grid.pen.ascii_template.flags;
            cell.width = char_w as u8;
            self.grid.cells[idx] = cell;
            let phys_r = self.grid.row_map[self.grid.cursor_row];
            self.grid.record_cell_extras(phys_r, self.grid.cursor_col);
            self.grid.extras.last_cell_pos = Some((phys_r, self.grid.cursor_col));

            if char_w == 2 {
                self.grid.mark_row_wide(self.grid.cursor_row);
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
                self.grid.update_fast_ascii_flag();
            }
            b'\x0f' => {
                self.grid.active_charset = 0; // Shift In (SI) -> Switch to G0
                self.grid.update_fast_ascii_flag();
            }
            b'\x07' => {} // Bell
            _ => {}
        }
        self.viewport.cursor_col = self.grid.cursor_col as u16;
        self.viewport.cursor_row = self.grid.cursor_row as u16;
    }

    fn osc_dispatch(&mut self, osc_num: u32, payload: &[u8]) {
        match osc_num {
            7501 => {
                if let Some(cmd) = parse_osc_7501(payload) {
                    self.status_store.apply(cmd);
                }
            }
            7 => {
                // OSC 7: Current Working Directory (\x1b]7;file://hostname/path\x1b\)
                if let Ok(uri) = std::str::from_utf8(payload) {
                    if let Some(path) = parse_osc_7_path(uri) {
                        self.grid.host.cwd = Some(path);
                    }
                }
            }
            8 => {
                // OSC 8: Hyperlinks (\x1b]8;<params>;<uri>\x1b\)
                if let Ok(s) = std::str::from_utf8(payload) {
                    if let Some((_params, uri)) = s.split_once(';') {
                        if uri.is_empty() {
                            self.grid.extras.active_hyperlink = None;
                        } else if let Some(idx) = self.grid.extras.hyperlinks.iter().position(|u| u == uri) {
                            self.grid.extras.active_hyperlink = Some(idx as u16);
                        } else if self.grid.extras.hyperlinks.len() < u16::MAX as usize {
                            let idx = self.grid.extras.hyperlinks.len() as u16;
                            self.grid.extras.hyperlinks.push(uri.to_string());
                            self.grid.extras.active_hyperlink = Some(idx);
                        }
                        self.grid.sync_pen_flags();
                    }
                }
            }
            9 => {
                // OSC 9;4;<state>[;<progress>] — ConEmu/WT Progress Bar
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.split(';');
                    if parts.next() == Some("4") {
                        if let Some(state) = parts.next().and_then(|v| v.parse::<u8>().ok()) {
                            let progress = parts.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0).min(100);
                            self.grid.host.osc9_progress = if state == 0 { None } else { Some((state, progress)) };
                        }
                    }
                }
            }
            133 => {
                // OSC 133: Semantic Prompts (A, B, C, D[;code], L)
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.split(';');
                    if let Some(kind_str) = parts.next() {
                        if let Some(&kind) = kind_str.as_bytes().first() {
                            let exit_code = if kind == b'D' {
                                parts.next().and_then(|c| c.parse::<i32>().ok())
                            } else {
                                None
                            };
                            if self.grid.host.semantic_prompts.len() >= 256 {
                                self.grid.host.semantic_prompts.remove(0);
                            }
                            let abs_row = self.scrollback.head() + self.grid.cursor_row;
                            self.grid.host.semantic_prompts.push((abs_row, kind, exit_code));
                        }
                    }
                }
            }
            777 => {
                // OSC 777;notify;<title>;<message>
                if let Ok(s) = std::str::from_utf8(payload) {
                    let mut parts = s.splitn(3, ';');
                    if parts.next() == Some("notify") {
                        let title = parts.next().unwrap_or("").to_string();
                        let msg = parts.next().unwrap_or("").to_string();
                        if self.grid.host.pending_notifications.len() >= 16 {
                            self.grid.host.pending_notifications.remove(0);
                        }
                        self.grid.host.pending_notifications.push((title, msg));
                    }
                }
            }
            52 => {
                // OSC 52: Clipboard Manipulation (\x1b]52;c;<base64>\x1b\ or query \x1b]52;c;?\x1b\)
                if let Ok(s) = std::str::from_utf8(payload) {
                    if let Some((target, data)) = s.split_once(';') {
                        if data == "?" {
                            // Query clipboard: reply with empty response if no clipboard
                            // to avoid hanging Neovim ':registers' (matches Foot commit c0d2c3e9)
                            let response = format!("\x1b]52;{};\x1b\\", target);
                            self.write_pty_response(response.as_bytes());
                        }
                    }
                }
            }
            0 | 2 => {
                if let Ok(title) = std::str::from_utf8(payload) {
                    self.grid.host.title = title.to_string();
                }
            }
            22 => {
                // OSC 22: Pointer shape (Foot / Kitty / Neovim)
                if let Ok(shape) = std::str::from_utf8(payload) {
                    let shape_s = shape.to_string();
                    self.grid.host.pointer_shape = if shape_s.is_empty() { None } else { Some(shape_s.clone()) };
                    self.grid.host.pending_pointer_shape = Some(shape_s);
                }
            }
            10 => {
                if payload == b"?" {
                    let response = b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\";
                    self.write_pty_response(response);
                }
            }
            11 => {
                if payload == b"?" {
                    let (r, g, b) = match self.grid.pen.bg {
                        c if (c & 0xFF_00_00_00) == crate::pen::color::TAG_RGB => {
                            let r = ((c >> 16) & 0xFF) as u8;
                            let g = ((c >> 8) & 0xFF) as u8;
                            let b = (c & 0xFF) as u8;
                            (r, g, b)
                        }
                        _ => (0, 0, 0),
                    };
                    let response = format!(
                        "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x1b\\",
                        r, r, g, g, b, b
                    );
                    self.write_pty_response(response.as_bytes());
                }
            }
            _ => {}
        }
        self.sync_cursor();
    }

    fn apc_dispatch(&mut self, payload: &[u8]) {
        if payload.first() == Some(&b'G') {
            let header = payload[1..].split(|&b| b == b';').next().unwrap_or(b"");
            let mut action = b't';
            let mut id: u32 = 0;
            let mut quiet: u8 = 0;
            if let Ok(hdr_str) = std::str::from_utf8(header) {
                for kv in hdr_str.split(',') {
                    if let Some((k, v)) = kv.split_once('=') {
                        match k {
                            "a" => action = v.as_bytes().first().copied().unwrap_or(b't'),
                            "i" => id = v.parse::<u32>().unwrap_or(0),
                            "q" => quiet = v.parse::<u8>().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
            }
            if action == b'q' {
                if quiet < 2 {
                    let resp = format!("\x1b_Gi={};OK\x1b\\", id);
                    self.write_pty_response(resp.as_bytes());
                }
            } else if self.grid.host.pending_apc_forwards.len() < 64 {
                self.grid.host.pending_apc_forwards.push(payload.to_vec());
            }
            log::trace!("Kitty Graphics APC action={} id={} ({} bytes)", action as char, id, payload.len());
        }
    }

    fn dcs_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8, payload: &[u8]) {
        // Sixel Graphics: DCS P1 ; P2 ; P3 q <sixel_data> ST
        if intermediates.is_empty() && action == b'q' {
            if self.grid.host.pending_sixels.len() < 16 {
                let mut seq = Vec::with_capacity(payload.len() + 24);
                seq.extend_from_slice(b"\x1bP");
                for idx in 0..params.len() {
                    if idx > 0 {
                        seq.push(b';');
                    }
                    seq.extend_from_slice(params.values[idx].to_string().as_bytes());
                }
                seq.push(b'q');
                seq.extend_from_slice(payload);
                seq.extend_from_slice(b"\x1b\\");
                self.grid.host.pending_sixels.push(seq);
            }
            return;
        }
        // XTGETTCAP: DCS + q <hex-cap>[;<hex-cap>...] ST
        if intermediates == b"+" && action == b'q' {
            for hex_cap in payload.split(|&b| b == b';') {
                if hex_cap.is_empty() {
                    continue;
                }
                let cap_bytes = match decode_hex_bytes(hex_cap) {
                    Some(b) => b,
                    None => continue,
                };
                let hex_key = std::str::from_utf8(hex_cap).unwrap_or("");
                let val: Option<&[u8]> = match cap_bytes.as_slice() {
                    b"TN" | b"name" => Some(b"smux"),
                    b"RGB" => Some(b"8/8/8"),
                    b"Tc" | b"Sync" | b"Smulx" => Some(b""),
                    _ => None,
                };
                let resp = match val {
                    Some(v) if v.is_empty() => format!("\x1bP1+r{}\x1b\\", hex_key),
                    Some(v) => format!("\x1bP1+r{}={}\x1b\\", hex_key, encode_hex_bytes(v)),
                    None => format!("\x1bP0+r{}\x1b\\", hex_key),
                };
                self.write_pty_response(resp.as_bytes());
            }
        }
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
                self.grid.cursor_row = if self.grid.modes.origin_mode {
                    (self.grid.scroll_top + row.saturating_sub(1)).min(self.grid.scroll_bottom)
                } else {
                    (row.saturating_sub(1)).min(self.grid.height.saturating_sub(1))
                };
                self.grid.cursor_col = (col.saturating_sub(1)).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Up (CUU)
            b'A' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor_row = self.grid.cursor_row.saturating_sub(n.max(1));
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Down (CUD) / VPR
            b'B' | b'e' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor_row = (self.grid.cursor_row + n.max(1)).min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Forward (CUF) / HPR
            b'C' | b'a' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor_col = (self.grid.cursor_col + n.max(1)).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Cursor Back (CUB)
            b'D' => {
                let n = params.get(0, 1) as usize;
                let clamped = self.grid.cursor_col.min(self.grid.width.saturating_sub(1));
                self.grid.cursor_col = clamped.saturating_sub(n.max(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Cursor Next Line (CNL)
            b'E' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor_col = 0;
                self.grid.cursor_row = (self.grid.cursor_row + n.max(1)).min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Cursor Preceding Line (CPL)
            b'F' => {
                let n = params.get(0, 1) as usize;
                self.grid.cursor_col = 0;
                self.grid.cursor_row = self.grid.cursor_row.saturating_sub(n.max(1));
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Erase in Display (ED)
            b'J' => {
                let mode = params.get(0, 0);
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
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
                        self.grid.clear_row_wide(cur_row);
                        for r in (cur_row + 1)..self.grid.height {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.cells[rs..rs + self.grid.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                            self.grid.clear_row_wide(r);
                        }
                    }
                    1 => {
                        let cur_row = self.grid.cursor_row;
                        for r in 0..cur_row {
                            let rs = self.grid.row_start(r);
                            for c in &mut self.grid.cells[rs..rs + self.grid.width] {
                                *c = empty;
                            }
                            self.viewport.damage.mark_row(r);
                            self.grid.clear_row_wide(r);
                        }
                        let r_start = self.grid.row_start(cur_row);
                        let end = (r_start + self.grid.cursor_col + 1).min(r_start + self.grid.width);
                        for c in &mut self.grid.cells[r_start..end] {
                            *c = empty;
                        }
                        self.viewport.damage.mark_row(cur_row);
                        self.grid.clear_row_wide(cur_row);
                    }
                    2 => {
                        self.grid.reset_row_map();
                        for c in &mut self.grid.cells {
                            *c = empty;
                        }
                        self.grid.clear_all_wide();
                        self.viewport.damage.mark_all(self.grid.height);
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
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let cur_col = self.grid.cursor_col.min(self.grid.width.saturating_sub(1));
                let empty = self.grid.erase_cell();
                match mode {
                    0 => {
                        let start = row_start + cur_col;
                        let end = row_start + self.grid.width;
                        if start < end && end <= self.grid.cells.len() {
                            for c in &mut self.grid.cells[start..end] {
                                *c = empty;
                            }
                        }
                    }
                    1 => {
                        let start = row_start;
                        let end = (row_start + cur_col + 1).min(row_start + self.grid.width);
                        for c in &mut self.grid.cells[start..end] {
                            *c = empty;
                        }
                    }
                    2 => {
                        let start = row_start;
                        let end = row_start + self.grid.width;
                        if end <= self.grid.cells.len() {
                            for c in &mut self.grid.cells[start..end] {
                                *c = empty;
                            }
                        }
                        self.grid.clear_row_wide(self.grid.cursor_row);
                    }
                    _ => {}
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
            }
            // Cursor Character Absolute (CHA) / HPA
            b'G' | b'\x60' => {
                let col = params.get(0, 1) as usize;
                self.grid.cursor_col = col.saturating_sub(1).min(self.grid.width.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Line Position Absolute (VPA)
            b'd' => {
                let row = params.get(0, 1) as usize;
                self.grid.cursor_row = if self.grid.modes.origin_mode {
                    (self.grid.scroll_top + row.saturating_sub(1)).min(self.grid.scroll_bottom)
                } else {
                    row.saturating_sub(1).min(self.grid.height.saturating_sub(1))
                };
                self.viewport.cursor_row = self.grid.cursor_row as u16;
            }
            // Set Scrolling Region (DECSTBM)
            b'r' if !is_private => {
                let top = params.get(0, 1) as usize;
                let bot = params.get(1, self.grid.height as u16) as usize;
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
                self.viewport.cursor_col = 0;
                self.viewport.cursor_row = 0;
            }
            // Scroll Up (SU)
            b'S' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.scroll_top;
                let bot = self.grid.scroll_bottom;
                self.grid.scroll_up_region(top, bot, n.max(1), self.scrollback, self.viewport);
            }
            // Scroll Down (SD)
            b'T' => {
                let n = params.get(0, 1) as usize;
                let top = self.grid.scroll_top;
                let bot = self.grid.scroll_bottom;
                self.grid.scroll_down_region(top, bot, n.max(1), self.viewport);
            }
            // Insert Line (IL)
            b'L' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor_row;
                if cur >= self.grid.scroll_top && cur <= self.grid.scroll_bottom {
                    let bot = self.grid.scroll_bottom;
                    self.grid.scroll_down_region(cur, bot, n, self.viewport);
                }
            }
            // Delete Line (DL)
            b'M' => {
                let n = (params.get(0, 1) as usize).max(1);
                let cur = self.grid.cursor_row;
                if cur >= self.grid.scroll_top && cur <= self.grid.scroll_bottom {
                    let bot = self.grid.scroll_bottom;
                    self.grid.delete_line_region(cur, bot, n, self.viewport);
                }
            }
            // Erase Character (ECH)
            b'X' => {
                let n = (params.get(0, 1) as usize).max(1);
                let row_start = self.grid.row_start(self.grid.cursor_row);
                let cur = self.grid.cursor_col;
                let empty = self.grid.erase_cell();
                let end = (cur + n).min(self.grid.width);
                for col in cur..end {
                    let idx = row_start + col;
                    if idx < self.grid.cells.len() {
                        self.grid.cells[idx] = empty;
                    }
                }
                self.viewport.damage.mark_row(self.grid.cursor_row);
            }
            // Cursor Forward Tabulation (CHT)
            b'I' => {
                let n = (params.get(0, 1) as usize).max(1);
                let tab_stops = 8;
                for _ in 0..n {
                    let cur = self.grid.cursor_col;
                    let next = ((cur / tab_stops) + 1) * tab_stops;
                    self.grid.cursor_col = next.min(self.grid.width.saturating_sub(1));
                }
                self.viewport.cursor_col = self.grid.cursor_col as u16;
            }
            // Cursor Backward Tabulation (CBT)
            b'Z' => {
                let n = (params.get(0, 1) as usize).max(1);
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
            b't' => {
                let code = params.get(0, 0);
                match code {
                    14 => {
                        let resp = format!("\x1b[4;{};{}t", self.grid.height * 16, self.grid.width * 8);
                        self.write_pty_response(resp.as_bytes());
                    }
                    18 => {
                        let resp = format!("\x1b[8;{};{}t", self.grid.height, self.grid.width);
                        self.write_pty_response(resp.as_bytes());
                    }
                    _ => {}
                }
            }
            // Delete Character (DCH)
            b'P' => {
                let n = (params.get(0, 1) as usize).max(1);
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
            b'@' => {
                let n = (params.get(0, 1) as usize).max(1);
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
            b'm' if params.has_prefix_greater => {
                // xterm modifyOtherKeys: CSI > 4 ; <mode> m
                if params.get(0, 0) == 4 {
                    self.grid.modes.modify_other_keys = params.get(1, 0) as u8;
                }
            }
            b'm' => {
                if params.is_empty() {
                    self.grid.pen = Pen::DEFAULT;
                    return;
                }

                let mut i = 0;
                let mut any = false;
                while i < params.len() {
                    any = true;
                    let code = params.values[i];
                    match code {
                        0 => {
                            self.grid.pen = Pen::DEFAULT;
                            self.grid.extras.ul_color = 0;
                        }
                        1 => self.grid.pen.attr |= 1, // Bold
                        4 => {
                            if i + 1 < params.len() && params.is_subparam(i + 1) {
                                let style = params.values[i + 1];
                                match style {
                                    0 => self.grid.pen.attr &= !(2 | 0x0700),
                                    1 => self.grid.pen.attr = (self.grid.pen.attr & !0x0700) | 2,
                                    2..=5 => {
                                        self.grid.pen.attr = (self.grid.pen.attr & !0x0700) | 2 | ((style & 0x7) << 8);
                                    }
                                    _ => self.grid.pen.attr = (self.grid.pen.attr & !0x0700) | 2,
                                }
                                i += 1;
                            } else {
                                self.grid.pen.attr = (self.grid.pen.attr & !0x0700) | 2;
                            }
                        }
                        7 => self.grid.pen.attr |= 4, // Reverse video
                        22 => self.grid.pen.attr &= !1, // Normal intensity
                        24 => self.grid.pen.attr &= !(2 | 0x0700), // Not underlined
                        27 => self.grid.pen.attr &= !4, // Positive image (Reverse off)
                        58 => {
                            if let Some((color, consumed)) = parse_sgr_color(params, i) {
                                self.grid.extras.ul_color = color;
                                i += consumed;
                            }
                        }
                        59 => self.grid.extras.ul_color = 0,
                        // Standard FG
                        30..=37 => self.grid.pen.fg = crate::pen::color::ansi((code - 30) as u8),
                        39 => self.grid.pen.fg = crate::pen::color::DEFAULT_FG,
                        // Standard BG
                        40..=47 => self.grid.pen.bg = crate::pen::color::ansi((code - 40) as u8),
                        49 => self.grid.pen.bg = crate::pen::color::DEFAULT_BG,
                        // Bright FG
                        90..=97 => self.grid.pen.fg = crate::pen::color::ansi((8 + code - 90) as u8),
                        // Bright BG
                        100..=107 => self.grid.pen.bg = crate::pen::color::ansi((8 + code - 100) as u8),
                        // Truecolor or 256 color FG
                        38 => {
                            if let Some((color, consumed)) = parse_sgr_color(params, i) {
                                self.grid.pen.fg = color;
                                i += consumed;
                            }
                        }
                        // Truecolor or 256 color BG
                        48 => {
                            if let Some((color, consumed)) = parse_sgr_color(params, i) {
                                self.grid.pen.bg = color;
                                i += consumed;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if !any {
                    self.grid.pen = Pen::DEFAULT;
                }
                self.grid.pen.update_template();
                self.grid.sync_pen_flags();
            }
            // Repeat Preceding Graphic Character (REP: \x1b[Ps b)
            b'b' => {
                if let Some(ch) = self.grid.last_graphic_char {
                    let count = (params.get(0, 1).max(1) as usize).min(self.grid.width * self.grid.height);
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
                    let col = self.grid.cursor_col.min(self.grid.width.saturating_sub(1)) + 1;
                    let response = if is_private {
                        format!("\x1b[?{};{}R", self.grid.cursor_row + 1, col)
                    } else {
                        format!("\x1b[{};{}R", self.grid.cursor_row + 1, col)
                    };
                    self.write_pty_response(response.as_bytes());
                    log::trace!("Replied to CPR query from PTY fd {}: {}", self.grid.pty_master_fd, response);
                }
            }
            // Save Cursor (ANSI.SYS / SCO: \x1b[s)
            b's' if !is_private && intermediates.is_empty() => {
                self.grid.saved_cursor_pos = (self.grid.cursor_col, self.grid.cursor_row);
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
                self.grid.cursor_col = self.grid.saved_cursor_pos.0.min(self.grid.width.saturating_sub(1));
                self.grid.cursor_row = self.grid.saved_cursor_pos.1.min(self.grid.height.saturating_sub(1));
                self.viewport.cursor_col = self.grid.cursor_col as u16;
                self.viewport.cursor_row = self.grid.cursor_row as u16;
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
            b'q' if intermediates.first() == Some(&b'>') => {
                let response = b"\x1bP>|smux(0.1)\x1b\\";
                self.write_pty_response(response);
            }
            // Soft Terminal Reset (DECSTR: \x1b[!p)
            b'p' if intermediates.first() == Some(&b'!') || params.has_prefix_bang => {
                self.grid.scroll_top = 0;
                self.grid.scroll_bottom = self.grid.height.saturating_sub(1);
                // Cursor position is NOT changed by DECSTR per VT510 specification.
                self.grid.saved_cursor_pos = (0, 0);
                self.grid.saved_pen = Pen::DEFAULT;
                self.grid.pen = Pen::DEFAULT;
                self.grid.cursor_style = CursorStyle::DEFAULT;
                self.grid.modes.mouse_reporting = false;
                self.grid.g0_charset = Charset::Ascii;
                self.grid.g1_charset = Charset::Ascii;
                self.grid.active_charset = 0;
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
                b'0' => self.grid.g0_charset = Charset::DecSpecialGraphics,
                _ => self.grid.g0_charset = Charset::Ascii,
            }
            self.grid.update_fast_ascii_flag();
            return;
        }

        if intermediates.first() == Some(&b')') {
            match byte {
                b'0' => self.grid.g1_charset = Charset::DecSpecialGraphics,
                _ => self.grid.g1_charset = Charset::Ascii,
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
                self.grid.modes.cursor_key_mode = true;
            }
            // DECKPNM - Keypad Numeric Mode
            b'>' => {
                self.grid.modes.cursor_key_mode = false;
            }
            // DECSC - Save Cursor
            b'7' => {
                self.grid.saved_cursor_pos = (self.grid.cursor_col, self.grid.cursor_row);
                self.grid.saved_pen = self.grid.pen;
            }
            // DECRC - Restore Cursor
            b'8' => {
                self.grid.cursor_col = self.grid.saved_cursor_pos.0.min(self.grid.width.saturating_sub(1));
                self.grid.cursor_row = self.grid.saved_cursor_pos.1.min(self.grid.height.saturating_sub(1));
                self.grid.pen = self.grid.saved_pen;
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
        self.sync_cursor();
    }
}

pub fn parse_osc_7_path(uri: &str) -> Option<std::path::PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    // Strip optional hostname: e.g. file://localhost/home/user or file:///home/user
    let path_str = if let Some(idx) = stripped.find('/') {
        &stripped[idx..]
    } else {
        stripped
    };

    let decoded = url_decode(path_str);
    let p = std::path::PathBuf::from(decoded);
    if p.is_absolute() {
        Some(p)
    } else {
        None
    }
}

fn url_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let h1 = chars.next();
            let h2 = chars.next();
            if let (Some(c1), Some(c2)) = (h1, h2) {
                let hex = format!("{}{}", c1, c2);
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    result.push(byte as char);
                    continue;
                } else {
                    result.push('%');
                    result.push(c1);
                    result.push(c2);
                    continue;
                }
            }
        }
        result.push(ch);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use crate::parser::SmuxParser;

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

        let mut parser = SmuxParser::new();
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
        let cell = *dispatcher.grid.cell(1, 0);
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

        let mut parser = SmuxParser::new();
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

        // HPA (move to column 15 using \x1b[15`):
        parser.advance(&mut dispatcher, b"\x1b[15`");
        assert_eq!(dispatcher.grid.cursor_col, 14);

        // CNL (Cursor Next Line 3 lines down, col 0: \x1b[3E):
        parser.advance(&mut dispatcher, b"\x1b[3E");
        assert_eq!(dispatcher.grid.cursor_row, 10);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // CPL (Cursor Preceding Line 2 lines up, col 0: \x1b[2F):
        parser.advance(&mut dispatcher, b"\x1b[2F");
        assert_eq!(dispatcher.grid.cursor_row, 8);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // CHT (Cursor Forward Tabulation 2 stops from col 0 -> col 16: \x1b[2I):
        parser.advance(&mut dispatcher, b"\x1b[2I");
        assert_eq!(dispatcher.grid.cursor_col, 16);

        // CBT (Cursor Backward Tabulation 1 stop -> col 8: \x1b[1Z):
        parser.advance(&mut dispatcher, b"\x1b[1Z");
        assert_eq!(dispatcher.grid.cursor_col, 8);
    }

    #[test]
    fn test_vte_pacman_multibar_cpl_cnl_progress() {
        let mut grid = PaneGrid::new(80, 24, -1);
        let mut scrollback = Buffer::new(100, 80).unwrap();
        let mut viewport = Viewport::new(0, 0, 80, 24);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Simulate pacman multibar initial rendering:
        // Package 1
        parser.advance(&mut dispatcher, b"pkg1\r\n");
        // Package 2
        parser.advance(&mut dispatcher, b"pkg2\r\n");
        // Total bar
        parser.advance(&mut dispatcher, b"Total (0/2)\r\n");

        assert_eq!(dispatcher.grid.cursor_row, 3);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // Pacman moves up 3 lines to update pkg1 using \x1b[3F (CPL 3 lines up)
        parser.advance(&mut dispatcher, b"\x1b[3F");
        assert_eq!(dispatcher.grid.cursor_row, 0);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // Pacman clears line with \x1b[K and writes updated progress
        parser.advance(&mut dispatcher, b"\x1b[Kpkg1 [======>    ] 50%");
        let row0 = dispatcher.grid.row_cells(0);
        let text0: String = row0[..22].iter().map(|c| char::from_u32(c.codepoint).unwrap_or(' ')).collect();
        assert_eq!(text0, "pkg1 [======>    ] 50%");

        // Pacman moves down 1 line to update pkg2 using \x1b[1E (CNL 1 line down)
        parser.advance(&mut dispatcher, b"\x1b[1E");
        assert_eq!(dispatcher.grid.cursor_row, 1);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // Pacman clears line with \x1b[K and writes updated progress
        parser.advance(&mut dispatcher, b"\x1b[Kpkg2 [=========> ] 75%");
        let row1 = dispatcher.grid.row_cells(1);
        let text1: String = row1[..22].iter().map(|c| char::from_u32(c.codepoint).unwrap_or(' ')).collect();
        assert_eq!(text1, "pkg2 [=========> ] 75%");

        // Pacman moves down 1 line to update Total using \x1b[1E
        parser.advance(&mut dispatcher, b"\x1b[1E");
        assert_eq!(dispatcher.grid.cursor_row, 2);
        assert_eq!(dispatcher.grid.cursor_col, 0);
        parser.advance(&mut dispatcher, b"\x1b[KTotal (1/2) 62%");
        let row2 = dispatcher.grid.row_cells(2);
        let text2: String = row2[..15].iter().map(|c| char::from_u32(c.codepoint).unwrap_or(' ')).collect();
        assert_eq!(text2, "Total (1/2) 62%");
    }

    #[test]
    fn test_vte_dsr_and_color_queries() {
        use std::os::fd::AsRawFd;
        use rustix::pipe::pipe;
        let (pipe_r, pipe_w) = pipe().unwrap();
        let pipe_w_fd = pipe_w.as_raw_fd();

        let mut grid = PaneGrid::new(40, 20, pipe_w_fd);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Query DSR 5n (\x1b[5n)
        parser.advance(&mut dispatcher, b"\x1b[5n");

        let mut buf = [0u8; 32];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[0n");

        // Query OSC 11 (\x1b]11;?\x1b\)
        parser.advance(&mut dispatcher, b"\x1b]11;?\x1b\\");
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b]11;rgb:0000/0000/0000\x1b\\");
    }

    #[test]
    fn test_xtsave_xtrestore_bracketed_paste() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Enable + save (2004 on), disable, restore.
        parser.advance(&mut dispatcher, b"\x1b[?2004h\x1b[?2004s");
        assert!(dispatcher.grid.modes.bracketed_paste);

        parser.advance(&mut dispatcher, b"\x1b[?2004l");
        assert!(!dispatcher.grid.modes.bracketed_paste);

        parser.advance(&mut dispatcher, b"\x1b[?2004u");
        assert!(
            dispatcher.grid.modes.bracketed_paste,
            "XTRESTORE must restore the saved 2004 state"
        );
    }

    #[test]
    fn test_kitty_query_answered_only_without_params() {
        use std::os::fd::AsRawFd;
        // \x1b[?u (no params) is the kitty keyboard query -> answered.
        // \x1b[?2004u (XTRESTORE) must NOT be answered with the kitty reply.
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pipe_w_fd = pipe_w.as_raw_fd();

        let mut grid = PaneGrid::new(40, 20, pipe_w_fd);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Bare kitty query -> answered.
        parser.advance(&mut dispatcher, b"\x1b[?u");
        let mut buf = [0u8; 32];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[?0u");

        // XTRESTORE with params -> must not produce a kitty reply.
        parser.advance(&mut dispatcher, b"\x1b[?2004u");
        match rustix::io::read(&pipe_r, &mut buf) {
            Err(rustix::io::Errno::AGAIN) => {} // correct: nothing written
            Ok(n) => panic!("XTRESTORE must not be answered as a kitty query: {:?}", &buf[..n]),
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn test_vte_dec_line_drawing() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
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

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Set alternate screen, restrict margins, write some text, move cursor
        parser.advance(&mut dispatcher, b"\x1b[?1049h\x1b[2;10r\x1b[5;5HHello");
        assert!(dispatcher.grid.modes.alternate_screen);
        assert_eq!(dispatcher.grid.scroll_top, 1);
        assert_eq!(dispatcher.grid.scroll_bottom, 9);
        assert_eq!(dispatcher.grid.cells[4 * 40 + 4].codepoint, 'H' as u32);

        // Send RIS (\x1bc)
        parser.advance(&mut dispatcher, b"\x1bc");
        assert!(!dispatcher.grid.modes.alternate_screen);
        assert_eq!(dispatcher.grid.scroll_top, 0);
        assert_eq!(dispatcher.grid.scroll_bottom, 19);
        assert_eq!(dispatcher.grid.cursor_col, 0);
        assert_eq!(dispatcher.grid.cursor_row, 0);
        // Cells should be cleared
        assert_eq!(dispatcher.grid.cells[4 * 40 + 4].codepoint, 0);

        // Test DECSTR (\x1b[!p)
        parser.advance(&mut dispatcher, b"\x1b[3;8r\x1b[?1h\x1b[10;15H");
        assert_eq!(dispatcher.grid.scroll_top, 2);
        assert_eq!(dispatcher.grid.scroll_bottom, 7);
        assert_eq!(dispatcher.grid.cursor_row, 9);
        assert_eq!(dispatcher.grid.cursor_col, 14);
        assert!(dispatcher.grid.modes.cursor_key_mode);

        parser.advance(&mut dispatcher, b"\x1b[!p");
        assert_eq!(dispatcher.grid.scroll_top, 0);
        assert_eq!(dispatcher.grid.scroll_bottom, 19);
        assert!(!dispatcher.grid.modes.cursor_key_mode);
        // Cursor position must NOT be reset by DECSTR
        assert_eq!(dispatcher.grid.cursor_row, 9);
        assert_eq!(dispatcher.grid.cursor_col, 14);

        // Test ED 3 clears scrollback
        dispatcher.scrollback.append_line(&vec![TerminalCell::default(); 40]);
        assert_eq!(dispatcher.scrollback.head(), 1);
        parser.advance(&mut dispatcher, b"\x1b[3J");
        assert_eq!(dispatcher.scrollback.head(), 0);

        // Test Delete Line (DL: \x1b[M) does NOT append to scrollback even at row 0
        parser.advance(&mut dispatcher, b"\x1b[1;1H\x1b[M");
        assert_eq!(dispatcher.scrollback.head(), 0, "Delete Line must never pollute scrollback history");

        // Test DECSC (\x1b7) saves pen and DECRC (\x1b8) restores pen
        parser.advance(&mut dispatcher, b"\x1b[31m\x1b7\x1b[32m");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::ansi(2)); // Green
        parser.advance(&mut dispatcher, b"\x1b8");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::ansi(1)); // Red restored
    }

    #[test]
    fn test_alternate_screen_resize_and_restore_cleanliness() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Write in primary screen
        parser.advance(&mut dispatcher, b"PrimaryLine1\r\nPrimaryLine2");
        assert_eq!(dispatcher.grid.cells[0].codepoint, 'P' as u32);
        assert_eq!(dispatcher.grid.cells[40].codepoint, 'P' as u32);

        // 2. Switch to alternate screen (?1049h)
        parser.advance(&mut dispatcher, b"\x1b[?1049h");
        assert!(dispatcher.grid.modes.alternate_screen);
        assert_eq!(dispatcher.grid.cells[0].codepoint, 0);

        // 3. Write in alternate screen (simulate nvtop/btop)
        parser.advance(&mut dispatcher, b"NvtopGraphLine");
        assert_eq!(dispatcher.grid.cells[0].codepoint, 'N' as u32);

        // 4. Resize while in alternate screen from 40x20 to 60x30
        dispatcher.grid.resize(60, 30);
        assert_eq!(dispatcher.grid.width, 60);
        assert_eq!(dispatcher.grid.height, 30);

        // 5. Exit alternate screen (?1049l)
        parser.advance(&mut dispatcher, b"\x1b[?1049l");
        assert!(!dispatcher.grid.modes.alternate_screen);

        // 6. Verify 2D coordinate preservation without memory skew:
        // Row 0 col 0 should be 'P', row 1 col 0 should be 'P' (at index 1 * 60 = 60, NOT skewed at 40!)
        assert_eq!(dispatcher.grid.cells[0].codepoint, 'P' as u32);
        assert_eq!(dispatcher.grid.cells[60].codepoint, 'P' as u32);
        assert_eq!(dispatcher.grid.cells[11].codepoint, '1' as u32);
        assert_eq!(dispatcher.grid.cells[60 + 11].codepoint, '2' as u32);

        // 7. Verify trailing cells are completely cleared to default (no nvtop graph leftovers)
        for r in 2..30 {
            for c in 0..60 {
                assert_eq!(dispatcher.grid.cells[r * 60 + c].codepoint, 0, "Row {} col {} should be clean default", r, c);
            }
        }
    }

    #[test]
    fn test_vte_wide_char_overwrite() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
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

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Set TrueColor BG (e.g. #27272E) and reverse video
        parser.advance(&mut dispatcher, b"\x1b[7;48;2;39;39;46m");
        assert_eq!(dispatcher.grid.pen.attr & 4, 4);
        assert_eq!(dispatcher.grid.pen.bg, crate::pen::color::rgb(39, 39, 46));

        // 2. Erase line (EL 0) should erase with active pen bg (BCE)
        parser.advance(&mut dispatcher, b"\x1b[K");
        let erased_cell = dispatcher.grid.cells[0];
        assert_eq!(erased_cell.bg_color, crate::pen::color::rgb(39, 39, 46));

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

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Semicolon TrueColor FG (38;2;r;g;b)
        parser.advance(&mut dispatcher, b"\x1b[38;2;100;150;200m");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::rgb(100, 150, 200));

        // 2. Colon TrueColor FG with empty color space: 38:2::r:g:b (ITU T.416)
        parser.advance(&mut dispatcher, b"\x1b[38:2::10:20:30m");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::rgb(10, 20, 30));

        // 3. Colon TrueColor FG without color space: 38:2:r:g:b
        parser.advance(&mut dispatcher, b"\x1b[38:2:50:60:70m");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::rgb(50, 60, 70));

        // 4. Colon TrueColor BG: 48:2::r:g:b
        parser.advance(&mut dispatcher, b"\x1b[48:2::80:90:100m");
        assert_eq!(dispatcher.grid.pen.bg, crate::pen::color::rgb(80, 90, 100));

        // 5. Colon 256-color FG: 38:5:idx
        parser.advance(&mut dispatcher, b"\x1b[38:5:196m");
        assert_eq!(dispatcher.grid.pen.fg, crate::pen::color::indexed256(196));
    }

    #[test]
    fn test_vte_decrqm_mode_query() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pipe_w_fd = pipe_w.as_raw_fd();

        let mut grid = PaneGrid::new(40, 20, pipe_w_fd);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Query Mode 2026 (Synchronized Output) via DECRQM (\x1b[?2026$p)
        parser.advance(&mut dispatcher, b"\x1b[?2026$p");

        let mut buf = [0u8; 64];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[?2026;2$y"); // 2 = reset (supported)

        // Now enable Mode 2026 (\x1b[?2026h) and query again
        parser.advance(&mut dispatcher, b"\x1b[?2026h\x1b[?2026$p");
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[?2026;1$y"); // 1 = set (active)
    }

    #[test]
    fn test_vte_osc_7_cwd_parsing() {
        let mut grid = PaneGrid::new(40, 20, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // 1. Emit OSC 7 with hostname and URL-encoded spaces: file://myhost/home/user/my%20project
        parser.advance(&mut dispatcher, b"\x1b]7;file://myhost/home/user/my%20project\x1b\\");
        assert_eq!(dispatcher.grid.host.cwd, Some(std::path::PathBuf::from("/home/user/my project")));

        // 2. Emit OSC 7 with file:///path
        parser.advance(&mut dispatcher, b"\x1b]7;file:///var/log\x07");
        assert_eq!(dispatcher.grid.host.cwd, Some(std::path::PathBuf::from("/var/log")));
    }

    #[test]
    fn test_vte_osc_52_query_response() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let pipe_w_fd = pipe_w.as_raw_fd();

        let mut grid = PaneGrid::new(40, 20, pipe_w_fd);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Query clipboard via OSC 52 (\x1b]52;c;?\x1b\)
        parser.advance(&mut dispatcher, b"\x1b]52;c;?\x1b\\");

        let mut buf = [0u8; 64];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        // Must send empty response to avoid hanging Neovim ':registers' (Foot #2493)
        assert_eq!(&buf[..n], b"\x1b]52;c;\x1b\\");
    }

    #[test]
    fn test_vte_xtgettcap_dcs_query() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut grid = PaneGrid::new(40, 20, pipe_w.as_raw_fd());
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Query RGB (524742), Tc (5463), and unknown "foo" (666f6f)
        parser.advance(&mut dispatcher, b"\x1bP+q524742;5463;666f6f\x1b\\");

        let mut buf = [0u8; 256];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        let out = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(out.contains("\x1bP1+r524742=382f382f38\x1b\\"), "got {:?}", out);
        assert!(out.contains("\x1bP1+r5463\x1b\\"), "got {:?}", out);
        assert!(out.contains("\x1bP0+r666f6f\x1b\\"), "got {:?}", out);
    }

    #[test]
    fn test_vte_decom_origin_mode_and_right_margin_cpr() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut grid = PaneGrid::new(5, 10, pipe_w.as_raw_fd());
        let mut scrollback = Buffer::new(100, 5).unwrap();
        let mut viewport = Viewport::new(0, 0, 5, 10);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // DECSTBM rows 3..=7 (1-based: 3;7) + DECOM (?6h) + CUP 1;1H
        parser.advance(&mut dispatcher, b"\x1b[3;7r\x1b[?6h\x1b[1;1H");
        assert_eq!(dispatcher.grid.cursor_row, 2);
        assert_eq!(dispatcher.grid.cursor_col, 0);

        // CUP 99;1H must clamp to scroll_bottom (6)
        parser.advance(&mut dispatcher, b"\x1b[99;1H");
        assert_eq!(dispatcher.grid.cursor_row, 6);

        // Reset DECOM (?6l) and write 5 chars filling 5-col width, then query CPR
        parser.advance(&mut dispatcher, b"\x1b[?6l\x1b[1;1HABCDE\x1b[6n");
        let mut buf = [0u8; 64];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[1;5R");
    }

    #[test]
    fn test_vte_rep_sgr_undercurl_and_osc_8_9_133_777() {
        let mut grid = PaneGrid::new(40, 10, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 10);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // REP: 'A' followed by CSI 4 b -> "AAAAA"
        parser.advance(&mut dispatcher, b"A\x1b[4b");
        for col in 0..5 {
            assert_eq!(dispatcher.grid.cell(0, col).codepoint, 'A' as u32);
        }

        // SGR 4:3 (curly underline) + SGR 58;2;255;0;0 (red underline color)
        parser.advance(&mut dispatcher, b"\x1b[4:3;58;2;255;0;0mX\x1b[59;24m");
        let c = dispatcher.grid.cell(0, 5);
        assert_eq!((c.attr >> 8) & 0x7, 3);
        assert_ne!(c.attr & 2, 0);
        assert_eq!(dispatcher.grid.extras.ul_color, 0);

        // OSC 8, OSC 9;4, OSC 133, OSC 777
        parser.advance(&mut dispatcher, b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\");
        assert_eq!(dispatcher.grid.extras.hyperlinks, vec!["https://example.com".to_string()]);
        assert_eq!(dispatcher.grid.extras.active_hyperlink, None);

        parser.advance(&mut dispatcher, b"\x1b]9;4;1;42\x07");
        assert_eq!(dispatcher.grid.host.osc9_progress, Some((1, 42)));
        parser.advance(&mut dispatcher, b"\x1b]9;4;0\x07");
        assert_eq!(dispatcher.grid.host.osc9_progress, None);

        parser.advance(&mut dispatcher, b"\x1b]133;A\x07\x1b]133;D;0\x07");
        assert_eq!(dispatcher.grid.host.semantic_prompts.len(), 2);
        assert_eq!(dispatcher.grid.host.semantic_prompts[1].1, b'D');
        assert_eq!(dispatcher.grid.host.semantic_prompts[1].2, Some(0));

        parser.advance(&mut dispatcher, b"\x1b]777;notify;Build;Done\x07");
        assert_eq!(dispatcher.grid.host.pending_notifications, vec![("Build".into(), "Done".into())]);
    }

    #[test]
    fn test_vte_kitty_kbd_stack_and_apc_graphics_query() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut grid = PaneGrid::new(40, 20, pipe_w.as_raw_fd());
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 20);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Push Kitty keyboard flags 1, OR 2 (=3), query (?u), pop (<1), query (?u)
        parser.advance(&mut dispatcher, b"\x1b[>1u\x1b[=2;2u\x1b[?u");
        let mut buf = [0u8; 128];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[?3u");

        parser.advance(&mut dispatcher, b"\x1b[<1u\x1b[?u");
        let n2 = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n2], b"\x1b[?0u");

        // Kitty Graphics query (a=q, i=31)
        parser.advance(&mut dispatcher, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
        let n3 = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n3], b"\x1b_Gi=31;OK\x1b\\");
    }

    #[test]
    fn test_vte_mode_2048_2031_996n_osc22_and_modify_other_keys() {
        let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        let mut grid = PaneGrid::new(80, 24, pipe_w.as_raw_fd());
        let mut scrollback = Buffer::new(100, 80).unwrap();
        let mut viewport = Viewport::new(0, 0, 80, 24);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Mode 2048 enable + resize notification
        parser.advance(&mut dispatcher, b"\x1b[?2048h");
        let mut buf = [0u8; 128];
        let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b[48;24;80;0;0t");

        dispatcher.grid.resize(100, 30);
        let n2 = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n2], b"\x1b[48;30;100;0;0t");

        // Color scheme query (dark -> 1, light -> 2)
        parser.advance(&mut dispatcher, b"\x1b[?996n");
        let n3 = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n3], b"\x1b[?997;1n");

        dispatcher.grid.host.is_light_theme = true;
        parser.advance(&mut dispatcher, b"\x1b[?996n");
        let n4 = rustix::io::read(&pipe_r, &mut buf).unwrap();
        assert_eq!(&buf[..n4], b"\x1b[?997;2n");

        // OSC 22 pointer shape & modifyOtherKeys (must not alter Pen)
        parser.advance(&mut dispatcher, b"\x1b]22;pointer\x1b\\\x1b[>4;2m");
        assert_eq!(dispatcher.grid.host.pointer_shape.as_deref(), Some("pointer"));
        assert_eq!(dispatcher.grid.host.pending_pointer_shape.as_deref(), Some("pointer"));
        assert_eq!(dispatcher.grid.modes.modify_other_keys, 2);
        assert_eq!(dispatcher.grid.pen, Pen::DEFAULT);
    }

    #[test]
    fn test_vte_sixel_dcs_and_mode_2027_grapheme_clustering() {
        let mut grid = PaneGrid::new(40, 10, -1);
        let mut scrollback = Buffer::new(100, 40).unwrap();
        let mut viewport = Viewport::new(0, 0, 40, 10);
        let mut status = PaneRecordStore::new();

        let mut parser = SmuxParser::new();
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };

        // Sixel DCS
        parser.advance(&mut dispatcher, b"\x1bP0;1q\"1;1;10;10#0~-\x1b\\");
        assert_eq!(dispatcher.grid.host.pending_sixels.len(), 1);
        assert!(dispatcher.grid.host.pending_sixels[0].starts_with(b"\x1bP0;1q"));

        // Mode 2027 grapheme clustering: ZWJ family/coder emoji stays in 1 cell
        parser.advance(&mut dispatcher, "\x1b[?2027h👨\u{200D}💻".as_bytes());
        assert!(dispatcher.grid.modes.grapheme_clustering);
        let c = dispatcher.grid.cell(0, 0);
        assert_ne!(c.flags & FLAG_GRAPHEME, 0);
        assert_eq!(dispatcher.grid.extras.grapheme_pool[c.codepoint as usize], "👨\u{200D}💻");
        assert_eq!(dispatcher.grid.cursor_col, 2); // Wide emoji = 2 cols, NOT 4
    }
}
