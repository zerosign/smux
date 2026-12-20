use crate::ui::sink::FrameBuffer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Default = 0,
    Block = 1,
    Underline = 2,
    Bar = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorStyle {
    pub shape: CursorShape,
    pub deccsusr_blink: bool,
    pub mode12_blink: bool,
    pub visible: bool,
}

impl CursorStyle {
    pub const DEFAULT: Self = Self {
        shape: CursorShape::Block,
        deccsusr_blink: true,
        mode12_blink: false,
        visible: true,
    };

    pub const BLOCK: Self = Self {
        shape: CursorShape::Block,
        deccsusr_blink: false,
        mode12_blink: false,
        visible: true,
    };

    pub const HIDDEN: Self = Self {
        shape: CursorShape::Default,
        deccsusr_blink: false,
        mode12_blink: false,
        visible: false,
    };

    #[must_use]
    pub fn is_blinking(&self) -> bool {
        self.deccsusr_blink || self.mode12_blink
    }

    #[must_use]
    pub fn decscusr_code(&self) -> u8 {
        match (self.shape, self.is_blinking()) {
            (CursorShape::Block, true) => 1,
            (CursorShape::Block, false) => 2,
            (CursorShape::Underline, true) => 3,
            (CursorShape::Underline, false) => 4,
            (CursorShape::Bar, true) => 5,
            (CursorShape::Bar, false) => 6,
            (CursorShape::Default, b) => {
                if b {
                    1
                } else {
                    2
                }
            }
        }
    }
}

pub struct PhysicalCursor {
    pub col: u16,
    pub row: u16,
    pub style: CursorStyle,
    pub visible: bool,
}

impl PhysicalCursor {
    pub const UNKNOWN: Self = Self {
        col: u16::MAX,
        row: u16::MAX,
        style: CursorStyle {
            shape: CursorShape::Default,
            deccsusr_blink: false,
            mode12_blink: false,
            visible: true,
        },
        visible: true,
    };

    #[inline]
    pub fn invalidate(&mut self) {
        self.col = u16::MAX;
        self.row = u16::MAX;
    }

    #[inline]
    pub fn move_to(&mut self, pos: crate::layout::bsp::Pos, out: &mut FrameBuffer) {
        if self.col != pos.col || self.row != pos.row {
            self.col = pos.col;
            self.row = pos.row;
            out.write_cursor_move(pos.row + 1, pos.col + 1);
        }
    }

    #[inline]
    pub fn advance(&mut self, cols: u16) {
        if self.col != u16::MAX {
            self.col += cols;
        }
    }

    #[inline]
    pub fn sync_style(&mut self, target: CursorStyle, out: &mut FrameBuffer) {
        if self.visible != target.visible {
            self.visible = target.visible;
            if self.visible {
                out.write_str("\x1b[?25h");
            } else {
                out.write_str("\x1b[?25l");
            }
        }

        if self.style.shape != target.shape || self.style.is_blinking() != target.is_blinking() {
            let code = target.decscusr_code();
            out.write_fmt(format_args!("\x1b[{code} q"));
            self.style = target;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cursor_styles() {
        let block_blink = CursorStyle {
            shape: CursorShape::Block,
            deccsusr_blink: true,
            mode12_blink: false,
            visible: true,
        };
        assert_eq!(block_blink.decscusr_code(), 1);

        let bar_steady = CursorStyle {
            shape: CursorShape::Bar,
            deccsusr_blink: false,
            mode12_blink: false,
            visible: true,
        };
        assert_eq!(bar_steady.decscusr_code(), 6);
    }
}
