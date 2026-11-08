# Data-First Architecture: Memory Models, Ownership, and State Layout

Before writing any traits or interfaces, we must establish **the data first**. In systems programming and Data-Oriented Design (DOD), algorithms and interfaces are merely consequences of how memory is structured and owned.

This document strips away all premature trait abstractions and defines the exact physical memory layout, ownership hierarchy, and byte-level representations of our terminal multiplexer.

---

## 1. The State of the Universe: Data Ownership Hierarchy

In our single-process Linux multiplexer, ownership is strictly hierarchical and tree-shaped. There are **zero cyclic references**, **zero `Arc<Mutex<T>>`**, and **zero thread channels**.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                             Multiplexer (World)                             │
│                                                                             │
│  ├── host_screen: ScreenDoubleBuffer                                        │
│  │     ├── front: Box<[TerminalCell]>  (cols * rows) [Hardware Visual State]│
│  │     ├── back:  Box<[TerminalCell]>  (cols * rows) [Composed Next Frame] │
│  │     └── dirty_rows: [u64; 2]        (128-bit bitmask of modified rows)   │
│  │                                                                          │
│  ├── panes: SlotMap<PaneId, Pane>      (Contiguous slab of all active panes)│
│  │     └── Pane                                                             │
│  │           ├── id: PaneId                                                 │
│  │           ├── pty_master: OwnedFd                                        │
│  │           ├── child_pid: libc::pid_t                                     │
│  │           ├── child_pidfd: OwnedFd                                       │
│  │           ├── grid: VirtualRingGrid (memfd double-mapped slice)          │
│  │           ├── cursor: CursorState   (x, y, visible, shape)               │
│  │           ├── modes: TerminalModes  (alt_screen, bracketed_paste, mouse) │
│  │           └── dirty: [u64; 2]       (Per-pane modified row bitmask)      │
│  │                                                                          │
│  ├── tabs: Vec<Tab>                    (List of user tabs)                  │
│  │     └── Tab                                                              │
│  │           ├── id: TabId                                                  │
│  │           ├── title: String                                              │
│  │           ├── tree: BspTree         (Flat Vec<BspNode> layout)           │
│  │           └── active_pane: PaneId                                        │
│  │                                                                          │
│  ├── active_tab: usize                 (Index into tabs)                    │
│  ├── reactor: LinuxReactor             (epoll_fd, signalfd)                 │
│  └── write_buf: Vec<u8>                (Preallocated output buffer)         │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Level 0: The Atomic Data (`TerminalCell`)

Every single glyph on the screen is represented by an exactly **16-byte packed cell**.

```rust
use bytemuck::{Pod, Zeroable};

/// 16 Bytes: Exactly 4 cells fit in a 64-byte L1 CPU cache line.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Pod, Zeroable)]
pub struct TerminalCell {
    /// Unicode UTF-32 scalar value (4 bytes).
    pub codepoint: u32,

    /// 24-bit TrueColor Foreground: 0x00RRGGBB (4 bytes).
    pub fg_color: u32,

    /// 24-bit TrueColor Background: 0x00RRGGBB (4 bytes).
    pub bg_color: u32,

    /// Style Attributes Bitmask: Bold, Italic, Underline, Inverse (2 bytes).
    pub attr: CellAttributes,

    /// Visual Cell Width: 1 = standard, 2 = wide (CJK/Emoji), 0 = spacer (1 byte).
    pub width: u8,

    /// Special flags: Hyperlink index, protected cell, dirty flag (1 byte).
    pub flags: u8,
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Pod, Zeroable)]
pub struct CellAttributes(pub u16);

impl CellAttributes {
    pub const BOLD: u16          = 1 << 0;
    pub const DIM: u16           = 1 << 1;
    pub const ITALIC: u16        = 1 << 2;
    pub const UNDERLINE: u16     = 1 << 3;
    pub const BLINK: u16         = 1 << 4;
    pub const INVERSE: u16       = 1 << 5;
    pub const HIDDEN: u16        = 1 << 6;
    pub const STRIKETHROUGH: u16 = 1 << 7;
}

const _: () = assert!(std::mem::size_of::<TerminalCell>() == 16);
const _: () = assert!(std::mem::align_of::<TerminalCell>() == 16);
```

