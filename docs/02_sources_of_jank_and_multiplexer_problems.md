# Sources of Jank and Latency in Terminal Multiplexers

Why do terminal multiplexers often feel "janky" compared to a raw terminal emulator, and what specific technical hurdles arise when building a high-performance multiplexer?

---

## 1. The Primary Causes of Jank

### 1.1 The Client-Server IPC Penalty
In **tmux**, **screen**, and **zellij**, the software runs as a background daemon (server) and a foreground client communicating over a Unix domain socket.

```
Keystroke Path:
[Host Terminal Emulator] 
      │ (read STDIN)
      ▼
[Multiplexer Client Process] 
      │ (write Unix Socket IPC)  <--- Context Switch & Kernel Buffer
      ▼
[Multiplexer Server Process] 
      │ (write PTY Master)       <--- Kernel TTY Line Discipline
      ▼
[Shell / Subprocess (PTY Slave)]

Output Path:
[Shell / Subprocess (PTY Slave)]
      │ (write PTY Slave)
      ▼
[Multiplexer Server Process] 
      │ (read PTY Master, Parse VT, Update Grid, Diff Scene)
      │ (write Unix Socket IPC)  <--- Context Switch & Kernel Buffer
      ▼
[Multiplexer Client Process]
      │ (read Unix Socket IPC)
      ▼
[Host Terminal Emulator] (write STDOUT)
```

```mermaid
sequenceDiagram
    autonumber
    actor User as User (Host Terminal)
    participant Client as Multiplexer Client
    participant Socket as Unix Domain Socket IPC
    participant Server as Multiplexer Server (Daemon)
    participant PTY as Kernel PTY Line Discipline
    participant Shell as Child Shell / App

    Note over User,Shell: Input Round-Trip
    User->>Client: Keystroke (read STDIN)
    Client->>Socket: write(IPC socket) [Context Switch 1]
    Socket->>Server: read(IPC socket) [Wakeup Daemon]
    Server->>PTY: write(PTY master)
    PTY->>Shell: Deliver keystroke to slave

    Note over User,Shell: Output Round-Trip
    Shell->>PTY: Child emits terminal output
    PTY->>Server: read(PTY master)
    Server->>Server: Parse VT, Update Grid, Diff Scene
    Server->>Socket: write(IPC socket) [Context Switch 2]
    Socket->>Client: read(IPC socket) [Wakeup Client]
    Client->>User: write(STDOUT to Host Terminal)
```

- **Two extra context switches and socket round-trips** per interaction.
- If the server is blocked performing layout calculations, garbage collecting history lines, or diffing another busy pane, user typing latency spikes immediately.
- **For a local split/tab manager where session detachment is not required, this entire IPC layer is pure overhead.**

---

### 1.2 Tearing, Flicker, and Lack of Frame Synchronization
Terminal emulators do not have a hardware V-Sync signal like a GPU windowing system. 
- When a multiplexer receives 4 KB of output from a PTY and immediately writes ANSI cursor moves and text runs to `STDOUT`, the host terminal emulator parses and renders that buffer mid-frame.
- When multiple panes are updating concurrently (e.g., `htop` in Pane A, a compiler compiling in Pane B), the screen will tear horizontally or flash cursor artifacts.
- **Root Cause**: Failure to utilize modern **Synchronized Output (DEC Mode 2026)**.

---

### 1.3 Inefficient History & Scrollback Memory Management
- **The tmux `memmove` Spike**:
  When history is full, tmux trims 10% of the oldest lines and shifts the remaining array using `memmove`:
  ```c
  memmove(&gd->linedata[0], &gd->linedata[ny], remaining * (sizeof *gd->linedata));
  ```
  In a 100,000-line history buffer during continuous high-throughput output (e.g. `cat 1GB.log`), the CPU spends major execution time in memory moves and pointer reallocations.
- **The Zellij `Vec<Vec>` Cache-Thrashing**:
  Using `VecDeque<Row>` where each row is a heap-allocated `Vec<TerminalCharacter>` scatters cells across non-contiguous heap memory. Iterating through rows causes frequent CPU L1/L2 cache misses.

---

