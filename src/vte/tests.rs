use super::sgr::xterm_256_to_rgb;
use super::*;
use crate::layout::bsp::{CellPx, GridPos, GridSize};
use crate::parser::SmuxParser;
use crate::ui::compositor::Viewport;
use rstest::{fixture, rstest};
use std::os::fd::{AsRawFd, OwnedFd};

struct TestVte {
    grid: PaneGrid,
    scrollback: Buffer,
    viewport: Viewport,
    status: ProgramStatus,
    parser: SmuxParser,
    pipe_r: Option<OwnedFd>,
    _pipe_w: Option<OwnedFd>,
}

impl TestVte {
    fn new(cols: usize, rows: usize) -> Self {
        Self::build(cols, rows, None)
    }

    fn with_pipe(cols: usize, rows: usize) -> Self {
        let pipe = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        Self::build(cols, rows, Some(pipe))
    }

    fn build(cols: usize, rows: usize, pipe: Option<(OwnedFd, OwnedFd)>) -> Self {
        let (pipe_r, pipe_w) = match pipe {
            Some((r, w)) => (Some(r), Some(w)),
            None => (None, None),
        };
        let reply_fd = pipe_w.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        Self {
            grid: PaneGrid::new(GridSize::new(cols, rows), reply_fd),
            scrollback: Buffer::new(100, cols).unwrap(),
            viewport: Viewport::new(
                0,
                0,
                u16::try_from(cols).unwrap(),
                u16::try_from(rows).unwrap(),
            ),
            status: ProgramStatus::new(),
            parser: SmuxParser::new(),
            pipe_r,
            _pipe_w: pipe_w,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        let mut dispatcher = VteDispatcher {
            grid: &mut self.grid,
            scrollback: &mut self.scrollback,
            viewport: &mut self.viewport,
            status_store: &mut self.status,
        };
        self.parser.advance(&mut dispatcher, bytes);
    }

    fn feed_all(&mut self, streams: &[&str]) {
        for stream in streams {
            self.feed(stream.as_bytes());
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        self.grid
            .resize(GridSize::new(cols, rows), &mut self.scrollback);
    }

    fn try_read_reply(&self) -> Result<Vec<u8>, rustix::io::Errno> {
        let pipe_r = self.pipe_r.as_ref().expect("TestVte created without pipe");
        let mut buf = [0u8; 256];
        let n = rustix::io::read(pipe_r, &mut buf)?;
        Ok(buf[..n].to_vec())
    }

    fn read_reply(&self) -> Vec<u8> {
        self.try_read_reply().unwrap()
    }

    fn reply_fd(&self) -> PtyReplyFd {
        PtyReplyFd(self._pipe_w.as_ref().expect("TestVte created without pipe").as_raw_fd())
    }
}

#[fixture]
fn vte(#[default(40)] cols: usize, #[default(20)] rows: usize) -> TestVte {
    TestVte::new(cols, rows)
}

#[fixture]
fn vte_pipe(#[default(40)] cols: usize, #[default(20)] rows: usize) -> TestVte {
    TestVte::with_pipe(cols, rows)
}

#[rstest]
#[case::black(0, 0x0000_00FF)]
#[case::red(1, 0xCC00_00FF)]
#[case::bright_white(15, 0xEEEE_ECFF)]
fn test_xterm_256_colors(#[case] idx: u8, #[case] expected: u32) {
    assert_eq!(xterm_256_to_rgb(idx), expected);
    assert_ne!(xterm_256_to_rgb(16), 0);
    assert_ne!(xterm_256_to_rgb(232), 0);
}

#[rstest]
fn test_vte_scrolling_and_margins(#[with(20, 10)] mut vte: TestVte) {
    // Write line 0, 1, 2
    vte.feed(b"Line 0\r\nLine 1\r\nLine 2");
    assert_eq!(vte.grid.cursor.pos.row, 2);

    // Set scroll region rows 1 to 5 (1-based: \x1b[2;6r)
    vte.feed(b"\x1b[2;6r");
    assert_eq!(vte.grid.screen.scroll_top, 1);
    assert_eq!(vte.grid.screen.scroll_bottom, 5);

    // Reverse Index at top of region should scroll region down
    vte.grid.cursor.pos.row = 1;
    vte.feed(b"\x1bM");
    // Row 1 should now be cleared
    assert_eq!(vte.grid.cell(1, 0).codepoint, 0);

    // Reset scroll region (\x1b[r)
    vte.feed(b"\x1b[r");
    assert_eq!(vte.grid.screen.scroll_top, 0);
    assert_eq!(vte.grid.screen.scroll_bottom, 9);
}

#[rstest]
fn test_vte_cursor_addressing(mut vte: TestVte) {
    // Move to row 5, col 12 (1-based: \x1b[5;12H)
    vte.feed(b"\x1b[5;12H");
    assert_eq!(vte.grid.cursor.pos.row, 4);
    assert_eq!(vte.grid.cursor.pos.col, 11);

    // CHA (move to column 25: \x1b[25G)
    vte.feed(b"\x1b[25G");
    assert_eq!(vte.grid.cursor.pos.col, 24);

    // VPA (move to row 8: \x1b[8d)
    vte.feed(b"\x1b[8d");
    assert_eq!(vte.grid.cursor.pos.row, 7);

    // HPA (move to column 15 using \x1b[15`):
    vte.feed(b"\x1b[15`");
    assert_eq!(vte.grid.cursor.pos.col, 14);

    // CNL (Cursor Next Line 3 lines down, col 0: \x1b[3E):
    vte.feed(b"\x1b[3E");
    assert_eq!(vte.grid.cursor.pos.row, 10);
    assert_eq!(vte.grid.cursor.pos.col, 0);

    // CPL (Cursor Preceding Line 2 lines up, col 0: \x1b[2F):
    vte.feed(b"\x1b[2F");
    assert_eq!(vte.grid.cursor.pos.row, 8);
    assert_eq!(vte.grid.cursor.pos.col, 0);

    // CHT (Cursor Forward Tabulation 2 stops from col 0 -> col 16: \x1b[2I):
    vte.feed(b"\x1b[2I");
    assert_eq!(vte.grid.cursor.pos.col, 16);

    // CBT (Cursor Backward Tabulation 1 stop -> col 8: \x1b[1Z):
    vte.feed(b"\x1b[1Z");
    assert_eq!(vte.grid.cursor.pos.col, 8);
}

#[rstest]
fn test_vte_pacman_multibar_cpl_cnl_progress(#[with(80, 24)] mut vte: TestVte) {
    // Simulate pacman multibar initial rendering:
    vte.feed(b"pkg1\r\npkg2\r\nTotal (0/2)\r\n");

    assert_eq!(vte.grid.cursor.pos.row, 3);
    assert_eq!(vte.grid.cursor.pos.col, 0);

    // Pacman moves up 3 lines to update pkg1 using \x1b[3F (CPL 3 lines up)
    vte.feed(b"\x1b[3F");
    assert_eq!(vte.grid.cursor.pos.row, 0);
    assert_eq!(vte.grid.cursor.pos.col, 0);

    // Pacman clears line with \x1b[K and writes updated progress
    vte.feed(b"\x1b[Kpkg1 [======>    ] 50%");
    let row0 = vte.grid.row_cells(0);
    let text0: String = row0[..22]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text0, "pkg1 [======>    ] 50%");

    // Pacman moves down 1 line to update pkg2 using \x1b[1E (CNL 1 line down)
    vte.feed(b"\x1b[1E");
    assert_eq!(vte.grid.cursor.pos.row, 1);
    assert_eq!(vte.grid.cursor.pos.col, 0);

    // Pacman clears line with \x1b[K and writes updated progress
    vte.feed(b"\x1b[Kpkg2 [=========> ] 75%");
    let row1 = vte.grid.row_cells(1);
    let text1: String = row1[..22]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text1, "pkg2 [=========> ] 75%");

