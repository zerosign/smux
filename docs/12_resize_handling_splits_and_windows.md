# Window and Split Resize Handling in Terminal Multiplexers

An exhaustive analysis of how **tmux**, **dvtm**, **GNU Screen**, **Zellij**, and the reference terminal **foot** handle host window resizing and split adjustments—including geometry recalculation, child PTY notification, and the critical distinction between **text reflow** and **alternate screen truncation**.

---

## 1. The Resize Event Pipeline

When a user resizes the host terminal emulator (e.g., dragging the window corner of `foot`) or drags an internal split border, the multiplexer executes a coordinated 5-step pipeline:

```mermaid
sequenceDiagram
    autonumber
    actor User as User / Host Window
    participant Host as Host Terminal (foot)
    participant Kernel as Linux Kernel (TTY / signalfd)
    participant Mux as Multiplexer Main Loop
    participant BSP as Layout Engine (BSP Tree)
    participant ChildPTY as Child PTY Master
    participant Shell as Child Shell / App (Neovim/btop)

    User->>Host: Resize window (e.g. 80x24 -> 160x50)
    Host->>Kernel: ioctl(TIOCSWINSZ) on Host PTY
    Kernel->>Mux: Deliver SIGWINCH via signalfd (EPOLLIN)
    Mux->>Kernel: ioctl(STDIN_FILENO, TIOCGWINSZ, &new_ws)
    
    Note over Mux,BSP: Step 1: Layout Geometry Recomputation
    Mux->>BSP: Recompute BSP tree bounds (root, 160, 50)
    BSP-->>Mux: New Pane 1 (80x50), New Pane 2 (79x50)

    Note over Mux,ChildPTY: Step 2: Buffer Adjustment (Reflow vs Truncate)
    Mux->>Mux: If Normal Buffer -> Reflow text lines<br/>If Alternate Screen -> Truncate & clamp cursor

    Note over Mux,Shell: Step 3: PTY Propagation
    Mux->>ChildPTY: ioctl(pty_master, TIOCSWINSZ, &pane_ws)
    Kernel->>Shell: Kernel raises SIGWINCH on Child Foreground Process Group

    Note over Mux,Host: Step 4: Atomic Screen Redraw
    Mux->>Host: Emit \033[?2026h + Redraw Borders + Diff + \033[?2026l
```

---

## 2. Comparison Across Multiplexers & Terminals

| Multiplexer / Terminal | Signal Capture Mechanism | Geometry Allocation Engine | Normal Screen Buffer (Scrollback) | Alternate Screen Buffer (Neovim/btop) | Child Notification Method |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **tmux** | `SIGWINCH` signal handler $\rightarrow$ Libevent callback | N-ary `layout_cell` tree (`layout_resize_pane_*`) | **Full Line Reflow** (`grid_reflow`): joins wrapped lines on expand, splits on shrink | **No Reflow**; truncates rows/cols and clamps cursor | `ioctl(TIOCSWINSZ)` on pane PTY |
| **dvtm** | `SIGWINCH` signal handler sets `screen.need_resize = true` | DWM master-and-stack arithmetic (`arrange()`) | **No Reflow**: simply expands/truncates max columns (`buffer_resize`) | **No Reflow**: adjusts `(rows, cols)` and clamps cursor | `ioctl(TIOCSWINSZ)` + `kill(-pid, SIGWINCH)` |
| **GNU Screen** | `SIGWINCH` signal handler | Orthogonal linked slice resizing (`Canvas`) | Reallocates `mline` arrays | Adjusts viewport | `ioctl(TIOCSWINSZ)` |
| **Zellij** | POSIX signal handler $\rightarrow$ async channel to Screen thread | Constraint-solver layout applier (`layout_applier.rs`) | **Full Reflow** (`resize_and_reflow`): wraps and unrolls lines | **No Reflow** in alternate screen | `ioctl(TIOCSWINSZ)` via PTY writer thread |
| **foot** *(Reference)* | Wayland `xdg_toplevel.configure` event | Pixman grid reallocation | `grid_resize_and_reflow`: recalculates wrapped lines with tracking points | `grid_resize_without_reflow`: strict truncation | `ioctl(TIOCSWINSZ)` on child PTY |

---

## 3. Deep Dive: Reflow vs. Non-Reflow (The Alternate Screen Rule)

A critical distinction in high-performance multiplexer engineering is knowing **when to reflow text and when NOT to reflow text**.

### 3.1 The Alternate Screen Rule (Neovim, btop, less, htop)
When a child application enters the Alternate Screen Buffer via `\033[?1049h`, it controls the entire 2D coordinate grid.
- **Why Reflow is Catastrophic in Alternate Screen**:
  If a multiplexer attempts to reflow text lines in the alternate screen when a pane narrows:
  - Neovim's statusline, vertical code splits, and floating popups get mangled and pushed into lower rows.
  - When Neovim receives `SIGWINCH`, it re-renders its entire viewport based on the new `(rows, cols)`. If the multiplexer also reflowed previous lines, the screen becomes completely corrupted with ghost artifacts.
- **The Correct Implementation**:
  ```rust
  if pane.is_alt_screen {
      // 1. Strict truncation without moving lines
      pane.buffer.resize_viewport_without_reflow(new_rows, new_cols);
      // 2. Clamp cursor within new boundaries
      pane.cursor_x = pane.cursor_x.min(new_cols.saturating_sub(1));
      pane.cursor_y = pane.cursor_y.min(new_rows.saturating_sub(1));
  }
  ```

