# End-to-End Lifecycle and Trait Architecture for a High-Performance Terminal Multiplexer

This document outlines the architectural trait system that encapsulates the end-to-end lifecycle of our single-process, zero-IPC Linux terminal multiplexer in **safe, idiomatic Rust**.

It defines the formal contract for every stage of the pipeline—from Linux kernel event reactor polling to PTY ingestion, virtual state mutation, BSP composition, SIMD differential scanning, and atomic `writev` delivery.

---

## 1. High-Level Flow and Architecture Diagram

```
                                      ┌────────────────────────────────────────┐
                                      │             Host Terminal              │
                                      │  STDIN (Keys) │ STDOUT (Mode 2026 Diff)│
                                      └───────┬────────────────────────▲───────┘
                                              │                        │
                                              ▼                        │
┌──────────────────────────────────────────────────────────────────────┴──────────────────────────────────────────────────────┐
│                                                 MULTIPLEXER LIFECYCLE ENGINE                                                │
│                                                                                                                             │
│   ┌─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐   │
│   │ 1. EventReactor Trait: epoll + signalfd + pidfd (Single Thread, 0% CPU Idle)                                        │   │
│   └──────┬──────────────────────────────────────────┬────────────────────────────────────────┬──────────────────────────┘   │
│          │ STDIN Event                              │ PTY Output Event                       │ SIGWINCH / Child Exit        │
│          ▼                                          ▼                                        ▼                              │
│   ┌───────────────────────────┐              ┌───────────────────────────┐            ┌───────────────────────────┐         │
│   │ Forward Keystrokes        │              │ 2. VirtualTerminal Trait  │            │ 3. LayoutEngine Trait     │         │
│   │ to Active Pane's PTY      │              │ - Stack-allocated drain   │            │ - BSP tree recomputation  │         │
│   └───────────────────────────┘              │ - Advance VTE state       │            │ - TIOCSWINSZ to child PTY │         │
│                                              └─────────────┬─────────────┘            └─────────────┬─────────────┘         │
│                                                            │                                        │                       │
│                                                            ▼                                        ▼                       │
│                                              ┌───────────────────────────┐            ┌───────────────────────────┐         │
│                                              │ 4. ScrollbackStorage      │            │ Active Tab Rectangles     │         │
│                                              │ - Demand-paged ring buffer│            │ & Border Junction Lines   │         │
│                                              │ - Zero-memmove MMU wrap   │            └─────────────┬─────────────┘         │
│                                              │ - 64-bit Damage Bitmask   │                          │                       │
│                                              └─────────────┬─────────────┘                          │                       │
│                                                            │                                        │                       │
│                                                            └───────────────────┬────────────────────┘                       │
│                                                                                ▼                                            │
│                                              ┌──────────────────────────────────────────────────────────────────────────┐   │
│                                              │ 5. Compositor Trait: Blit Pane Viewports & Render Unicode Split Borders   │   │
│                                              └─────────────────────────────────┬────────────────────────────────────────┘   │
│                                                                                ▼                                            │
│                                              ┌──────────────────────────────────────────────────────────────────────────┐   │
│                                              │ 6. DifferentialScanner Trait: SIMD Line Diff (u8x32 / u128, < 4 µs)      │   │
│                                              └─────────────────────────────────┬────────────────────────────────────────┘   │
│                                                                                ▼                                            │
│                                              ┌──────────────────────────────────────────────────────────────────────────┐   │
│                                              │ 7. OutputSink Trait: DEC Mode 2026 Wrap + Coalesced SGR + writev Flush   │   │
│                                              └──────────────────────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. The Trait Hierarchy

To maintain zero runtime overhead while ensuring modularity and testability, the system is decomposed into 7 focused traits:

```
Trait Hierarchy:
1. EventReactor        ──► OS polling & descriptor lifecycle (epoll, signalfd, pidfd)
2. ScrollbackStorage   ──► Ring buffer storage, line indexing & madvise memory trimming
3. VirtualTerminal     ──► Escape sequence decoding, cursor state & character attributes
4. LayoutEngine        ──► Tiling splits, BSP trees & geometry recalculation
5. Compositor          ──► Viewport blitting, split border junctions & wide-char guards
6. DifferentialScanner ──► SIMD front/back comparison & dirty row identification
7. OutputSink          ──► ANSI escape serialization & vectorized atomic flush
-----------------------------------------------------------------------------------------
8. MultiplexerCore     ──► Top-level orchestrator driving the full frame lifecycle
```

---

### Trait 1: `EventReactor` (Linux OS Event Demultiplexing)

The `EventReactor` abstracts Linux `epoll` notification. It provides non-blocking, asynchronous signal and process monitoring without spawning background threads:

```rust
use std::os::fd::RawFd;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactorEvent {
    Stdin,
    PtyReadable(u16), // PaneId
    SignalWinch,
    SignalTerminate,
    ChildExit(u16),   // PaneId
}