### Memory Footprint of the Atomic Cell:
- 1 row (120 columns) = $120 \times 16 = \mathbf{1,920\text{ bytes}}$ (under 2 KB; fits comfortably in L1 data cache).
- 1 full viewport (160 cols $\times$ 50 rows) = $8,000 \text{ cells} = \mathbf{128\text{ KB}}$ (fits in L2 cache).

---

## 3. Level 1: The Grid & History Memory Model (`VirtualRingGrid`)

How does a pane store its history and its active visible screen?

Instead of storing two separate buffers (a scrollback list and a viewport matrix), a pane's buffer is **one continuous virtual ring of $N$ lines**:

```
Logical Ring Buffer (Capacity N = 5,000 Lines, Cols = 120)
┌────────────────────────────────────────────────────────┬───────────────────────────┐
│              Scrollback History Lines                  │   Visible Viewport (H)    │
│                 (Lines 0 .. Head-H)                    │    (Lines Head-H .. Head) │
└────────────────────────────────────────────────────────┴───────────────────────────┘
                                                         ▲                           ▲
                                                         │                           │
                                                    Viewport Top                Cursor Row
                                                    (head - height)               (head)
```

### Physical Memory Layout:
```rust
use std::ptr::NonNull;

pub struct VirtualRingGrid {
    /// Pointer to the double-mapped virtual address space (2 * size_bytes).
    pub ptr: NonNull<TerminalCell>,

    /// Total line capacity (e.g. 10,000 lines).
    pub capacity: usize,

    /// Width of every line in columns (e.g. 120 columns).
    pub cols: usize,

    /// Size of 1 full capacity buffer in bytes: (capacity * cols * 16).
    pub size_bytes: usize,

    /// Monotonically increasing head counter (never decrements; wrapping handled by MMU).
    pub head_line: u64,

    /// Total lines currently stored (clamps at `capacity`).
    pub stored_lines: usize,
}
```

### How Data is Accessed:
To get line $Y$ of the active viewport (where $0 \le Y < \text{viewport\_height}$):
$$\text{logical\_line} = (\text{head\_line} - \text{viewport\_height}) + Y$$
$$\text{physical\_offset} = (\text{logical\_line} \pmod{\text{capacity}}) \times \text{cols}$$
$$\text{row\_slice} = \&\text{ptr}[\text{physical\_offset} \dots \text{physical\_offset} + \text{cols}]$$

Because memory is double-mapped (`mmap` duplicated in virtual address space), any multi-line range is **guaranteed to be contiguous in virtual memory**—even when wrapping around the end of the ring!

---

## 4. Level 2: The Pane Data Model

A `Pane` is an isolated instance of a terminal process and its state:

```rust
use std::os::fd::OwnedFd;

pub type PaneId = u16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorState {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    pub shape: CursorShape, // Block, Underline, Bar
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalModes {
    pub alt_screen: bool,       // DEC 1049 (Neovim, htop, less)
    pub bracketed_paste: bool,  // DEC 2004
    pub focus_reporting: bool,  // DEC 1004
    pub mouse_sgr: bool,        // SGR 1006 mouse coordinates
    pub cursor_keys_app: bool,  // DECCKM application cursor keys
}

pub struct Pane {
    pub id: PaneId,

    // --- OS File Descriptors ---
    pub pty_master: OwnedFd,
    pub child_pid: libc::pid_t,
    pub child_pidfd: OwnedFd,

    // --- Grid Storage ---
    pub normal_grid: VirtualRingGrid,  // Regular shell buffer + scrollback
    pub alt_grid: VirtualRingGrid,     // 0-scrollback alternate screen for Neovim/btop

    // --- State & Modes ---
    pub cursor: CursorState,
    pub modes: TerminalModes,

    // --- Damage Tracking ---
    pub dirty: [u64; 2],               // 128-bit bitmask of dirty rows
}
```

---

## 5. Level 3: Layout Geometry & Windowing Data (`BspTree`)

How are splits represented? Not with heap-allocated pointers or arbitrary graph structs, but with a **contiguous flat array of nodes** (a Binary Space Partitioning tree):

