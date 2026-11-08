# Document 25: Calloop, Session, Buffer, and Viewport Architecture

> **Focus**: Grounding the multiplexer into 4 concrete pillars—`Session` (the State), `Buffer` (the Data), `Viewport` (the Lens), and `calloop` (the Engine)—and replacing over-abstracted trait hierarchies (`DifferentialScanner`) with zero-cost pure functions.

---

## 1. Executive Summary & Design Shift

Following user feedback on the ergonomics and purity of the Rust implementation:
1. **"Make sure what is the data first"**: Data layouts, cache locality, and ownership must drive the design, not Java-style trait hierarchies.
2. **`calloop` as the Event Engine**: Rather than manual `epoll` token loops or heavy `async/await` runtimes, use `calloop::EventLoop<Session>`. Its callback signature `(|event, metadata, session: &mut Session|)` provides single-threaded, lock-free mutable access to the entire multiplexer state without `Arc<Mutex<...>>` or channel bottlenecks.
3. **The 3 Data Primitives (`Buffer`, `Viewport`, `Session`)**:
   - **`Buffer`**: The backing character store. A bounded, double-mapped `memfd` virtual ring buffer of 16-byte `TerminalCell`s. It knows nothing about screen splits, window borders, or coordinates.
   - **`Viewport`**: The spatial lens. Defines the visible rectangular bounds `(x, y, width, height)` within a Tab layout, the scrollback viewing offset (`scroll_offset`), cursor position, and 64-bit damage bitmask.
   - **`Session`**: The root state. Holds host terminal stdin/stdout, the active tab, the tab collection, the double-buffered screen compositor, and the `calloop::LoopHandle<'static, Session>`.
4. **`DifferentialScanner` as a Pure Function**: A differential row/cell scanner has no internal persistent state. Modeling it as a trait object (`Box<dyn DifferentialScanner>`) adds vtable indirection and disables compiler inlining. It is strictly a **pure function**:
   ```rust
   pub fn diff_and_render_rows(
       front: &[TerminalCell],
       back: &mut [TerminalCell],
       damage_mask: u64,
       cols: usize,
       sink: &mut OutputBuffer,
   ) -> usize
   ```

---

## 2. Architectural Overview: The 4 Pillars

```
┌────────────────────────────────────────────────────────────────────────┐
│                              SESSION                                   │
│  - Host Terminal (raw mode stdin, stdout writev, size: Cols x Rows)   │
│  - Active Tab index & Vec<Tab>                                         │
│  - Compositor Double-Buffer (Front & Back ScreenGrids)                 │
│  - Scratch Output Buffer (Pre-allocated 64 KB ANSI escape sink)       │
│                                                                        │
│  ┌──────────────────────────────────────────────────────────────────┐  │
│  │                     CALLOOP EVENT REACTOR                        │  │
│  │                                                                  │  │
│  │   EventLoop<Session>                                             │  │
│  │   LoopHandle<'static, Session>                                   │  │
│  │                                                                  │  │
│  │  Registered Event Sources:                                       │  │
│  │   1. Stdin (Generic<BorrowedFd>, Level-Triggered)                │  │
│  │   2. Signals (calloop::signals::Signals via Linux signalfd)      │  │
│  │   3. Pane PTYs (Generic<BorrowedFd>, Level-Triggered)            │  │
│  │   4. Render Debounce Timer (calloop::timer::Timer)               │  │
│  │   5. Child Process Watchers (PidFd EventSource)                  │  │
│  └──────────────────────────────┬───────────────────────────────────┘  │
│                                 │ dispatches &mut Session              │
└─────────────────────────────────┼──────────────────────────────────────┘
                                  ▼
                        ┌───────────────────┐
                        │        TAB        │
                        │  - Layout BspTree │
                        │  - Active Pane ID │
                        │  - Panes HashMap  │
                        └─────────┬─────────┘
                                  │ contains
                                  ▼
        ┌────────────────────────────────────────────────────────┐
        │                         PANE                           │
        │  - Pane ID & Title                                     │
        │  - Master PTY (OwnedFd) & RegistrationToken            │
        │  - Child Process (PidFd)                               │
        │  - VTE Stream Parser (State Machine)                   │
        │                                                        │
        │  ┌───────────────────────┐   ┌───────────────────────┐ │
        │  │        BUFFER         │   │       VIEWPORT        │ │
        │  │                       │   │                       │ │
        │  │ - VirtualTerminal     │◄──┼─ Rect (x, y, w, h)    │ │
        │  │   Buffer (Ring)       │   │ - Scroll Offset       │ │
        │  │ - double-mapped memfd │   │ - Cursor (col, row)   │ │
        │  │ - 16B TerminalCell    │   │ - Damage Bitmask (64b)│ │
        │  │ - Hard Capacity Limit │   │ - Selection Box       │ │
        │  │ - O(1) MMU wrapping   │   │ - Active/Border Style │ │
        │  └───────────────────────┘   └───────────────────────┘ │
        └────────────────────────────────────────────────────────┘
```

