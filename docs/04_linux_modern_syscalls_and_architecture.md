# Modern Linux Syscalls and OS Architecture for Multiplexers

By targeting **Linux exclusively**, we can discard legacy POSIX compatibility layers and use modern Linux-native syscalls to achieve maximum determinism, safety, and performance.

---

## 1. Unified Event Loop: `epoll` + `signalfd` + `pidfd`

Traditional multiplexers split event handling across `select`/`poll`, POSIX signal handlers (`signal()`, `sigaction()`), and `waitpid()` polling. This creates race conditions, reentrancy complications, and jitter.

On modern Linux, **every single event** (keystrokes, PTY output, window resizing, child process exits) is represented as a file descriptor and monitored in one single `epoll_wait` loop.

```
                     ┌───────────────────────────┐
                     │    epoll_wait() Loop      │
                     └─────────────┬─────────────┘
                                   │
      ┌────────────────┬───────────┴───────────┬────────────────┐
      ▼                ▼                       ▼                ▼
[ STDIN fd ]     [ signalfd ]            [ pidfd fds ]    [ PTY master fds ]
Keyboard / Mouse  SIGWINCH (Resize)       Child Exit       Shell output
```

---

### 1.1 Synchronous Signals via `signalfd`
Instead of an asynchronous `SIGWINCH` signal handler modifying global flags, use `signalfd(2)` in Rust:

```rust
use std::os::fd::{FromRawFd, OwnedFd};

pub fn setup_signalfd() -> std::io::Result<OwnedFd> {
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGWINCH);
        libc::sigaddset(&mut mask, libc::SIGINT);
        libc::sigaddset(&mut mask, libc::SIGTERM);

        // Block signals so they are delivered exclusively via signalfd
        if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) < 0 {
            return Err(std::io::Error::last_os_error());
        }

        let sfd = libc::signalfd(-1, &mask, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC);
        if sfd < 0 {
            return Err(std::io::Error::last_os_error());
        }

        Ok(OwnedFd::from_raw_fd(sfd))
    }
}
```

When the terminal window resizes, `epoll` wakes up with `EPOLLIN` on `sfd`. Reading `libc::signalfd_siginfo` returns the resize event cleanly in the main thread with **zero asynchronous signal hazard**.

---

### 1.2 Race-Free Child Process Management via `pidfd` (Linux 5.3+)
Traditional multiplexers face PID recycling hazards: if a child process terminates quickly and another system process reuses the PID, calling `kill()` or `waitpid()` might target the wrong process.

Linux 5.3+ introduced **`pidfd_open`**, which provides a stable file descriptor reference to a process:

```rust
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub fn open_child_pidfd(pid: libc::pid_t) -> std::io::Result<OwnedFd> {
    let pfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as RawFd };
    if pfd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(pfd) })
}

pub fn register_child_epoll(epoll_fd: RawFd, child_pidfd: &OwnedFd, pane_id: u16) -> std::io::Result<()> {
    let mut ev = libc::epoll_event {
        events: (libc::EPOLLIN | libc::EPOLLONESHOT) as u32,
        u64: ((pane_id as u64) << 32) | (child_pidfd.as_raw_fd() as u32 as u64),
    };

    let res = unsafe {
        libc::epoll_ctl(
            epoll_fd,
            libc::EPOLL_CTL_ADD,
            child_pidfd.as_raw_fd(),
            &mut ev,
        )
    };
    if res < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
```

#### Why `pidfd` is Revolutionary for Multiplexers:
1. **Pollable Exits**: When the child process terminates, `pfd` becomes readable (`EPOLLIN`).
2. **Zero Signal Handling**: No need for `SIGCHLD` or periodic `waitpid(-1, WNOHANG)`.
3. **Safe Signal Delivery**: To kill a pane's shell, call `pidfd_send_signal(pfd, SIGTERM, NULL, 0)`. Even if the process died, it will never kill an unrelated recycled PID.

---

### 1.3 High-Throughput Non-Blocking PTY Allocation
Create PTY masters using `posix_openpt` configured with non-blocking and close-on-exec flags from the start:

```rust
use std::ffi::CStr;
use std::os::fd::{FromRawFd, OwnedFd};

pub struct PtyPair {
    pub master: OwnedFd,
    pub slave_name: String,
}

pub fn create_ptypair() -> std::io::Result<PtyPair> {
    unsafe {
        let fd = libc::posix_openpt(
            libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }

        if libc::grantpt(fd) < 0 || libc::unlockpt(fd) < 0 {
            libc::close(fd);
            return Err(std::io::Error::last_os_error());
        }

        let name_ptr = libc::ptsname(fd);
        if name_ptr.is_null() {
            libc::close(fd);
            return Err(std::io::Error::last_os_error());
        }
        let slave_name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();

        Ok(PtyPair {
            master: OwnedFd::from_raw_fd(fd),
            slave_name,
        })
    }
}
```

