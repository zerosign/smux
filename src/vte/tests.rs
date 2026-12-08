use super::sgr::xterm_256_to_rgb;
use super::*;
use crate::ui::compositor::Viewport;
use crate::layout::bsp::{CellPx, GridPos, GridSize};
use crate::parser::SmuxParser;
use std::os::fd::AsRawFd;

#[test]
fn test_xterm_256_colors() {
    assert_eq!(xterm_256_to_rgb(0), 0x0000_00FF);
    assert_eq!(xterm_256_to_rgb(1), 0xCC00_00FF);
    assert_eq!(xterm_256_to_rgb(15), 0xEEEE_ECFF);
    // Test color cube and grayscale
    assert_ne!(xterm_256_to_rgb(16), 0);
    assert_ne!(xterm_256_to_rgb(232), 0);
}

#[test]
fn test_vte_scrolling_and_margins() {
    let mut grid = PaneGrid::new(GridSize::new(20, 10), -1);
    let mut scrollback = Buffer::new(100, 20).unwrap();
    let mut viewport = Viewport::new(0, 0, 20, 10);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Write line 0, 1, 2
    parser.advance(&mut dispatcher, b"Line 0\r\nLine 1\r\nLine 2");
    assert_eq!(dispatcher.grid.cursor.pos.row, 2);

    // Set scroll region rows 1 to 5 (1-based: \x1b[2;6r)
    parser.advance(&mut dispatcher, b"\x1b[2;6r");
    assert_eq!(dispatcher.grid.screen.scroll_top, 1);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 5);

    // Reverse Index at top of region should scroll region down
    dispatcher.grid.cursor.pos.row = 1;
    parser.advance(&mut dispatcher, b"\x1bM");
    // Row 1 should now be cleared
    let cell = *dispatcher.grid.cell(1, 0);
    assert_eq!(cell.codepoint, 0);

    // Reset scroll region (\x1b[r)
    parser.advance(&mut dispatcher, b"\x1b[r");
    assert_eq!(dispatcher.grid.screen.scroll_top, 0);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 9);
}

#[test]
fn test_vte_cursor_addressing() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Move to row 5, col 12 (1-based: \x1b[5;12H)
    parser.advance(&mut dispatcher, b"\x1b[5;12H");
    assert_eq!(dispatcher.grid.cursor.pos.row, 4);
    assert_eq!(dispatcher.grid.cursor.pos.col, 11);

    // CHA (move to column 25: \x1b[25G)
    parser.advance(&mut dispatcher, b"\x1b[25G");
    assert_eq!(dispatcher.grid.cursor.pos.col, 24);

    // VPA (move to row 8: \x1b[8d)
    parser.advance(&mut dispatcher, b"\x1b[8d");
    assert_eq!(dispatcher.grid.cursor.pos.row, 7);

    // HPA (move to column 15 using \x1b[15`):
    parser.advance(&mut dispatcher, b"\x1b[15`");
    assert_eq!(dispatcher.grid.cursor.pos.col, 14);

    // CNL (Cursor Next Line 3 lines down, col 0: \x1b[3E):
    parser.advance(&mut dispatcher, b"\x1b[3E");
    assert_eq!(dispatcher.grid.cursor.pos.row, 10);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // CPL (Cursor Preceding Line 2 lines up, col 0: \x1b[2F):
    parser.advance(&mut dispatcher, b"\x1b[2F");
    assert_eq!(dispatcher.grid.cursor.pos.row, 8);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // CHT (Cursor Forward Tabulation 2 stops from col 0 -> col 16: \x1b[2I):
    parser.advance(&mut dispatcher, b"\x1b[2I");
    assert_eq!(dispatcher.grid.cursor.pos.col, 16);

    // CBT (Cursor Backward Tabulation 1 stop -> col 8: \x1b[1Z):
    parser.advance(&mut dispatcher, b"\x1b[1Z");
    assert_eq!(dispatcher.grid.cursor.pos.col, 8);
}

#[test]
fn test_vte_pacman_multibar_cpl_cnl_progress() {
    let mut grid = PaneGrid::new(GridSize::new(80, 24), -1);
    let mut scrollback = Buffer::new(100, 80).unwrap();
    let mut viewport = Viewport::new(0, 0, 80, 24);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Simulate pacman multibar initial rendering:
    // Package 1
    parser.advance(&mut dispatcher, b"pkg1\r\n");
    // Package 2
    parser.advance(&mut dispatcher, b"pkg2\r\n");
    // Total bar
    parser.advance(&mut dispatcher, b"Total (0/2)\r\n");

    assert_eq!(dispatcher.grid.cursor.pos.row, 3);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // Pacman moves up 3 lines to update pkg1 using \x1b[3F (CPL 3 lines up)
    parser.advance(&mut dispatcher, b"\x1b[3F");
    assert_eq!(dispatcher.grid.cursor.pos.row, 0);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // Pacman clears line with \x1b[K and writes updated progress
    parser.advance(&mut dispatcher, b"\x1b[Kpkg1 [======>    ] 50%");
    let row0 = dispatcher.grid.row_cells(0);
    let text0: String = row0[..22]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text0, "pkg1 [======>    ] 50%");

    // Pacman moves down 1 line to update pkg2 using \x1b[1E (CNL 1 line down)
    parser.advance(&mut dispatcher, b"\x1b[1E");
    assert_eq!(dispatcher.grid.cursor.pos.row, 1);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // Pacman clears line with \x1b[K and writes updated progress
    parser.advance(&mut dispatcher, b"\x1b[Kpkg2 [=========> ] 75%");
    let row1 = dispatcher.grid.row_cells(1);
    let text1: String = row1[..22]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text1, "pkg2 [=========> ] 75%");

    // Pacman moves down 1 line to update Total using \x1b[1E
    parser.advance(&mut dispatcher, b"\x1b[1E");
    assert_eq!(dispatcher.grid.cursor.pos.row, 2);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);
    parser.advance(&mut dispatcher, b"\x1b[KTotal (1/2) 62%");
    let row2 = dispatcher.grid.row_cells(2);
    let text2: String = row2[..15]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text2, "Total (1/2) 62%");
}