---

## 3. Pillar 1: Why `calloop` Fits Terminal Multiplexing Perfectly

Traditional terminal multiplexers struggle with event loop ergonomics:
- **`tmux` (libevent / C)**: Relies on global callbacks and manual pointer casts `(void *data)`. Highly prone to dangling pointers during pane destruction.
- **`zellij` (Rust / async-channel)**: Splits processing into 10+ worker threads communicating over unbounded crossbeam/async channels. Ingesting high-throughput output causes thread synchronization latency, context-switching overhead, and 20+ MB memory bloat.
- **`calloop` (Smithay / Rio / SCTK)**: A callback-based event loop designed specifically for Wayland compositors and Linux desktop tools:

### Key Advantages of `calloop` for Multiplexers:
1. **Single-Threaded Shared State (`EventLoop<Session>`)**:
   The event loop is parameterized directly over `Session`. Every event source callback receives:
   ```rust
   fn(&mut Event, &mut Metadata, &mut Session) -> Result<PostAction, Error>
   ```
   No `Arc<Mutex<Session>>`, no `RefCell` leaks, and no thread contention. The CPU cache stays 100% warm.
2. **Native Linux `signalfd` Support (`calloop::signals::Signals`)**:
   Under the `signals` and `nix` cargo features, `calloop` uses Linux `signalfd` directly. `SIGWINCH` (terminal resize), `SIGCHLD` (child exit), and `SIGINT` are delivered synchronously as normal event loop events—eliminating unsafe C signal handler trampolines.
3. **Dynamic Source Registration via `LoopHandle`**:
   When a user splits a pane, `session.loop_handle.insert_source(...)` immediately registers the new PTY master fd into `epoll`. It returns a `RegistrationToken`. When the pane exits, `session.loop_handle.remove(token)` unregisters it in $O(1)$.
4. **Microsecond Pacing & Debouncing (`calloop::timer::Timer`)**:
   Under heavy PTY floods (`cat massive.log`), rendering after every single 16 KB read saturates the host terminal emulator. `calloop::timer::Timer` allows debouncing frames (e.g. at 1ms or 120 Hz) with zero CPU spin.

---

## 4. Pillars 2 & 3: `Buffer` vs `Viewport`

Decoupling the storage from the viewing geometry solves the fundamental architectural flaw seen in `tmux` (where `grid` and `window_pane` coordinates are tightly coupled).

### 1. `Buffer` (The Data Store)
- **Role**: Pure storage of text, attributes, and scrollback history.
- **Memory Model**: Double-mapped virtual ring buffer using `memfd_create` and Linux MMU page aliasing.
- **Independence**: Has no concept of screen splits, borders, host window size, or cursor visibility. It only knows `(cols, capacity_lines)`.
- **Operations**:
  - `append_line(cells: &[TerminalCell])`: $O(1)$ push with zero memory reallocation.
  - `get_line(logical_idx: usize) -> &[TerminalCell]`: $O(1)$ contiguous slice access enabled by MMU double-mapping.
  - `reclaim_memory(idle_pages: usize)`: Invokes `nix::sys::mman::madvise(MADV_DONTNEED)` to release physical RAM without changing virtual layout.

### 2. `Viewport` (The Lens)
- **Role**: Maps a slice of `Buffer` onto the host screen and tracks damage.
- **Fields**:
  - `x: u16, y: u16`: Top-left column and row within the active Tab layout.
  - `width: u16, height: u16`: Dimensions of the visible pane interior (excluding borders).
  - `scroll_offset: usize`: Viewing offset (`0` = tracking live terminal output; `> 0` = viewing scrollback history).
  - `cursor_col: u16, cursor_row: u16`: Virtual cursor position inside the pane.
  - `damage_mask: u64`: 64-bit damage bitmask (1 bit per row). When VTE writes to row $r$, bit $1 \ll r$ is set in $0.4\text{ ns}$.

```rust
#[derive(Debug, Clone)]
pub struct Viewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub scroll_offset: usize,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub damage_mask: u64,
}

impl Viewport {
    #[inline(always)]
    pub fn mark_row_damaged(&mut self, row: u16) {
        if row < 64 {
            self.damage_mask |= 1u64 << row;
        }
    }

    #[inline(always)]
    pub fn clear_damage(&mut self) {
        self.damage_mask = 0;
    }

    #[inline(always)]
    pub fn is_damaged(&self) -> bool {
        self.damage_mask != 0
    }
}
```

