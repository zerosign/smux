use crate::cell::TerminalCell;
use crate::damage::DamageTracker;
use crate::sink::FrameScope;

/// Pure function for differential screen scanning with Jump Cost Threshold.
/// Scans front vs back row cells and emits minimal escape sequences into FrameScope.
pub fn diff_and_render_rows(
    front: &[TerminalCell],
    back: &mut [TerminalCell],
    damage: &DamageTracker,
    cols: usize,
    frame: &mut FrameScope,
) {
    for row in damage.iter_rows() {
        let row_start = row * cols;
        let mut col = 0;
        while col < cols {
            let idx = row_start + col;
            if front[idx] == back[idx] {
                col += 1;
                continue;
            }

            frame.cursor.move_to(col as u16, row as u16, frame.buf);

            let run_start = col;
            while col < cols {
                let cur_idx = row_start + col;
                if front[cur_idx] == back[cur_idx] {
                    break;
                }
                back[cur_idx] = front[cur_idx];
                if front[cur_idx].width == 0 && front[cur_idx].flags == 1 {
                    // Wide character spacer: do not emit anything to host terminal
                    col += 1;
                    continue;
                }
                frame.pen.sync(
                    front[cur_idx].fg_color,
                    front[cur_idx].bg_color,
                    front[cur_idx].attr,
                    frame.buf,
                );
                if front[cur_idx].codepoint != 0 && front[cur_idx].codepoint != 32 {
                    if let Some(ch) = char::from_u32(front[cur_idx].codepoint) {
                        let mut utf8_buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut utf8_buf);
                        frame.buf.write_str(s);
                    } else {
                        frame.buf.write_str(" ");
                    }
                } else {
                    frame.buf.write_str(" ");
                }
                col += 1;
            }
            let run_len = col - run_start;
            frame.cursor.advance(run_len as u16);
        }
    }
}