#[test]
fn test_vte_dsr_and_color_queries() {
    use rustix::pipe::pipe;
    use std::os::fd::AsRawFd;
    let (pipe_r, pipe_w) = pipe().unwrap();
    let pipe_w_fd = pipe_w.as_raw_fd();

    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w_fd);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Query DSR 5n (\x1b[5n)
    parser.advance(&mut dispatcher, b"\x1b[5n");

    let mut buf = [0u8; 32];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[0n");

    // Query OSC 11 (\x1b]11;?\x1b\)
    parser.advance(&mut dispatcher, b"\x1b]11;?\x1b\\");
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b]11;rgb:0000/0000/0000\x1b\\");
}

#[test]
fn test_xtsave_xtrestore_bracketed_paste() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Enable + save (2004 on), disable, restore.
    parser.advance(&mut dispatcher, b"\x1b[?2004h\x1b[?2004s");
    assert!(dispatcher.grid.modes.bracketed_paste());

    parser.advance(&mut dispatcher, b"\x1b[?2004l");
    assert!(!dispatcher.grid.modes.bracketed_paste());

    parser.advance(&mut dispatcher, b"\x1b[?2004u");
    assert!(
        dispatcher.grid.modes.bracketed_paste(),
        "XTRESTORE must restore the saved 2004 state"
    );
}

#[test]
fn test_kitty_query_answered_only_without_params() {
    use std::os::fd::AsRawFd;
    // \x1b[?u (no params) is the kitty keyboard query -> answered.
    // \x1b[?2004u (XTRESTORE) must NOT be answered with the kitty reply.
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let pipe_w_fd = pipe_w.as_raw_fd();

    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w_fd);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Bare kitty query -> answered.
    parser.advance(&mut dispatcher, b"\x1b[?u");
    let mut buf = [0u8; 32];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[?0u");

    // XTRESTORE with params -> must not produce a kitty reply.
    parser.advance(&mut dispatcher, b"\x1b[?2004u");
    match rustix::io::read(&pipe_r, &mut buf) {
        Err(rustix::io::Errno::AGAIN) => {} // correct: nothing written
        Ok(n) => panic!(
            "XTRESTORE must not be answered as a kitty query: {:?}",
            &buf[..n]
        ),
        Err(e) => panic!("unexpected error: {e}"),
    }
}

#[test]
fn test_vte_dec_line_drawing() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Switch to DEC Line Drawing: \x1b(0
    parser.advance(&mut dispatcher, b"\x1b(0lqqk\r\nx  x\r\nmqqj");
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, '┌' as u32);
    assert_eq!(dispatcher.grid.screen.cells[1].codepoint, '─' as u32);
    assert_eq!(dispatcher.grid.screen.cells[2].codepoint, '─' as u32);
    assert_eq!(dispatcher.grid.screen.cells[3].codepoint, '┐' as u32);

    // Switch back to US-ASCII: \x1b(B
    parser.advance(&mut dispatcher, b"\x1b(B");
    parser.advance(&mut dispatcher, b"\r\nlqqk");
    let start = 3 * 40;
    assert_eq!(dispatcher.grid.screen.cells[start].codepoint, 'l' as u32);
    assert_eq!(
        dispatcher.grid.screen.cells[start + 1].codepoint,
        'q' as u32
    );
}

#[test]
fn test_vte_ris_and_decstr() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Set alternate screen, restrict margins, write some text, move cursor
    parser.advance(&mut dispatcher, b"\x1b[?1049h\x1b[2;10r\x1b[5;5HHello");
    assert!(dispatcher.grid.is_alternate_screen());
    assert_eq!(dispatcher.grid.screen.scroll_top, 1);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 9);
    assert_eq!(
        dispatcher.grid.screen.cells[4 * 40 + 4].codepoint,
        'H' as u32
    );

    // Send RIS (\x1bc)
    parser.advance(&mut dispatcher, b"\x1bc");
    assert!(!dispatcher.grid.is_alternate_screen());
    assert_eq!(dispatcher.grid.screen.scroll_top, 0);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 19);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);
    assert_eq!(dispatcher.grid.cursor.pos.row, 0);
    // Cells should be cleared
    assert_eq!(dispatcher.grid.screen.cells[4 * 40 + 4].codepoint, 0);

    // Test DECSTR (\x1b[!p)
    parser.advance(&mut dispatcher, b"\x1b[3;8r\x1b[?1h\x1b[10;15H");
    assert_eq!(dispatcher.grid.screen.scroll_top, 2);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 7);
    assert_eq!(dispatcher.grid.cursor.pos.row, 9);
    assert_eq!(dispatcher.grid.cursor.pos.col, 14);
    assert!(dispatcher.grid.modes.cursor_key_mode());

    parser.advance(&mut dispatcher, b"\x1b[!p");
    assert_eq!(dispatcher.grid.screen.scroll_top, 0);
    assert_eq!(dispatcher.grid.screen.scroll_bottom, 19);
    assert!(!dispatcher.grid.modes.cursor_key_mode());
    // Cursor position must NOT be reset by DECSTR
    assert_eq!(dispatcher.grid.cursor.pos.row, 9);
    assert_eq!(dispatcher.grid.cursor.pos.col, 14);

    // Test ED 3 clears scrollback
    dispatcher
        .scrollback
        .append_line(&vec![TerminalCell::default(); 40]);
    assert_eq!(dispatcher.scrollback.head(), 1);
    parser.advance(&mut dispatcher, b"\x1b[3J");
    assert_eq!(dispatcher.scrollback.head(), 0);

    // Test Delete Line (DL: \x1b[M) does NOT append to scrollback even at row 0
    parser.advance(&mut dispatcher, b"\x1b[1;1H\x1b[M");
    assert_eq!(
        dispatcher.scrollback.head(),
        0,
        "Delete Line must never pollute scrollback history"
    );

    // Test DECSC (\x1b7) saves pen and DECRC (\x1b8) restores pen
    parser.advance(&mut dispatcher, b"\x1b[31m\x1b7\x1b[32m");
    assert_eq!(dispatcher.grid.cursor.pen.fg, crate::term::pen::color::ansi(2)); // Green
    parser.advance(&mut dispatcher, b"\x1b8");
    assert_eq!(dispatcher.grid.cursor.pen.fg, crate::term::pen::color::ansi(1)); // Red restored
}