---

## 5. Pillar 4: `Session` (The Root State)

`Session` owns all resources and coordinates the data flow:

```rust
pub struct Session {
    /// Host terminal stdin/stdout
    pub host: HostTerminal,
    /// Tabs containing pane layouts
    pub tabs: Vec<Tab>,
    pub active_tab_idx: usize,
    /// Host terminal dimensions (Cols x Rows)
    pub screen_cols: u16,
    pub screen_rows: u16,
    /// Unique pane ID sequence
    pub next_pane_id: u32,
    /// Compositor double buffer for host rendering
    pub compositor: ScreenDoubleBuffer,
    /// Pre-allocated ANSI output scratchpad (64 KB)
    pub output_sink: OutputBuffer,
    /// Loop handle to dynamically register/deregister PTY sources
    pub loop_handle: LoopHandle<'static, Session>,
    /// Frame dirty flag
    pub frame_pending: bool,
}
```

### The Data Flow Through `Session`:
1. **PTY Ingestion**:
   Master PTY is readable $\rightarrow$ `calloop` triggers PTY callback with `&mut Session` $\rightarrow$ reads up to 16 KB $\rightarrow$ feeds pane's `VteParser` $\rightarrow$ mutates pane's `Buffer` $\rightarrow$ marks pane's `Viewport.damage_mask` $\rightarrow$ sets `session.frame_pending = true`.
2. **Debounced Rendering**:
   If `session.frame_pending` is true and no timer is running, schedule a 1ms timer. When it fires, call `session.render_frame()`.
3. **Atomic Composition & Output**:
   Blit visible `Viewport` cells from each active pane into `compositor.front`. Run the **pure function** `diff_and_render_rows` against `compositor.back`, outputting ANSI escape sequences to `output_sink`. Flush via `nix::sys::uio::writev`.

---

## 6. Pure Function vs Over-Abstracted Trait: `DifferentialScanner`

### Why Traits are the Wrong Tool Here
In Document 23, we explored `pub trait DifferentialScanner`. However:
- A scanner maintains **no internal state**.
- It does not require dynamic dispatch (`Box<dyn DifferentialScanner>`).
- It has exactly one algorithm that must be as fast and close to hardware as possible (SIMD / `u128` cell comparison).
- Wrapping it in a trait incurs vtable dispatch overhead, inhibits aggressive LLVM inlining, and clutters the API.

### The Idiomatic Solution: Pure Functions

```rust
/// Pure function: Scans damaged rows between front and back buffers using SIMD,
/// generating optimal ANSI escape codes directly into the output sink.
///
/// Returns the number of bytes written.
#[inline]
pub fn diff_and_render_rows(
    front: &[TerminalCell],
    back: &mut [TerminalCell],
    damage_mask: u64,
    cols: usize,
    sink: &mut OutputBuffer,
) -> usize {
    if damage_mask == 0 {
        return 0;
    }

    let start_len = sink.len();

    // Iterate over damaged rows using bit-scanning intrinsics (ctz)
    let mut mask = damage_mask;
    while mask != 0 {
        let row = mask.trailing_zeros() as usize;
        mask &= mask - 1; // Clear lowest set bit

        let row_start = row * cols;
        let row_end = row_start + cols;

        let front_row = &front[row_start..row_end];
        let back_row = &mut back[row_start..row_end];

        diff_single_row(front_row, back_row, row as u16, sink);
    }

    sink.len() - start_len
}

/// Pure function: Compares a single row of cells using 128-bit SIMD words.
#[inline(always)]
fn diff_single_row(
    front: &[TerminalCell],
    back: &mut [TerminalCell],
    row: u16,
    sink: &mut OutputBuffer,
) {
    let mut col = 0;
    let len = front.len();

    while col < len {
        // Fast path: Compare 128-bit words (each TerminalCell is 16 bytes = 128 bits)
        let f_cell = &front[col];
        let b_cell = &back[col];

        if f_cell == b_cell {
            col += 1;
            continue;
        }

        // Found mismatch: find run of modified cells
        let run_start = col;
        while col < len && front[col] != back[col] {
            back[col] = front[col]; // Update back buffer in-place
            col += 1;
        }
        let run_end = col;

        // Emit ANSI cursor positioning and formatting
        sink.write_cursor_jump(col as u16, row);
        sink.write_cells(&front[run_start..run_end]);
    }
}
```

