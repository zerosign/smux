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
}

pub fn parse_sgr_mouse(buf: &[u8]) -> Option<(MouseEvent, usize)> {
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

    Some((MouseEvent { kind, col, row }, cursor))
}

fn parse_next_u16(buf: &[u8], cursor: &mut usize) -> Option<u16> {
    let mut val: u16 = 0;
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add((buf[*cursor] - b'0') as u16)?;
        *cursor += 1;
    }
    if *cursor == start {
        None
    } else {
        Some(val)
    }
}

pub fn virtualize_mouse_for_pane(
    event: &MouseEvent,
    pane_x: u16,
    pane_y: u16,
    pane_w: u16,
    pane_h: u16,
) -> Option<String> {
    if event.col > pane_x
        && event.col <= pane_x + pane_w
        && event.row > pane_y
        && event.row <= pane_y + pane_h
    {
        let child_x = event.col - pane_x;
        let child_y = event.row - pane_y;
        let trailer = match event.kind {
            MouseEventKind::Release(_) => 'm',
            _ => 'M',
        };
        let btn_code = match event.kind {
            MouseEventKind::Press(b) | MouseEventKind::Release(b) => match b {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                MouseButton::Release => 3,
                MouseButton::WheelUp => 64,
                MouseButton::WheelDown => 65,
                MouseButton::Other(c) => c,
            },
            MouseEventKind::Drag(b) => {
                let base = match b {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    MouseButton::Release => 3,
                    MouseButton::WheelUp => 64,
                    MouseButton::WheelDown => 65,
                    MouseButton::Other(c) => c,
                };
                base + 32
            }
            MouseEventKind::Move => 35,
        };
        Some(format!("\x1b[<{};{};{}{}", btn_code, child_x, child_y, trailer))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sgr_mouse_parser() {
        let input = b"\x1b[<0;20;10M";
        let (evt, consumed) = parse_sgr_mouse(input).unwrap();
        assert_eq!(consumed, 11);
        assert_eq!(evt.col, 20);
        assert_eq!(evt.row, 10);
        assert_eq!(evt.kind, MouseEventKind::Press(MouseButton::Left));

        let virt = virtualize_mouse_for_pane(&evt, 10, 5, 40, 20).unwrap();
        assert_eq!(virt, "\x1b[<0;10;5M");

        // Test WheelUp virtualization
        let wheel_input = b"\x1b[<64;20;10M";
        let (wheel_evt, _) = parse_sgr_mouse(wheel_input).unwrap();
        assert_eq!(wheel_evt.kind, MouseEventKind::Press(MouseButton::WheelUp));
        let wheel_virt = virtualize_mouse_for_pane(&wheel_evt, 10, 5, 40, 20).unwrap();
        assert_eq!(wheel_virt, "\x1b[<64;10;5M");

        // Test WheelDown virtualization
        let wheel_down_input = b"\x1b[<65;20;10M";
        let (wheel_down_evt, _) = parse_sgr_mouse(wheel_down_input).unwrap();
        assert_eq!(wheel_down_evt.kind, MouseEventKind::Press(MouseButton::WheelDown));
        let wheel_down_virt = virtualize_mouse_for_pane(&wheel_down_evt, 10, 5, 40, 20).unwrap();
        assert_eq!(wheel_down_virt, "\x1b[<65;10;5M");
    }
}