pub trait EventReactor {
    /// Register host STDIN for user key input.
    fn register_stdin(&mut self) -> std::io::Result<()>;

    /// Register a pane's master PTY descriptor with edge-triggered or level-triggered polling.
    fn register_pty(&mut self, pty_fd: RawFd, pane_id: u16) -> std::io::Result<()>;

    /// Register signalfd for race-free SIGWINCH and SIGTERM notifications.
    fn register_signalfd(&mut self, sfd: RawFd) -> std::io::Result<()>;

    /// Register pidfd for race-free child shell exit detection.
    fn register_child_pidfd(&mut self, pid_fd: RawFd, pane_id: u16) -> std::io::Result<()>;

    /// Deregister a file descriptor upon pane close.
    fn unregister(&mut self, fd: RawFd) -> std::io::Result<()>;

    /// Wait for events. Timeout is -1 for true 0% CPU quiescent idle, or 8ms for 120Hz streaming.
    fn poll_events(&mut self, timeout_ms: i32, out: &mut Vec<ReactorEvent>) -> std::io::Result<usize>;
}
```

---

### Trait 2: `ScrollbackStorage` (Bounded Memory & Ring Buffering)

The `ScrollbackStorage` trait defines the contract for memory-mapped virtual ring buffers (`memfd_create` + 2x `mmap`). It encapsulates capacity bounding, zero-copy line retrieval, and active RAM trimming:

```rust
use crate::TerminalCell;

pub trait ScrollbackStorage {
    /// Configured maximum capacity in lines.
    fn capacity(&self) -> usize;

    /// Width in columns.
    fn cols(&self) -> usize;

    /// Total number of lines appended since creation.
    fn total_lines(&self) -> u64;

    /// Read an immutable slice of cells for a given logical line index.
    fn get_line(&self, line_idx: u64) -> &[TerminalCell];

    /// Read a mutable slice of cells for a given logical line index.
    fn get_line_mut(&mut self, line_idx: u64) -> &mut [TerminalCell];

    /// Append a new line at the head. Automatically wraps in O(1) via MMU.
    fn append_line(&mut self, first_cell: TerminalCell);

    /// Actively reclaim physical RAM for inactive history lines using madvise(MADV_DONTNEED).
    fn trim_inactive_pages(&mut self, lines_to_trim: usize) -> nix::Result<()>;
}
```

---

### Trait 3: `VirtualTerminal` (State Emulation & Mutation)

The `VirtualTerminal` trait encapsulates virtual terminal state (ANSI/VT parsing, cursor position, alternate screens, and damage bitmasking):

```rust
use crate::PaneDamage;

pub trait VirtualTerminal {
    /// Ingest raw bytes read from the child PTY and advance the state machine.
    fn advance(&mut self, bytes: &[u8], storage: &mut dyn ScrollbackStorage, damage: &mut PaneDamage);

    /// Get current active cursor coordinates (0-indexed column, row).
    fn cursor_position(&self) -> (u16, u16);

    /// Whether the cursor is currently visible.
    fn cursor_visible(&self) -> bool;

    /// Whether the terminal is currently rendering the alternate screen buffer (DEC Mode 1049).
    fn is_alternate_screen(&self) -> bool;

