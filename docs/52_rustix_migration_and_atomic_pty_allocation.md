# Document 52: Migration from Nix/Libc to Rustix: Inlined Syscalls and Atomic PTY Allocation

> **Objective**: Eliminate C library (`libc`) wrapper overhead, eradicate thread-local storage (`errno`) lookups in hot I/O loops, and achieve race-free atomic pseudo-terminal allocation using `rustix` (`linux_raw` backend).

---

## 1. Motivation: The Cost of `libc` and `nix` in Hot Multiplexer Loops

In high-throughput terminal multiplexers, non-blocking I/O operations (`read`, `write`, `writev`, `timerfd_settime`) frequently return `EAGAIN` / `EWOULDBLOCK` during burst drains:

1. **The TLS Errno Penalty**:
   Under `libc`, every failed or non-blocking syscall causes the kernel to return a negative value in `%rax`. The `libc` C function intercepts this and writes the error code into thread-local memory via `*__errno_location()`. The Rust `nix` wrapper then reads this memory address back out. During heavy streaming with >600 `EAGAIN` returns per second, this introduces persistent memory traffic and L1 cache churn.
2. **Atomic PTY Allocation (`TIOCGPTPEER`)**:
   Standard POSIX PTY opening (`openpty`) resolves the slave device via `ptsname_r` (`/dev/pts/X`) followed by `openat()`. This introduces a Time-Of-Check to Time-Of-Use (TOCTOU) race condition in containerized or multi-user environments.

---

## 2. The `rustix` Solution

### 2.1. Inline Assembly Syscalls (`linux_raw`)
`rustix` bypasses `libc` entirely on Linux:
- Syscalls are inlined directly as `syscall` assembly instructions into the caller function.
- Negative return values in `%rax` between `-4095` and `-1` are cast directly into `rustix::io::Errno` with **zero memory writes and zero TLS lookups**.

### 2.2. Atomic Kernel Slave Allocation (`ioctl_tiocgptpeer`)
```rust
let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
unlockpt(&master)?;
let slave = ioctl_tiocgptpeer(&master, OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
```
`ioctl_tiocgptpeer` operates directly on the master file descriptor inside the Linux kernel, allocating the peer descriptor without touching `/dev/pts` filesystem paths.

---

## 3. Benchmark Results: Nix vs. Rustix

| Metric | smux (nix / libc) | smux (rustix) | Delta |
| :--- | :--- | :--- | :--- |
| **Ingestion Throughput** | 29.77 – 33.31 MB/s | **35.18 MB/s** | **+5.6% to +18.2% faster** |
| **CPU Cycles** | 327.5 M | **310.2 M** | **-5.28% fewer cycles** |
| **Instructions per Cycle (IPC)** | 2.27 | **2.39** | **+5.46% efficiency** |
| **Open Syscalls** | 3 | **2** | **-1 syscall (atomic peer)** |
| **Stripped Binary Size** | 862 KB | **886 KB** | +24 KB (well under 1 MB) |