#[test]
fn test_alternate_screen_resize_and_restore_cleanliness() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // 1. Write in primary screen
    parser.advance(&mut dispatcher, b"PrimaryLine1\r\nPrimaryLine2");
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 'P' as u32);
    assert_eq!(dispatcher.grid.screen.cells[40].codepoint, 'P' as u32);

    // 2. Switch to alternate screen (?1049h)
    parser.advance(&mut dispatcher, b"\x1b[?1049h");
    assert!(dispatcher.grid.is_alternate_screen());
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 0);

    // 3. Write in alternate screen (simulate nvtop/btop)
    parser.advance(&mut dispatcher, b"NvtopGraphLine");
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 'N' as u32);

    // 4. Resize while in alternate screen from 40x20 to 60x30
    dispatcher
        .grid
        .resize(GridSize::new(60, 30), dispatcher.scrollback);
    assert_eq!(dispatcher.grid.screen.width, 60);
    assert_eq!(dispatcher.grid.screen.height, 30);

    // 5. Exit alternate screen (?1049l)
    parser.advance(&mut dispatcher, b"\x1b[?1049l");
    assert!(!dispatcher.grid.is_alternate_screen());

    // 6. Verify 2D coordinate preservation without memory skew:
    // Row 0 col 0 should be 'P', row 1 col 0 should be 'P' (at index 1 * 60 = 60, NOT skewed at 40!)
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 'P' as u32);
    assert_eq!(dispatcher.grid.screen.cells[60].codepoint, 'P' as u32);
    assert_eq!(dispatcher.grid.screen.cells[11].codepoint, '1' as u32);
    assert_eq!(dispatcher.grid.screen.cells[60 + 11].codepoint, '2' as u32);

    // 7. Verify trailing cells are completely cleared to default (no nvtop graph leftovers)
    for r in 2..30 {
        for c in 0..60 {
            assert_eq!(
                dispatcher.grid.screen.cells[r * 60 + c].codepoint,
                0,
                "Row {r} col {c} should be clean default",
            );
        }
    }
}

#[test]
fn test_vte_wide_char_overwrite() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Print a wide char at col 0: Korean '가' (codepoint 0xAC00)
    parser.advance(&mut dispatcher, "가".as_bytes());
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 0xAC00);
    assert_eq!(dispatcher.grid.screen.cells[0].width, 2);
    assert_eq!(dispatcher.grid.screen.cells[1].width, 0);
    assert_eq!(dispatcher.grid.screen.cells[1].flags, 1); // Spacer

    // Overwrite col 0 with single char 'X'
    parser.advance(&mut dispatcher, b"\rX");
    assert_eq!(dispatcher.grid.screen.cells[0].codepoint, 'X' as u32);
    assert_eq!(dispatcher.grid.screen.cells[0].width, 1);
    // Spacer at col 1 must have been cleared!
    assert_eq!(dispatcher.grid.screen.cells[1].flags, 0);
    assert_eq!(dispatcher.grid.screen.cells[1].codepoint, 0);
}

#[test]
fn test_vte_sgr_empty_param_reset_and_bce() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // 1. Set TrueColor BG (e.g. #27272E) and reverse video
    parser.advance(&mut dispatcher, b"\x1b[7;48;2;39;39;46m");
    assert_eq!(
        dispatcher.grid.cursor.pen.attr & crate::term::pen::attr::REVERSE,
        crate::term::pen::attr::REVERSE
    );
    assert_eq!(
        dispatcher.grid.cursor.pen.bg,
        crate::term::pen::color::rgb(39, 39, 46)
    );

    // 2. Erase line (EL 0) should erase with active pen bg (BCE)
    parser.advance(&mut dispatcher, b"\x1b[K");
    let erased_cell = dispatcher.grid.screen.cells[0];
    assert_eq!(erased_cell.bg_color, crate::term::pen::color::rgb(39, 39, 46));

    // 3. Reset via empty \x1b[m (omitted parameter)
    parser.advance(&mut dispatcher, b"\x1b[m");
    assert_eq!(dispatcher.grid.cursor.pen, Pen::DEFAULT);
    assert_eq!(dispatcher.grid.cursor.pen.bg, 0x0000_0000);
    assert_eq!(dispatcher.grid.cursor.pen.attr, 0);

    // 4. Following EL should erase with default background (0)
    dispatcher.grid.cursor.pos.col = 5;
    parser.advance(&mut dispatcher, b"\x1b[K");
    let reset_cell = dispatcher.grid.screen.cells[5];
    assert_eq!(reset_cell.bg_color, 0x0000_0000);
}

#[test]
fn test_vte_truecolor_colon_and_semicolon_syntax() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // 1. Semicolon TrueColor FG (38;2;r;g;b)
    parser.advance(&mut dispatcher, b"\x1b[38;2;100;150;200m");
    assert_eq!(
        dispatcher.grid.cursor.pen.fg,
        crate::term::pen::color::rgb(100, 150, 200)
    );

    // 2. Colon TrueColor FG with empty color space: 38:2::r:g:b (ITU T.416)
    parser.advance(&mut dispatcher, b"\x1b[38:2::10:20:30m");
    assert_eq!(
        dispatcher.grid.cursor.pen.fg,
        crate::term::pen::color::rgb(10, 20, 30)
    );

    // 3. Colon TrueColor FG without color space: 38:2:r:g:b
    parser.advance(&mut dispatcher, b"\x1b[38:2:50:60:70m");
    assert_eq!(
        dispatcher.grid.cursor.pen.fg,
        crate::term::pen::color::rgb(50, 60, 70)
    );

    // 4. Colon TrueColor BG: 48:2::r:g:b
    parser.advance(&mut dispatcher, b"\x1b[48:2::80:90:100m");
    assert_eq!(
        dispatcher.grid.cursor.pen.bg,
        crate::term::pen::color::rgb(80, 90, 100)
    );

    // 5. Colon 256-color FG: 38:5:idx
    parser.advance(&mut dispatcher, b"\x1b[38:5:196m");
    assert_eq!(
        dispatcher.grid.cursor.pen.fg,
        crate::term::pen::color::indexed256(196)
    );
}

