use crate::cell::TerminalCell;
use crate::compositor::Viewport;

use super::screen::{AltScreenState, CursorState, SavedPrimaryGrid, ScreenBuffer};
use super::write_pty_response;

/// Grouped DEC / xterm / Kitty terminal mode flags and stacks for a pane.
pub struct TerminalModes {
    pub(super) mouse_reporting: bool,
    pub(super) alternate_screen: bool,
    pub(super) cursor_key_mode: bool,
    pub(super) auto_wrap: bool,
    pub(super) bracketed_paste: bool,
    pub(super) focus_reporting: bool,
    pub(super) insert_mode: bool,
    pub(super) origin_mode: bool,
    pub(super) sync_output: bool,
    pub(super) in_band_resize: bool,
    pub(super) color_scheme_reporting: bool,
    pub(super) grapheme_clustering: bool,
    pub(super) modify_other_keys: u8,
    /// XTSAVE (`CSI ? P s s`): last saved value per DEC private mode.
    pub(super) xtsaved_dec: Vec<(u16, bool)>,
    pub(super) kitty_kbd_stack: Vec<u8>,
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

/// Short-lived borrowing handler for DEC private modes (`DECSET`/`DECRST`/`DECRQM`/`XTSAVE`)
/// and alternate screen transitions (`Mode 47/1047/1049`).
pub(super) struct ModeHandler<'a> {
    pub(super) modes: &'a mut TerminalModes,
    pub(super) screen: &'a mut ScreenBuffer,
    pub(super) cursor: &'a mut CursorState,
    pub(super) alt: &'a mut AltScreenState,
    pub(super) viewport: &'a mut Viewport,
    pub(super) pty_master_fd: i32,
}

impl<'a> ModeHandler<'a> {
    fn clear_active_screen(&mut self) {
        self.screen.cells.fill(TerminalCell::default());
        self.cursor.col = 0;
        self.cursor.row = 0;
        self.screen.reset_row_map();
        self.screen.clear_all_wide();
        self.viewport.damage.mark_all(self.screen.height);
    }

    pub(super) fn set_dec_mode(&mut self, mode: u16, enable: bool) {
        match mode {
            1 => self.modes.cursor_key_mode = enable,
            6 => {
                self.modes.origin_mode = enable;
                self.cursor.col = 0;
                self.cursor.row = if enable { self.screen.scroll_top } else { 0 };
            }
            7 => self.modes.auto_wrap = enable,
            25 => self.cursor.style.visible = enable,
            1000 | 1002 | 1003 | 1006 => self.modes.mouse_reporting = enable,
            1004 => self.modes.focus_reporting = enable,
            2004 => self.modes.bracketed_paste = enable,
            2026 => self.modes.sync_output = enable,
            2027 => self.modes.grapheme_clustering = enable,
            2031 => self.modes.color_scheme_reporting = enable,
            2048 => {
                self.modes.in_band_resize = enable;
                if enable {
                    let seq = format!("\x1b[48;{};{};0;0t", self.screen.height, self.screen.width);
                    write_pty_response(self.pty_master_fd, seq.as_bytes());
                }
            }
            1049 | 1047 | 47 => {
                if enable {
                    if !self.modes.alternate_screen {
                        self.screen.normalize_rows();
                        self.alt.saved_primary = Some(SavedPrimaryGrid {
                            cells: self.screen.cells.clone(),
                            width: self.screen.width,
                            height: self.screen.height,
                            cursor_col: self.cursor.col,
                            cursor_row: self.cursor.row,
                        });
                        self.modes.alternate_screen = true;
                        self.clear_active_screen();
                    } else if mode == 1049 {
                        self.clear_active_screen();
                    }
                } else if self.modes.alternate_screen {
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
                    self.modes.alternate_screen = false;
                    self.screen.clear_all_wide();
                    self.viewport.damage.mark_all(self.screen.height);
                }
            }
            _ => {}
        }
    }
}
