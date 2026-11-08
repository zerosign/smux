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
        let row_end = row_start + cols;
        if row_end > front.len() || row_end > back.len() {
            continue;
        }

        // 1. Vectorized whole-row comparison (SIMD / memcmp)
        // If the front and back rows are identical, skip all scalar cell iteration immediately
        if front[row_start..row_end] == back[row_start..row_end] {
            continue;
        }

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
                let cell_fg = front[cur_idx].fg_color;
                let cell_bg = front[cur_idx].bg_color;
                let cell_attr = front[cur_idx].attr;
                if !frame.pen.matches(cell_fg, cell_bg, cell_attr) {
                    frame.pen.sync(cell_fg, cell_bg, cell_attr, frame.buf);
                }
                let cp = front[cur_idx].codepoint;
                // Direct ASCII fast-path: bypass char validation and utf8 encoding for standard 7-bit characters
                if cp.wrapping_sub(32) <= (126 - 32) {
                    frame.buf.push(cp as u8);
                } else if cp != 0 && cp != 32 {
                    if let Some(ch) = char::from_u32(cp) {
                        let mut utf8_buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut utf8_buf);
                        frame.buf.write_str(s);
                    } else {
                        frame.buf.push(b' ');
                    }
                } else {
                    frame.buf.push(b' ');
                }
                col += 1;
            }
            let run_len = col - run_start;
            frame.cursor.advance(run_len as u16);
        }
    }
}
