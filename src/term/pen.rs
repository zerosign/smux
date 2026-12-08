use crate::term::cell::TerminalCell;
use crate::ui::sink::FrameBuffer;

pub mod color {
    pub const DEFAULT_FG: u32 = 0x00_00_00_00;
    pub const DEFAULT_BG: u32 = 0x00_00_00_00;

    /// "Foreground = whatever the terminal's default is", spelled as the
    /// all-ones packer the compositor and every UI row writer use. `decode`
    /// maps it to `ColorKind::Default` exactly like `DEFAULT_FG`, so there is
    /// one meaning (no color emitted) and one spelling per producer — a raw
    /// `0xFFFFFFFF` at a call site is indistinguishable from "white", which is
    /// what the `RowCursor::fill` foreground is.
    pub const DEFAULT_FG_UI: u32 = u32::MAX;

    pub const TAG_MASK: u32 = 0xFF_00_00_00;
    pub const TAG_ANSI: u32 = 0x01_00_00_00;
    pub const TAG_256: u32 = 0x02_00_00_00;
    pub const TAG_RGB: u32 = 0x03_00_00_00;

    #[inline]
    #[must_use]
    pub const fn ansi(idx: u8) -> u32 {
        TAG_ANSI | (idx as u32)
    }

    #[inline]
    #[must_use]
    pub const fn indexed256(idx: u8) -> u32 {
        TAG_256 | (idx as u32)
    }

    #[inline]
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
        TAG_RGB | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    #[inline]
    #[must_use]
    pub const fn tag(c: u32) -> u32 {
        c & TAG_MASK
    }

    #[inline]
    #[must_use]
    pub const fn index(c: u32) -> u8 {
        (c & 0xFF) as u8
    }

