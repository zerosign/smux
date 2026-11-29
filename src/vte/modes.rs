use crate::cell::TerminalCell;
use crate::compositor::Viewport;

use super::screen::{AltScreenState, CursorState, SavedPrimaryGrid, ScreenBuffer};
use super::ReplySink;

pub(super) mod mode_bits {
    pub(crate) const MOUSE_REPORTING: u32 = 1 << 0;
    pub(crate) const ALTERNATE_SCREEN: u32 = 1 << 1;
    pub(crate) const CURSOR_KEY_MODE: u32 = 1 << 2;
    pub(crate) const AUTO_WRAP: u32 = 1 << 3;
    pub(crate) const BRACKETED_PASTE: u32 = 1 << 4;
    pub(crate) const FOCUS_REPORTING: u32 = 1 << 5;
    pub(crate) const INSERT_MODE: u32 = 1 << 6;
    pub(crate) const ORIGIN_MODE: u32 = 1 << 7;
    pub(crate) const SYNC_OUTPUT: u32 = 1 << 8;
    pub(crate) const IN_BAND_RESIZE: u32 = 1 << 9;
    pub(crate) const COLOR_SCHEME_REPORTING: u32 = 1 << 10;
    pub(crate) const GRAPHEME_CLUSTERING: u32 = 1 << 11;

    pub(crate) const DEFAULT_MASK: u32 = AUTO_WRAP;
    pub(crate) const FAST_PATH_BLOCKERS: u32 = INSERT_MODE;
}

struct ModeSpec {
    dec_num: u16,
    bit: u32,
    reset_on_soft: bool,
}

const MODE_SPECS: &[ModeSpec] = &[
    ModeSpec { dec_num: 1, bit: mode_bits::CURSOR_KEY_MODE, reset_on_soft: true },
    ModeSpec { dec_num: 6, bit: mode_bits::ORIGIN_MODE, reset_on_soft: true },
    ModeSpec { dec_num: 7, bit: mode_bits::AUTO_WRAP, reset_on_soft: true },
    ModeSpec { dec_num: 47, bit: mode_bits::ALTERNATE_SCREEN, reset_on_soft: false },
    ModeSpec { dec_num: 1000, bit: mode_bits::MOUSE_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 1002, bit: mode_bits::MOUSE_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 1003, bit: mode_bits::MOUSE_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 1004, bit: mode_bits::FOCUS_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 1006, bit: mode_bits::MOUSE_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 1047, bit: mode_bits::ALTERNATE_SCREEN, reset_on_soft: false },
    ModeSpec { dec_num: 1049, bit: mode_bits::ALTERNATE_SCREEN, reset_on_soft: false },
    ModeSpec { dec_num: 2004, bit: mode_bits::BRACKETED_PASTE, reset_on_soft: true },
    ModeSpec { dec_num: 2026, bit: mode_bits::SYNC_OUTPUT, reset_on_soft: false },
    ModeSpec { dec_num: 2027, bit: mode_bits::GRAPHEME_CLUSTERING, reset_on_soft: true },
    ModeSpec { dec_num: 2031, bit: mode_bits::COLOR_SCHEME_REPORTING, reset_on_soft: true },
    ModeSpec { dec_num: 2048, bit: mode_bits::IN_BAND_RESIZE, reset_on_soft: true },
];

const fn soft_reset_mask() -> u32 {
    let mut mask = 0u32;
    let mut i = 0;
    while i < MODE_SPECS.len() {
        if MODE_SPECS[i].reset_on_soft {
            mask |= MODE_SPECS[i].bit;
        }
        i += 1;
    }
    mask
}

/// Grouped DEC / xterm / Kitty terminal mode flags and stacks for a pane.
pub struct TerminalModes {
    flags: u32,
    modify_other_keys: u8,
    /// XTSAVE (`CSI ? P s s`): last saved value per DEC private mode.
    xtsaved_dec: Vec<(u16, bool)>,
    kitty_kbd_stack: Vec<u8>,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            flags: mode_bits::DEFAULT_MASK,
            modify_other_keys: 0,
            xtsaved_dec: Vec::new(),
            kitty_kbd_stack: Vec::new(),
        }
    }
}

