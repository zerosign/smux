use crate::cell::TerminalCell;
use crate::sink::FrameBuffer;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pen {
    pub fg: u32,
    pub bg: u32,
    pub attr: u16,
}

impl Pen {
    pub const DEFAULT: Self = Self {
        fg: 0xFFFFFFFF,
        bg: 0x00000000,
        attr: 0,
    };

    #[inline(always)]
    pub fn update_attributes(&mut self, cell: &TerminalCell, out: &mut FrameBuffer) {
        self.sync(cell.fg_color, cell.bg_color, cell.attr, out);
    }

    #[inline(always)]
    pub fn sync(&mut self, fg: u32, bg: u32, attr: u16, out: &mut FrameBuffer) {
        if self.attr != attr {
            out.write_str("\x1b[0m");
            self.attr = 0;
            self.fg = 0xFFFFFFFF;
            self.bg = 0x00000000;
            if (attr & 1) != 0 {
                out.write_str("\x1b[1m");
                self.attr |= 1;
            }
            if (attr & 2) != 0 {
                out.write_str("\x1b[4m");
                self.attr |= 2;
            }
            if (attr & 4) != 0 {
                out.write_str("\x1b[7m");
                self.attr |= 4;
            }
        }

        if self.fg != fg {
            if fg == 0xFFFFFFFF || fg == 0 {
                out.write_str("\x1b[39m");
            } else {
                let r = (fg >> 24) & 0xFF;
                let g = (fg >> 16) & 0xFF;
                let b = (fg >> 8) & 0xFF;
                out.write_rgb_fg(r, g, b);
            }
            self.fg = fg;
        }

        if self.bg != bg {
            if bg == 0x00000000 {
                out.write_str("\x1b[49m");
            } else {
                let r = (bg >> 24) & 0xFF;
                let g = (bg >> 16) & 0xFF;
                let b = (bg >> 8) & 0xFF;
                out.write_rgb_bg(r, g, b);
            }
            self.bg = bg;
        }
    }
}