    #[inline]
    #[must_use]
    pub const fn unpack_rgb(c: u32) -> Option<(u8, u8, u8)> {
        if (c & TAG_MASK) == TAG_RGB {
            Some((
                ((c >> 16) & 0xFF) as u8,
                ((c >> 8) & 0xFF) as u8,
                (c & 0xFF) as u8,
            ))
        } else {
            None
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ColorKind {
        Default,
        Ansi(u8),
        Indexed256(u8),
        Rgb(u8, u8, u8),
    }

    #[inline]
    #[must_use]
    pub const fn decode(c: u32) -> ColorKind {
        if c == DEFAULT_FG || c == DEFAULT_FG_UI {
            return ColorKind::Default;
        }
        match c & TAG_MASK {
            TAG_ANSI => ColorKind::Ansi((c & 0xFF) as u8),
            TAG_256 => ColorKind::Indexed256((c & 0xFF) as u8),
            TAG_RGB => ColorKind::Rgb(
                ((c >> 16) & 0xFF) as u8,
                ((c >> 8) & 0xFF) as u8,
                (c & 0xFF) as u8,
            ),
            _ if (c & 0xFF) == 0xFF => {
                // Legacy RGBA format: (r << 24) | (g << 16) | (b << 8) | 0xFF
                ColorKind::Rgb(
                    ((c >> 24) & 0xFF) as u8,
                    ((c >> 16) & 0xFF) as u8,
                    ((c >> 8) & 0xFF) as u8,
                )
            }
            _ => ColorKind::Default,
        }
    }
}

pub mod attr {
    pub const BOLD: u16 = 1 << 0;
    pub const UNDERLINE: u16 = 1 << 1;
    pub const REVERSE: u16 = 1 << 2;
    pub const UNDERLINE_STYLE_SHIFT: u16 = 8;
    pub const UNDERLINE_STYLE_MASK: u16 = 0x07 << UNDERLINE_STYLE_SHIFT;
    pub const UNDERLINE_ALL: u16 = UNDERLINE | UNDERLINE_STYLE_MASK;

    #[inline]
    #[must_use]
    pub const fn underline_with_style(style: u16) -> u16 {
        UNDERLINE | ((style & 0x7) << UNDERLINE_STYLE_SHIFT)
    }

    #[inline]
    #[must_use]
    pub const fn underline_style(attr: u16) -> u16 {
        (attr & UNDERLINE_STYLE_MASK) >> UNDERLINE_STYLE_SHIFT
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pen {
    pub fg: u32,
    pub bg: u32,
    pub attr: u16,
    ascii_template: TerminalCell,
}

impl Pen {
    pub const DEFAULT: Self = Self {
        fg: color::DEFAULT_FG,
        bg: color::DEFAULT_BG,
        attr: 0,
        ascii_template: TerminalCell {
            codepoint: 0,
            attr: 0,
            width: 1,
            flags: 0,
            fg_color: color::DEFAULT_FG,
            bg_color: color::DEFAULT_BG,
        },
    };

    #[inline]
    pub fn set_bold(&mut self, enable: bool) {
        if enable {
            self.attr |= attr::BOLD;
        } else {
            self.attr &= !attr::BOLD;
        }
    }

    #[inline]
    pub fn set_reverse(&mut self, enable: bool) {
        if enable {
            self.attr |= attr::REVERSE;
        } else {
            self.attr &= !attr::REVERSE;
        }
    }

    #[inline]
    pub fn clear_underline(&mut self) {
        self.attr &= !attr::UNDERLINE_ALL;
    }

    #[inline]
    pub fn set_underline_style(&mut self, style: u16) {
        self.attr &= !attr::UNDERLINE_STYLE_MASK;
        match style {
            0 => self.attr &= !attr::UNDERLINE,
            2..=5 => self.attr |= attr::underline_with_style(style),
            _ => self.attr |= attr::UNDERLINE,
        }
    }

    #[inline]
    pub fn update_template(&mut self) {
        self.ascii_template = TerminalCell {
            codepoint: 0,
            attr: self.attr,
            width: 1,
            flags: 0,
            fg_color: self.fg,
            bg_color: self.bg,
        };
    }

    /// Recompute the cached cell template and apply active extra flags (links, underline color).
    #[inline]
    pub fn sync_template(&mut self, extra_flags: u8) {
        self.update_template();
        self.ascii_template.flags = extra_flags;
    }

    /// Return a copy of the cached single-width cell template for fast row/ASCII stamping.
    #[inline]
    #[must_use]
    pub const fn cell_template(&self) -> TerminalCell {
        self.ascii_template
    }

    /// Build a cell from the cached template with the given codepoint and display width.
    #[inline]
    #[must_use]
    pub const fn stamp_cell(&self, codepoint: u32, width: u8) -> TerminalCell {
        let mut cell = self.ascii_template;
        cell.codepoint = codepoint;
        cell.width = width;
        cell
    }

    #[inline]
    #[must_use]
    pub fn matches(&self, fg: u32, bg: u32, attr: u16) -> bool {
        self.fg == fg && self.bg == bg && self.attr == attr
    }

    #[inline]
    pub fn update_attributes(&mut self, cell: &TerminalCell, out: &mut FrameBuffer) {
        self.sync(cell.fg_color, cell.bg_color, cell.attr, out);
    }

    #[inline]
    pub fn sync(&mut self, fg: u32, bg: u32, attr: u16, out: &mut FrameBuffer) {
        if self.fg == fg && self.bg == bg && self.attr == attr {
            return;
        }
        if self.attr != attr {
            out.write_str("\x1b[0m");
            self.attr = 0;
            self.fg = color::DEFAULT_FG;
            self.bg = color::DEFAULT_BG;
            if (attr & attr::BOLD) != 0 {
                out.write_str("\x1b[1m");
                self.attr |= attr::BOLD;
            }
            if (attr & attr::UNDERLINE) != 0 {
                match attr::underline_style(attr) {
                    2 => out.write_str("\x1b[4:2m"),
                    3 => out.write_str("\x1b[4:3m"),
                    4 => out.write_str("\x1b[4:4m"),
                    5 => out.write_str("\x1b[4:5m"),
                    _ => out.write_str("\x1b[4m"),
                }
                self.attr |= attr & attr::UNDERLINE_ALL;
            }
            if (attr & attr::REVERSE) != 0 {
                out.write_str("\x1b[7m");
                self.attr |= attr::REVERSE;
            }
        }

        if self.fg != fg {
            match color::decode(fg) {
                color::ColorKind::Default => out.write_str("\x1b[39m"),
                color::ColorKind::Ansi(idx) if idx < 8 => {
                    out.extend_from_slice(b"\x1b[3");
                    out.push(b'0' + idx);
                    out.push(b'm');
                }
                color::ColorKind::Ansi(idx) if idx < 16 => {
                    out.extend_from_slice(b"\x1b[9");
                    out.push(b'0' + (idx - 8));
                    out.push(b'm');
                }
                color::ColorKind::Ansi(_) => {}
                color::ColorKind::Indexed256(idx) => out.write_256_fg(idx),
                color::ColorKind::Rgb(r, g, b) => {
                    out.write_rgb_fg(u32::from(r), u32::from(g), u32::from(b))
                }
            }
            self.fg = fg;
        }

        if self.bg != bg {
            match color::decode(bg) {
                color::ColorKind::Default => out.write_str("\x1b[49m"),
                color::ColorKind::Ansi(idx) if idx < 8 => {
                    out.extend_from_slice(b"\x1b[4");
                    out.push(b'0' + idx);
                    out.push(b'm');
                }
                color::ColorKind::Ansi(idx) if idx < 16 => {
                    out.extend_from_slice(b"\x1b[10");
                    out.push(b'0' + (idx - 8));
                    out.push(b'm');
                }
                color::ColorKind::Ansi(_) => {}
                color::ColorKind::Indexed256(idx) => out.write_256_bg(idx),
                color::ColorKind::Rgb(r, g, b) => {
                    out.write_rgb_bg(u32::from(r), u32::from(g), u32::from(b))
                }
            }
            self.bg = bg;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ansi_and_truecolor_emission() {
        let mut pen = Pen::DEFAULT;
        let mut out = FrameBuffer::new();

        // ANSI red FG (1) -> \x1b[31m
        pen.sync(color::ansi(1), color::DEFAULT_BG, 0, &mut out);
        assert_eq!(std::str::from_utf8(out.as_slice()).unwrap(), "\x1b[31m");
        out.clear();

        // ANSI bright green FG (10) -> \x1b[92m
        pen.sync(color::ansi(10), color::DEFAULT_BG, 0, &mut out);
        assert_eq!(std::str::from_utf8(out.as_slice()).unwrap(), "\x1b[92m");
        out.clear();

        // ANSI blue BG (4) -> \x1b[44m
        pen.sync(color::ansi(10), color::ansi(4), 0, &mut out);
        assert_eq!(std::str::from_utf8(out.as_slice()).unwrap(), "\x1b[44m");
        out.clear();

        // ANSI bright black BG (8) -> \x1b[100m
        pen.sync(color::ansi(10), color::ansi(8), 0, &mut out);
        assert_eq!(std::str::from_utf8(out.as_slice()).unwrap(), "\x1b[100m");
        out.clear();

        // 256 color FG (196) -> \x1b[38;5;196m
        pen.sync(color::indexed256(196), color::ansi(8), 0, &mut out);
        assert_eq!(
            std::str::from_utf8(out.as_slice()).unwrap(),
            "\x1b[38;5;196m"
        );
        out.clear();

        // 24-bit TrueColor FG and BG -> \x1b[38;2;...m\x1b[48;2;...m
        pen.sync(color::rgb(10, 20, 30), color::rgb(40, 50, 60), 0, &mut out);
        assert_eq!(
            std::str::from_utf8(out.as_slice()).unwrap(),
            "\x1b[38;2;10;20;30m\x1b[48;2;40;50;60m"
        );
        out.clear();

        // Reset to default
        pen.sync(color::DEFAULT_FG, color::DEFAULT_BG, 0, &mut out);
        assert_eq!(
            std::str::from_utf8(out.as_slice()).unwrap(),
            "\x1b[39m\x1b[49m"
        );
    }
}