    // Pacman moves down 1 line to update Total using \x1b[1E
    vte.feed(b"\x1b[1E");
    assert_eq!(vte.grid.cursor.pos.row, 2);
    assert_eq!(vte.grid.cursor.pos.col, 0);
    vte.feed(b"\x1b[KTotal (1/2) 62%");
    let row2 = vte.grid.row_cells(2);
    let text2: String = row2[..15]
        .iter()
        .map(|c| char::from_u32(c.codepoint).unwrap_or(' '))
        .collect();
    assert_eq!(text2, "Total (1/2) 62%");
}

#[rstest]
#[case::dsr_5n(b"\x1b[5n", b"\x1b[0n")]
#[case::osc_11_bg_query(b"\x1b]11;?\x1b\\", b"\x1b]11;rgb:0000/0000/0000\x1b\\")]
#[case::kitty_kbd_query(b"\x1b[?u", b"\x1b[?0u")]
#[case::decrqm_2026_reset(b"\x1b[?2026$p", b"\x1b[?2026;2$y")]
#[case::decrqm_2026_set(b"\x1b[?2026h\x1b[?2026$p", b"\x1b[?2026;1$y")]
#[case::osc_52_empty_query(b"\x1b]52;c;?\x1b\\", b"\x1b]52;c;\x1b\\")]
#[case::osc_996_dark(b"\x1b[?996n", b"\x1b[?997;1n")]
fn test_vte_query_replies(mut vte_pipe: TestVte, #[case] input: &[u8], #[case] expected: &[u8]) {
    vte_pipe.feed(input);
    assert_eq!(vte_pipe.read_reply(), expected);
}

#[rstest]
fn test_xtsave_xtrestore_bracketed_paste(mut vte: TestVte) {
    // Enable + save (2004 on), disable, restore.
    vte.feed(b"\x1b[?2004h\x1b[?2004s");
    assert!(vte.grid.modes.bracketed_paste());

    vte.feed(b"\x1b[?2004l");
    assert!(!vte.grid.modes.bracketed_paste());

    vte.feed(b"\x1b[?2004u");
    assert!(
        vte.grid.modes.bracketed_paste(),
        "XTRESTORE must restore the saved 2004 state"
    );
}

#[rstest]
fn test_kitty_query_answered_only_without_params(mut vte_pipe: TestVte) {
    // \x1b[?2004u (XTRESTORE) must NOT be answered with the kitty reply.
    vte_pipe.feed(b"\x1b[?2004u");
    match vte_pipe.try_read_reply() {
        Err(rustix::io::Errno::AGAIN) => {} // correct: nothing written
        Ok(reply) => panic!("XTRESTORE must not be answered as a kitty query: {reply:?}"),
        Err(e) => panic!("unexpected error: {e}"),
    }
}

#[rstest]
fn test_vte_dec_line_drawing(mut vte: TestVte) {
    // Switch to DEC Line Drawing: \x1b(0
    vte.feed(b"\x1b(0lqqk\r\nx  x\r\nmqqj");
    assert_eq!(vte.grid.screen.cells[0].codepoint, '┌' as u32);
    assert_eq!(vte.grid.screen.cells[1].codepoint, '─' as u32);
    assert_eq!(vte.grid.screen.cells[2].codepoint, '─' as u32);
    assert_eq!(vte.grid.screen.cells[3].codepoint, '┐' as u32);

    // Switch back to US-ASCII: \x1b(B
    vte.feed(b"\x1b(B\r\nlqqk");
    let start = 3 * 40;
    assert_eq!(vte.grid.screen.cells[start].codepoint, 'l' as u32);
    assert_eq!(vte.grid.screen.cells[start + 1].codepoint, 'q' as u32);
}

