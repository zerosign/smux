use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, write, writev};
use std::io::{self, IoSlice};
use std::os::fd::OwnedFd;

use crate::cursor::{CursorStyle, PhysicalCursor};
use crate::pen::Pen;

pub struct FrameBuffer {
    buf: Vec<u8>,
}

impl Default for FrameBuffer {
    fn default() -> Self {
        Self::with_capacity(4096)
    }
}

impl FrameBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            buf: bytes.to_vec(),
        }
    }

    #[inline(always)]
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    #[inline(always)]
    pub fn write_str(&mut self, s: &str) {
        self.buf.extend_from_slice(s.as_bytes());
    }

    #[inline(always)]
    pub fn write_fmt(&mut self, args: std::fmt::Arguments) {
        use std::io::Write;
        let _ = self.buf.write_fmt(args);
    }

    #[inline(always)]
    pub fn push(&mut self, b: u8) {
        self.buf.push(b);
    }

    #[inline(always)]
    pub fn write_cursor_move(&mut self, row: u16, col: u16) {
        self.buf.extend_from_slice(b"\x1b[");
        push_u16_ascii(&mut self.buf, row);
        self.buf.push(b';');
        push_u16_ascii(&mut self.buf, col);
        self.buf.push(b'H');
    }

    #[inline(always)]
    pub fn write_rgb_fg(&mut self, r: u32, g: u32, b: u32) {
        self.buf.extend_from_slice(b"\x1b[38;2;");
        push_u8_ascii(&mut self.buf, r);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, g);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, b);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_rgb_bg(&mut self, r: u32, g: u32, b: u32) {
        self.buf.extend_from_slice(b"\x1b[48;2;");
        push_u8_ascii(&mut self.buf, r);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, g);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, b);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_256_fg(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[38;5;");
        push_u8_ascii(&mut self.buf, idx as u32);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_256_bg(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[48;5;");
        push_u8_ascii(&mut self.buf, idx as u32);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_sgr58_rgb(&mut self, r: u8, g: u8, b: u8) {
        self.buf.extend_from_slice(b"\x1b[58;2;");
        push_u8_ascii(&mut self.buf, r as u32);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, g as u32);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, b as u32);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_sgr58_indexed(&mut self, idx: u8) {
        self.buf.extend_from_slice(b"\x1b[58;5;");
        push_u8_ascii(&mut self.buf, idx as u32);
        self.buf.push(b'm');
    }

    #[inline(always)]
    pub fn write_osc9_progress(&mut self, state: u8, percent: u8) {
        self.buf.extend_from_slice(b"\x1b]9;4;");
        push_u8_ascii(&mut self.buf, state as u32);
        self.buf.push(b';');
        push_u8_ascii(&mut self.buf, percent as u32);
        self.buf.push(0x07);
    }

    #[inline(always)]
    pub fn write_osc9_progress_off(&mut self) {
        self.buf.extend_from_slice(b"\x1b]9;4;0\x07");
    }

    #[inline(always)]
    pub fn write_ech_cuf(&mut self, count: u16) {
        self.buf.extend_from_slice(b"\x1b[");
        push_u16_ascii(&mut self.buf, count);
        self.buf.extend_from_slice(b"X\x1b[");
        push_u16_ascii(&mut self.buf, count);
        self.buf.push(b'C');
    }

    #[inline(always)]
    pub fn extend_from_slice(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    #[inline(always)]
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

    #[inline(always)]
    pub fn ensure_sync_started(&mut self) {
        if !self.sync_started {
            self.sync_started = true;
            // Begin Mode 2026 Synchronous Update & Hide cursor during frame redraw
            self.buf.write_str("\x1b[?2026h\x1b[?25l");
            self.cursor.visible = false;
        }
    }

    pub fn write_sixel(&mut self, pos: crate::bsp::Pos, data: &[u8]) {
        self.ensure_sync_started();
        self.buf.write_cursor_move(pos.row + 1, pos.col + 1);
        self.buf.extend_from_slice(data);
        self.cursor.invalidate();
    }

    pub fn finish(mut self, target_pos: crate::bsp::Pos, target_style: CursorStyle) {
        self.finish_internal(target_pos, target_style);
    }

    fn finish_internal(&mut self, target_pos: crate::bsp::Pos, target_style: CursorStyle) {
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

impl<'a> Drop for FrameScope<'a> {
    fn drop(&mut self) {
        self.finish_internal(crate::bsp::Pos::ZERO, CursorStyle::DEFAULT);
    }
}

#[inline(always)]
fn push_u16_ascii(buf: &mut Vec<u8>, mut n: u16) {
    if n >= 10000 {
        buf.push(b'0' + (n / 10000) as u8);
        n %= 10000;
        buf.push(b'0' + (n / 1000) as u8);
        n %= 1000;
        buf.push(b'0' + (n / 100) as u8);
        n %= 100;
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else if n >= 1000 {
        buf.push(b'0' + (n / 1000) as u8);
        n %= 1000;
        buf.push(b'0' + (n / 100) as u8);
        n %= 100;
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else if n >= 100 {
        buf.push(b'0' + (n / 100) as u8);
        n %= 100;
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else if n >= 10 {
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else {
        buf.push(b'0' + n as u8);
    }
}

#[inline(always)]
fn push_u8_ascii(buf: &mut Vec<u8>, mut n: u32) {
    if n >= 100 {
        buf.push(b'0' + (n / 100) as u8);
        n %= 100;
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else if n >= 10 {
        buf.push(b'0' + (n / 10) as u8);
        buf.push(b'0' + (n % 10) as u8);
    } else {
        buf.push(b'0' + n as u8);
    }
}

pub struct HostStdout {
    fd: OwnedFd,
}

impl HostStdout {
    pub fn new(fd: OwnedFd) -> Self {
        Self { fd }
    }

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

    pub fn flush_frame(&mut self, frame: &FrameBuffer) -> io::Result<usize> {
        self.flush(frame)
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut slice = data;
        while !slice.is_empty() {
            match write(&self.fd, slice) {
                Ok(0) => break,
                Ok(n) => slice = &slice[n..],
                Err(Errno::AGAIN | Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}
