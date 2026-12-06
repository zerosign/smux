use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::pty::{OpenptFlags, ioctl_tiocgptpeer, openpt, unlockpt};
use rustix::termios::{OptionalActions, Termios, Winsize, tcgetattr, tcsetattr, tcsetwinsize};

pub struct PtyPair {
    pub master: OwnedFd,
    pub slave: OwnedFd,
}

/// Opens a pty pair sized to `size` (cells). The kernel's `winsize` is
/// `u16` per axis, so the one saturating cell crossing lives here instead of
/// at every allocation site.
///
/// # Errors
///
/// Returns the `io::Error` of the first failing step: `openpt` (no ptmx,
/// process limit), `fcntl` on the master, `unlockpt`, or `TIOCGPTPEER`.
///
/// # Panics
///
/// Never; `Winsize` conversion saturates rather than panicking on a huge
/// requested grid.
pub fn open_nonblocking_pty(size: crate::layout::bsp::GridSize) -> io::Result<PtyPair> {
    // 1. Open master (/dev/ptmx) with O_CLOEXEC directly in kernel
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;

    // Set non-blocking on master
    let flags = fcntl_getfl(&master)?;
    fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;

    // 2. Unlock slave side
    unlockpt(&master)?;

    // 3. Atomically open the slave peer FD directly via TIOCGPTPEER ioctl
    let slave = ioctl_tiocgptpeer(&master, OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;

    // 4. Set initial window size
    let ws = Winsize {
        ws_row: crate::layout::geom::cells(size.height),
        ws_col: crate::layout::geom::cells(size.width),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let _ = tcsetwinsize(&master, ws);

    Ok(PtyPair { master, slave })
}

/// Spawns `$SHELL` attached to `slave` with `SMUX_*` environment variables and controlling TTY setup.
///
/// # Errors
/// Returns an `io::Error` if cloning `slave` descriptors, running `setsid`/`TIOCSCTTY`, or spawning the child fails.
pub fn spawn_login_shell(
    slave: OwnedFd,
    sock_path: &str,
    pane_id: u32,
    tab_id: u32,
    cwd: Option<&std::path::Path>,
) -> io::Result<u32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let mut cmd = std::process::Command::new(&shell);

    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }

    // Pass slave FD to child stdio (automatically dup'd & non-stdio FDs closed)
    cmd.stdin(slave.try_clone()?);
    cmd.stdout(slave.try_clone()?);
    cmd.stderr(slave);

    cmd.env("SMUX_SOCK", sock_path);
    cmd.env("SMUX_PANE_ID", pane_id.to_string());
    cmd.env("SMUX_TAB_ID", tab_id.to_string());
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    unsafe {
        cmd.pre_exec(move || {
            // New session
            rustix::process::setsid()?;
            // Set controlling terminal (rustix built-in ioctl)
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            // Set foreground process group
            rustix::termios::tcsetpgrp(rustix::stdio::stdin(), rustix::process::getpid())?;
            Ok(())
        });
    }

    let child = cmd.spawn()?;
    Ok(child.id())
}

pub struct TerminalGuard {
    original_termios: Termios,
}

impl TerminalGuard {
    /// Saves the host terminal termios, switches stdin to raw mode, and enables alt screen + mouse tracking.
    ///
    /// # Errors
    /// Returns an `io::Error` if `tcgetattr` or `tcsetattr` on stdin fails.
    pub fn enter_raw_mode() -> io::Result<Self> {
        let stdin = rustix::stdio::stdin();
        let orig = tcgetattr(stdin)?;
        let mut raw = orig.clone();
        raw.make_raw();
        tcsetattr(stdin, OptionalActions::Now, &raw)?;

        // Enter alternate screen, bracketed paste (DEC 2004: host frames all pastes so smux
        // can re-frame them atomically for children that request it), hide cursor initially,
        // enable SGR button-event mouse tracking (wheel + drag)
        print!("\x1b[?1049h\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        let _ = io::Write::flush(&mut io::stdout());

        Ok(Self {
            original_termios: orig,
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // Exit alternate screen, disable bracketed paste, restore cursor, disable SGR mouse, reset title
        print!(
            "\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?25h\x1b[0 q\x1b[?1049l\x1b]2;\x07"
        );
        let _ = io::Write::flush(&mut io::stdout());
        let _ = tcsetattr(
            rustix::stdio::stdin(),
            OptionalActions::Now,
            &self.original_termios,
        );
    }
}