#[test]
fn test_vte_decrqm_mode_query() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let pipe_w_fd = pipe_w.as_raw_fd();

    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w_fd);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Query Mode 2026 (Synchronized Output) via DECRQM (\x1b[?2026$p)
    parser.advance(&mut dispatcher, b"\x1b[?2026$p");

    let mut buf = [0u8; 64];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[?2026;2$y"); // 2 = reset (supported)

    // Now enable Mode 2026 (\x1b[?2026h) and query again
    parser.advance(&mut dispatcher, b"\x1b[?2026h\x1b[?2026$p");
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[?2026;1$y"); // 1 = set (active)
}

#[test]
fn test_vte_osc_7_cwd_parsing() {
    let mut grid = PaneGrid::new(GridSize::new(40, 20), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // 1. Emit OSC 7 with hostname and URL-encoded spaces: file://myhost/home/user/my%20project
    parser.advance(
        &mut dispatcher,
        b"\x1b]7;file://myhost/home/user/my%20project\x1b\\",
    );
    assert_eq!(
        dispatcher.grid.host.cwd().cloned(),
        Some(std::path::PathBuf::from("/home/user/my project"))
    );

    // 2. Emit OSC 7 with file:///path
    parser.advance(&mut dispatcher, b"\x1b]7;file:///var/log\x07");
    assert_eq!(
        dispatcher.grid.host.cwd().cloned(),
        Some(std::path::PathBuf::from("/var/log"))
    );
}

#[test]
fn test_vte_osc_52_query_response() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let pipe_w_fd = pipe_w.as_raw_fd();

    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w_fd);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Query clipboard via OSC 52 (\x1b]52;c;?\x1b\)
    parser.advance(&mut dispatcher, b"\x1b]52;c;?\x1b\\");

    let mut buf = [0u8; 64];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    // Must send empty response to avoid hanging Neovim ':registers' (Foot #2493)
    assert_eq!(&buf[..n], b"\x1b]52;c;\x1b\\");

    // Child clipboard write forwards sanitized OSC 52 payload to HostEvent; control chars dropped.
    parser.advance(&mut dispatcher, b"\x1b]52;c;aGVsbG8=\x07");
    parser.advance(&mut dispatcher, b"\x1b]52;c;bad\x1bpayload\x07");
    assert_eq!(
        dispatcher.grid.host_mut().drain_events().collect::<Vec<_>>(),
        vec![HostEvent::ClipboardWrite {
            target: "c".into(),
            data: "aGVsbG8=".into(),
        }]
    );
}

#[test]
fn test_vte_xtgettcap_dcs_query() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w.as_raw_fd());
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Query RGB (524742), Tc (5463), and unknown "foo" (666f6f)
    parser.advance(&mut dispatcher, b"\x1bP+q524742;5463;666f6f\x1b\\");

    let mut buf = [0u8; 256];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    let out = std::str::from_utf8(&buf[..n]).unwrap();
    assert!(
        out.contains("\x1bP1+r524742=382f382f38\x1b\\"),
        "got {out:?}"
    );
    assert!(out.contains("\x1bP1+r5463\x1b\\"), "got {out:?}");
    assert!(out.contains("\x1bP0+r666f6f\x1b\\"), "got {out:?}");
}

#[test]
fn test_vte_decom_origin_mode_and_right_margin_cpr() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let mut grid = PaneGrid::new(GridSize::new(5, 10), pipe_w.as_raw_fd());
    let mut scrollback = Buffer::new(100, 5).unwrap();
    let mut viewport = Viewport::new(0, 0, 5, 10);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // DECSTBM rows 3..=7 (1-based: 3;7) + DECOM (?6h) + CUP 1;1H
    parser.advance(&mut dispatcher, b"\x1b[3;7r\x1b[?6h\x1b[1;1H");
    assert_eq!(dispatcher.grid.cursor.pos.row, 2);
    assert_eq!(dispatcher.grid.cursor.pos.col, 0);

    // CUP 99;1H must clamp to scroll_bottom (6)
    parser.advance(&mut dispatcher, b"\x1b[99;1H");
    assert_eq!(dispatcher.grid.cursor.pos.row, 6);

    // Reset DECOM (?6l) and write 5 chars filling 5-col width, then query CPR
    parser.advance(&mut dispatcher, b"\x1b[?6l\x1b[1;1HABCDE\x1b[6n");
    let mut buf = [0u8; 64];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[1;5R");
}

#[test]
fn test_vte_rep_sgr_undercurl_and_osc_8_9_133_777() {
    let mut grid = PaneGrid::new(GridSize::new(40, 10), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 10);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // REP: 'A' followed by CSI 4 b -> "AAAAA"
    parser.advance(&mut dispatcher, b"A\x1b[4b");
    for col in 0..5 {
        assert_eq!(dispatcher.grid.cell(0, col).codepoint, 'A' as u32);
    }

    // SGR 4:3 (curly underline) + SGR 58;2;255;0;0 (red underline color)
    parser.advance(&mut dispatcher, b"\x1b[4:3;58;2;255;0;0mX\x1b[59;24m");
    let c = dispatcher.grid.cell(0, 5);
    assert_eq!(crate::term::pen::attr::underline_style(c.attr), 3);
    assert_ne!(c.attr & crate::term::pen::attr::UNDERLINE, 0);
    assert_eq!(dispatcher.grid.extras.ul_color(), 0);

    // OSC 8, OSC 9;4, OSC 133, OSC 777
    parser.advance(
        &mut dispatcher,
        b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
    );
    assert_eq!(
        dispatcher.grid.extras.hyperlinks(),
        &["https://example.com".to_string()]
    );
    assert_eq!(dispatcher.grid.extras.active_hyperlink(), None);

    parser.advance(&mut dispatcher, b"\x1b]9;4;1;42\x07");
    assert_eq!(dispatcher.grid.host.osc9_progress(), Some((1, 42)));
    parser.advance(&mut dispatcher, b"\x1b]9;4;0\x07");
    assert_eq!(dispatcher.grid.host.osc9_progress(), None);

    parser.advance(&mut dispatcher, b"\x1b]133;A\x07\x1b]133;D;0\x07");
    assert_eq!(dispatcher.grid.host.semantic_prompts().len(), 2);
    assert_eq!(dispatcher.grid.host.semantic_prompts()[1].1, b'D');
    assert_eq!(dispatcher.grid.host.semantic_prompts()[1].2, Some(0));

    parser.advance(&mut dispatcher, b"\x1b]777;notify;Build;Done\x07");
    assert_eq!(
        dispatcher.grid.host.pending_events(),
        &[HostEvent::Notification {
            title: "Build".into(),
            msg: "Done".into()
        }]
    );
}