impl TerminalModes {
    #[inline(always)]
    pub(super) fn has(&self, bit: u32) -> bool {
        (self.flags & bit) != 0
    }

    #[inline(always)]
    pub(super) fn set_bit(&mut self, bit: u32, enable: bool) {
        if enable {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    #[inline(always)]
    pub(super) fn blocks_fast_ascii(&self) -> bool {
        (self.flags & mode_bits::FAST_PATH_BLOCKERS) != 0
    }

    #[inline(always)]
    pub(super) fn dec_mode_bit(mode: u16) -> Option<u32> {
        MODE_SPECS.iter().find(|s| s.dec_num == mode).map(|s| s.bit)
    }

    #[inline(always)]
    pub fn mouse_reporting(&self) -> bool { self.has(mode_bits::MOUSE_REPORTING) }
    #[inline(always)]
    pub fn alternate_screen(&self) -> bool { self.has(mode_bits::ALTERNATE_SCREEN) }
    #[inline(always)]
    pub fn cursor_key_mode(&self) -> bool { self.has(mode_bits::CURSOR_KEY_MODE) }
    #[inline(always)]
    pub fn bracketed_paste(&self) -> bool { self.has(mode_bits::BRACKETED_PASTE) }
    #[inline(always)]
    pub fn focus_reporting(&self) -> bool { self.has(mode_bits::FOCUS_REPORTING) }
    #[inline(always)]
    pub fn sync_output(&self) -> bool { self.has(mode_bits::SYNC_OUTPUT) }
    #[inline(always)]
    pub fn color_scheme_reporting(&self) -> bool { self.has(mode_bits::COLOR_SCHEME_REPORTING) }
    #[inline(always)]
    pub(super) fn auto_wrap(&self) -> bool { self.has(mode_bits::AUTO_WRAP) }
    #[inline(always)]
    pub(super) fn origin_mode(&self) -> bool { self.has(mode_bits::ORIGIN_MODE) }
    #[inline(always)]
    pub(super) fn in_band_resize(&self) -> bool { self.has(mode_bits::IN_BAND_RESIZE) }
    #[inline(always)]
    pub(super) fn grapheme_clustering(&self) -> bool { self.has(mode_bits::GRAPHEME_CLUSTERING) }

    #[cfg(test)]
    pub(crate) fn set_focus_reporting(&mut self, enable: bool) {
        self.set_bit(mode_bits::FOCUS_REPORTING, enable);
    }

    #[cfg(test)]
    pub(crate) fn set_bracketed_paste(&mut self, enable: bool) {
        self.set_bit(mode_bits::BRACKETED_PASTE, enable);
    }

    #[cfg(test)]
    pub(crate) fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    #[inline(always)]
    pub(super) fn set_modify_other_keys(&mut self, level: u8) {
        self.modify_other_keys = level;
    }

    pub(super) fn xtsave(&mut self, mode: u16, value: bool) {
        match self.xtsaved_dec.iter_mut().find(|(m, _)| *m == mode) {
            Some(entry) => entry.1 = value,
            None => self.xtsaved_dec.push((mode, value)),
        }
    }

    pub(super) fn xtrestore(&self, mode: u16) -> Option<bool> {
        self.xtsaved_dec.iter().rev().find(|(m, _)| *m == mode).map(|&(_, v)| v)
    }

    #[inline(always)]
    pub(super) fn kitty_query_flags(&self) -> u8 {
        self.kitty_kbd_stack.last().copied().unwrap_or(0)
    }

    pub(super) fn kitty_push(&mut self, flags: u8) {
        if self.kitty_kbd_stack.len() >= 8 {
            self.kitty_kbd_stack.remove(0);
        }
        self.kitty_kbd_stack.push(flags);
    }

    pub(super) fn kitty_pop(&mut self, count: usize) {
        let keep = self.kitty_kbd_stack.len().saturating_sub(count);
        self.kitty_kbd_stack.truncate(keep);
    }

    pub(super) fn kitty_set(&mut self, flags: u8, mode: u16) {
        let top = self.kitty_query_flags();
        let new_flags = match mode {
            2 => top | flags,
            3 => top & !flags,
            _ => flags,
        };
        if let Some(last) = self.kitty_kbd_stack.last_mut() {
            *last = new_flags;
        } else {
            self.kitty_kbd_stack.push(new_flags);
        }
    }

    /// Resets modes affected by `DECSTR` (`CSI ! p`) without touching `alternate_screen` or `xtsaved_dec`.
    pub fn reset_soft(&mut self) {
        const CLEAR_MASK: u32 = soft_reset_mask();
        self.flags = (self.flags & !CLEAR_MASK) | (mode_bits::DEFAULT_MASK & CLEAR_MASK);
        self.modify_other_keys = 0;
    }

    /// Full reset for `RIS` (`ESC c`).
    pub fn reset_hard(&mut self) {
        *self = Self::default();
    }
}

/// Short-lived borrowing handler for DEC private modes (`DECSET`/`DECRST`/`DECRQM`/`XTSAVE`)
/// and alternate screen transitions (`Mode 47/1047/1049`).
pub(super) struct ModeHandler<'a, R: ReplySink> {
    pub(super) modes: &'a mut TerminalModes,
    pub(super) screen: &'a mut ScreenBuffer,
    pub(super) cursor: &'a mut CursorState,
    pub(super) alt: &'a mut AltScreenState,
    pub(super) viewport: &'a mut Viewport,
    pub(super) reply: R,
}

impl<'a, R: ReplySink> ModeHandler<'a, R> {
    fn clear_active_screen(&mut self) {
        self.screen.cells.fill(TerminalCell::default());
        self.cursor.col = 0;
        self.cursor.row = 0;
        self.screen.reset_row_map();
        self.screen.clear_all_wide();
        self.viewport.damage.mark_all(self.screen.height);
    }