```rust
pub type NodeId = u16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BspNode {
    /// A leaf node is a terminal pane.
    Leaf {
        pane_id: PaneId,
        rect: Rect,
    },

    /// A horizontal split divides top and bottom.
    SplitHorizontal {
        left: NodeId,   // Top child
        right: NodeId,  // Bottom child
        ratio: f32,     // Split ratio (e.g. 0.5)
        rect: Rect,     // Bounding box of both children
    },

    /// A vertical split divides left and right.
    SplitVertical {
        left: NodeId,   // Left child
        right: NodeId,  // Right child
        ratio: f32,     // Split ratio (e.g. 0.5)
        rect: Rect,     // Bounding box of both children
    },
}

pub struct BspTree {
    /// Flat, contiguous memory array of all nodes in this tab.
    pub nodes: Vec<BspNode>,
    /// Index of the root node.
    pub root: Option<NodeId>,
}
```

### Memory Footprint of Layout:
- 1 `BspNode` = **16 bytes**.
- A complex layout of 16 splits requires only **$32 \text{ nodes} \times 16\text{B} = \mathbf{512\text{ bytes}}$**.
- Recalculating geometry on window resize (`SIGWINCH`) is a single contiguous array traversal that completes in **sub-microsecond CPU time**.

---

## 6. Level 4: The Display Output Canvas (`ScreenDoubleBuffer`)

The host terminal screen is modeled as a double-buffer:

```rust
pub struct ScreenDoubleBuffer {
    pub cols: u16,
    pub rows: u16,

    /// What the host terminal is currently displaying (GPU/Surface state).
    pub front: Box<[TerminalCell]>,

    /// What the compositor is constructing for the next frame.
    pub back: Box<[TerminalCell]>,

    /// 128-bit bitmask: row i is dirty if bit (1 << (i % 64)) is set.
    pub dirty_rows: [u64; 2],
}

impl ScreenDoubleBuffer {
    pub fn new(cols: u16, rows: u16) -> Self {
        let count = (cols as usize) * (rows as usize);
        Self {
            cols,
            rows,
            front: vec![TerminalCell::default(); count].into_boxed_slice(),
            back: vec![TerminalCell::default(); count].into_boxed_slice(),
            dirty_rows: [!0u64, !0u64], // Initial full draw
        }
    }

    #[inline(always)]
    pub fn mark_dirty(&mut self, row: u16) {
        if row < 128 {
            self.dirty_rows[(row / 64) as usize] |= 1u64 << (row % 64);
        }
    }

    #[inline(always)]
    pub fn is_dirty(&self) -> bool {
        (self.dirty_rows[0] | self.dirty_rows[1]) != 0
    }

    #[inline(always)]
    pub fn clear_damage(&mut self) {
        self.dirty_rows = [0, 0];
    }
}
```

---

## 7. Concrete Data Flow: Step-by-Step

With the concrete data structures established, the entire lifecycle is just four simple, concrete operations:

### Step 1: PTY Ingestion (Data Inflow)
```
Child Shell PTY ──(read 16KB stack buf)──► VTE Parser ──► Mutates pane.grid[head]
                                                       ──► Sets pane.dirty[row]
```

### Step 2: Tab Composition (Memory Blit)
```
For each leaf node (Pane) in Active Tab's BspTree:
    Copy pane.grid viewport cells ──► screen.back[pane.rect.y .. y+h][pane.rect.x .. x+w]
    Render border chars (│, ─, ┼) ──► screen.back along division lines
    screen.mark_dirty(row)
```

### Step 3: Differential Diffing (SIMD Compare)
```
For each row marked in screen.dirty_rows:
    Compare screen.front[row] vs screen.back[row] using u8x32 SIMD
    If changed: extract modified span & format ANSI sequences into write_buf
```

### Step 4: Atomic Commit (Data Outflow)
```
writev(STDOUT_FILENO, [ "\033[?2026h", write_buf, "\033[?2026l" ])
screen.front.copy_from_slice(&screen.back)
screen.clear_damage()
```

---

## 8. Summary: Simplicity Over Trait Indirection

1. **No Polymorphic Wrappers**: We do not need `dyn VirtualTerminal` or `dyn ScrollbackStorage` in the hot render loop.
2. **Predictable Memory Footprint**: A full running session with 4 panes consumes **$\approx 22\text{ MB}$ of physical RAM**, allocated in contiguous blocks.
3. **Cache Coherency**: Every cell is 16 bytes; every row is a contiguous linear slice; layouts are flat arrays.