#[test]
fn test_vte_kitty_kbd_stack_and_apc_graphics_query() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let mut grid = PaneGrid::new(GridSize::new(40, 20), pipe_w.as_raw_fd());
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 20);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Push Kitty keyboard flags 1, OR 2 (=3), query (?u), pop (<1), query (?u)
    parser.advance(&mut dispatcher, b"\x1b[>1u\x1b[=2;2u\x1b[?u");
    let mut buf = [0u8; 128];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[?3u");

    parser.advance(&mut dispatcher, b"\x1b[<1u\x1b[?u");
    let n2 = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n2], b"\x1b[?0u");

    // Kitty Graphics query (a=q, i=31) only replies OK when host supports Kitty graphics
    let mut host = HostBridge::default();
    DcsApcHandler {
        host: &mut host,
        reply: PtyReplyFd(pipe_w.as_raw_fd()),
        cursor_pos: GridPos::ZERO,
        kitty_graphics: false,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA");
    assert!(rustix::io::read(&pipe_r, &mut buf).is_err());

    DcsApcHandler {
        host: &mut host,
        reply: PtyReplyFd(pipe_w.as_raw_fd()),
        cursor_pos: GridPos::ZERO,
        kitty_graphics: true,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA");
    let n3 = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n3], b"\x1b_Gi=31;OK\x1b\\");
}

#[test]
fn test_vte_apc_graphics_ledger_lifecycle() {
    // docs/65 wiring test: dispatch_apc must forward AND keep the ledger.
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let mut host = HostBridge::default();

    DcsApcHandler {
        host: &mut host,
        reply: PtyReplyFd(pipe_w.as_raw_fd()),
        cursor_pos: GridPos::new(5, 2),
        kitty_graphics: true,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Ga=p,i=1,w=80,h=48;#0;64;0q~");
    assert_eq!(host.pending_events().len(), 1);
    assert!(
        matches!(&host.pending_events()[0], HostEvent::ApcForward(p) if p.starts_with(b"G")),
        "placement must be forwarded verbatim"
    );
    assert!(!host.graphics_is_empty(), "placement must arm the ledger");

    // Frame append (a=f) to the same id: still one placement tracked.
    DcsApcHandler {
        host: &mut host,
        reply: PtyReplyFd(pipe_w.as_raw_fd()),
        cursor_pos: GridPos::new(5, 2),
        kitty_graphics: true,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Ga=f,i=1;frame-data");
    assert!(!host.graphics_is_empty());
    assert_eq!(host.pending_events().len(), 2);

    // Delete: forwarded verbatim, ledger cleared, NO invalidation latch
    // (the host erases on its own for explicit deletes).
    DcsApcHandler {
        host: &mut host,
        reply: PtyReplyFd(pipe_w.as_raw_fd()),
        cursor_pos: GridPos::new(5, 2),
        kitty_graphics: true,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Ga=d,i=1");
    assert_eq!(host.pending_events().len(), 3);
    assert!(host.graphics_is_empty());
    assert!(
        !host.take_sixel_cleared(),
        "explicit delete must not force a full repaint"
    );

    drop(pipe_r);
}

#[test]
fn test_vte_mode_2048_2031_996n_osc22_and_modify_other_keys() {
    let (pipe_r, pipe_w) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
    let mut grid = PaneGrid::new(GridSize::new(80, 24), pipe_w.as_raw_fd());
    let mut scrollback = Buffer::new(100, 80).unwrap();
    let mut viewport = Viewport::new(0, 0, 80, 24);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Mode 2048 enable + resize notification
    parser.advance(&mut dispatcher, b"\x1b[?2048h");
    let mut buf = [0u8; 128];
    let n = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"\x1b[48;24;80;0;0t");

    dispatcher
        .grid
        .resize(GridSize::new(100, 30), dispatcher.scrollback);
    let n2 = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n2], b"\x1b[48;30;100;0;0t");

    // Color scheme query (dark -> 1, light -> 2)
    parser.advance(&mut dispatcher, b"\x1b[?996n");
    let n3 = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n3], b"\x1b[?997;1n");

    dispatcher.grid.host.set_light_theme(true);
    parser.advance(&mut dispatcher, b"\x1b[?996n");
    let n4 = rustix::io::read(&pipe_r, &mut buf).unwrap();
    assert_eq!(&buf[..n4], b"\x1b[?997;2n");

    // OSC 22 pointer shape & modifyOtherKeys (must not alter Pen)
    parser.advance(&mut dispatcher, b"\x1b]22;pointer\x1b\\\x1b[>4;2m");
    assert_eq!(dispatcher.grid.host.pointer_shape(), Some("pointer"));
    assert_eq!(
        dispatcher.grid.host.pending_events(),
        &[HostEvent::PointerShape("pointer".into())]
    );
    assert_eq!(dispatcher.grid.modes.modify_other_keys(), 2);
    assert_eq!(dispatcher.grid.cursor.pen, Pen::DEFAULT);
}

#[test]
fn test_vte_sixel_dcs_and_mode_2027_grapheme_clustering() {
    let mut grid = PaneGrid::new(GridSize::new(40, 10), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 10);
    let mut status = PaneRecordStore::new();

    let mut parser = SmuxParser::new();
    let mut dispatcher = VteDispatcher {
        grid: &mut grid,
        scrollback: &mut scrollback,
        viewport: &mut viewport,
        status_store: &mut status,
    };

    // Sixel DCS captures cursor position at dispatch time (even if cursor moves later)
    parser.advance(
        &mut dispatcher,
        b"\x1b[3;6H\x1bP0;1q\"1;1;10;10#0~-\x1b\\\x1b[9;21H",
    );
    assert_eq!(dispatcher.grid.host.pending_events().len(), 1);
    assert!(matches!(
        &dispatcher.grid.host.pending_events()[0],
        HostEvent::Sixel { pos, data } if *pos == GridPos::new(5, 2) && data.starts_with(b"\x1bP0;1q")
    ));
    parser.advance(&mut dispatcher, b"\x1b[1;1H");

    // Mode 2027 grapheme clustering: ZWJ family/coder emoji stays in 1 cell
    parser.advance(&mut dispatcher, "\x1b[?2027h👨\u{200D}💻".as_bytes());
    assert!(dispatcher.grid.modes.grapheme_clustering());
    let c = dispatcher.grid.cell(0, 0);
    assert_ne!(c.flags & crate::term::cell::FLAG_GRAPHEME, 0);
    assert_eq!(
        dispatcher.grid.extras.grapheme_pool()[c.codepoint as usize],
        "👨\u{200D}💻"
    );
    assert_eq!(dispatcher.grid.cursor.pos.col, 2); // Wide emoji = 2 cols, NOT 4
}