    fn enter_alt_screen(&mut self, clear_if_already_active: bool) {
        if !self.modes.alternate_screen() {
            self.screen.normalize_rows();
            self.alt.saved_primary = Some(SavedPrimaryGrid {
                cells: self.screen.cells.clone(),
                width: self.screen.width,
                height: self.screen.height,
                cursor_col: self.cursor.col,
                cursor_row: self.cursor.row,
            });
            self.modes.set_bit(mode_bits::ALTERNATE_SCREEN, true);
            self.clear_active_screen();
        } else if clear_if_already_active {
            self.clear_active_screen();
        }
    }

    fn exit_alt_screen(&mut self) {
        if !self.modes.alternate_screen() {
            return;
        }
        if let Some(primary) = self.alt.saved_primary.take() {
            let target_w = self.screen.width;
            let target_h = self.screen.height;
            self.screen.cells.fill(TerminalCell::default());
            let copy_w = primary.width.min(target_w);
            let copy_h = primary.height.min(target_h);
            for r in 0..copy_h {
                let src_start = r * primary.width;
                let dst_start = r * target_w;
                self.screen.cells[dst_start..dst_start + copy_w]
                    .copy_from_slice(&primary.cells[src_start..src_start + copy_w]);
            }
            self.cursor.col = primary.cursor_col.min(target_w.saturating_sub(1));
            self.cursor.row = primary.cursor_row.min(target_h.saturating_sub(1));
            self.viewport.cursor_col = self.cursor.col as u16;
            self.viewport.cursor_row = self.cursor.row as u16;
        }
        self.screen.reset_row_map();
        self.modes.set_bit(mode_bits::ALTERNATE_SCREEN, false);
        self.screen.clear_all_wide();
        self.viewport.damage.mark_all(self.screen.height);
    }

    pub(super) fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        match mode {
            25 => {
                self.cursor.style.visible = enable;
                return;
            }
            1049 | 1047 | 47 => {
                if enable {
                    self.enter_alt_screen(mode == 1049);
                } else {
                    self.exit_alt_screen();
                }
                return;
            }
            _ => {}
        }

        let Some(bit) = TerminalModes::dec_mode_bit(mode) else {
            return;
        };
        self.modes.set_bit(bit, enable);

        // Mode-specific side effects
        match mode {
            6 => {
                self.cursor.col = 0;
                self.cursor.row = if enable { self.screen.scroll_top } else { 0 };
            }
            2048 if enable => {
                let seq = format!("\x1b[48;{};{};0;0t", self.screen.height, self.screen.width);
                self.reply.write_reply(seq.as_bytes());
            }
            _ => {}
        }
    }
}