    /// Resize viewport geometry.
    fn resize(&mut self, cols: u16, rows: u16);
}
```

---

### Trait 4: `LayoutEngine` (Tiling Splits & Geometry Calculation)

The `LayoutEngine` manages the arrangement of panes within a window (Binary Space Partitioning tree), calculating integer pixel/character rectangles:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitDirection {
    Horizontal, // Split top/bottom
    Vertical,   // Split left/right
}

pub trait LayoutEngine {
    /// Recompute all pane bounds given the root window rectangle.
    fn compute_layout(&mut self, root_rect: Rect);

    /// Retrieve the precomputed bounding box for a given pane.
    fn get_pane_rect(&self, pane_id: u16) -> Option<Rect>;

    /// The currently focused active pane.
    fn active_pane(&self) -> u16;

    /// Set keyboard/mouse focus to a pane.
    fn set_active_pane(&mut self, pane_id: u16);

    /// Split a pane in two.
    fn split_pane(
        &mut self,
        target_pane: u16,
        new_pane: u16,
        direction: SplitDirection,
        ratio: f32,
    ) -> Result<(), &'static str>;

    /// Remove a pane from the layout tree and redistribute space to its sibling.
    fn remove_pane(&mut self, pane_id: u16) -> Result<(), &'static str>;
}
```

---

### Trait 5: `Compositor` (Scene Blitting & Split Borders)

The `Compositor` composites visible viewports and split border characters into a unified screen back-buffer:

```rust
use crate::{PaneDamage, TerminalCell};

pub trait Compositor {
    /// Blit active viewports and render Unicode box-drawing junctions along split boundaries.
    fn compose(
        &mut self,
        layout: &dyn LayoutEngine,
        panes: &[(u16, &dyn ScrollbackStorage, &dyn VirtualTerminal, &PaneDamage)],
        back_buffer: &mut [TerminalCell],
        screen_cols: usize,
        screen_rows: usize,
        global_damage: &mut PaneDamage,
    );
}
```

---

### Trait 6: `DifferentialScanner` (SIMD Damage Diffing)

The `DifferentialScanner` compares the freshly composed `back_buffer` against the current hardware visual state in `front_buffer`:

```rust
use crate::TerminalCell;

pub trait DifferentialScanner {
    /// Scan damaged rows using SIMD (u8x32 / u128) and invoke `on_span` for mismatched cell ranges.
    fn scan_differences<'a>(
        &self,
        front: &'a [TerminalCell],
        back: &'a [TerminalCell],
        dirty_rows: [u64; 2],
        cols: usize,
        rows: usize,
        on_span: &mut dyn FnMut(usize, usize, &'a [TerminalCell], &'a [TerminalCell]),
    );
}
```

---

### Trait 7: `OutputSink` (ANSI Serialization & Vectorized Delivery)

The `OutputSink` formats ANSI escape sequences, surrounds updates in DEC Mode 2026 synchronization, and dispatches them via `writev`:

```rust
use crate::TerminalCell;

pub trait OutputSink {
    /// Emit DEC Mode 2026 Begin Synchronized Update: \033[?2026h
    fn begin_synchronized_update(&mut self) -> std::io::Result<()>;

    /// Move hardware cursor using minimal escape sequences (\r\n or \033[y;xH).
    fn move_cursor(&mut self, x: u16, y: u16) -> std::io::Result<()>;

    /// Emit a contiguous span of modified cells with run-length coalesced SGR attributes.
    fn write_cells(&mut self, cells: &[TerminalCell]) -> std::io::Result<()>;

    /// Position hardware cursor to match the focused pane's cursor.
    fn set_hardware_cursor(&mut self, x: u16, y: u16, visible: bool) -> std::io::Result<()>;

    /// Emit DEC Mode 2026 End Synchronized Update: \033[?2026l
    fn end_synchronized_update(&mut self) -> std::io::Result<()>;

    /// Commit all collected buffers to STDOUT in a single vectorized writev() system call.
    fn flush(&mut self) -> std::io::Result<usize>;
}
```

---

## 3. The End-to-End Orchestrator: `MultiplexerCore`