---

## 2. Eliminating Display Tearing: DEC Mode 2026 (Synchronized Output)

One of the biggest contributors to "tmux jank" is visual tearing when multiple splits update simultaneously.

All modern terminal emulators (Kitty, Alacritty, WezTerm, foot, iTerm2, Windows Terminal) support **DEC Private Mode 2026 (Synchronized Output)**.

### How it Works:
```
Multiplexer Output Stream:
\033[?2026h           <--- Begin Synchronized Update (Terminal freezes rendering)
\033[1;1H [Pane 1 Update...]
\033[1;80H│ [Border]
\033[1;81H [Pane 2 Update...]
\033[?2026l           <--- End Synchronized Update (Terminal swaps buffer atomically)
```

- When `\033[?2026h` is sent, the host terminal emulator stops drawing to the GPU/screen and diverts all incoming text and escape sequences into an internal off-screen buffer.
- When `\033[?2026l` is received, the host terminal emulator renders the entire composed frame in a single atomic redraw.
- **Result**: Zero flicker, zero half-rendered split lines, and buttery-smooth 120 FPS rendering.

---

## 3. High-Performance Frame Pacing (Event Loop Debouncing)

A common mistake in terminal multiplexer design is rendering immediately upon every PTY read. If a command runs `find /`, the PTY might emit hundreds of 1 KB read events per millisecond. Diffing and generating terminal escape codes on every read destroys performance.

### Optimal Event Loop Architecture:
1. **Drain Phase**:
   - `epoll_wait` wakes up.
   - Loop and read all available bytes from all ready PTY file descriptors until `EAGAIN`.
   - Feed raw bytes into the respective pane's virtual VT parser (updating the double-mapped virtual circular grid).
   - Mark modified lines in the pane's `dirty_mask`.
2. **Debounce / Render Phase**:
   - Do NOT render yet if a render occurred recently (e.g., within 8ms for 120 FPS limit).
   - If `dirty_mask` is non-zero and frame timer allows:
     1. Compose all visible panes in the active tab into `back_buffer`.
     2. Diff `back_buffer` against `front_buffer`.
     3. If differences exist:
        - Emit `\033[?2026h`.
        - Write dirty spans to `STDOUT`.
        - Emit `\033[?2026l`.
        - Copy changed cells into `front_buffer`.
        - Clear `dirty_mask`.

```
                    ┌────────────────────────────┐
                    │      epoll_wait() tick     │
                    └─────────────┬──────────────┘
                                  │
                  ┌───────────────┴───────────────┐
                  ▼                               ▼
          Drain STDIN                     Drain All Active PTYs
     (Forward to Active Pane)        (Parse into Virtual Buffers)
                  │                               │
                  └───────────────┬───────────────┘
                                  ▼
                     Frame Rate Gate (e.g. 120 Hz)
                                  │
                        [ Dirty lines exist? ]
                             /          \
                           Yes           No
                           /              \
            Compose & Diff Back Buffer     Loop back to epoll_wait
                          │
          Emit \033[?2026h + Spans + \033[?2026l
                          │
                 Atomic writev to STDOUT
```

---

## 4. Vectorized Terminal Output with `writev` in Rust

Instead of multiple small `write()` calls to `STDOUT` (one for cursor positioning, one for text, one for color attributes), collect spans into `IoSlice` arrays and flush via vectorized `write_vectored` or `writev(2)`:

```rust
use std::io::{self, IoSlice, Write};

pub fn flush_frame_vectored(
    stdout: &mut impl Write,
    sync_start: &[u8],
    content: &[u8],
    sync_end: &[u8],
) -> io::Result<usize> {
    let slices = [
        IoSlice::new(sync_start), // \033[?2026h (DEC Mode 2026 Begin)
        IoSlice::new(content),    // Full diffed ANSI character runs
        IoSlice::new(sync_end),   // \033[?2026l (DEC Mode 2026 End)
    ];

    stdout.write_vectored(&slices)
}
```

This ensures that the frame update reaches the kernel TTY buffer in a single system call, reducing kernel mode transitions and avoiding packet fragmentation.