#[test]
fn test_vertical_shrink_preserves_bottom_content_and_pushes_to_scrollback() {
    let mut grid = PaneGrid::new(GridSize::new(40, 10), -1);
    let mut scrollback = Buffer::new(100, 40).unwrap();
    let mut viewport = Viewport::new(0, 0, 40, 10);
    let mut status = PaneRecordStore::new();
    let mut parser = SmuxParser::new();

    {
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        for i in 0..8 {
            let s = format!("row-{i}\r\n");
            parser.advance(&mut dispatcher, s.as_bytes());
        }
        parser.advance(&mut dispatcher, b"row-8");
    }
    assert_eq!(scrollback.head(), 0);
    assert_eq!(grid.cursor.pos.row, 8);

    // Shrink height from 10 to 5: cursor is on row 8, so 4 rows (row-0..row-3) must scroll into scrollback
    grid.resize(GridSize::new(40, 5), &mut scrollback);
    assert_eq!(scrollback.head(), 4);
    assert_eq!(grid.cursor.pos.row, 4);

    let sb0: String = scrollback
        .line(0)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(sb0, "row-0");
    let live0: String = grid
        .row_cells(0)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(live0, "row-4");
    let live4: String = grid
        .row_cells(4)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(live4, "row-8");
}

#[test]
fn test_alt_screen_shrink_preserves_saved_primary_scrollback_and_clips_wide_edge() {
    let mut grid = PaneGrid::new(GridSize::new(6, 6), -1);
    let mut scrollback = Buffer::new(100, 6).unwrap();
    let mut viewport = Viewport::new(0, 0, 6, 6);
    let mut status = PaneRecordStore::new();
    let mut parser = SmuxParser::new();

    {
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        // Primary screen: rows 0..4, with a wide char at cols 4..6 on row 4
        for i in 0..4 {
            parser.advance(&mut dispatcher, format!("p-{i}\r\n").as_bytes());
        }
        parser.advance(&mut dispatcher, "abcd가".as_bytes());
        // Enter alt screen and shrink while in alt screen (6x6 -> 5x3)
        parser.advance(&mut dispatcher, b"\x1b[?1049h");
    }
    grid.resize(GridSize::new(5, 3), &mut scrollback);

    // Saved primary had 5 active rows -> 2 rows (p-0, p-1) must be flushed to scrollback
    assert_eq!(scrollback.head(), 2);

    {
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        parser.advance(&mut dispatcher, b"\x1b[?1049l");
    }
    // Bottom of restored primary must have 'abcd' and the sliced wide char at col 4 blanked (width != 2)
    assert_eq!(grid.cell(2, 0).codepoint, 'a' as u32);
    assert_eq!(grid.cell(2, 4).codepoint, 0);
    assert_eq!(grid.cell(2, 4).width, 0);
}

/// Shared feed harness for the docs/60 VS16 / wide-pair invariant tests.
fn feed_streams(cols: usize, rows: usize, streams: &[&str]) -> (PaneGrid, Buffer, Viewport) {
    let mut grid = PaneGrid::new(GridSize::new(cols, rows), -1);
    let mut scrollback = Buffer::new(100, cols).unwrap();
    let mut viewport = Viewport::new(
        0,
        0,
        u16::try_from(cols).unwrap(),
        u16::try_from(rows).unwrap(),
    );
    let mut status = PaneRecordStore::new();
    let mut parser = SmuxParser::new();
    {
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        for stream in streams {
            parser.advance(&mut dispatcher, stream.as_bytes());
        }
    }
    (grid, scrollback, viewport)
}