#[rstest]
fn test_vte_ris_and_decstr(mut vte: TestVte) {
    // Set alternate screen, restrict margins, write some text, move cursor
    vte.feed(b"\x1b[?1049h\x1b[2;10r\x1b[5;5HHello");
    assert!(vte.grid.is_alternate_screen());
    assert_eq!(vte.grid.screen.scroll_top, 1);
    assert_eq!(vte.grid.screen.scroll_bottom, 9);
    assert_eq!(vte.grid.screen.cells[4 * 40 + 4].codepoint, 'H' as u32);

    // Send RIS (\x1bc)
    vte.feed(b"\x1bc");
    assert!(!vte.grid.is_alternate_screen());
    assert_eq!(vte.grid.screen.scroll_top, 0);
    assert_eq!(vte.grid.screen.scroll_bottom, 19);
    assert_eq!(vte.grid.cursor.pos.col, 0);
    assert_eq!(vte.grid.cursor.pos.row, 0);
    // Cells should be cleared
    assert_eq!(vte.grid.screen.cells[4 * 40 + 4].codepoint, 0);

    // Test DECSTR (\x1b[!p)
    vte.feed(b"\x1b[3;8r\x1b[?1h\x1b[10;15H");
    assert_eq!(vte.grid.screen.scroll_top, 2);
    assert_eq!(vte.grid.screen.scroll_bottom, 7);
    assert_eq!(vte.grid.cursor.pos.row, 9);
    assert_eq!(vte.grid.cursor.pos.col, 14);
    assert!(vte.grid.modes.cursor_key_mode());

    vte.feed(b"\x1b[!p");
    assert_eq!(vte.grid.screen.scroll_top, 0);
    assert_eq!(vte.grid.screen.scroll_bottom, 19);
    assert!(!vte.grid.modes.cursor_key_mode());
    // Cursor position must NOT be reset by DECSTR
    assert_eq!(vte.grid.cursor.pos.row, 9);
    assert_eq!(vte.grid.cursor.pos.col, 14);

    // Test ED 3 clears scrollback
    vte.scrollback.append_line(&vec![TerminalCell::default(); 40]);
    assert_eq!(vte.scrollback.head(), 1);
    vte.feed(b"\x1b[3J");
    assert_eq!(vte.scrollback.head(), 0);

    // Test Delete Line (DL: \x1b[M) does NOT append to scrollback even at row 0
    vte.feed(b"\x1b[1;1H\x1b[M");
    assert_eq!(
        vte.scrollback.head(),
        0,
        "Delete Line must never pollute scrollback history"
    );

    // Test DECSC (\x1b7) saves pen and DECRC (\x1b8) restores pen
    vte.feed(b"\x1b[31m\x1b7\x1b[32m");
    assert_eq!(vte.grid.cursor.pen.fg, crate::term::pen::color::ansi(2)); // Green
    vte.feed(b"\x1b8");
    assert_eq!(vte.grid.cursor.pen.fg, crate::term::pen::color::ansi(1)); // Red restored
}

#[rstest]
fn test_alternate_screen_resize_and_restore_cleanliness(mut vte: TestVte) {
    // 1. Write in primary screen
    vte.feed(b"PrimaryLine1\r\nPrimaryLine2");
    assert_eq!(vte.grid.screen.cells[0].codepoint, 'P' as u32);
    assert_eq!(vte.grid.screen.cells[40].codepoint, 'P' as u32);

    // 2. Switch to alternate screen (?1049h)
    vte.feed(b"\x1b[?1049h");
    assert!(vte.grid.is_alternate_screen());
    assert_eq!(vte.grid.screen.cells[0].codepoint, 0);

    // 3. Write in alternate screen (simulate nvtop/btop)
    vte.feed(b"NvtopGraphLine");
    assert_eq!(vte.grid.screen.cells[0].codepoint, 'N' as u32);

    // 4. Resize while in alternate screen from 40x20 to 60x30
    vte.resize(60, 30);
    assert_eq!(vte.grid.screen.width, 60);
    assert_eq!(vte.grid.screen.height, 30);

    // 5. Exit alternate screen (?1049l)
    vte.feed(b"\x1b[?1049l");
    assert!(!vte.grid.is_alternate_screen());

    // 6. Verify 2D coordinate preservation without memory skew:
    // Row 0 col 0 should be 'P', row 1 col 0 should be 'P' (at index 1 * 60 = 60, NOT skewed at 40!)
    assert_eq!(vte.grid.screen.cells[0].codepoint, 'P' as u32);
    assert_eq!(vte.grid.screen.cells[60].codepoint, 'P' as u32);
    assert_eq!(vte.grid.screen.cells[11].codepoint, '1' as u32);
    assert_eq!(vte.grid.screen.cells[60 + 11].codepoint, '2' as u32);

    // 7. Verify trailing cells are completely cleared to default (no nvtop graph leftovers)
    for r in 2..30 {
        for c in 0..60 {
            assert_eq!(
                vte.grid.screen.cells[r * 60 + c].codepoint,
                0,
                "Row {r} col {c} should be clean default",
            );
        }
    }
}

