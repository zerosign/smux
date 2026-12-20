use crate::layout::bsp::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Release,
    WheelUp,
    WheelDown,
    Other(u16),
}

impl MouseButton {
    #[inline]
    #[must_use]
    pub const fn sgr_code(self) -> u16 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
            Self::Release => 3,
            Self::WheelUp => 64,
            Self::WheelDown => 65,
            Self::Other(c) => c,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    Press(MouseButton),
    Release(MouseButton),
    Drag(MouseButton),
    Move,
}

#[derive(Debug, Clone, Copy)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub col: u16,
    pub row: u16,
    pub shift: bool,
}

impl MouseEvent {
    /// Returns 0-based `(col, row)` screen coordinates clamped at zero.
    #[inline]
    #[must_use]
    pub const fn zero_based(self) -> (u16, u16) {
        (self.col.saturating_sub(1), self.row.saturating_sub(1))
    }
}

#[cfg(feature = "mouse")]
#[must_use]
pub fn parse_sgr(buf: &[u8]) -> Option<(MouseEvent, usize)> {
    if buf.len() < 6 || !buf.starts_with(b"\x1b[<") {
        return None;
    }

    let mut cursor = 3;
    let btn_code = parse_next_u16(buf, &mut cursor)?;
    if cursor >= buf.len() || buf[cursor] != b';' {
        return None;
    }
    cursor += 1;

    let col = parse_next_u16(buf, &mut cursor)?;
    if cursor >= buf.len() || buf[cursor] != b';' {
        return None;
    }
    cursor += 1;

    let row = parse_next_u16(buf, &mut cursor)?;
    if cursor >= buf.len() {
        return None;
    }

    let trailer = buf[cursor];
    cursor += 1;

    let is_release = trailer == b'm';
    let is_press = trailer == b'M';
    if !is_release && !is_press {
        return None;
    }

    let shift = (btn_code & 4) != 0;
    let is_drag = (btn_code & 32) != 0;
    let base_btn = btn_code & 0b1100_0011;

    let button = match base_btn {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        3 => MouseButton::Release,
        64 => MouseButton::WheelUp,
        65 => MouseButton::WheelDown,
        other => MouseButton::Other(other),
    };

    let kind = if is_release {
        MouseEventKind::Release(button)
    } else if is_drag {
        MouseEventKind::Drag(button)
    } else {
        MouseEventKind::Press(button)
    };

    Some((
        MouseEvent {
            kind,
            col,
            row,
            shift,
        },
        cursor,
    ))
}

#[cfg(feature = "mouse")]
fn parse_next_u16(buf: &[u8], cursor: &mut usize) -> Option<u16> {
    let mut val: u16 = 0;
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor].is_ascii_digit() {
        val = val
            .checked_mul(10)?
            .checked_add(u16::from(buf[*cursor] - b'0'))?;
        *cursor += 1;
    }
    if *cursor == start { None } else { Some(val) }
}

#[must_use]
pub fn virtualize_mouse_for_pane(event: &MouseEvent, pane_rect: Rect) -> Option<String> {
    let local = pane_rect.to_1based_local(event.col, event.row)?;
    let trailer = match event.kind {
        MouseEventKind::Release(_) => 'm',
        _ => 'M',
    };
    let btn_code = match event.kind {
        MouseEventKind::Press(b) | MouseEventKind::Release(b) => b.sgr_code(),
        MouseEventKind::Drag(b) => b.sgr_code() + 32,
        MouseEventKind::Move => 35,
    };
    Some(format!(
        "\x1b[<{};{};{}{}",
        btn_code, local.col, local.row, trailer
    ))
}

#[cfg(not(feature = "mouse"))]
#[inline]
#[must_use]
pub const fn parse_sgr(_: &[u8]) -> Option<(MouseEvent, usize)> {
    None
}

#[cfg(all(test, feature = "mouse"))]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::left_press(
        b"\x1b[<0;20;10M",
        MouseEventKind::Press(MouseButton::Left),
        false,
        "\x1b[<0;10;5M"
    )]
    #[case::wheel_up(
        b"\x1b[<64;20;10M",
        MouseEventKind::Press(MouseButton::WheelUp),
        false,
        "\x1b[<64;10;5M"
    )]
    #[case::wheel_down(
        b"\x1b[<65;20;10M",
        MouseEventKind::Press(MouseButton::WheelDown),
        false,
        "\x1b[<65;10;5M"
    )]
    #[case::shift_left_press(b"\x1b[<4;20;10M", MouseEventKind::Press(MouseButton::Left), true)]
    fn test_sgr_mouse_parser(
        #[case] input: &[u8],
        #[case] expected_kind: MouseEventKind,
        #[case] expected_shift: bool,
        #[case(opt)] expected_virt: Option<&str>,
    ) {
        let (evt, consumed) = parse_sgr(input).unwrap();
        assert_eq!(consumed, input.len());
        assert_eq!(evt.col, 20);
        assert_eq!(evt.row, 10);
        assert_eq!(evt.kind, expected_kind);
        assert_eq!(evt.shift, expected_shift);
        if let Some(expected_virt) = expected_virt {
            let virt = virtualize_mouse_for_pane(&evt, Rect::new(10, 5, 40, 20)).unwrap();
            assert_eq!(virt, expected_virt);
        }
    }
}