All 7 traits are orchestrated by a top-level trait defining the end-to-end event and render loop:

```rust
pub trait MultiplexerCore {
    /// 1. User pressed a key on the host terminal keyboard
    fn on_user_input(&mut self, key_bytes: &[u8]) -> std::io::Result<()>;

    /// 2. PTY master descriptor has data ready to read
    fn on_pty_data(&mut self, pane_id: u16) -> std::io::Result<bool>;

    /// 3. Host window was resized (SIGWINCH via signalfd)
    fn on_window_resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()>;

    /// 4. Child shell process exited (pidfd)
    fn on_child_process_exit(&mut self, pane_id: u16) -> std::io::Result<()>;

    /// 5. Render Tick: Compose viewports and flush differential output to host terminal
    fn render_frame(&mut self) -> std::io::Result<()>;

    /// 6. Determine epoll timeout (-1 for 0% CPU quiescent sleep, 8ms for 120Hz debouncing)
    fn compute_poll_timeout(&self) -> i32;
}
```

---

## 4. End-to-End Event Loop Implementation

Here is how the traits tie together into a clean, zero-allocation main event loop:

```rust
pub fn run_multiplexer_event_loop<M: MultiplexerCore, R: EventReactor>(
    mux: &mut M,
    reactor: &mut R,
) -> std::io::Result<()> {
    let mut event_buffer: Vec<ReactorEvent> = Vec::with_capacity(64);
    let mut stdin_buf = [0u8; 1024];

    loop {
        event_buffer.clear();
        let timeout_ms = mux.compute_poll_timeout();

        // 1. Quiescent or Debounced Polling
        let event_count = reactor.poll_events(timeout_ms, &mut event_buffer)?;

        let mut had_pty_output = false;

        for event in &event_buffer {
            match *event {
                ReactorEvent::Stdin => {
                    // Drain raw keystrokes from host STDIN and route to active pane PTY
                    let n = unsafe { libc::read(libc::STDIN_FILENO, stdin_buf.as_mut_ptr() as *mut _, stdin_buf.len()) };
                    if n > 0 {
                        mux.on_user_input(&stdin_buf[..n as usize])?;
                    }
                }
                ReactorEvent::PtyReadable(pane_id) => {
                    // Drain PTY master into pane's virtual terminal and mark damage
                    had_pty_output |= mux.on_pty_data(pane_id)?;
                }
                ReactorEvent::SignalWinch => {
                    // Query host winsize and recompute BSP tree
                    let (cols, rows) = query_host_terminal_size()?;
                    mux.on_window_resize(cols, rows)?;
                }
                ReactorEvent::ChildExit(pane_id) => {
                    // Child shell terminated; close split pane
                    mux.on_child_process_exit(pane_id)?;
                }
                ReactorEvent::SignalTerminate => {
                    // Clean graceful exit
                    return Ok(());
                }
            }
        }

        // 2. Render Pass: Batched & debounced at max 120 Hz
        if had_pty_output || mux.compute_poll_timeout() == 0 {
            mux.render_frame()?;
        }
    }
}
```

---

## 5. Architectural Benefits of This Trait Model

1. **Zero-Cost Abstraction**:
   - By designing traits for static dispatch via generic parameters (`<M: MultiplexerCore, R: EventReactor>`), the Rust compiler monomorphizes and inlines method calls. There is **zero vtable overhead** in the hot render loop.
2. **Complete Testability**:
   - Every stage can be unit-tested in isolation without creating real OS processes:
     - Test `LayoutEngine` with pure geometric coordinates.
     - Test `Compositor` with dummy mock grids.
     - Test `DifferentialScanner` by feeding synthetic before/after `TerminalCell` arrays.
3. **Decoupled Platform Backends**:
   - The Linux-specific `EventReactor` (using `epoll`, `signalfd`, `pidfd`) is strictly decoupled from terminal emulation and layout logic.
4. **Explicit State & Clean Lifecycles**:
   - Ownership is unambiguous: Panes own their buffers and PTYs; Tabs own BSP layout trees; the Multiplexer owns the front/back display screens.