#[rstest]
fn test_vte_wide_char_overwrite(mut vte: TestVte) {
    // Print a wide char at col 0: Korean '가' (codepoint 0xAC00)
    vte.feed("가".as_bytes());
    assert_eq!(vte.grid.screen.cells[0].codepoint, 0xAC00);
    assert_eq!(vte.grid.screen.cells[0].width, 2);
    assert_eq!(vte.grid.screen.cells[1].width, 0);
    assert_eq!(vte.grid.screen.cells[1].flags, 1); // Spacer

    // Overwrite col 0 with single char 'X'
    vte.feed(b"\rX");
    assert_eq!(vte.grid.screen.cells[0].codepoint, 'X' as u32);
    assert_eq!(vte.grid.screen.cells[0].width, 1);
    // Spacer at col 1 must have been cleared!
    assert_eq!(vte.grid.screen.cells[1].flags, 0);
    assert_eq!(vte.grid.screen.cells[1].codepoint, 0);
}

#[rstest]
fn test_vte_sgr_empty_param_reset_and_bce(mut vte: TestVte) {
    // 1. Set TrueColor BG (e.g. #27272E) and reverse video
    vte.feed(b"\x1b[7;48;2;39;39;46m");
    assert_eq!(
        vte.grid.cursor.pen.attr & crate::term::pen::attr::REVERSE,
        crate::term::pen::attr::REVERSE
    );
    assert_eq!(
        vte.grid.cursor.pen.bg,
        crate::term::pen::color::rgb(39, 39, 46)
    );

    // 2. Erase line (EL 0) should erase with active pen bg (BCE)
    vte.feed(b"\x1b[K");
    assert_eq!(
        vte.grid.screen.cells[0].bg_color,
        crate::term::pen::color::rgb(39, 39, 46)
    );

    // 3. Reset via empty \x1b[m (omitted parameter)
    vte.feed(b"\x1b[m");
    assert_eq!(vte.grid.cursor.pen, Pen::DEFAULT);
    assert_eq!(vte.grid.cursor.pen.bg, 0x0000_0000);
    assert_eq!(vte.grid.cursor.pen.attr, 0);

    // 4. Following EL should erase with default background (0)
    vte.grid.cursor.pos.col = 5;
    vte.feed(b"\x1b[K");
    assert_eq!(vte.grid.screen.cells[5].bg_color, 0x0000_0000);
}

#[rstest]
#[case::semicolon_fg(b"\x1b[38;2;100;150;200m", true, crate::term::pen::color::rgb(100, 150, 200))]
#[case::colon_colorspace_fg(b"\x1b[38:2::10:20:30m", true, crate::term::pen::color::rgb(10, 20, 30))]
#[case::colon_fg(b"\x1b[38:2:50:60:70m", true, crate::term::pen::color::rgb(50, 60, 70))]
#[case::colon_bg(b"\x1b[48:2::80:90:100m", false, crate::term::pen::color::rgb(80, 90, 100))]
#[case::colon_256_fg(b"\x1b[38:5:196m", true, crate::term::pen::color::indexed256(196))]
fn test_vte_truecolor_colon_and_semicolon_syntax(
    mut vte: TestVte,
    #[case] seq: &[u8],
    #[case] is_fg: bool,
    #[case] expected: u32,
) {
    vte.feed(seq);
    let actual = if is_fg {
        vte.grid.cursor.pen.fg
    } else {
        vte.grid.cursor.pen.bg
    };
    assert_eq!(actual, expected);
}

#[rstest]
#[case::url_encoded_host(b"\x1b]7;file://myhost/home/user/my%20project\x1b\\", "/home/user/my project")]
#[case::local_bel(b"\x1b]7;file:///var/log\x07", "/var/log")]
fn test_vte_osc_7_cwd_parsing(mut vte: TestVte, #[case] seq: &[u8], #[case] expected: &str) {
    vte.feed(seq);
    assert_eq!(
        vte.grid.host.cwd().cloned(),
        Some(std::path::PathBuf::from(expected))
    );
}

#[rstest]
fn test_vte_osc_52_clipboard_write(mut vte: TestVte) {
    // Child clipboard write forwards sanitized OSC 52 payload to HostEvent; control chars dropped.
    vte.feed(b"\x1b]52;c;aGVsbG8=\x07");
    vte.feed(b"\x1b]52;c;bad\x1bpayload\x07");
    assert_eq!(
        vte.grid.host_mut().drain_events().collect::<Vec<_>>(),
        vec![HostEvent::ClipboardWrite {
            target: "c".into(),
            data: "aGVsbG8=".into(),
        }]
    );
}

#[rstest]
fn test_vte_xtgettcap_dcs_query(mut vte_pipe: TestVte) {
    // Query RGB (524742), Tc (5463), and unknown "foo" (666f6f)
    vte_pipe.feed(b"\x1bP+q524742;5463;666f6f\x1b\\");

    let reply = vte_pipe.read_reply();
    let out = std::str::from_utf8(&reply).unwrap();
    assert!(
        out.contains("\x1bP1+r524742=382f382f38\x1b\\"),
        "got {out:?}"
    );
    assert!(out.contains("\x1bP1+r5463\x1b\\"), "got {out:?}");
    assert!(out.contains("\x1bP0+r666f6f\x1b\\"), "got {out:?}");
}

