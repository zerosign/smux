use std::simd::cmp::SimdPartialEq;
use std::simd::{Simd, u8x16, u8x32};

use crate::cell::TerminalCell;
use crate::damage::DamageTracker;
use crate::sink::FrameScope;

/// Minimum unchanged gap (in cells) required to justify emitting a CSI cursor
/// move (`\x1b[row;colH`, ~6-10 bytes) instead of overwriting the unchanged cells.
const JUMP_COST_THRESHOLD: usize = 6;

/// Finds the first column `>= start_col` where `front[col] != back[col]`,
/// scanning 2 `TerminalCell`s (32 bytes) per iteration with `std::simd`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn find_next_diff_col_avx2(
    front_bytes: &[u8],
    back_bytes: &[u8],
    mut col: usize,
    cols: usize,
) -> usize {
    while col + 2 <= cols {
        let byte_off = col * 16;
        let f = u8x32::from_slice(&front_bytes[byte_off..byte_off + 32]);
        let b = u8x32::from_slice(&back_bytes[byte_off..byte_off + 32]);
        let diff_mask = f.simd_ne(b).to_bitmask();
        if diff_mask != 0 {
            let first_diff_byte = diff_mask.trailing_zeros() as usize;
            return col + (first_diff_byte >> 4);
        }
        col += 2;
    }

    if col < cols {
        let byte_off = col * 16;
        let f = u8x16::from_slice(&front_bytes[byte_off..byte_off + 16]);
        let b = u8x16::from_slice(&back_bytes[byte_off..byte_off + 16]);
        if f.simd_ne(b).any() {
            return col;
        }
        col += 1;
    }

    col
}

#[inline(always)]
fn find_next_diff_col_sse2(
    front_bytes: &[u8],
    back_bytes: &[u8],
    mut col: usize,
    cols: usize,
) -> usize {
    while col < cols {
        let byte_off = col * 16;
        let f = Simd::<u8, 16>::from_slice(&front_bytes[byte_off..byte_off + 16]);
        let b = Simd::<u8, 16>::from_slice(&back_bytes[byte_off..byte_off + 16]);
        if f.simd_ne(b).any() {
            return col;
        }
        col += 1;
    }
    cols
}

#[inline(always)]
fn find_next_diff_col(front_row: &[TerminalCell], back_row: &[TerminalCell], start_col: usize) -> usize {
    let cols = front_row.len();
    let front_bytes: &[u8] = bytemuck::cast_slice(front_row);
    let back_bytes: &[u8] = bytemuck::cast_slice(back_row);

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if cols.saturating_sub(start_col) >= 2 && std::is_x86_feature_detected!("avx2") {
            // SAFETY: Guarded by `is_x86_feature_detected!("avx2")`.
            return unsafe { find_next_diff_col_avx2(front_bytes, back_bytes, start_col, cols) };
        }
    }

    find_next_diff_col_sse2(front_bytes, back_bytes, start_col, cols)
}

/// Checks if another differing cell exists within `JUMP_COST_THRESHOLD` cells
/// without crossing any wide-character spacer (`flags == 1`).
#[inline(always)]
fn should_bridge_unchanged_gap(
    front_row: &[TerminalCell],
    back_row: &[TerminalCell],
    col: usize,
) -> bool {
    let limit = (col + JUMP_COST_THRESHOLD + 1).min(front_row.len());
    for probe in col..limit {
        if front_row[probe].flags == 1 {
            return false;
        }
        if front_row[probe] != back_row[probe] {
            return true;
        }
    }
    false
}

