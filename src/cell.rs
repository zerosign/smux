use bytemuck::{Pod, Zeroable};

pub const FLAG_WIDE_SPACER: u8 = 1;
pub const FLAG_UL_COLOR: u8 = 2;
pub const FLAG_HYPERLINK: u8 = 4;
pub const FLAG_GRAPHEME: u8 = 8;

/// 16-byte cache-aligned TerminalCell.
/// Exactly 4 cells fit into a single 64-byte L1 CPU cache line.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Zeroable, Pod)]
pub struct TerminalCell {
    pub codepoint: u32,
    pub attr: u16,
    pub width: u8,
    pub flags: u8,
    pub fg_color: u32,
    pub bg_color: u32,
}

const _: () = assert!(std::mem::size_of::<TerminalCell>() == 16);
const _: () = assert!(std::mem::align_of::<TerminalCell>() == 16);

impl TerminalCell {
    pub const SENTINEL: Self = Self {
        codepoint: u32::MAX,
        attr: u16::MAX,
        width: 255,
        flags: 255,
        fg_color: u32::MAX,
        bg_color: u32::MAX,
    };

    pub const SPACE: Self = Self {
        codepoint: ' ' as u32,
        attr: 0,
        width: 1,
        flags: 0,
        fg_color: 0xFFFFFFFF,
        bg_color: 0x00000000,
    };

    pub fn new(codepoint: char, fg_color: u32, bg_color: u32) -> Self {
        Self {
            codepoint: codepoint as u32,
            attr: 0,
            width: 1,
            flags: 0,
            fg_color,
            bg_color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cell_memory_layout() {
        assert_eq!(std::mem::size_of::<TerminalCell>(), 16);
        assert_eq!(std::mem::align_of::<TerminalCell>(), 16);
    }
}
