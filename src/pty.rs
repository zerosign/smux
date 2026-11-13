use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use nix::pty::{openpty, OpenptyResult, Winsize};
use nix::sys::termios::{cfmakeraw, tcgetattr, tcsetattr, SetArg, Termios};
use nix::unistd::{close, dup2_raw, execvp, fork, getpid, setsid, tcsetpgrp, ForkResult, Pid};

nix::ioctl_none_bad!(tiocsctty, nix::libc::TIOCSCTTY);

pub struct PtyPair {
    pub master: OwnedFd,
    pub slave: OwnedFd,
}

pub fn open_nonblocking_pty(cols: u16, rows: u16) -> io::Result<PtyPair> {
    let ws = Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    let OpenptyResult { master, slave } = openpty(Some(&ws), None)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    // Set master to non-blocking O_NONBLOCK
    let flags = fcntl(&master, FcntlArg::F_GETFL)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    let nonblocking = OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK;
    fcntl(&master, FcntlArg::F_SETFL(nonblocking))
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

    Ok(PtyPair { master, slave })
}

pub fn spawn_login_shell(
    slave: OwnedFd,
    sock_path: &str,
    pane_id: u32,
    tab_id: u32,
) -> io::Result<Pid> {
    match unsafe { fork() } {
        Ok(ForkResult::Parent { child }) => Ok(child),
        Ok(ForkResult::Child) => {
            // Setup slave FD as stdin (0), stdout (1), stderr (2)
            let _ = setsid();
            if let Ok(fd0) = unsafe { dup2_raw(&slave, 0) } {
                std::mem::forget(fd0);
            }
            if let Ok(fd1) = unsafe { dup2_raw(&slave, 1) } {
                std::mem::forget(fd1);
            }
            if let Ok(fd2) = unsafe { dup2_raw(&slave, 2) } {
                std::mem::forget(fd2);
            }
            unsafe {
                let _ = tiocsctty(0);
            }
            let _ = tcsetpgrp(unsafe { BorrowedFd::borrow_raw(0) }, getpid());

            // Close all inherited file descriptors 3..256 in child process
            for fd in 3..256 {
                let _ = close(fd);
            }

            // Export environment variables
            unsafe {
                std::env::set_var("SMUX_SOCK", sock_path);
                std::env::set_var("SMUX_PANE_ID", pane_id.to_string());
                std::env::set_var("SMUX_TAB_ID", tab_id.to_string());
                std::env::set_var("TERM", "xterm-256color");
                std::env::set_var("COLORTERM", "truecolor");
            }

            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
            let c_shell = std::ffi::CString::new(shell.clone()).unwrap();
            let c_arg0 = std::ffi::CString::new(shell).unwrap();
            let args = [&c_arg0];

            let _ = execvp(&c_shell, &args);
            std::process::exit(1);
        }
        Err(e) => Err(io::Error::new(io::ErrorKind::Other, e.to_string())),
    }
}

pub struct TerminalGuard {
    original_termios: Termios,
    stdin_fd: i32,
}

impl TerminalGuard {
    pub fn enter_raw_mode() -> io::Result<Self> {
        let stdin_fd = nix::libc::STDIN_FILENO;
        let orig = tcgetattr(unsafe { BorrowedFd::borrow_raw(stdin_fd) })
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let mut raw = orig.clone();
        cfmakeraw(&mut raw);
        tcsetattr(unsafe { BorrowedFd::borrow_raw(stdin_fd) }, SetArg::TCSANOW, &raw)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

        // Enter alternate screen, bracketed paste (DEC 2004: host frames all pastes so smux
        // can re-frame them atomically for children that request it), hide cursor initially,
        // enable SGR button-event mouse tracking (wheel + drag)
        print!("\x1b[?1049h\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        let _ = io::Write::flush(&mut io::stdout());

        Ok(Self {
            original_termios: orig,
            stdin_fd,
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // Exit alternate screen, disable bracketed paste, restore cursor, disable SGR mouse
        print!("\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?25h\x1b[0 q\x1b[?1049l");
        let _ = io::Write::flush(&mut io::stdout());
        let _ = tcsetattr(
            unsafe { BorrowedFd::borrow_raw(self.stdin_fd) },
            SetArg::TCSANOW,
            &self.original_termios,
        );
    }
}