/// Pure function for differential screen scanning with `std::simd` and Jump Cost Threshold.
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

        let front_row = &front[row_start..row_end];
        let back_row = &mut back[row_start..row_end];

        // 1. Vectorized whole-row comparison (`memcmp` over Pod byte slices)
        if bytemuck::cast_slice::<TerminalCell, u8>(front_row)
            == bytemuck::cast_slice::<TerminalCell, u8>(back_row)
        {
            continue;
        }

        let mut col = 0;
        while col < cols {
            col = find_next_diff_col(front_row, back_row, col);
            if col >= cols {
                break;
            }

            frame.ensure_sync_started();
            frame.cursor.move_to(col as u16, row as u16, frame.buf);

            let run_start = col;
            while col < cols {
                if front_row[col] == back_row[col]
                    && !should_bridge_unchanged_gap(front_row, back_row, col)
                {
                    break;
                }
                if front_row[col].width == 0 && front_row[col].flags == 1 {
                    // Wide character spacer: do not emit anything to host terminal
                    back_row[col] = front_row[col];
                    col += 1;
                    continue;
                }
                let cell_fg = front_row[col].fg_color;
                let cell_bg = front_row[col].bg_color;
                let cell_attr = front_row[col].attr;
                if !frame.pen.matches(cell_fg, cell_bg, cell_attr) {
                    frame.pen.sync(cell_fg, cell_bg, cell_attr, frame.buf);
                }
                let cp = front_row[col].codepoint;
                // Space run-length coalescing via ECH + CUF (\x1b[nX\x1b[nC) for >= 10 blanks
                if cp == 0 || cp == 32 {
                    let mut blank_end = col + 1;
                    while blank_end < cols {
                        let c = &front_row[blank_end];
                        if (c.codepoint != 0 && c.codepoint != 32)
                            || c.flags == 1
                            || c.bg_color != cell_bg
                            || c.attr != cell_attr
                            || *c == back_row[blank_end]
                        {
                            break;
                        }
                        blank_end += 1;
                    }
                    let blank_len = blank_end - col;
                    if blank_len >= 10 {
                        frame.buf.write_ech_cuf(blank_len as u16);
                        back_row[col..blank_end].copy_from_slice(&front_row[col..blank_end]);
                        col = blank_end;
                        continue;
                    }
                }
                back_row[col] = front_row[col];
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::PhysicalCursor;
    use crate::pen::Pen;
    use crate::sink::FrameBuffer;

    #[test]
    fn test_simd_find_next_diff_col_positions() {
        let cols = 17;
        let mut front = vec![TerminalCell::SPACE; cols];
        let back = vec![TerminalCell::SPACE; cols];
        assert_eq!(find_next_diff_col(&front, &back, 0), cols);

        for pos in [0, 1, 2, 3, 15, 16] {
            front.fill(TerminalCell::SPACE);
            front[pos] = TerminalCell::new('X', 0xFFFFFFFF, 0x00000000);
            assert_eq!(find_next_diff_col(&front, &back, 0), pos);
        }
    }

    #[test]
    fn test_jump_cost_threshold_coalesces_small_gaps() {
        let cols = 20;
        let mut front = vec![TerminalCell::SPACE; cols];
        let mut back = vec![TerminalCell::SPACE; cols];
        front[1] = TerminalCell::new('A', 0xFFFFFFFF, 0x00000000);
        // 2-cell unchanged gap at cols 2..4 (<= JUMP_COST_THRESHOLD), then 'B' at col 4
        front[4] = TerminalCell::new('B', 0xFFFFFFFF, 0x00000000);

        let mut damage = DamageTracker::new();
        damage.mark_row(0);

        let mut buf = FrameBuffer::new();
        let mut cursor = PhysicalCursor::UNKNOWN;
        let mut pen = Pen::DEFAULT;
        let mut scope = FrameScope::begin(&mut buf, &mut cursor, &mut pen);

        diff_and_render_rows(&front, &mut back, &damage, cols, &mut scope);
        let out = String::from_utf8_lossy(scope.buf.as_bytes());
        assert!(out.contains("A  B"), "Expected bridged output 'A  B', got {:?}", out);
        assert_eq!(front, back);
    }

    #[test]
    fn test_ech_cuf_coalescing_and_lazy_sync_framing() {
        let cols = 25;
        let front = vec![TerminalCell::SPACE; cols];
        let mut back = vec![TerminalCell::new('Z', 0xFFFFFFFF, 0x00000000); cols];

        let mut damage = DamageTracker::new();
        damage.mark_row(0);

        let mut buf = FrameBuffer::new();
        let mut cursor = PhysicalCursor::UNKNOWN;
        let mut pen = Pen::DEFAULT;
        let scope = FrameScope::begin(&mut buf, &mut cursor, &mut pen);
        let mut scope = scope;
        diff_and_render_rows(&front, &mut back, &damage, cols, &mut scope);
        scope.finish(0, 0, crate::cursor::CursorStyle::DEFAULT);

        let out = String::from_utf8_lossy(buf.as_bytes());
        assert!(out.contains("\x1b[?2026h"), "Expected sync start when cells changed");
        assert!(out.contains("\x1b[25X\x1b[25C"), "Expected ECH+CUF, got {:?}", out);
        assert!(out.contains("\x1b[?2026l"), "Expected sync end when cells changed");

        // Second pass with zero cell changes: lazy sync must omit 2026h/2026l
        let mut buf2 = FrameBuffer::new();
        let mut scope2 = FrameScope::begin(&mut buf2, &mut cursor, &mut pen);
        diff_and_render_rows(&front, &mut back, &damage, cols, &mut scope2);
        scope2.finish(0, 0, crate::cursor::CursorStyle::DEFAULT);
        let out2 = String::from_utf8_lossy(buf2.as_bytes());
        assert!(!out2.contains("\x1b[?2026h"), "Did not expect 2026h on no-op frame: {:?}", out2);
        assert!(!out2.contains("\x1b[?2026l"), "Did not expect 2026l on no-op frame: {:?}", out2);
    }
}