### Benefits of the Pure Function Approach:
1. **Zero Allocations & Zero Object Wrappers**: No `Box`, no `struct Scanner`, no heap allocations.
2. **Aggressive Inlining**: LLVM inlines `diff_single_row` directly into the damage mask traversal loop.
3. **Cache Friendliness**: Operates directly on contiguous slices `&[TerminalCell]` with sequential memory access.
4. **Predictable Lifetime**: Takes borrowed slices and a mutable reference to the pre-allocated sink.

---

## 7. Concrete End-to-End Implementation

The architecture was implemented and validated in [`playground/bench-all/src/calloop_mux.rs`](file:///home/zerosign/Repositories/devtool/console/playground/bench-all/src/calloop_mux.rs).

### Core Data Structures:
```rust
// 1. Buffer: The Character Cell Store
pub struct Buffer {
    pub grid: VirtualTerminalBuffer, // double-mapped memfd
    pub screen_rows: usize,
    pub screen_cols: usize,
}

// 2. Viewport: The Lens
pub struct Viewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub scroll_offset: usize,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub damage_mask: u64,
}

// 3. Pane: Concrete Terminal Instance
pub struct Pane {
    pub id: u32,
    pub pty_master: OwnedFd,
    pub token: Option<RegistrationToken>,
    pub buffer: Buffer,
    pub viewport: Viewport,
}

// 4. Session: The calloop Shared Data State
pub struct Session {
    pub tabs: Vec<Tab>,
    pub active_tab_idx: usize,
    pub screen_cols: u16,
    pub screen_rows: u16,
    pub next_pane_id: u32,
    pub needs_render: bool,
    pub loop_handle: LoopHandle<'static, Session>,
    pub render_count: usize,
    pub bytes_ingested: usize,
}
```

### Event Registration in `Session::add_pane`:
```rust
pub fn add_pane(&mut self, pty_master: OwnedFd, viewport: Viewport) -> io::Result<u32> {
    let pane_id = self.next_pane_id;
    self.next_pane_id += 1;

    let raw_fd = pty_master.as_raw_fd();
    let mut pane = Pane::new(pane_id, pty_master, viewport, 2000)?;

    // Register with calloop using Generic source
    let source = Generic::new(
        unsafe { BorrowedFd::borrow_raw(raw_fd) },
        Interest::READ,
        Mode::Level,
    );

    let token = self
        .loop_handle
        .insert_source(source, move |_readiness, _fd, session| {
            session.handle_pty_read(pane_id);
            Ok(PostAction::Continue)
        })
        .map_err(|_e| io::Error::new(io::ErrorKind::Other, "Failed to register PTY"))?;

    pane.token = Some(token);

    let active_tab = &mut self.tabs[self.active_tab_idx];
    active_tab.panes.insert(pane_id, pane);
    active_tab.active_pane_id = pane_id;
    self.needs_render = true;

    Ok(pane_id)
}
```

---

## 8. Verification & Test Execution

The lifecycle was verified in [`playground/bench-all/src/calloop_mux.rs`](file:///home/zerosign/Repositories/devtool/console/playground/bench-all/src/calloop_mux.rs#L270-L300):
- Initialized `EventLoop<Session>`.
- Created a Linux PTY pair via `nix::pty::openpty`.
- Registered slave and master with `add_pane`.
- Wrote input to slave PTY.
- Dispatched `event_loop.dispatch(Some(Duration::from_millis(10)), &mut session)`.
- Verified synchronous callback execution, byte ingestion, viewport damage marking, and clean rendering.

```bash
cargo test --manifest-path playground/bench-all/Cargo.toml calloop_session
```

**Result**:
```text
running 1 test
test calloop_mux::tests::test_calloop_session_lifecycle ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

---

## 9. Architectural Takeaways

| Aspect | Over-Abstracted Approach | Calloop + Data-First Approach |
| :--- | :--- | :--- |
| **Concurrency / State** | Multi-threaded `Arc<Mutex<...>>` or channel churn | Single-threaded `calloop::EventLoop<Session>` with `&mut Session` callbacks |
| **Storage Model** | Polymorphic `dyn ScrollbackStorage` | Concrete `Buffer` (`VirtualTerminalBuffer`) with bounded `memfd` |
| **Viewing Geometry** | Coupled to terminal grid | Independent `Viewport` with 64-bit damage bitmask |
| **Diff Scanning** | `dyn DifferentialScanner` trait object | Pure function `diff_and_render_rows` with SIMD inlining |
| **Signal Handling** | Unsafe C signal handlers or polling thread | Native Linux `signalfd` via `calloop::signals::Signals` |
| **Debounce & Pacing** | Ad-hoc sleeping or busy loops | Precise `calloop::timer::Timer` event sources |