#[test]
fn test_vs16_promotion_basic() {
    let (grid, _, viewport) = feed_streams(20, 5, &["a\u{26A0}\u{FE0F}b"]);
    assert_eq!(grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(grid.cell(0, 1).codepoint, 0x26A0);
    assert_eq!(grid.cell(0, 1).width, 2, "VS16 must promote base to wide");
    assert_eq!(grid.cell(0, 2).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(grid.cell(0, 2).width, 0);
    assert_eq!(grid.cell(0, 3).codepoint, 'b' as u32);
    assert_eq!(grid.cursor_pos().col, 4);
    assert!(grid.is_row_wide(0));
    assert_eq!(viewport.cursor_col, 4);
}

#[test]
fn test_vs16_text_alignment() {
    // docs/59 §1.1 regression: text following ⚠️ must not phase-shift.
    let (grid, _, _) = feed_streams(40, 5, &["print(\" \u{26A0}\u{FE0F} Google Sheets\")"]);
    assert_eq!(grid.cell(0, 8).codepoint, 0x26A0);
    assert_eq!(grid.cell(0, 8).width, 2);
    assert_eq!(grid.cell(0, 11).codepoint, 'G' as u32);
    assert_eq!(grid.cell(0, 18).codepoint, 'S' as u32);
    assert_eq!(grid.cell(0, 25).codepoint, ')' as u32);
    assert_eq!(grid.cursor_pos().col, 26);
}

#[test]
fn test_vs16_row_edge_no_promotion() {
    // Base committed at the last column: host cannot widen retroactively.
    let (grid, _, _) = feed_streams(3, 5, &["ab\u{26A0}\u{FE0F}"]);
    assert_eq!(grid.cell(0, 2).codepoint, 0x26A0);
    assert_eq!(
        grid.cell(0, 2).width,
        1,
        "no room for spacer: promotion skipped"
    );
    assert_eq!(grid.cursor_pos().col, 3);
}

#[test]
fn test_vs16_after_wide_noop() {
    // VS16 after an already-wide (Emoji_Presentation) base: no double promotion.
    let (grid, _, _) = feed_streams(20, 5, &["\u{2705}\u{FE0F}"]);
    assert_eq!(grid.cell(0, 0).width, 2);
    assert_eq!(grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(grid.cell(0, 2).codepoint, 0);
    assert_eq!(
        grid.cursor_pos().col,
        2,
        "VS16 on spacer must not advance cursor again"
    );
}

#[test]
fn test_vs16_keycap_promotion() {
    // "#️⃣": FE0F promotes '#', U+20E3 (zero-width) is then ignored.
    let (grid, _, _) = feed_streams(20, 5, &["#\u{FE0F}\u{20E3}x"]);
    assert_eq!(grid.cell(0, 0).width, 2);
    assert_eq!(grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(grid.cell(0, 2).codepoint, 'x' as u32);
    assert_eq!(grid.cursor_pos().col, 3);
}

#[test]
fn test_vs16_rep_after_promotion_noop() {
    let (grid, _, _) = feed_streams(20, 5, &["\u{26A0}\u{FE0F}\x1b[2b"]);
    assert_eq!(grid.cell(0, 0).width, 2);
    assert_eq!(
        grid.cell(0, 2).codepoint,
        0,
        "REP of VS16 must not double-promote"
    );
    assert_eq!(grid.cursor_pos().col, 2);
}

#[test]
fn test_vs16_mode2027_anchor_promotion() {
    let (grid, _, _) = feed_streams(20, 5, &["\x1b[?2027h\u{26A0}\u{FE0F}x"]);
    let anchor = grid.cell(0, 0);
    assert_eq!(
        anchor.flags & crate::term::cell::FLAG_GRAPHEME,
        crate::term::cell::FLAG_GRAPHEME
    );
    assert_eq!(
        anchor.width, 2,
        "pool anchor must widen to match emitted cluster"
    );
    assert_eq!(
        grid.grapheme_pool()[anchor.codepoint as usize],
        "\u{26A0}\u{FE0F}"
    );
    assert_eq!(grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(grid.cell(0, 2).codepoint, 'x' as u32);
    assert_eq!(grid.cursor_pos().col, 3);
}

#[test]
fn test_vs16_mode2027_stale_anchor_guard() {
    // CUP between base and VS16: append must NOT write the off-cursor anchor.
    let (grid, _, _) = feed_streams(20, 5, &["\x1b[?2027h\u{26A0}\x1b[1;10H\u{FE0F}"]);
    assert_eq!(grid.cell(0, 0).width, 1, "stale anchor stays untouched");
    assert_eq!(grid.cell(0, 0).flags & crate::term::cell::FLAG_GRAPHEME, 0);
    assert_eq!(grid.cell(0, 9).codepoint, 0);
    assert_eq!(grid.cursor_pos().col, 9);
}

#[test]
fn test_el0_wide_pair_repair() {
    // EL 0 starting on a spacer erases the WHOLE pair, never half of it.
    let (grid, _, _) = feed_streams(10, 5, &["ab\u{6F22}\x1b[1;4H\x1b[K"]);
    assert_eq!(grid.cell(0, 1).codepoint, 'b' as u32);
    assert_eq!(
        grid.cell(0, 2).codepoint,
        0,
        "wide primary must be erased with its spacer"
    );
    assert_eq!(grid.cell(0, 2).width, 0);
    assert_eq!(grid.cell(0, 3).codepoint, 0);
}

#[test]
fn test_ed0_preserves_wide_row_mask() {
    // Partial ED 0 keeps the wide-row mask truthful: surviving pairs left of
    // the cursor must still force the ASCII bulk-fill's safety scan.
    let mut grid = PaneGrid::new(GridSize::new(6, 5), -1);
    let mut scrollback = Buffer::new(100, 6).unwrap();
    let mut viewport = Viewport::new(0, 0, 6, 5);
    let mut status = PaneRecordStore::new();
    let mut parser = SmuxParser::new();
    {
        let mut dispatcher = VteDispatcher {
            grid: &mut grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        parser.advance(&mut dispatcher, "\u{6F22}x\x1b[1;4H\x1b[J".as_bytes());
        assert!(
            dispatcher.grid.is_row_wide(0),
            "mask must survive partial erase"
        );
        assert_eq!(dispatcher.grid.cell(0, 0).width, 2);
        assert_eq!(
            dispatcher.grid.cell(0, 1).flags,
            crate::term::cell::FLAG_WIDE_SPACER
        );
        assert_eq!(dispatcher.grid.cell(0, 2).codepoint, 'x' as u32);
        // Bulk ASCII after the erased zone: fast fill must not clobber cols 0..2.
        parser.advance(&mut dispatcher, b"abcd");
        assert_eq!(
            dispatcher.grid.cell(0, 0).width,
            2,
            "pair survived bulk ASCII fill"
        );
        assert_eq!(
            dispatcher.grid.cell(0, 1).flags,
            crate::term::cell::FLAG_WIDE_SPACER
        );
    }
}

#[test]
fn test_ech_pair_repair() {
    // ECH starting on a spacer erases the owning pair too.
    let (grid, _, _) = feed_streams(10, 5, &["ab\u{6F22}x\x1b[1;4H\x1b[2X"]);
    assert_eq!(grid.cell(0, 1).codepoint, 'b' as u32);
    assert_eq!(
        grid.cell(0, 2).codepoint,
        0,
        "primary erased via pair closure"
    );
    assert_eq!(grid.cell(0, 4).codepoint, 0, "x inside the ECH span erased");
}

#[test]
fn test_dch_pair_atomic() {
    // DCH from a spacer deletes the whole pair; the tail shifts intact.
    let (grid, _, _) = feed_streams(10, 5, &["ab\u{6F22}c\x1b[1;4H\x1b[P"]);
    assert_eq!(grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(grid.cell(0, 1).codepoint, 'b' as u32);
    assert_eq!(grid.cell(0, 2).codepoint, 'c' as u32);
    assert_eq!(grid.cell(0, 3).codepoint, 0);
    assert_eq!(grid.cell(0, 2).flags & crate::term::cell::FLAG_WIDE_SPACER, 0);
}

#[test]
fn test_ich_edge_truncation() {
    // ICH pushing a pair off the row edge blanks the clipped primary (O(1),
    // same rule as resize_matrix); no orphan primary survives at the edge.
    let (grid, _, _) = feed_streams(6, 5, &["ab\u{6F22}\x1b[1;3H\x1b[3@"]);
    assert_eq!(grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(grid.cell(0, 1).codepoint, 'b' as u32);
    for col in 2..6 {
        assert_ne!(
            grid.cell(0, col).width,
            2,
            "no clipped primary may survive at col {col}"
        );
    }
}

#[test]
fn test_osc9_text_becomes_notification() {
    let (grid, _, _) = feed_streams(20, 5, &["\x1b]9;opencode needs input\x07"]);
    let evs = grid.host.pending_events();
    assert!(
        matches!(
            &evs[0],
            HostEvent::Notification { title, msg } if title.is_empty() && msg == "opencode needs input"
        ),
        "OSC 9;text must normalize to Notification"
    );
}

#[test]
fn test_osc9_progress_stays_state_not_notification() {
    let (grid, _, _) = feed_streams(20, 5, &["\x1b]9;4;3;50\x07"]);
    assert_eq!(grid.host.osc9_progress(), Some((3, 50)));
    assert!(
        !grid
            .host
            .pending_events()
            .iter()
            .any(|e| matches!(e, HostEvent::Notification { .. })),
        "ConEmu progress form must not enqueue notifications"
    );
}

#[test]
fn test_osc9_numeric_family_dropped() {
    // `9;<other-digits>;…` ConEmu taskbar family: foot ignores, so must we.
    let (grid, _, _) = feed_streams(20, 5, &["\x1b]9;7;nope\x07"]);
    assert_eq!(grid.host.pending_events(), []);
}

#[test]
fn test_osc99_two_stage_title_body() {
    let (grid, _, _) = feed_streams(
        20,
        5,
        &[
            "\x1b]99;i=7:d=0;Deploy\x1b\\",
            "\x1b]99;i=7:p=body;waiting on y/n\x1b\\",
        ],
    );
    let evs = grid.host.pending_events();
    assert!(matches!(
        &evs[0],
        HostEvent::Notification { title, msg } if title == "Deploy" && msg == "waiting on y/n"
    ));
    assert_eq!(evs.len(), 1, "title stage alone must not emit");
}

#[test]
fn test_osc99_single_stage_done_flag() {
    let (grid, _, _) = feed_streams(20, 5, &["\x1b]99;;Immediate\x1b\\"]);
    let evs = grid.host.pending_events();
    assert!(matches!(
        &evs[0],
        HostEvent::Notification { title, msg } if title.is_empty() && msg == "Immediate"
    ));
}

#[test]
fn test_osc99_id_mismatch_discards_stale_title() {
    let (grid, _, _) = feed_streams(
        20,
        5,
        &[
            "\x1b]99;i=1:d=0;Stale\x1b\\",
            "\x1b]99;i=2:p=body;Fresh\x1b\\",
        ],
    );
    let evs = grid.host.pending_events();
    assert!(matches!(
        &evs[0],
        HostEvent::Notification { title, msg } if title.is_empty() && msg == "Fresh"
    ));
}

#[test]
fn test_bell_latches_and_reset_clears() {
    let (grid, _, _) = feed_streams(20, 5, &["hi\x07", "\x1b[?25h\x07"]);
    assert!(grid.host.bell_latched(), "BEL must latch, not drop");

    // Idempotent under a flood: still one latch.
    let (grid, _, _) = feed_streams(20, 5, &["\x07\x07\x07\x07"]);
    assert!(grid.host.bell_latched());
    let mut grid = grid;
    assert!(grid.host_mut().take_bell_latch());
    assert!(!grid.host.bell_latched(), "take consumes exactly once");

    // RIS resets the latch with the rest of the host state.
    let (mut grid, _, _) = feed_streams(20, 5, &["\x07"]);
    grid.reset_to_initial_state(&mut Viewport::new(0, 0, 20, 5));
    assert!(!grid.host.bell_latched());
}

#[test]
fn test_sixel_overlay_registered_from_decgcr() {
    // Default CellPx 8x16: 40x64px at cursor (col 9, row 2) => 5x4 cells.
    let (grid, _, _) = feed_streams(40, 10, &["\x1b[3;10H\x1bP0;1;q\"1;1;40;64#0~\x1b\\"]);
    let ov = grid
        .host()
        .sixel_overlay()
        .expect("DECGCR sixel must arm overlay");
    assert_eq!((ov.x, ov.y, ov.width, ov.height), (9, 2, 5, 4));
}

#[test]
fn test_sixel_overlay_replaced_and_survives_plain_writes() {
    let (mut grid, _, _) = feed_streams(40, 10, &["\x1b[3;10H\x1bP0;1;q\"1;1;40;64#0~\x1b\\"]);
    let first = grid.host().sixel_overlay();
    // A plain grid write must NOT disarm the overlay (that is render-side).
    feed_streams_in(&mut grid, "\x1b[3;10Hhello");
    assert_eq!(grid.host().sixel_overlay(), first);
    // A new image replaces it.
    feed_streams_in(&mut grid, "\x1b[1;1H\x1bP0;1;q\"1;1;16;16#0~\x1b\\");
    assert_eq!(
        grid.host().sixel_overlay().map(|r| (r.x, r.y)),
        Some((0, 0))
    );
}

fn feed_streams_in(grid: &mut PaneGrid, s: &str) {
    // local continuation helper for overlay state-machine tests
    let mut scrollback = Buffer::new(100, grid.width()).unwrap();
    let mut viewport = Viewport::new(
        0,
        0,
        u16::try_from(grid.width()).unwrap(),
        u16::try_from(grid.height()).unwrap(),
    );
    let mut status = PaneRecordStore::new();
    let mut parser = SmuxParser::new();
    {
        let mut dispatcher = VteDispatcher {
            grid,
            scrollback: &mut scrollback,
            viewport: &mut viewport,
            status_store: &mut status,
        };
        parser.advance(&mut dispatcher, s.as_bytes());
    }
}

#[test]
fn test_on_child_exit_clears_tui_modes_and_preserves_session_modes() {
    let (mut grid, _, mut viewport) = feed_streams(
        20,
        5,
        &[
            "shell$",
            "\x1b[?2004h", // session-scoped: bracketed paste
            "\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2026h\x1b[?25l\x1b[>1u",
            "btop",
        ],
    );
    assert!(grid.is_alternate_screen());
    assert!(grid.modes().mouse_reporting());
    assert!(grid.modes().focus_reporting());
    assert!(grid.modes().sync_output());
    assert!(!grid.cursor_style().visible);
    assert!(grid.has_foreground_child_state());

    grid.on_child_exit(&mut viewport);

    assert!(!grid.is_alternate_screen());
    assert!(!grid.modes().mouse_reporting());
    assert!(!grid.modes().focus_reporting());
    assert!(!grid.modes().sync_output());
    assert!(grid.cursor_style().visible);
    assert_eq!(grid.modes().kitty_query_flags(), 0);
    // Session-scoped modes and primary screen content survive child exit.
    assert!(grid.modes().bracketed_paste());
    assert_eq!(grid.cell(0, 0).codepoint, 's' as u32);
    assert!(!grid.has_foreground_child_state());
}
