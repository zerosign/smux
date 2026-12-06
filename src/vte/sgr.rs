use crate::layout::geom::param;
use crate::parser::CsiParams;
use crate::term::pen::Pen;

use super::extras::CellExtras;

#[inline]
#[must_use]
pub fn xterm_256_to_rgb(idx: u8) -> u32 {
    if idx < 16 {
        const ANSI16: [u32; 16] = [
            0x00_00_00_FF,
            0xCC_00_00_FF,
            0x4E_9A_06_FF,
            0xC4_A0_00_FF,
            0x34_65_A4_FF,
            0x75_50_7B_FF,
            0x06_98_9A_FF,
            0xD3_D7_CF_FF,
            0x55_57_53_FF,
            0xEF_29_29_FF,
            0x8A_E2_34_FF,
            0xFC_E9_4F_FF,
            0x72_9F_CF_FF,
            0xAD_7F_A8_FF,
            0x34_E2_E2_FF,
            0xEE_EE_EC_FF,
        ];
        return ANSI16[idx as usize];
    }
    if idx < 232 {
        let i = idx - 16;
        let r = (i / 36) % 6;
        let g = (i / 6) % 6;
        let b = i % 6;
        let conv = |v: u8| if v == 0 { 0 } else { 55 + u32::from(v) * 40 };
        return (conv(r) << 24) | (conv(g) << 16) | (conv(b) << 8) | 0xFF;
    }
    let gray = 8 + u32::from(idx - 232) * 10;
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
                let r = param(params.values[start_idx + 3]);
                let g = param(params.values[start_idx + 4]);
                let b = param(params.values[start_idx + 5]);
                return Some((crate::term::pen::color::rgb(r, g, b), 5));
            } else if start_idx + 4 < params.len() && params.is_subparam(start_idx + 2) {
                let r = param(params.values[start_idx + 2]);
                let g = param(params.values[start_idx + 3]);
                let b = param(params.values[start_idx + 4]);
                return Some((crate::term::pen::color::rgb(r, g, b), 4));
            }
        }
        if start_idx + 4 < params.len() {
            let r = param(params.values[start_idx + 2]);
            let g = param(params.values[start_idx + 3]);
            let b = param(params.values[start_idx + 4]);
            return Some((crate::term::pen::color::rgb(r, g, b), 4));
        }
    } else if mode == 5 && start_idx + 2 < params.len() {
        let idx = param(params.values[start_idx + 2]);
        return Some((crate::term::pen::color::indexed256(idx), 2));
    }
    None
}

/// Short-lived borrowing handler for SGR (`CSI ... m`) attributes and `SGR 58` underline color.
pub(super) struct SgrHandler<'a> {
    pub(super) pen: &'a mut Pen,
    pub(super) extras: &'a mut CellExtras,
}

impl SgrHandler<'_> {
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
                    self.extras.set_ul_color(0);
                }
                1 => self.pen.set_bold(true),
                4 => {
                    let style = if i + 1 < params.len() && params.is_subparam(i + 1) {
                        i += 1;
                        params.values[i]
                    } else {
                        1
                    };
                    self.pen.set_underline_style(style);
                }
                7 => self.pen.set_reverse(true),
                22 => self.pen.set_bold(false),
                24 => self.pen.clear_underline(),
                27 => self.pen.set_reverse(false),
                58 => {
                    if let Some((color, consumed)) = parse_sgr_color(params, i) {
                        self.extras.set_ul_color(color);
                        i += consumed;
                    }
                }
                59 => self.extras.set_ul_color(0),
                30..=37 => self.pen.fg = crate::term::pen::color::ansi(param(code - 30)),
                39 => self.pen.fg = crate::term::pen::color::DEFAULT_FG,
                40..=47 => self.pen.bg = crate::term::pen::color::ansi(param(code - 40)),
                49 => self.pen.bg = crate::term::pen::color::DEFAULT_BG,
                90..=97 => self.pen.fg = crate::term::pen::color::ansi(param(8 + code - 90)),
                100..=107 => self.pen.bg = crate::term::pen::color::ansi(param(8 + code - 100)),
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
        self.pen.ascii_template.flags = self.extras.pen_flags();
    }
}