### 1.4 Uncoalesced Rendering vs. PTY Saturation
- Subprocesses write to PTYs in arbitrary chunk sizes (often 64 bytes to 4096 bytes).
- If the event loop triggers a full render pass on every single PTY read:
  1. Parsing 128 bytes takes 2 microseconds.
  2. Generating VT diff and formatting escape sequences takes 50 microseconds.
  3. Writing to STDOUT takes 20 microseconds.
- The multiplexer spends 95% of its CPU time diffing and rendering partial output frames rather than reading PTY buffers.
- Without **read batching** and **frame-rate debouncing**, the multiplexer falls behind child process output, saturating buffers and introducing perceptible input delay.

---

### 1.5 Escape Sequence Bloat & Suboptimal Cursor Routing
When updating different split panes on screen:
- Bad multiplexers emit absolute coordinate moves for every text segment:
  `\033[10;45H Hello \033[10;60H World \033[11;45H Test`
- Absolute cursor jumps (`CUP`: `\033[row;colH`) cost 6–10 bytes each. If pane borders, timestamps, and multi-pane cells emit hundreds of these sequences, the terminal emulator spends excessive time parsing escape sequences.
- Optimal terminal engines calculate whether `\r\n`, `\n`, relative cursor forward (`\033[C`), or `\t` requires fewer bytes than absolute positioning.

---

## 2. Exhaustive List of Multiplexer Engineering Problems

When designing an alternative multiplexer specialized for splits and tabs, the following core challenges must be addressed:

### Problem 1: Non-Blocking PTY I/O and Backpressure
- When a child process generates output faster than the host terminal can display it (e.g. dumping a gigabyte of text), the multiplexer must balance:
  - Consuming PTY output so the child process doesn't block.
  - Not accumulating unbounded memory buffers in user-space.
  - Throttling rendering to a fixed refresh rate (e.g. 60–120 Hz) while parsing at line rate.

### Problem 2: Signal Multiplexing & Process Lifecycles
- Traditional Unix signal handlers (`SIGCHLD`, `SIGWINCH`) interrupt system calls and operate with asynchronous-signal-safety restrictions.
- In multi-process multiplexers, PID recycling races can occur if children die before `waitpid` cleans them up.

### Problem 3: Window Resize Cascades (`TIOCSWINSZ`)
- When the host terminal window resizes from $80 \times 24$ to $160 \times 50$, the multiplexer must:
  1. Recalculate its layout tree (BSP tree).
  2. Recompute each pane's integer rows and columns.
  3. Send `ioctl(pty_fd, TIOCSWINSZ, &ws)` to every active child process.
  4. Reflow or truncate line wraps cleanly.

### Problem 4: Escape Sequence Interception and Passthrough
- Panes run interactive applications (like `neovim`, `htop`, or `fzf`) that issue control sequences:
  - Alternate Screen Buffer (`\033[?1049h`).
  - Mouse Tracking (`\033[?1000h`, `\033[?1006h`).
  - Bracketed Paste (`\033[?2004h`).
  - Terminal Titles (`OSC 0; ... \007`).
  - Hyperlinks (`OSC 8;; ... \007`).
- A multiplexer must virtualize these states: an inactive pane's request to switch to the alternate screen buffer must NOT hijack the host terminal's screen.

### Problem 5: Split Border Rendering & Intersection Math
- Tiling panes share vertical and horizontal boundaries.
- Intersecting borders need correct Unicode box-drawing characters (`┌`, `┬`, `┐`, `├`, `┼`, `┤`, `└`, `┴`, `┘`).
- Computing box characters on every resize or split must be $O(1)$ or $O(N)$ with respect to the number of panes, never cell-by-cell geometric queries.

### Problem 6: Grapheme Clusters and East Asian Width
- A character in a terminal is not necessarily 1 byte or 1 column:
  - ASCII: 1 column.
  - Chinese/Japanese/Korean (CJK) ideographs: 2 columns.
  - Emojis: 2 columns.
  - Combining diacritics / Zero-Width Joiners (ZWJ) (e.g. family emojis, flags): multiple Unicode scalar values occupying 1 or 2 visual columns.
- The cell data structure must either fit wide characters without extra allocations or use an interned table for extended clusters.
