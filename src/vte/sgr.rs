use crate::cell::{FLAG_HYPERLINK, FLAG_UL_COLOR};
use crate::parser::CsiParams;
use crate::pen::Pen;

use super::extras::CellExtras;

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

pub(super) fn parse_sgr_color(params: &CsiParams, start_idx: usize) -> Option<(u32, usize)> {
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

/// Short-lived borrowing handler for SGR (`CSI ... m`) attributes and `SGR 58` underline color.
pub(super) struct SgrHandler<'a> {
    pub(super) pen: &'a mut Pen,
    pub(super) extras: &'a mut CellExtras,
}

impl<'a> SgrHandler<'a> {
    pub(super) fn apply(&mut self, params: &CsiParams) {
        if params.is_empty() {
            *self.pen = Pen::DEFAULT;
            return;
        }

        let mut i = 0;
        let mut any = false;
        while i < params.len() {
            any = true;
            let code = params.values[i];
            match code {
                0 => {
                    *self.pen = Pen::DEFAULT;
                    self.extras.ul_color = 0;
                }
                1 => self.pen.attr |= 1,
                4 => {
                    if i + 1 < params.len() && params.is_subparam(i + 1) {
                        let style = params.values[i + 1];
                        match style {
                            0 => self.pen.attr &= !(2 | 0x0700),
                            1 => self.pen.attr = (self.pen.attr & !0x0700) | 2,
                            2..=5 => {
                                self.pen.attr = (self.pen.attr & !0x0700) | 2 | ((style & 0x7) << 8);
                            }
                            _ => self.pen.attr = (self.pen.attr & !0x0700) | 2,
                        }
                        i += 1;
                    } else {
                        self.pen.attr = (self.pen.attr & !0x0700) | 2;
                    }
                }
                7 => self.pen.attr |= 4,
                22 => self.pen.attr &= !1,
                24 => self.pen.attr &= !(2 | 0x0700),
                27 => self.pen.attr &= !4,
                58 => {
                    if let Some((color, consumed)) = parse_sgr_color(params, i) {
                        self.extras.ul_color = color;
                        i += consumed;
                    }
                }
                59 => self.extras.ul_color = 0,
                30..=37 => self.pen.fg = crate::pen::color::ansi((code - 30) as u8),
                39 => self.pen.fg = crate::pen::color::DEFAULT_FG,
                40..=47 => self.pen.bg = crate::pen::color::ansi((code - 40) as u8),
                49 => self.pen.bg = crate::pen::color::DEFAULT_BG,
                90..=97 => self.pen.fg = crate::pen::color::ansi((8 + code - 90) as u8),
                100..=107 => self.pen.bg = crate::pen::color::ansi((8 + code - 100) as u8),
                38 => {
                    if let Some((color, consumed)) = parse_sgr_color(params, i) {
                        self.pen.fg = color;
                        i += consumed;
                    }
                }
                48 => {
                    if let Some((color, consumed)) = parse_sgr_color(params, i) {
                        self.pen.bg = color;
                        i += consumed;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        if !any {
            *self.pen = Pen::DEFAULT;
        }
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
}
