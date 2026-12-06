use std::collections::HashMap;
use std::simd::cmp::SimdPartialEq;
use std::simd::{Simd, u8x16, u8x32};

use crate::geom::{cells};
use crate::cell::{FLAG_GRAPHEME, FLAG_HYPERLINK, FLAG_UL_COLOR, FLAG_WIDE_SPACER, TerminalCell};
use crate::damage::DamageTracker;
use crate::sink::FrameScope;

/// Optional per-screen sidecar metadata for `SGR 58`, `OSC 8`, and `Mode 2027` graphemes.
/// Keeping this out of `TerminalCell` preserves its 16-byte cache-line layout.
pub struct RenderExtras<'a> {
    pub ul_colors: &'a HashMap<(usize, usize), u32>,
    pub links: &'a HashMap<(usize, usize), &'a str>,
    pub graphemes: &'a [String],
}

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

#[inline]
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

#[inline]
fn find_next_diff_col(
    front_row: &[TerminalCell],
    back_row: &[TerminalCell],
    start_col: usize,
) -> usize {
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
#[inline]
fn should_bridge_unchanged_gap(
    front_row: &[TerminalCell],
    back_row: &[TerminalCell],
    col: usize,
) -> bool {
    let limit = (col + JUMP_COST_THRESHOLD + 1).min(front_row.len());
    for probe in col..limit {
        if (front_row[probe].flags & FLAG_WIDE_SPACER) != 0 {
            return false;
        }
        if front_row[probe] != back_row[probe] {
            return true;
        }
    }
    false
}

/// Pure function for differential screen scanning with `std::simd` and Jump Cost Threshold.
/// Scans front vs back row cells and emits minimal escape sequences into `FrameScope`.
pub fn diff_and_render_rows(
    front: &[TerminalCell],
    back: &mut [TerminalCell],
    damage: &DamageTracker,
    cols: usize,
    frame: &mut FrameScope,
) {
    diff_and_render_rows_with_extras(front, back, damage, cols, frame, None);
}

#[inline]
fn emit_ul_color(ul: u32, buf: &mut crate::sink::FrameBuffer) {
    // Byte-direct emission (no `format!` heap allocation on the render path).
    if let Some((r, g, b)) = crate::pen::color::unpack_rgb(ul) {
        buf.write_sgr58_rgb(r, g, b);
    } else if matches!(
        crate::pen::color::tag(ul),
        crate::pen::color::TAG_256 | crate::pen::color::TAG_ANSI
    ) {
        buf.write_sgr58_indexed(crate::pen::color::index(ul));
    }
}

pub fn diff_and_render_rows_with_extras(
    front: &[TerminalCell],
    back: &mut [TerminalCell],
    damage: &DamageTracker,
    cols: usize,
    frame: &mut FrameScope,
    extras: Option<&RenderExtras<'_>>,
) {
    let mut active_ul_color: u32 = 0;
    let mut active_link: Option<&str> = None;

    for row in damage {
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
            frame
                .cursor
                .move_to(crate::bsp::Pos::new(cells(col), cells(row)), frame.buf);

            let run_start = col;
            while col < cols {
                if front_row[col] == back_row[col]
                    && !should_bridge_unchanged_gap(front_row, back_row, col)
                {
                    break;
                }
                let cell_flags = front_row[col].flags;
                if front_row[col].width == 0 && (cell_flags & FLAG_WIDE_SPACER) != 0 {
                    // Wide character spacer: do not emit anything to host terminal
                    back_row[col] = front_row[col];
                    col += 1;
                    continue;
                }
                let fg = front_row[col].fg_color;
                let bg = front_row[col].bg_color;
                let attr = front_row[col].attr;
                if !frame.pen.matches(fg, bg, attr) {
                    frame.pen.sync(fg, bg, attr, frame.buf);
                    if active_ul_color != 0 {
                        // SGR 0 inside Pen::sync resets underline color too
                        active_ul_color = 0;
                    }
                }

                // Sidecar SGR 58 underline color & OSC 8 hyperlink (only when flag bit is set)
                if (cell_flags & (FLAG_UL_COLOR | FLAG_HYPERLINK)) != 0 {
                    if let Some(ex) = extras {
                        let target_ul = if (cell_flags & FLAG_UL_COLOR) != 0 {
                            ex.ul_colors.get(&(row, col)).copied().unwrap_or(0)
                        } else {
                            0
                        };
                        if target_ul != active_ul_color {
                            if target_ul == 0 {
                                frame.buf.write_str("\x1b[59m");
                            } else {
                                emit_ul_color(target_ul, frame.buf);
                            }
                            active_ul_color = target_ul;
                        }
                        let target_link = if (cell_flags & FLAG_HYPERLINK) != 0 {
                            ex.links.get(&(row, col)).copied()
                        } else {
                            None
                        };
                        if target_link != active_link {
                            if let Some(url) = target_link {
                                frame.buf.write_str("\x1b]8;;");
                                frame.buf.write_str(url);
                                frame.buf.write_str("\x1b\\");
                            } else {
                                frame.buf.write_str("\x1b]8;;\x1b\\");
                            }
                            active_link = target_link;
                        }
                    }
                } else {
                    if active_ul_color != 0 {
                        frame.buf.write_str("\x1b[59m");
                        active_ul_color = 0;
                    }
                    if active_link.is_some() {
                        frame.buf.write_str("\x1b]8;;\x1b\\");
                        active_link = None;
                    }
                }

                let cp = front_row[col].codepoint;
                // Space run-length coalescing via ECH + CUF (\x1b[nX\x1b[nC) for >= 10 blanks
                if (cp == 0 || cp == 32)
                    && (cell_flags & (FLAG_UL_COLOR | FLAG_HYPERLINK | FLAG_GRAPHEME)) == 0
                {
                    let mut blank_end = col + 1;
                    while blank_end < cols {
                        let c = &front_row[blank_end];
                        if (c.codepoint != 0 && c.codepoint != 32)
                            || c.flags != 0
                            || c.bg_color != bg
                            || c.attr != attr
                            || *c == back_row[blank_end]
                        {
                            break;
                        }
                        blank_end += 1;
                    }
                    let blank_len = blank_end - col;
                    if blank_len >= 10 {
                        frame.buf.write_ech_cuf(cells(blank_len));
                        back_row[col..blank_end].copy_from_slice(&front_row[col..blank_end]);
                        col = blank_end;
                        continue;
                    }
                }
                back_row[col] = front_row[col];
                if (cell_flags & FLAG_GRAPHEME) != 0
                    && let Some(ex) = extras
                        && let Some(cluster) = ex.graphemes.get(cp as usize) {
                            frame.buf.write_str(cluster);
                            col += 1;
                            continue;
                        }
                // Direct ASCII fast-path: bypass char validation and utf8 encoding for standard 7-bit characters
                if cp.wrapping_sub(32) <= (126 - 32) {
                    // Guarded range is 32..=126; the mask keeps the byte
                    // conversion total rather than relying on that range.
                    frame.buf.push((cp & 0xFF) as u8);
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
            frame.cursor.advance(cells(run_len));
        }
    }

    if active_ul_color != 0 {
        frame.buf.write_str("\x1b[59m");
    }
    if active_link.is_some() {
        frame.buf.write_str("\x1b]8;;\x1b\\");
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
        assert!(
            out.contains("A  B"),
            "Expected bridged output 'A  B', got {:?}",
            out
        );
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
        scope.finish(crate::bsp::Pos::ZERO, crate::cursor::CursorStyle::DEFAULT);

        let out = String::from_utf8_lossy(buf.as_bytes());
        assert!(
            out.contains("\x1b[?2026h"),
            "Expected sync start when cells changed"
        );
        assert!(
            out.contains("\x1b[25X\x1b[25C"),
            "Expected ECH+CUF, got {:?}",
            out
        );
        assert!(
            out.contains("\x1b[?2026l"),
            "Expected sync end when cells changed"
        );

        // Second pass with zero cell changes: lazy sync must omit 2026h/2026l
        let mut buf2 = FrameBuffer::new();
        let mut scope2 = FrameScope::begin(&mut buf2, &mut cursor, &mut pen);
        diff_and_render_rows(&front, &mut back, &damage, cols, &mut scope2);
        scope2.finish(crate::bsp::Pos::ZERO, crate::cursor::CursorStyle::DEFAULT);
        let out2 = String::from_utf8_lossy(buf2.as_bytes());
        assert!(
            !out2.contains("\x1b[?2026h"),
            "Did not expect 2026h on no-op frame: {:?}",
            out2
        );
        assert!(
            !out2.contains("\x1b[?2026l"),
            "Did not expect 2026l on no-op frame: {:?}",
            out2
        );
    }

    #[test]
    fn test_simd_emits_sgr58_osc8_and_graphemes() {
        let cols = 10;
        let mut front = vec![TerminalCell::SPACE; cols];
        let mut back = vec![TerminalCell::SPACE; cols];

        let mut c0 = TerminalCell::new('A', 0xFFFFFFFF, 0x00000000);
        c0.attr = crate::pen::attr::underline_with_style(3); // curly underline
        c0.flags = FLAG_UL_COLOR | FLAG_HYPERLINK;
        front[0] = c0;

        let mut c1 = TerminalCell::default();
        c1.codepoint = 0;
        c1.width = 2;
        c1.flags = FLAG_GRAPHEME;
        front[1] = c1;

        let mut ul_colors = HashMap::new();
        ul_colors.insert((0, 0), crate::pen::color::rgb(255, 0, 0));
        let mut links = HashMap::new();
        links.insert((0, 0), "https://example.com");
        let graphemes = vec!["👨‍💻".to_string()];

        let extras = RenderExtras {
            ul_colors: &ul_colors,
            links: &links,
            graphemes: &graphemes,
        };

        let mut damage = DamageTracker::new();
        damage.mark_row(0);
        let mut buf = FrameBuffer::new();
        let mut cursor = PhysicalCursor::UNKNOWN;
        let mut pen = Pen::DEFAULT;
        let mut scope = FrameScope::begin(&mut buf, &mut cursor, &mut pen);

        diff_and_render_rows_with_extras(
            &front,
            &mut back,
            &damage,
            cols,
            &mut scope,
            Some(&extras),
        );
        scope.finish(crate::bsp::Pos::ZERO, crate::cursor::CursorStyle::DEFAULT);

        let out = String::from_utf8_lossy(buf.as_bytes());
        assert!(
            out.contains("\x1b[4:3m"),
            "Expected curly underline, got {:?}",
            out
        );
        assert!(
            out.contains("\x1b[58;2;255;0;0m"),
            "Expected SGR 58 red, got {:?}",
            out
        );
        assert!(
            out.contains("\x1b]8;;https://example.com\x1b\\"),
            "Expected OSC 8 open, got {:?}",
            out
        );
        assert!(
            out.contains("👨‍💻"),
            "Expected grapheme cluster, got {:?}",
            out
        );
        assert!(
            out.contains("\x1b[0m\x1b]8;;\x1b\\"),
            "Expected SGR 0 + OSC 8 close, got {:?}",
            out
        );
    }
}
