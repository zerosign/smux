use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, write, writev};
use std::io::{self, IoSlice};
use std::os::fd::OwnedFd;

use crate::term::cursor::{CursorStyle, PhysicalCursor};
use crate::term::pen::Pen;

pub struct FrameBuffer {
    buf: Vec<u8>,
}

impl Default for FrameBuffer {
    fn default() -> Self {
        Self::with_capacity(4096)
    }
}

impl FrameBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            buf: bytes.to_vec(),
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    #[inline]
    pub fn write_str(&mut self, s: &str) {
        self.buf.extend_from_slice(s.as_bytes());
    }

    #[inline]
    pub fn write_fmt(&mut self, args: std::fmt::Arguments) {
        use std::io::Write;
        let _ = self.buf.write_fmt(args);
    }

    #[inline]
    pub fn push(&mut self, b: u8) {
        self.buf.push(b);
    }

    #[inline]
    pub fn write_cursor_move(&mut self, row: u16, col: u16) {
        self.buf.extend_from_slice(b"\x1b[");
        push_decimal(&mut self.buf, u32::from(row));
        self.buf.push(b';');
        push_decimal(&mut self.buf, u32::from(col));
        self.buf.push(b'H');
    }

    #[inline]
    pub fn write_rgb_fg(&mut self, r: u32, g: u32, b: u32) {
        self.buf.extend_from_slice(b"\x1b[38;2;");
        push_decimal(&mut self.buf, r);
        self.buf.push(b';');
        push_decimal(&mut self.buf, g);
        self.buf.push(b';');
        push_decimal(&mut self.buf, b);
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_rgb_bg(&mut self, r: u32, g: u32, b: u32) {
        self.buf.extend_from_slice(b"\x1b[48;2;");
        push_decimal(&mut self.buf, r);
        self.buf.push(b';');
        push_decimal(&mut self.buf, g);
        self.buf.push(b';');
        push_decimal(&mut self.buf, b);
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_256_fg(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[38;5;");
        push_decimal(&mut self.buf, u32::from(idx));
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_256_bg(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[48;5;");
        push_decimal(&mut self.buf, u32::from(idx));
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_sgr58_rgb(&mut self, r: u8, g: u8, b: u8) {
        self.buf.extend_from_slice(b"\x1b[58;2;");
        push_decimal(&mut self.buf, u32::from(r));
        self.buf.push(b';');
        push_decimal(&mut self.buf, u32::from(g));
        self.buf.push(b';');
        push_decimal(&mut self.buf, u32::from(b));
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_sgr58_indexed(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[58;5;");
        push_decimal(&mut self.buf, u32::from(idx));
        self.buf.push(b'm');
    }

    #[inline]
    pub fn write_osc9_progress(&mut self, state: u8, percent: u8) {
        self.buf.extend_from_slice(b"\x1b]9;4;");
        push_decimal(&mut self.buf, u32::from(state));
        self.buf.push(b';');
        push_decimal(&mut self.buf, u32::from(percent));
        self.buf.push(0x07);
    }

    #[inline]
    pub fn write_osc9_progress_off(&mut self) {
        self.buf.extend_from_slice(b"\x1b]9;4;0\x07");
    }

    #[inline]
    pub fn write_ech_cuf(&mut self, count: u16) {
        self.buf.extend_from_slice(b"\x1b[");
        push_decimal(&mut self.buf, u32::from(count));
        self.buf.extend_from_slice(b"X\x1b[");
        push_decimal(&mut self.buf, u32::from(count));
        self.buf.push(b'C');
    }

    #[inline]
    pub fn extend_from_slice(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }
}

pub struct FrameScope<'a> {
    pub buf: &'a mut FrameBuffer,
    pub cursor: &'a mut PhysicalCursor,
    pub pen: &'a mut Pen,
    sync_started: bool,
    finished: bool,
}

impl<'a> FrameScope<'a> {
    pub fn begin(
        buf: &'a mut FrameBuffer,
        cursor: &'a mut PhysicalCursor,
        pen: &'a mut Pen,
    ) -> Self {
        buf.clear();

        Self {
            buf,
            cursor,
            pen,
            sync_started: false,
            finished: false,
        }
    }

    /// Resumes a `FrameScope` over an already-started frame buffer without clearing it.
    pub fn resume(
        buf: &'a mut FrameBuffer,
        cursor: &'a mut PhysicalCursor,
        pen: &'a mut Pen,
        sync_started: bool,
    ) -> Self {
        Self {
            buf,
            cursor,
            pen,
            sync_started,
            finished: false,
        }
    }

    /// Releases the borrow without running `Drop` and returns whether sync mode started.
    #[must_use]
    pub fn into_sync_started(mut self) -> bool {
        self.finished = true;
        self.sync_started
    }

    #[inline]
    pub fn ensure_sync_started(&mut self) {
        if !self.sync_started {
            self.sync_started = true;
            // Begin Mode 2026 Synchronous Update & Hide cursor during frame redraw
            self.buf.write_str("\x1b[?2026h\x1b[?25l");
            self.cursor.visible = false;
        }
    }

    pub fn write_sixel(&mut self, pos: crate::layout::bsp::Pos, data: &[u8]) {
        self.ensure_sync_started();
        self.buf.write_cursor_move(pos.row + 1, pos.col + 1);
        self.buf.extend_from_slice(data);
        self.cursor.invalidate();
    }

    pub fn finish(mut self, target_pos: crate::layout::bsp::Pos, target_style: CursorStyle) {
        self.finish_internal(target_pos, target_style);
    }

    fn finish_internal(&mut self, target_pos: crate::layout::bsp::Pos, target_style: CursorStyle) {
        if self.finished {
            return;
        }

        self.cursor.move_to(target_pos, self.buf);
        self.cursor.sync_style(target_style, self.buf);
        if self.sync_started {
            self.buf.write_str("\x1b[?2026l"); // End Mode 2026 Synchronous Update
        }

        self.finished = true;
    }
}

impl Drop for FrameScope<'_> {
    fn drop(&mut self) {
        self.finish_internal(crate::layout::bsp::Pos::ZERO, CursorStyle::DEFAULT);
    }
}

struct DecEntry {
    bytes: [u8; 3],
    len: u8,
}

const DEC_U8_LUT: [DecEntry; 256] = {
    const DIGITS: &[u8; 10] = b"0123456789";
    let mut table = [const {
        DecEntry {
            bytes: [0; 3],
            len: 0,
        }
    }; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut bytes = [0u8; 3];
        let len = if n >= 100 {
            bytes[0] = DIGITS[n / 100];
            bytes[1] = DIGITS[(n / 10) % 10];
            bytes[2] = DIGITS[n % 10];
            3
        } else if n >= 10 {
            bytes[0] = DIGITS[n / 10];
            bytes[1] = DIGITS[n % 10];
            2
        } else {
            bytes[0] = DIGITS[n];
            1
        };
        table[n] = DecEntry { bytes, len };
        n += 1;
    }
    table
};

/// Appends `n` in decimal — no leading zeros, `"0"` for zero.
///
/// One writer for every integer that reaches the wire. Values `< 256` (all RGB
/// channels and 256-color indices) hit a 1 KB lookup table; larger values fall
/// back to a short digit loop.
#[inline]
fn push_decimal(buf: &mut Vec<u8>, mut n: u32) {
    if n < 256 {
        let entry = &DEC_U8_LUT[n as usize];
        buf.extend_from_slice(&entry.bytes[..entry.len as usize]);
        return;
    }
    let mut digits = [0u8; 10];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + crate::layout::geom::param32(n % 10);
        n /= 10;
        if n == 0 {
            break;
        }
    }
    buf.extend_from_slice(&digits[i..]);
}

pub struct HostStdout {
    fd: OwnedFd,
}

impl HostStdout {
    #[must_use]
    pub fn new(fd: OwnedFd) -> Self {
        Self { fd }
    }

    /// Writes `buf` to the host stdout fd using `writev`, polling on `EAGAIN`/`EINTR`.
    ///
    /// # Errors
    /// Returns an `io::Error` if `writev` fails with a non-transient errno.
    pub fn flush(&mut self, buf: &FrameBuffer) -> io::Result<usize> {
        let mut bytes = buf.as_bytes();
        let total = bytes.len();
        while !bytes.is_empty() {
            let slices = [IoSlice::new(bytes)];
            match writev(&self.fd, &slices) {
                Ok(0) => break,
                Ok(n) => bytes = &bytes[n..],
                Err(Errno::AGAIN | Errno::INTR) => {
                    let mut pollfd = [PollFd::new(&self.fd, PollFlags::OUT)];
                    let timeout = rustix::time::Timespec {
                        tv_sec: 0,
                        tv_nsec: 10_000_000,
                    };
                    let _ = poll(&mut pollfd, Some(&timeout));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(total - bytes.len())
    }

    /// Writes the entire `data` slice to the host stdout fd.
    ///
    /// # Errors
    /// Returns an `io::Error` if `write` fails with a non-transient errno.
    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut slice = data;
        while !slice.is_empty() {
            match write(&self.fd, slice) {
                Ok(0) => break,
                Ok(n) => slice = &slice[n..],
                // Partial write: the loop condition re-issues on the remainder.
                Err(Errno::AGAIN | Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

/// Output sink for rendered terminal frames and immediate host escape sequences.
pub trait FrameSink {
    /// Flushes a complete frame buffer to the host terminal, returning bytes written.
    ///
    /// # Errors
    /// Returns an `io::Error` if the underlying write fails.
    fn flush_frame(&mut self, buf: &FrameBuffer) -> io::Result<usize>;

    /// Writes raw escape sequence bytes immediately to the host terminal.
    ///
    /// # Errors
    /// Returns an `io::Error` if the underlying write fails.
    fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()>;
}

impl FrameSink for HostStdout {
    fn flush_frame(&mut self, buf: &FrameBuffer) -> io::Result<usize> {
        self.flush(buf)
    }

    fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.write_all(data)
    }
}

impl FrameSink for Vec<u8> {
    fn flush_frame(&mut self, buf: &FrameBuffer) -> io::Result<usize> {
        let bytes = buf.as_bytes();
        self.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.extend_from_slice(data);
        Ok(())
    }
}

/// Change-only state latch that runs an emitter only when the tracked value differs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffState<T>(T);

impl<T> DiffState<T> {
    #[must_use]
    pub const fn new(initial: T) -> Self {
        Self(initial)
    }

    #[inline]
    #[must_use]
    pub const fn get(&self) -> &T {
        &self.0
    }

    /// Updates `self` and invokes `emit` only when `next != self.0`.
    #[inline]
    pub fn update(&mut self, next: T, emit: impl FnOnce(&T)) -> bool
    where
        T: PartialEq,
    {
        if self.0 == next {
            return false;
        }
        emit(&next);
        self.0 = next;
        true
    }
}

/// Outer terminal output sink and last-emitted wire state.
pub struct Display<S: FrameSink = HostStdout> {
    pub stdout: S,
    pub buf: FrameBuffer,
    pub cursor: PhysicalCursor,
    pub pen: Pen,
    osc9: DiffState<Option<(u8, u8)>>,
    pointer: DiffState<Option<Box<str>>>,
}

impl Display<HostStdout> {
    #[must_use]
    pub fn new(stdout_fd: OwnedFd) -> Self {
        Self::with_sink(HostStdout::new(stdout_fd))
    }
}

impl<S: FrameSink> Display<S> {
    /// Constructs a `Display` backed by a custom [`FrameSink`].
    #[must_use]
    pub fn with_sink(stdout: S) -> Self {
        Self {
            stdout,
            buf: FrameBuffer::with_capacity(65536),
            cursor: PhysicalCursor::UNKNOWN,
            pen: Pen::DEFAULT,
            osc9: DiffState::new(None),
            pointer: DiffState::new(None),
        }
    }

    pub fn begin_frame(&mut self) -> FrameScope<'_> {
        FrameScope::begin(&mut self.buf, &mut self.cursor, &mut self.pen)
    }

    /// Clears the outer terminal screen and resets the tracked physical cursor.
    pub fn clear_screen(&mut self) {
        let _ = self.stdout.write_all_bytes(b"\x1b[2J\x1b[H");
        self.cursor = PhysicalCursor::UNKNOWN;
    }

    /// Emits a raw escape sequence immediately to the outer terminal.
    pub fn emit(&mut self, bytes: &[u8]) {
        let _ = self.stdout.flush_frame(&FrameBuffer::from_bytes(bytes));
    }

    /// Sets the outer terminal window title via OSC 2.
    pub fn set_title(&mut self, title: &str, tty: Option<&str>) {
        let Some(tty) = tty else {
            return;
        };
        let seq = if title.is_empty() {
            format!("\x1b]2;smux ({tty})\x07")
        } else {
            format!("\x1b]2;smux: {title} ({tty})\x07")
        };
        self.emit(seq.as_bytes());
    }

    /// Appends raw pre-formatted escape sequences into the current frame buffer.
    #[inline]
    pub fn write_raw(&mut self, s: &str) {
        self.buf.write_str(s);
    }

    /// Appends a Kitty/APC passthrough sequence (`ESC _ <payload> ESC \`) into the current frame buffer.
    #[inline]
    pub fn write_apc(&mut self, payload: &[u8]) {
        self.buf.extend_from_slice(b"\x1b_");
        self.buf.extend_from_slice(payload);
        self.buf.extend_from_slice(b"\x1b\\");
    }

    /// Syncs all sticky out-of-grid host mirrors in one change-only pass.
    #[inline]
    pub fn sync_mirrors(&mut self, mirrors: crate::vte::HostMirrors<'_>) {
        self.set_progress(mirrors.osc9_progress);
        self.set_pointer(mirrors.pointer_shape);
    }

    /// Diffs and emits OSC 9 progress into the current frame buffer.
    pub fn set_progress(&mut self, osc9: Option<(u8, u8)>) {
        self.osc9.update(osc9, |next| match next {
            Some((state, percent)) => self.buf.write_osc9_progress(*state, *percent),
            None => self.buf.write_osc9_progress_off(),
        });
    }

    /// Diffs and emits OSC 22 pointer shape into the current frame buffer.
    pub fn set_pointer(&mut self, pointer: Option<&str>) {
        if pointer == self.pointer.get().as_deref() {
            return;
        }
        self.pointer.update(pointer.map(Box::<str>::from), |next| match next {
            Some(shape) => {
                self.buf.write_str("\x1b]22;");
                self.buf.write_str(shape);
                self.buf.write_str("\x1b\\");
            }
            None => self.buf.write_str("\x1b]22;default\x1b\\"),
        });
    }

    /// Flushes `self.buf` to the underlying [`FrameSink`].
    ///
    /// # Errors
    /// Returns an `io::Error` if the underlying write fails.
    pub fn flush(&mut self) -> io::Result<usize> {
        self.stdout.flush_frame(&self.buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(n: u32) -> String {
        let mut buf = Vec::new();
        push_decimal(&mut buf, n);
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn decimal_matches_the_standard_formatter() {
        for n in [0, 1, 9, 10, 99, 100, 999, 1000, 65_535, 4_294_967_295] {
            assert_eq!(decimal(n), n.to_string(), "{n}");
        }
    }

    /// `push_u8_ascii` only emitted three digits, so an oversized component in
    /// `38;2;<r>;<g>;<b>` (params are `u16`) reached the host as corrupt bytes.
    /// The unified writer is width-correct, and `write_rgb_fg` is the seam that
    /// proves it: the parameter is forwarded, not clamped.
    #[test]
    fn rgb_components_are_never_truncated() {
        let mut frame = FrameBuffer::new();
        frame.write_rgb_fg(9999, 0, 255);
        assert_eq!(String::from_utf8_lossy(&frame.buf), "\x1b[38;2;9999;0;255m");
    }

    #[test]
    fn display_with_memory_sink_captures_frames_and_osc() {
        let mut display = Display::with_sink(Vec::new());
        {
            let scope = display.begin_frame();
            scope.buf.write_str("hi");
        }
        display.set_progress(Some((1, 50)));
        display.set_pointer(Some("pointer"));
        display.write_apc(b"Gq=1");
        let n = display.flush().unwrap();
        assert!(n > 0);
        let wire = String::from_utf8_lossy(&display.stdout);
        assert!(wire.contains("hi"));
        assert!(wire.contains("\x1b]9;4;1;50\x07"));
        assert!(wire.contains("\x1b]22;pointer\x1b\\"));
        assert!(wire.contains("\x1b_Gq=1\x1b\\"));
    }
}
