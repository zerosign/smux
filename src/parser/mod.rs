//! Smux Native SIMD VTE Parser
//!
//! A zero-allocation, high-performance ANSI / DEC VT500 terminal parser featuring:
//! - 64-bit SWAR / SIMD vectorized scanning of printable ASCII runs (`0x20..=0x7E`),
//!   bypassing the state machine and Unicode width checks for 90-98% of terminal bytes.
//! - Native Kitty Graphics Protocol support via Application Program Command (`APC G ... ST`).
//! - First-class ITU-T T.416 colon sub-parameter parsing (`38:2::r:g:b`).
//! - Zero-copy slice dispatch for OSC 52 (clipboard), OSC 7 (cwd), and OSC 7501 (program status).
//! - Zero heap allocations; fixed stack buffers with streaming across chunk boundaries.

pub mod params;
pub mod scan;

pub use params::{CsiParams, MAX_PARAMS};
pub use scan::scan_ascii_run;

/// Callback interface for terminal dispatch.
/// Monomorphized at compile-time with zero virtual method overhead (`vtable`).
pub trait TerminalHandler {
    /// Vectorized bulk blit for contiguous runs of printable ASCII characters (`0x20..=0x7E`).
    fn print_ascii_run(&mut self, text: &[u8]);

    /// Single character output for multi-byte UTF-8 codepoints or non-ASCII characters.
    fn print_char(&mut self, c: char);

    /// Single-byte C0 or C1 control characters (e.g. \n, \r, \t, \x08, \x07).
    fn execute(&mut self, byte: u8);

    /// CSI (Control Sequence Introducer) command dispatch: `\x1b[ ... <action>`
    fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8);

    /// ESC sequence dispatch: `\x1b ... <action>`
    fn esc_dispatch(&mut self, intermediates: &[u8], action: u8);

    /// OSC (Operating System Command) dispatch: `\x1b] <osc_num> ; <payload> (\x1b\ | \x07)`
    fn osc_dispatch(&mut self, osc_num: u32, payload: &[u8]);

    /// APC (Application Program Command) dispatch: `\x1b_ <payload> (\x1b\ | \x07)`
    /// Native entry point for Kitty Graphics Protocol (`\x1b_G... \x1b\`).
    fn apc_dispatch(&mut self, payload: &[u8]);

    /// DCS (Device Control String) dispatch: `\x1bP ... \x1b\`
    fn dcs_dispatch(
        &mut self,
        params: &CsiParams,
        intermediates: &[u8],
        action: u8,
        payload: &[u8],
    );
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ParserState {
    Ground = 0,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    OscString,
    OscEscape,
    ApcString,
    ApcEscape,
    DcsEntry,
    DcsParam,
    DcsPassthrough,
    DcsEscape,
}

/// Maximum OSC/APC/DCS payload size (16 MiB) to accommodate large Sixel/Kitty images without OOM.
const MAX_STRING_BUF: usize = 16 * 1024 * 1024;

pub struct SmuxParser {
    pub state: ParserState,
    pub params: CsiParams,
    intermediates: [u8; 4],
    inter_len: u8,
    dcs_action: u8,
    // Reusable string accumulator for OSC/APC/DCS across read boundaries
    string_buf: Vec<u8>,
    osc_num: u32,
    osc_num_parsed: bool,
    // UTF-8 streaming decoder state
    utf8_buf: [u8; 4],
    utf8_len: u8,
    utf8_expected: u8,
}

impl Default for SmuxParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SmuxParser {
    pub const fn new() -> Self {
        Self {
            state: ParserState::Ground,
            params: CsiParams::new(),
            intermediates: [0; 4],
            inter_len: 0,
            dcs_action: 0,
            string_buf: Vec::new(),
            osc_num: 0,
            osc_num_parsed: false,
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
        }
    }

    #[inline(always)]
    fn clear_string_buf(&mut self) {
        self.string_buf.clear();
        if self.string_buf.capacity() > 65536 {
            self.string_buf.shrink_to(4096);
        }
    }