---

### 3.2 Normal Screen Buffer Reflow (Shell Prompts, Compiler Logs, git diff)
In the normal screen buffer, lines that were wrapped because they exceeded the terminal width have a `GRID_LINE_WRAPPED` flag set.

```mermaid
flowchart TD
    subgraph REFLOW_LOGIC["Normal Buffer Reflow Mechanism (Width Shrink)"]
        direction TB
        L1["Line 1 (Length: 80 cols)"] -->|Width shrunk to 40 cols| S1["Line 1a: cols 00..39 (WRAPPED: 1)"]
        S1 --> S2["Line 1b: cols 40..79 (Original End)"]
        S2 -->|Scroll offset updated| CURS["Cursor Coordinates Recalculated"]
    end
```

- **When Width Expands ($W_{\text{new}} > W_{\text{old}}$)**:
  If Line $Y$ has `flags & WRAPPED`, the multiplexer pulls characters from Line $Y+1$ into Line $Y$ until Line $Y$ is full, deleting empty wrapped lines and moving history up.
- **When Width Shrinks ($W_{\text{new}} < W_{\text{old}}$)**:
  Characters past column $W_{\text{new}}$ are split into a newly inserted wrapped line below, adjusting scrollback offsets.

---

## 4. Internal Split Resizing (Border Dragging)

When the user drags an internal pane border with the mouse:
1. The host terminal window size does **NOT** change.
2. The multiplexer translates the mouse drag coordinate into a change in `split_ratio` on the target `BspNode`:
   $$\Delta \text{ratio} = \frac{\Delta x}{\text{node.width}}$$
3. The multiplexer re-evaluates `bsp_compute_geometry()` down that branch of the tree.
4. Only the panes whose bounding boxes changed receive:
   - Buffer resize / reflow.
   - `ioctl(TIOCSWINSZ)` on their respective PTYs.
5. Unaffected split panes on other branches of the tree are completely untouched (zero CPU overhead, zero redraw).

---

## 5. Optimal Rust Implementation for Resize Handling

```rust
use std::os::unix::io::AsRawFd;

pub struct ResizeManager;

impl ResizeManager {
    /// Step 1: Query new host terminal dimensions from Linux kernel
    pub fn fetch_host_winsize(stdout_fd: i32) -> std::io::Result<libc::winsize> {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let res = unsafe { libc::ioctl(stdout_fd, libc::TIOCGWINSZ, &mut ws) };
        if res < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(ws)
        }
    }

    /// Step 2: Propagate new pane dimensions to Child PTY
    pub fn notify_child_pty(pty_master_fd: i32, rows: u16, cols: u16) -> std::io::Result<()> {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        // Kernel automatically raises SIGWINCH on child foreground process group
        let res = unsafe { libc::ioctl(pty_master_fd, libc::TIOCSWINSZ, &ws) };
        if res < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Step 3: Handle Window Resize in Single-Process Multiplexer
    pub fn handle_window_resize(
        mux: &mut Multiplexer,
        new_width: u16,
        new_height: u16,
    ) {
        mux.screen_cols = new_width;
        mux.screen_rows = new_height;

        // 1. Recompute active tab's BSP layout tree
        let active_tab = &mut mux.tabs[mux.active_tab];
        active_tab.layout.compute_geometry(
            active_tab.layout.root_index,
            0,
            0,
            new_width,
            new_height,
        );

        // 2. Adjust each pane and notify its PTY
        for node in active_tab.layout.nodes.iter().flatten() {
            if let NodeData::Leaf { pane_id } = node.data {
                let pane = &mut mux.panes[pane_id as usize];
                
                // Truncate or Reflow buffer
                if pane.alt_screen {
                    pane.buffer.resize_viewport_without_reflow(node.height, node.width);
                } else {
                    pane.buffer.resize_viewport_and_reflow(node.height, node.width);
                }

                // Push new size to child PTY master
                let _ = Self::notify_child_pty(pane.pty_master, node.height, node.width);

                // Mark entire pane dirty for full screen redraw
                pane.damage.dirty_mask = [!0u64, !0u64];
            }
        }

        // 3. Mark global screen dirty and trigger synchronized redraw
        mux.global_dirty = [!0u64, !0u64];
    }
}
```

---

## 6. Edge Cases & Mitigations

1. **Minimum Pane Size Collapsing**:
   - What happens when a window is shrunk so small that a split pane has width $< 2$ or height $< 1$?
   - *Mitigation*: Enforce a hard clamp in `compute_geometry`: `node.width = node.width.max(2)`. If total window size cannot accommodate all panes, collapse secondary panes into hidden status until the window expands.
2. **SIGWINCH Flood Debouncing**:
   - Dragging a window corner on Wayland generates a stream of resize events (e.g., 60 configure events per second).
   - *Mitigation*: Drain all `SIGWINCH` events in `epoll_wait` and execute `handle_window_resize()` **only once per 8ms frame tick**.
3. **Double-Mapped Virtual Ring Buffer Expansion**:
   - What happens if the pane width grows beyond the preallocated `cols` in `memfd_create`?
   - *Mitigation*: Preallocate `VirtualTerminalBuffer` with `cols = 256` (the practical maximum display width). When the pane width is 80 columns, the buffer simply indexes up to column 80; memory is never reallocated when resizing splits under 256 columns.