#[rstest]
fn test_vte_decom_origin_mode_and_right_margin_cpr(#[with(5, 10)] mut vte_pipe: TestVte) {
    // DECSTBM rows 3..=7 (1-based: 3;7) + DECOM (?6h) + CUP 1;1H
    vte_pipe.feed(b"\x1b[3;7r\x1b[?6h\x1b[1;1H");
    assert_eq!(vte_pipe.grid.cursor.pos.row, 2);
    assert_eq!(vte_pipe.grid.cursor.pos.col, 0);

    // CUP 99;1H must clamp to scroll_bottom (6)
    vte_pipe.feed(b"\x1b[99;1H");
    assert_eq!(vte_pipe.grid.cursor.pos.row, 6);

    // Reset DECOM (?6l) and write 5 chars filling 5-col width, then query CPR
    vte_pipe.feed(b"\x1b[?6l\x1b[1;1HABCDE\x1b[6n");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[1;5R");
}

#[rstest]
fn test_vte_rep_sgr_undercurl_and_osc_8_9_133_777(#[with(40, 10)] mut vte: TestVte) {
    // REP: 'A' followed by CSI 4 b -> "AAAAA"
    vte.feed(b"A\x1b[4b");
    for col in 0..5 {
        assert_eq!(vte.grid.cell(0, col).codepoint, 'A' as u32);
    }

    // SGR 4:3 (curly underline) + SGR 58;2;255;0;0 (red underline color)
    vte.feed(b"\x1b[4:3;58;2;255;0;0mX\x1b[59;24m");
    let c = vte.grid.cell(0, 5);
    assert_eq!(crate::term::pen::attr::underline_style(c.attr), 3);
    assert_ne!(c.attr & crate::term::pen::attr::UNDERLINE, 0);
    assert_eq!(vte.grid.extras.ul_color(), 0);

    // OSC 8, OSC 9;4, OSC 133, OSC 777
    vte.feed(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\");
    assert_eq!(
        vte.grid.extras.hyperlinks(),
        &["https://example.com".to_string()]
    );
    assert_eq!(vte.grid.extras.active_hyperlink(), None);

    vte.feed(b"\x1b]9;4;1;42\x07");
    assert_eq!(vte.grid.host.osc9_progress(), Some((1, 42)));
    vte.feed(b"\x1b]9;4;0\x07");
    assert_eq!(vte.grid.host.osc9_progress(), None);

    vte.feed(b"\x1b]133;A\x07\x1b]133;D;0\x07");
    assert_eq!(vte.grid.host.semantic_prompts().len(), 2);
    assert_eq!(vte.grid.host.semantic_prompts()[1].1, b'D');
    assert_eq!(vte.grid.host.semantic_prompts()[1].2, Some(0));

    vte.feed(b"\x1b]777;notify;Build;Done\x07");
    assert_eq!(
        vte.grid.host.pending_events(),
        &[HostEvent::Notification {
            title: "Build".into(),
            msg: "Done".into()
        }]
    );
}

#[rstest]
fn test_vte_kitty_kbd_stack_and_apc_graphics_query(mut vte_pipe: TestVte) {
    // Push Kitty keyboard flags 1, OR 2 (=3), query (?u), pop (<1), query (?u)
    vte_pipe.feed(b"\x1b[>1u\x1b[=2;2u\x1b[?u");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[?3u");

    vte_pipe.feed(b"\x1b[<1u\x1b[?u");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[?0u");

    // Kitty Graphics query (a=q, i=31) only replies OK when host supports Kitty graphics
    let mut host = HostBridge::default();
    DcsApcHandler {
        host: &mut host,
        reply: vte_pipe.reply_fd(),
        cursor_pos: GridPos::ZERO,
        kitty_graphics: false,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA");
    assert!(vte_pipe.try_read_reply().is_err());

    DcsApcHandler {
        host: &mut host,
        reply: vte_pipe.reply_fd(),
        cursor_pos: GridPos::ZERO,
        kitty_graphics: true,
        cell_px: CellPx::DEFAULT,
        screen: GridSize::new(80, 24),
    }
    .dispatch_apc(b"Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA");
    assert_eq!(vte_pipe.read_reply(), b"\x1b_Gi=31;OK\x1b\\");
}

#[rstest]
fn test_vte_apc_graphics_ledger_lifecycle(vte_pipe: TestVte) {
    // docs/65 wiring test: dispatch_apc must forward AND keep the ledger.
    let mut host = HostBridge::default();

    DcsApcHandler {
        host: &mut host,
        reply: vte_pipe.reply_fd(),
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
        reply: vte_pipe.reply_fd(),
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
        reply: vte_pipe.reply_fd(),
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
}

#[rstest]
fn test_vte_mode_2048_2031_996n_osc22_and_modify_other_keys(#[with(80, 24)] mut vte_pipe: TestVte) {
    // Mode 2048 enable + resize notification
    vte_pipe.feed(b"\x1b[?2048h");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[48;24;80;0;0t");

    vte_pipe.resize(100, 30);
    assert_eq!(vte_pipe.read_reply(), b"\x1b[48;30;100;0;0t");

    // Color scheme query (dark -> 1, light -> 2)
    vte_pipe.feed(b"\x1b[?996n");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[?997;1n");

    *vte_pipe.grid.host.color_scheme_mut() = crate::vte::host::ColorScheme::Light;
    vte_pipe.feed(b"\x1b[?996n");
    assert_eq!(vte_pipe.read_reply(), b"\x1b[?997;2n");

    // OSC 22 pointer shape & modifyOtherKeys (must not alter Pen)
    vte_pipe.feed(b"\x1b]22;pointer\x1b\\\x1b[>4;2m");
    assert_eq!(vte_pipe.grid.host.pointer_shape(), Some("pointer"));
    assert_eq!(
        vte_pipe.grid.host.pending_events(),
        &[HostEvent::PointerShape("pointer".into())]
    );
    assert_eq!(vte_pipe.grid.modes.modify_other_keys(), 2);
    assert_eq!(vte_pipe.grid.cursor.pen, Pen::DEFAULT);
}

#[rstest]
fn test_vte_sixel_dcs_and_mode_2027_grapheme_clustering(#[with(40, 10)] mut vte: TestVte) {
    // Sixel DCS captures cursor position at dispatch time (even if cursor moves later)
    vte.feed(b"\x1b[3;6H\x1bP0;1q\"1;1;10;10#0~-\x1b\\\x1b[9;21H");
    assert_eq!(vte.grid.host.pending_events().len(), 1);
    assert!(matches!(
        &vte.grid.host.pending_events()[0],
        HostEvent::Sixel { pos, data } if *pos == GridPos::new(5, 2) && data.starts_with(b"\x1bP0;1q")
    ));
    vte.feed(b"\x1b[1;1H");

    // Mode 2027 grapheme clustering: ZWJ family/coder emoji stays in 1 cell
    vte.feed("\x1b[?2027h👨\u{200D}💻".as_bytes());
    assert!(vte.grid.modes.grapheme_clustering());
    let c = vte.grid.cell(0, 0);
    assert_ne!(c.flags & crate::term::cell::FLAG_GRAPHEME, 0);
    assert_eq!(
        vte.grid.extras.grapheme_pool()[c.codepoint as usize],
        "👨\u{200D}💻"
    );
    assert_eq!(vte.grid.cursor.pos.col, 2); // Wide emoji = 2 cols, NOT 4
}

#[rstest]
fn test_vertical_shrink_preserves_bottom_content_and_pushes_to_scrollback(
    #[with(40, 10)] mut vte: TestVte,
) {
    for i in 0..8 {
        vte.feed(format!("row-{i}\r\n").as_bytes());
    }
    vte.feed(b"row-8");
    assert_eq!(vte.scrollback.head(), 0);
    assert_eq!(vte.grid.cursor.pos.row, 8);

    // Shrink height from 10 to 5: cursor is on row 8, so 4 rows (row-0..row-3) must scroll into scrollback
    vte.resize(40, 5);
    assert_eq!(vte.scrollback.head(), 4);
    assert_eq!(vte.grid.cursor.pos.row, 4);

    let sb0: String = vte
        .scrollback
        .line(0)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(sb0, "row-0");
    let live0: String = vte
        .grid
        .row_cells(0)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(live0, "row-4");
    let live4: String = vte
        .grid
        .row_cells(4)
        .iter()
        .take(5)
        .filter_map(|c| char::from_u32(c.codepoint))
        .collect();
    assert_eq!(live4, "row-8");
}

#[rstest]
fn test_alt_screen_shrink_preserves_saved_primary_scrollback_and_clips_wide_edge(
    #[with(6, 6)] mut vte: TestVte,
) {
    // Primary screen: rows 0..4, with a wide char at cols 4..6 on row 4
    for i in 0..4 {
        vte.feed(format!("p-{i}\r\n").as_bytes());
    }
    vte.feed("abcd가".as_bytes());
    // Enter alt screen and shrink while in alt screen (6x6 -> 5x3)
    vte.feed(b"\x1b[?1049h");
    vte.resize(5, 3);

    // Saved primary had 5 active rows -> 2 rows (p-0, p-1) must be flushed to scrollback
    assert_eq!(vte.scrollback.head(), 2);

    vte.feed(b"\x1b[?1049l");
    // Bottom of restored primary must have 'abcd' and the sliced wide char at col 4 blanked (width != 2)
    assert_eq!(vte.grid.cell(2, 0).codepoint, 'a' as u32);
    assert_eq!(vte.grid.cell(2, 4).codepoint, 0);
    assert_eq!(vte.grid.cell(2, 4).width, 0);
}

#[rstest]
fn test_vs16_promotion_basic(#[with(20, 5)] mut vte: TestVte) {
    vte.feed("a\u{26A0}\u{FE0F}b".as_bytes());
    assert_eq!(vte.grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(vte.grid.cell(0, 1).codepoint, 0x26A0);
    assert_eq!(vte.grid.cell(0, 1).width, 2, "VS16 must promote base to wide");
    assert_eq!(vte.grid.cell(0, 2).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(vte.grid.cell(0, 2).width, 0);
    assert_eq!(vte.grid.cell(0, 3).codepoint, 'b' as u32);
    assert_eq!(vte.grid.cursor_pos().col, 4);
    assert!(vte.grid.is_row_wide(0));
    assert_eq!(vte.viewport.cursor().col, 4);
}

#[rstest]
fn test_vs16_text_alignment(#[with(40, 5)] mut vte: TestVte) {
    // docs/59 §1.1 regression: text following ⚠️ must not phase-shift.
    vte.feed("print(\" \u{26A0}\u{FE0F} Google Sheets\")".as_bytes());
    assert_eq!(vte.grid.cell(0, 8).codepoint, 0x26A0);
    assert_eq!(vte.grid.cell(0, 8).width, 2);
    assert_eq!(vte.grid.cell(0, 11).codepoint, 'G' as u32);
    assert_eq!(vte.grid.cell(0, 18).codepoint, 'S' as u32);
    assert_eq!(vte.grid.cell(0, 25).codepoint, ')' as u32);
    assert_eq!(vte.grid.cursor_pos().col, 26);
}

#[rstest]
fn test_vs16_row_edge_no_promotion(#[with(3, 5)] mut vte: TestVte) {
    // Base committed at the last column: host cannot widen retroactively.
    vte.feed("ab\u{26A0}\u{FE0F}".as_bytes());
    assert_eq!(vte.grid.cell(0, 2).codepoint, 0x26A0);
    assert_eq!(
        vte.grid.cell(0, 2).width,
        1,
        "no room for spacer: promotion skipped"
    );
    assert_eq!(vte.grid.cursor_pos().col, 3);
}

#[rstest]
#[case::after_wide_noop("\u{2705}\u{FE0F}", 0, 2)]
#[case::keycap_promotion("#\u{FE0F}\u{20E3}x", 'x' as u32, 3)]
#[case::rep_after_promotion_noop("\u{26A0}\u{FE0F}\x1b[2b", 0, 2)]
fn test_vs16_pair_cases(
    #[with(20, 5)] mut vte: TestVte,
    #[case] stream: &str,
    #[case] expected_col2: u32,
    #[case] expected_cursor_col: usize,
) {
    vte.feed(stream.as_bytes());
    assert_eq!(vte.grid.cell(0, 0).width, 2);
    assert_eq!(vte.grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(vte.grid.cell(0, 2).codepoint, expected_col2);
    assert_eq!(vte.grid.cursor_pos().col, expected_cursor_col);
}

#[rstest]
fn test_vs16_mode2027_anchor_promotion(#[with(20, 5)] mut vte: TestVte) {
    vte.feed("\x1b[?2027h\u{26A0}\u{FE0F}x".as_bytes());
    let anchor = vte.grid.cell(0, 0);
    assert_eq!(
        anchor.flags & crate::term::cell::FLAG_GRAPHEME,
        crate::term::cell::FLAG_GRAPHEME
    );
    assert_eq!(
        anchor.width, 2,
        "pool anchor must widen to match emitted cluster"
    );
    assert_eq!(
        vte.grid.grapheme_pool()[anchor.codepoint as usize],
        "\u{26A0}\u{FE0F}"
    );
    assert_eq!(vte.grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(vte.grid.cell(0, 2).codepoint, 'x' as u32);
    assert_eq!(vte.grid.cursor_pos().col, 3);
}

#[rstest]
fn test_vs16_mode2027_stale_anchor_guard(#[with(20, 5)] mut vte: TestVte) {
    // CUP between base and VS16: append must NOT write the off-cursor anchor.
    vte.feed("\x1b[?2027h\u{26A0}\x1b[1;10H\u{FE0F}".as_bytes());
    assert_eq!(vte.grid.cell(0, 0).width, 1, "stale anchor stays untouched");
    assert_eq!(vte.grid.cell(0, 0).flags & crate::term::cell::FLAG_GRAPHEME, 0);
    assert_eq!(vte.grid.cell(0, 9).codepoint, 0);
    assert_eq!(vte.grid.cursor_pos().col, 9);
}

#[rstest]
#[case::el0("ab\u{6F22}\x1b[1;4H\x1b[K", false)]
#[case::ech("ab\u{6F22}x\x1b[1;4H\x1b[2X", true)]
fn test_erase_on_wide_spacer_repairs_pair(
    #[with(10, 5)] mut vte: TestVte,
    #[case] stream: &str,
    #[case] check_col4: bool,
) {
    // EL 0 / ECH starting on a spacer erases the WHOLE pair, never half of it.
    vte.feed(stream.as_bytes());
    assert_eq!(vte.grid.cell(0, 1).codepoint, 'b' as u32);
    assert_eq!(
        vte.grid.cell(0, 2).codepoint,
        0,
        "wide primary must be erased with its spacer"
    );
    assert_eq!(vte.grid.cell(0, 2).width, 0);
    assert_eq!(vte.grid.cell(0, 3).codepoint, 0);
    if check_col4 {
        assert_eq!(vte.grid.cell(0, 4).codepoint, 0, "x inside the ECH span erased");
    }
}

#[rstest]
fn test_ed0_preserves_wide_row_mask(#[with(6, 5)] mut vte: TestVte) {
    // Partial ED 0 keeps the wide-row mask truthful: surviving pairs left of
    // the cursor must still force the ASCII bulk-fill's safety scan.
    vte.feed("\u{6F22}x\x1b[1;4H\x1b[J".as_bytes());
    assert!(
        vte.grid.is_row_wide(0),
        "mask must survive partial erase"
    );
    assert_eq!(vte.grid.cell(0, 0).width, 2);
    assert_eq!(vte.grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
    assert_eq!(vte.grid.cell(0, 2).codepoint, 'x' as u32);
    // Bulk ASCII after the erased zone: fast fill must not clobber cols 0..2.
    vte.feed(b"abcd");
    assert_eq!(
        vte.grid.cell(0, 0).width,
        2,
        "pair survived bulk ASCII fill"
    );
    assert_eq!(vte.grid.cell(0, 1).flags, crate::term::cell::FLAG_WIDE_SPACER);
}

#[rstest]
fn test_dch_pair_atomic(#[with(10, 5)] mut vte: TestVte) {
    // DCH from a spacer deletes the whole pair; the tail shifts intact.
    vte.feed("ab\u{6F22}c\x1b[1;4H\x1b[P".as_bytes());
    assert_eq!(vte.grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(vte.grid.cell(0, 1).codepoint, 'b' as u32);
    assert_eq!(vte.grid.cell(0, 2).codepoint, 'c' as u32);
    assert_eq!(vte.grid.cell(0, 3).codepoint, 0);
    assert_eq!(vte.grid.cell(0, 2).flags & crate::term::cell::FLAG_WIDE_SPACER, 0);
}

#[rstest]
fn test_ich_edge_truncation(#[with(6, 5)] mut vte: TestVte) {
    // ICH pushing a pair off the row edge blanks the clipped primary (O(1),
    // same rule as resize_matrix); no orphan primary survives at the edge.
    vte.feed("ab\u{6F22}\x1b[1;3H\x1b[3@".as_bytes());
    assert_eq!(vte.grid.cell(0, 0).codepoint, 'a' as u32);
    assert_eq!(vte.grid.cell(0, 1).codepoint, 'b' as u32);
    for col in 2..6 {
        assert_ne!(
            vte.grid.cell(0, col).width,
            2,
            "no clipped primary may survive at col {col}"
        );
    }
}

#[rstest]
#[case::osc9_text(&["\x1b]9;opencode needs input\x07"], "", "opencode needs input")]
#[case::osc99_two_stage(
    &["\x1b]99;i=7:d=0;Deploy\x1b\\", "\x1b]99;i=7:p=body;waiting on y/n\x1b\\"],
    "Deploy",
    "waiting on y/n"
)]
#[case::osc99_single_stage(&["\x1b]99;;Immediate\x1b\\"], "", "Immediate")]
#[case::osc99_id_mismatch(
    &["\x1b]99;i=1:d=0;Stale\x1b\\", "\x1b]99;i=2:p=body;Fresh\x1b\\"],
    "",
    "Fresh"
)]
fn test_osc_notification_normalization(
    #[with(20, 5)] mut vte: TestVte,
    #[case] streams: &[&str],
    #[case] expected_title: &str,
    #[case] expected_msg: &str,
) {
    vte.feed_all(streams);
    let evs = vte.grid.host.pending_events();
    assert_eq!(evs.len(), 1);
    assert!(
        matches!(
            &evs[0],
            HostEvent::Notification { title, msg }
                if title == expected_title && msg == expected_msg
        ),
        "expected Notification({expected_title:?}, {expected_msg:?}), got {evs:?}"
    );
}

#[rstest]
fn test_osc9_progress_stays_state_not_notification(#[with(20, 5)] mut vte: TestVte) {
    vte.feed(b"\x1b]9;4;3;50\x07");
    assert_eq!(vte.grid.host.osc9_progress(), Some((3, 50)));
    assert!(
        !vte.grid
            .host
            .pending_events()
            .iter()
            .any(|e| matches!(e, HostEvent::Notification { .. })),
        "ConEmu progress form must not enqueue notifications"
    );
}

#[rstest]
fn test_osc9_numeric_family_dropped(#[with(20, 5)] mut vte: TestVte) {
    // `9;<other-digits>;…` ConEmu taskbar family: foot ignores, so must we.
    vte.feed(b"\x1b]9;7;nope\x07");
    assert_eq!(vte.grid.host.pending_events(), []);
}

#[rstest]
fn test_bell_latches_and_reset_clears(#[with(20, 5)] mut vte: TestVte) {
    vte.feed_all(&["hi\x07", "\x1b[?25h\x07"]);
    assert!(vte.grid.host.bell_latched(), "BEL must latch, not drop");

    // Idempotent under a flood: still one latch.
    vte.feed(b"\x07\x07\x07\x07");
    assert!(vte.grid.host.bell_latched());
    assert!(vte.grid.host_mut().take_bell_latch());
    assert!(!vte.grid.host.bell_latched(), "take consumes exactly once");

    // RIS resets the latch with the rest of the host state.
    vte.feed(b"\x07");
    vte.grid
        .reset_to_initial_state(&mut Viewport::new(0, 0, 20, 5));
    assert!(!vte.grid.host.bell_latched());
}

#[rstest]
fn test_sixel_overlay_registered_from_decgcr(#[with(40, 10)] mut vte: TestVte) {
    // Default CellPx 8x16: 40x64px at cursor (col 9, row 2) => 5x4 cells.
    vte.feed(b"\x1b[3;10H\x1bP0;1;q\"1;1;40;64#0~\x1b\\");
    let ov = vte
        .grid
        .host()
        .sixel_overlay()
        .expect("DECGCR sixel must arm overlay");
    assert_eq!((ov.x, ov.y, ov.width, ov.height), (9, 2, 5, 4));
}

#[rstest]
fn test_sixel_overlay_replaced_and_survives_plain_writes(#[with(40, 10)] mut vte: TestVte) {
    vte.feed(b"\x1b[3;10H\x1bP0;1;q\"1;1;40;64#0~\x1b\\");
    let first = vte.grid.host().sixel_overlay();
    // A plain grid write must NOT disarm the overlay (that is render-side).
    vte.feed(b"\x1b[3;10Hhello");
    assert_eq!(vte.grid.host().sixel_overlay(), first);
    // A new image replaces it.
    vte.feed(b"\x1b[1;1H\x1bP0;1;q\"1;1;16;16#0~\x1b\\");
    assert_eq!(
        vte.grid.host().sixel_overlay().map(|r| (r.x, r.y)),
        Some((0, 0))
    );
}

#[rstest]
fn test_on_child_exit_clears_tui_modes_and_preserves_session_modes(
    #[with(20, 5)] mut vte: TestVte,
) {
    vte.feed_all(&[
        "shell$",
        "\x1b[?2004h", // session-scoped: bracketed paste
        "\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2026h\x1b[?25l\x1b[>1u",
        "btop",
    ]);
    assert!(vte.grid.is_alternate_screen());
    assert!(vte.grid.modes().mouse_reporting());
    assert!(vte.grid.modes().focus_reporting());
    assert!(vte.grid.modes().sync_output());
    assert!(!vte.grid.cursor_style().visible);
    assert!(vte.grid.has_foreground_child_state());

    vte.grid.on_child_exit(&mut vte.viewport);

    assert!(!vte.grid.is_alternate_screen());
    assert!(!vte.grid.modes().mouse_reporting());
    assert!(!vte.grid.modes().focus_reporting());
    assert!(!vte.grid.modes().sync_output());
    assert!(vte.grid.cursor_style().visible);
    assert_eq!(vte.grid.modes().kitty_query_flags(), 0);
    // Session-scoped modes and primary screen content survive child exit.
    assert!(vte.grid.modes().bracketed_paste());
    assert_eq!(vte.grid.cell(0, 0).codepoint, 's' as u32);
    assert!(!vte.grid.has_foreground_child_state());
}