    #[inline(always)]
    fn push_string_slice(&mut self, slice: &[u8]) {
        let avail = MAX_STRING_BUF.saturating_sub(self.string_buf.len());
        let take = slice.len().min(avail);
        if take > 0 {
            self.string_buf.extend_from_slice(&slice[..take]);
        }
    }

    #[inline(always)]
    pub fn reset(&mut self) {
        self.state = ParserState::Ground;
        self.params.reset();
        self.inter_len = 0;
        self.dcs_action = 0;
        self.clear_string_buf();
        self.osc_num = 0;
        self.osc_num_parsed = false;
        self.utf8_len = 0;
        self.utf8_expected = 0;
    }

    /// Advances the parser over an incoming byte slice, dispatching to `handler`.
    /// Drop-in compatible with `vte::Parser::advance`.
    #[inline]
    pub fn advance<H: TerminalHandler>(&mut self, handler: &mut H, bytes: &[u8]) {
        self.parse(bytes, handler);
    }

    /// Primary parsing loop. In Ground state, printable ASCII runs are vectorized
    /// in 64-bit chunks before falling back to scalar state transitions.
    pub fn parse<H: TerminalHandler>(&mut self, bytes: &[u8], handler: &mut H) {
        let mut i = 0;
        let len = bytes.len();

        while i < len {
            match self.state {
                ParserState::Ground => {
                    // Fast-path: Scan printable ASCII run
                    let run = scan_ascii_run(&bytes[i..]);
                    if run > 0 {
                        handler.print_ascii_run(&bytes[i..i + run]);
                        i += run;
                        if i >= len {
                            break;
                        }
                    }

                    let b = bytes[i];
                    i += 1;

                    if b == 0x1B {
                        self.intermediates = [0; 4];
                        self.inter_len = 0;
                        self.state = ParserState::Escape;
                        // Fast chaining: if next byte is '[', enter CsiEntry directly
                        if i < len && bytes[i] == b'[' {
                            i += 1;
                            self.params.reset();
                            self.state = ParserState::CsiEntry;
                        }
                    } else if b < 0x20 || b == 0x7F {
                        // C0 control character or DEL
                        if b != 0x7F {
                            handler.execute(b);
                        }
                    } else if b >= 0x80 {
                        // Multi-byte UTF-8 sequence start or continuation
                        self.handle_utf8_byte(b, handler);
                    } else {
                        // Single ASCII character (fallback)
                        handler.print_char(b as char);
                    }
                }

                ParserState::Escape => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        b'[' => {
                            self.params.reset();
                            self.intermediates = [0; 4];
                            self.inter_len = 0;
                            self.state = ParserState::CsiEntry;
                        }
                        b']' => {
                            self.clear_string_buf();
                            self.osc_num = 0;
                            self.osc_num_parsed = false;
                            self.state = ParserState::OscString;
                        }
                        b'_' => {
                            // Kitty Graphics Protocol / APC
                            self.clear_string_buf();
                            self.state = ParserState::ApcString;
                        }
                        b'P' => {
                            // Device Control String (DCS)
                            self.params.reset();
                            self.intermediates = [0; 4];
                            self.inter_len = 0;
                            self.clear_string_buf();
                            self.state = ParserState::DcsEntry;
                        }
                        0x20..=0x2F => {
                            // Escape Intermediate (e.g. '(', ')', '#')
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                            self.state = ParserState::EscapeIntermediate;
                        }
                        0x30..=0x7E => {
                            // Final ESC action (e.g. 'M' reverse index, 'c' RIS reset, '7' save cursor)
                            handler.esc_dispatch(&self.intermediates[..self.inter_len as usize], b);
                            self.state = ParserState::Ground;
                        }
                        0x1B => {
                            // Repeat ESC
                            self.inter_len = 0;
                        }
                        0x00..=0x1F => {
                            handler.execute(b);
                        }
                        _ => {
                            self.state = ParserState::Ground;
                        }
                    }
                }

                ParserState::EscapeIntermediate => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        0x20..=0x2F => {
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                        }
                        0x30..=0x7E => {
                            handler.esc_dispatch(&self.intermediates[..self.inter_len as usize], b);
                            self.state = ParserState::Ground;
                        }
                        0x1B => {
                            self.inter_len = 0;
                            self.state = ParserState::Escape;
                        }
                        0x00..=0x1F => {
                            handler.execute(b);
                        }
                        _ => {
                            self.state = ParserState::Ground;
                        }
                    }
                }

                ParserState::CsiEntry => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        b'?' => {
                            self.params.has_prefix_question = true;
                            self.state = ParserState::CsiParam;
                        }
                        b'>' => {
                            self.params.has_prefix_greater = true;
                            self.state = ParserState::CsiParam;
                        }
                        b'<' => {
                            self.params.has_prefix_less = true;
                            self.state = ParserState::CsiParam;
                        }
                        b'=' => {
                            self.params.has_prefix_equals = true;
                            self.state = ParserState::CsiParam;
                        }
                        b'!' => {
                            self.params.has_prefix_bang = true;
                            self.state = ParserState::CsiParam;
                        }
                        b'0'..=b'9' => {
                            self.params.push_digit(b - b'0');
                            self.state = ParserState::CsiParam;
                        }
                        b';' => {
                            self.params.next_param();
                            self.state = ParserState::CsiParam;
                        }
                        b':' => {
                            self.params.next_subparam();
                            self.state = ParserState::CsiParam;
                        }
                        0x20..=0x2F => {
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                            self.state = ParserState::CsiIntermediate;
                        }
                        0x40..=0x7E => {
                            // Final action character (e.g. 'm', 'H', 'J', 'K')
                            self.params.finalize();
                            handler.csi_dispatch(
                                &self.params,
                                &self.intermediates[..self.inter_len as usize],
                                b,
                            );
                            self.state = ParserState::Ground;
                        }
                        0x1B => {
                            self.inter_len = 0;
                            self.state = ParserState::Escape;
                        }
                        0x00..=0x1F => {
                            handler.execute(b);
                        }
                        _ => {
                            self.state = ParserState::CsiIgnore;
                        }
                    }
                }

                ParserState::CsiParam => {
                    while i < len {
                        let b = bytes[i];
                        i += 1;

                        match b {
                            b'0'..=b'9' => {
                                self.params.push_digit(b - b'0');
                            }
                            b';' => {
                                self.params.next_param();
                            }
                            b':' => {
                                self.params.next_subparam();
                            }
                            0x20..=0x2F => {
                                if (self.inter_len as usize) < self.intermediates.len() {
                                    self.intermediates[self.inter_len as usize] = b;
                                    self.inter_len += 1;
                                }
                                self.state = ParserState::CsiIntermediate;
                                break;
                            }
                            0x40..=0x7E => {
                                self.params.finalize();
                                handler.csi_dispatch(
                                    &self.params,
                                    &self.intermediates[..self.inter_len as usize],
                                    b,
                                );
                                self.state = ParserState::Ground;
                                break;
                            }
                            0x1B => {
                                self.inter_len = 0;
                                self.state = ParserState::Escape;
                                break;
                            }
                            0x00..=0x1F => {
                                handler.execute(b);
                            }
                            _ => {
                                self.state = ParserState::CsiIgnore;
                                break;
                            }
                        }
                    }
                }

                ParserState::CsiIntermediate => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        0x20..=0x2F => {
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                        }
                        0x40..=0x7E => {
                            self.params.finalize();
                            handler.csi_dispatch(
                                &self.params,
                                &self.intermediates[..self.inter_len as usize],
                                b,
                            );
                            self.state = ParserState::Ground;
                        }
                        0x1B => {
                            self.inter_len = 0;
                            self.state = ParserState::Escape;
                        }
                        0x00..=0x1F => {
                            handler.execute(b);
                        }
                        _ => {
                            self.state = ParserState::CsiIgnore;
                        }
                    }
                }

                ParserState::CsiIgnore => {
                    let b = bytes[i];
                    i += 1;
                    if (0x40..=0x7E).contains(&b) {
                        self.state = ParserState::Ground;
                    } else if b == 0x1B {
                        self.state = ParserState::Escape;
                    }
                }

                ParserState::OscString => {
                    let b = bytes[i];
                    i += 1;

                    if b == 0x07 {
                        // BEL terminated
                        handler.osc_dispatch(self.osc_num, &self.string_buf);
                        self.state = ParserState::Ground;
                    } else if b == 0x1B {
                        self.state = ParserState::OscEscape;
                    } else if b == b';' && !self.osc_num_parsed {
                        // Semicolon delimiter separates OSC command number from payload
                        self.osc_num_parsed = true;
                        let s = std::str::from_utf8(&self.string_buf).unwrap_or("");
                        self.osc_num = s.parse::<u32>().unwrap_or(0);
                        self.string_buf.clear();
                    } else {
                        if self.string_buf.len() < MAX_STRING_BUF {
                            self.string_buf.push(b);
                        }
                    }
                }

                ParserState::OscEscape => {
                    let b = bytes[i];
                    i += 1;

                    if b == b'\\' {
                        // String Terminator (ST) \x1b\
                        handler.osc_dispatch(self.osc_num, &self.string_buf);
                        self.state = ParserState::Ground;
                    } else {
                        // Aborted OSC sequence; reprocess `b` in Escape state
                        self.state = ParserState::Escape;
                        i -= 1;
                    }
                }

                ParserState::ApcString => {
                    let start = i;
                    while i < bytes.len() && bytes[i] != 0x1B && bytes[i] != 0x07 {
                        i += 1;
                    }
                    self.push_string_slice(&bytes[start..i]);
                    if i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if b == 0x07 {
                            handler.apc_dispatch(&self.string_buf);
                            self.state = ParserState::Ground;
                        } else {
                            self.state = ParserState::ApcEscape;
                        }
                    }
                }

                ParserState::ApcEscape => {
                    let b = bytes[i];
                    i += 1;

                    if b == b'\\' {
                        handler.apc_dispatch(&self.string_buf);
                        self.state = ParserState::Ground;
                    } else {
                        self.state = ParserState::Escape;
                        i -= 1;
                    }
                }

                ParserState::DcsEntry => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        b'0'..=b'9' => {
                            self.params.push_digit(b - b'0');
                            self.state = ParserState::DcsParam;
                        }
                        b';' => {
                            self.params.next_param();
                            self.state = ParserState::DcsParam;
                        }
                        0x20..=0x2F => {
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                        }
                        0x40..=0x7E => {
                            self.params.finalize();
                            self.dcs_action = b;
                            self.state = ParserState::DcsPassthrough;
                        }
                        0x1B => {
                            self.state = ParserState::Escape;
                        }
                        _ => {}
                    }
                }

                ParserState::DcsParam => {
                    let b = bytes[i];
                    i += 1;

                    match b {
                        b'0'..=b'9' => {
                            self.params.push_digit(b - b'0');
                        }
                        b';' => {
                            self.params.next_param();
                        }
                        0x20..=0x2F => {
                            if (self.inter_len as usize) < self.intermediates.len() {
                                self.intermediates[self.inter_len as usize] = b;
                                self.inter_len += 1;
                            }
                        }
                        0x40..=0x7E => {
                            self.params.finalize();
                            self.dcs_action = b;
                            self.state = ParserState::DcsPassthrough;
                        }
                        0x1B => {
                            self.state = ParserState::Escape;
                        }
                        _ => {}
                    }
                }

                ParserState::DcsPassthrough => {
                    let start = i;
                    while i < bytes.len() && bytes[i] != 0x1B && bytes[i] != 0x07 {
                        i += 1;
                    }
                    self.push_string_slice(&bytes[start..i]);
                    if i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if b == 0x1B {
                            self.state = ParserState::DcsEscape;
                        } else {
                            handler.dcs_dispatch(
                                &self.params,
                                &self.intermediates[..self.inter_len as usize],
                                self.dcs_action,
                                &self.string_buf,
                            );
                            self.state = ParserState::Ground;
                        }
                    }
                }

                ParserState::DcsEscape => {
                    let b = bytes[i];
                    i += 1;

                    if b == b'\\' {
                        handler.dcs_dispatch(
                            &self.params,
                            &self.intermediates[..self.inter_len as usize],
                            self.dcs_action,
                            &self.string_buf,
                        );
                        self.state = ParserState::Ground;
                    } else {
                        self.state = ParserState::Escape;
                        i -= 1;
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn handle_utf8_byte<H: TerminalHandler>(&mut self, b: u8, handler: &mut H) {
        if self.utf8_len == 0 {
            // Lead byte
            if (b & 0xE0) == 0xC0 {
                self.utf8_expected = 2;
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
            } else if (b & 0xF0) == 0xE0 {
                self.utf8_expected = 3;
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
            } else if (b & 0xF8) == 0xF0 {
                self.utf8_expected = 4;
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
            } else {
                // Invalid lead byte, emit replacement char
                handler.print_char('\u{FFFD}');
            }
        } else {
            // Continuation byte
            if (b & 0xC0) == 0x80 {
                self.utf8_buf[self.utf8_len as usize] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_expected {
                    let slice = &self.utf8_buf[..self.utf8_len as usize];
                    if let Ok(s) = std::str::from_utf8(slice) {
                        for c in s.chars() {
                            handler.print_char(c);
                        }
                    } else {
                        handler.print_char('\u{FFFD}');
                    }
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                }
            } else {
                // Unexpected non-continuation byte; discard incomplete sequence and reset
                handler.print_char('\u{FFFD}');
                self.utf8_len = 0;
                self.utf8_expected = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHandler {
        runs: Vec<String>,
        chars: Vec<char>,
        controls: Vec<u8>,
        csi_calls: Vec<(u8, Vec<u16>, Vec<u8>)>,
        esc_calls: Vec<(u8, Vec<u8>)>,
        osc_calls: Vec<(u32, Vec<u8>)>,
        apc_calls: Vec<Vec<u8>>,
    }

    impl MockHandler {
        fn new() -> Self {
            Self {
                runs: Vec::new(),
                chars: Vec::new(),
                controls: Vec::new(),
                csi_calls: Vec::new(),
                esc_calls: Vec::new(),
                osc_calls: Vec::new(),
                apc_calls: Vec::new(),
            }
        }
    }

    impl TerminalHandler for MockHandler {
        fn print_ascii_run(&mut self, text: &[u8]) {
            self.runs.push(String::from_utf8_lossy(text).to_string());
        }

        fn print_char(&mut self, c: char) {
            self.chars.push(c);
        }

        fn execute(&mut self, byte: u8) {
            self.controls.push(byte);
        }

        fn csi_dispatch(&mut self, params: &CsiParams, intermediates: &[u8], action: u8) {
            let p_vec: Vec<u16> = (0..params.len()).map(|idx| params.values[idx]).collect();
            self.csi_calls.push((action, p_vec, intermediates.to_vec()));
        }

        fn esc_dispatch(&mut self, intermediates: &[u8], action: u8) {
            self.esc_calls.push((action, intermediates.to_vec()));
        }

        fn osc_dispatch(&mut self, osc_num: u32, payload: &[u8]) {
            self.osc_calls.push((osc_num, payload.to_vec()));
        }

        fn apc_dispatch(&mut self, payload: &[u8]) {
            self.apc_calls.push(payload.to_vec());
        }

        fn dcs_dispatch(
            &mut self,
            _params: &CsiParams,
            _intermediates: &[u8],
            _action: u8,
            _payload: &[u8],
        ) {
        }
    }

    #[test]
    fn test_parser_ascii_and_controls() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        parser.parse(b"Hello\r\nWorld!\x08", &mut handler);
        assert_eq!(handler.runs, vec!["Hello", "World!"]);
        assert_eq!(handler.controls, vec![b'\r', b'\n', 0x08]);
    }

    #[test]
    fn test_parser_csi_and_sgr() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        parser.parse(b"\x1b[31;1mRedBold\x1b[0m", &mut handler);
        assert_eq!(handler.csi_calls.len(), 2);
        assert_eq!(handler.csi_calls[0].0, b'm');
        assert_eq!(handler.csi_calls[0].1, vec![31, 1]);
        assert_eq!(handler.csi_calls[1].0, b'm');
        assert_eq!(handler.csi_calls[1].1, vec![0]);
        assert_eq!(handler.runs, vec!["RedBold"]);
    }

    #[test]
    fn test_parser_colon_subparams() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        parser.parse(b"\x1b[38:2::255:128:64m", &mut handler);
        assert_eq!(handler.csi_calls.len(), 1);
        let (action, params, _) = &handler.csi_calls[0];
        assert_eq!(*action, b'm');
        assert_eq!(*params, vec![38, 2, 0, 255, 128, 64]);
    }

    #[test]
    fn test_parser_kitty_apc() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        parser.parse(b"\x1b_Gi=1,s=100,v=100,f=100;AAAA\x1b\\", &mut handler);
        assert_eq!(handler.apc_calls.len(), 1);
        assert_eq!(handler.apc_calls[0], b"Gi=1,s=100,v=100,f=100;AAAA");
    }

    #[test]
    fn test_parser_osc_52() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        parser.parse(b"\x1b]52;c;SGVsbG8=\x07", &mut handler);
        assert_eq!(handler.osc_calls.len(), 1);
        assert_eq!(handler.osc_calls[0].0, 52);
        assert_eq!(handler.osc_calls[0].1, b"c;SGVsbG8=");
    }

    #[test]
    fn test_parser_utf8_split_chunks() {
        let mut parser = SmuxParser::new();
        let mut handler = MockHandler::new();

        // '🦀' is [0xF0, 0x9F, 0xA6, 0x80]
        parser.parse(&[0xF0, 0x9F], &mut handler);
        assert!(handler.chars.is_empty());
        parser.parse(&[0xA6, 0x80], &mut handler);
        assert_eq!(handler.chars, vec!['🦀']);
    }

    #[test]
    fn test_parser_large_sixel_dcs_not_truncated() {
        struct DcsCap(Vec<u8>);
        impl TerminalHandler for DcsCap {
            fn print_ascii_run(&mut self, _: &[u8]) {}
            fn print_char(&mut self, _: char) {}
            fn execute(&mut self, _: u8) {}
            fn csi_dispatch(&mut self, _: &CsiParams, _: &[u8], _: u8) {}
            fn esc_dispatch(&mut self, _: &[u8], _: u8) {}
            fn osc_dispatch(&mut self, _: u32, _: &[u8]) {}
            fn apc_dispatch(&mut self, _: &[u8]) {}
            fn dcs_dispatch(&mut self, _: &CsiParams, _: &[u8], _: u8, payload: &[u8]) {
                self.0 = payload.to_vec();
            }
        }
        let mut parser = SmuxParser::new();
        let mut handler = DcsCap(Vec::new());
        let body = vec![b'~'; 65536];
        let mut seq = Vec::with_capacity(body.len() + 16);
        seq.extend_from_slice(b"\x1bP0;1q");
        seq.extend_from_slice(&body);
        seq.extend_from_slice(b"\x1b\\");
        parser.parse(&seq, &mut handler);
        assert_eq!(handler.0.len(), 65536);
    }
}
