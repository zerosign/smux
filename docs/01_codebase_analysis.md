# Deep Codebase Analysis: tmux, GNU Screen, dvtm, and Zellij

This document analyzes the internal data structures, memory layouts, rendering pipelines, and layout engines of four terminal multiplexers located in this repository: **tmux**, **GNU Screen**, **dvtm**, and **Zellij**.

---

## 1. tmux

### 1.1 Terminal Grid & Cell Data Structure
tmux defines its cell and grid structures in [tmux/tmux.h](file:///home/zerosign/Repositories/devtool/console/tmux/tmux.h#L920-L1001) and [tmux/grid.c](file:///home/zerosign/Repositories/devtool/console/tmux/grid.c#L1-L100):

```c
/* tmux/tmux.h */
struct grid_cell {
    struct utf8_data    data;
    u_short             attr;
    u_char              flags;
    int                 fg;
    int                 bg;
    int                 us;
    u_int               link;
};

/* Packed 5-byte representation for common ASCII/basic color cells */
struct grid_cell_entry {
    union {
        u_int           offset;  /* Offset into extddata if extended attributes/UTF-8 */
        struct {
            u_char      attr;
            u_char      fg;
            u_char      bg;
            u_char      data;
        } data;
    };
    u_char              flags;
} __packed;

struct grid_line {
    struct grid_cell_entry  *celldata;
    struct grid_extd_entry  *extddata;
    u_short                 cellused;
    u_short                 cellsize;
    u_int                   extdsize;
    u_int                   time;
    struct osc133_data      osc133_data;
    u_short                 flags;
};

struct grid {
    int                 flags;
    u_int               sx;
    u_int               sy;
    u_int               hscrolled;
    u_int               hsize;
    u_int               hlimit;
    struct grid_line    *linedata;
};
```

```mermaid
flowchart TD
    subgraph TMUX_MEM["tmux Grid Memory Architecture"]
        direction TB
        GL["grid->linedata (Pointer Array)"] --> L0["struct grid_line (Line 0)"]
        GL --> L1["struct grid_line (Line 1)"]
        GL --> LN["struct grid_line (Line N)"]

        L1 --> CD["celldata: 5-byte grid_cell_entry array"]
        L1 -.->|flags & EXTENDED| ED["extddata: grid_extd_entry array (TrueColor/Unicode)"]
    end
```

#### Observations & Bottlenecks:
- **Two-tier Cell Storage**: To conserve memory on massive history buffers, tmux compresses cells into a 5-byte `struct grid_cell_entry`. When unicode or 24-bit RGB truecolor is used, an overflow flag is set and `offset` points into a dynamically resized `extddata` heap array.
- **Line Pointer Indirection**: `grid->linedata` is a flat pointer array `struct grid_line *linedata`. Each line owns independent heap allocations (`celldata` and `extddata`).
- **History Scroll & Trimming Penalty**:
  In [tmux/grid.c](file:///home/zerosign/Repositories/devtool/console/tmux/grid.c#L453-L516):
  ```c
  void grid_scroll_history_region(struct grid *gd, u_int upper, u_int lower, u_int bg) {
      ...
      gd->linedata = xreallocarray(gd->linedata, yy + 1, sizeof *gd->linedata);
      gl_history = &gd->linedata[gd->hsize];
      memmove(gl_history + 1, gl_history, gd->sy * sizeof *gl_history);
      ...
  }
  ```
  When history reaches `hlimit`, [grid_collect_history()](file:///home/zerosign/Repositories/devtool/console/tmux/grid.c#L405-L431) trims the oldest 10% of lines:
  ```c
  grid_trim_history(gd, ny);
  memmove(&gd->linedata[0], &gd->linedata[ny], remaining * (sizeof *gd->linedata));
  ```
  This triggers large `memmove` operations on thousands of pointers whenever lines are written to full scrollback buffers.

### 1.2 Layout & Splitting
- Defined in [tmux/tmux.h:1635](file:///home/zerosign/Repositories/devtool/console/tmux/tmux.h#L1635) and implemented in [tmux/layout.c](file:///home/zerosign/Repositories/devtool/console/tmux/layout.c):
  ```c
  struct layout_cell {
      enum layout_type        type; /* LAYOUT_LEAF, LAYOUT_TOPBOTTOM, LAYOUT_LEFTRIGHT */
      struct layout_cell     *parent;
      struct layout_geometry  g;
      struct window_pane     *wp;
      struct layout_cells    cells; /* TAILQ list of child cells */
      TAILQ_ENTRY(layout_cell) entry;
  };
  ```
- **Tree Structure**: An N-ary hierarchical tree where interior nodes represent horizontal splits (`LAYOUT_LEFTRIGHT`) or vertical splits (`LAYOUT_TOPBOTTOM`), and leaves contain pointers to `window_pane`.
- **Tabs (Windows)**: Managed at the session level using a Red-Black Tree (`RB_HEAD(winlinks, winlink)`). Each `struct window` owns a root `layout_cell`.

### 1.3 Rendering Pipeline
- Located in [tmux/screen-redraw.c](file:///home/zerosign/Repositories/devtool/console/tmux/screen-redraw.c) and [tmux/screen-write.c](file:///home/zerosign/Repositories/devtool/console/tmux/screen-write.c).
- **Damage Collection**: `screen_write_cline` uses a `TAILQ` linked list of `struct screen_write_citem` per row. Changes are pushed into linked list items, trimmed, coalesced, and flushed.
- **Scene & Spans**: During redraw, tmux builds a temporary 2D cell grid (`redraw_build_cells`), scans horizontally to coalesce identical adjacent cells into "spans" (`redraw_make_scene`), and renders spans via `tty_write`.

---

## 2. GNU Screen

### 2.1 Terminal Grid & Cell Data Structure
Located in [screen/src/image.h:45](file:///home/zerosign/Repositories/devtool/console/screen/src/image.h#L45) and [screen/src/window.h](file:///home/zerosign/Repositories/devtool/console/screen/src/window.h#L182):

```c
struct mline {
    uint32_t *image;    /* Character codepoint */
    uint32_t *attr;     /* Video attributes */
    uint32_t *font;     /* Font index */
    uint32_t *colorbg;  /* 32-bit background color */
    uint32_t *colorfg;  /* 32-bit foreground color */
};
```

```mermaid
flowchart LR
    subgraph SCREEN_SOA["GNU Screen Struct-of-Arrays (SoA) per Line"]
        ML["struct mline"]
        ML --> P1["uint32_t* image (Heap Alloc 1)"]
        ML --> P2["uint32_t* attr (Heap Alloc 2)"]
        ML --> P3["uint32_t* font (Heap Alloc 3)"]
        ML --> P4["uint32_t* colorbg (Heap Alloc 4)"]
        ML --> P5["uint32_t* colorfg (Heap Alloc 5)"]
    end
```

#### Observations & Bottlenecks:
- **Struct-of-Arrays (SoA) per line**: Each line (`mline`) maintains 5 separate dynamic heap pointers. For a grid of $R$ rows, rendering or modifying a line requires 5 pointer dereferences across memory.
- **Pointer Chasing**: Cache locality is suboptimal; reading a cell requires indexing into 5 disparate memory segments.

### 2.2 Split Layout (Canvas / Slices)
Defined in [screen/src/canvas.h:48](file:///home/zerosign/Repositories/devtool/console/screen/src/canvas.h#L48) and [screen/src/canvas.c](file:///home/zerosign/Repositories/devtool/console/screen/src/canvas.c):
- GNU screen uses an orthogonal slice tree:
  ```c
  struct Canvas {
      Canvas   *c_next;      /* Next canvas on display */
      Display  *c_display;
      Canvas   *c_slnext;    /* Next canvas in display slice */
      Canvas   *c_slprev;    /* Prev canvas in display slice */
      Canvas   *c_slperp;    /* Perpendicular slice */
      Canvas   *c_slback;    /* Perpendicular slice back pointer */
      int       c_slorient;  /* SLICE_VERT or SLICE_HORI */
      int       c_slweight;  /* Size ratio */
      Viewport *c_vplist;
      Layer    *c_layer;
  };
  ```
- Slices form an alternating perpendicular linked hierarchy instead of a clean binary tree.

---

## 3. dvtm

### 3.1 Architecture & Concept
Unlike tmux and screen, **dvtm** is a single-process, non-client/server terminal multiplexer written in C that borrows the dwm window manager tiling philosophy.

### 3.2 Terminal Grid & Buffer Data Structure
Defined in [dvtm/vt.c:91-166](file:///home/zerosign/Repositories/devtool/console/dvtm/vt.c#L91-L166):

```c
typedef struct {
    wchar_t text;
    attr_t  attr;
    short   fg;
    short   bg;
} Cell;

typedef struct {
    Cell *cells;
    unsigned dirty:1;
} Row;

typedef struct {
    Row     *lines;        /* Active viewport rows (size 'rows') */
    Row     *curs_row;
    Row     *scroll_buf;   /* Ring buffer holding scrollback content */
    Row     *scroll_top;
    Row     *scroll_bot;
    int      scroll_size;  /* Capacity of scrollback buffer */
    int      scroll_index; /* Current head in circular ring buffer */
    int      scroll_above;
    int      scroll_below;
    int      rows, cols;
    int      maxcols;
} Buffer;

struct Vt {
    Buffer  buffer_normal;
    Buffer  buffer_alternate;
    Buffer *buffer;
    int     pty;
    pid_t   pid;
};
```

```mermaid
flowchart TD
    subgraph DVTM_MEM["dvtm Circular Ring Buffer Architecture"]
        B["Buffer"] --> L["lines (Active Viewport: Row[rows])"]
        B --> SB["scroll_buf (Ring Buffer: Row[scroll_size])"]
        B --> SI["scroll_index (Head Pointer)"]

        L --> R1["Row: Cell* cells + unsigned dirty:1"]
        SB --> R2["Row: Cell* cells + unsigned dirty:1"]

        SI -.->|Wrap O(1) without memmove| SB
    end
```

#### Key Strengths:
1. **Circular Ring Buffer for Scrollback**:
   Instead of shifting arrays with `memmove` like tmux, `dvtm` uses `scroll_index` wrapping over `scroll_buf`. Appending to scrollback is $O(1)$ pointer math.
2. **Per-Row Dirty Tracking**:
   `Row` contains a 1-bit `dirty` flag (`unsigned dirty:1`). When redrawing, only lines with `dirty == 1` are refreshed to the curses window.
3. **No Client-Server IPC**:
   `dvtm` runs directly attached to the host terminal. PTY reads go straight into the VT parser and into curses structures with no socket serialization.

#### Limitations:
- Relies on `ncurses` (`doupdate()`, `wnoutrefresh()`), which introduces curses internal buffering and terminal capability lookup overhead instead of emitting optimized direct VT sequences.
- Cell structure is uncompressed and wide (32-bit `wchar_t`, 32-bit `attr_t`, 16-bit fg, 16-bit bg = 16-24 bytes per cell).

---

## 4. Zellij

### 4.1 Terminal Grid & Cell Data Structure
Located in [zellij/zellij-server/src/panes/grid.rs:956](file:///home/zerosign/Repositories/devtool/console/zellij/zellij-server/src/panes/grid.rs#L956) and [zellij/zellij-server/src/panes/terminal_character.rs:1130](file:///home/zerosign/Repositories/devtool/console/zellij/zellij-server/src/panes/terminal_character.rs#L1130):

```rust
pub struct TerminalCharacter {
    pub character: char,          // 4 bytes
    pub styles: RcCharacterStyles,// 8 bytes (reference-counted styles)
    packed: u32,                  // 4 bytes (width + cluster table index)
} // Total: 16 bytes

pub struct Row {
    pub columns: Vec<TerminalCharacter>,
    osc133_markers: Osc133Markers,
    width: Option<NonZeroU32>,
    trailing_blanks: u32,
    pub bg_color: Option<AnsiCode>,
    pub is_canonical: bool,
    pub may_have_groups: bool,
    only_single_width: bool,
    pub link_scan_pending: bool,
}

pub struct Grid {
    pub(crate) lines_above: VecDeque<Row>, // Scrollback
    pub(crate) viewport: VecDeque<Row>,    // Active screen
    pub(crate) lines_below: VecDeque<Row>,
    cursor: Cursor,
    pub should_render: bool,
    pub change_counter: u64,
}
```

```mermaid
flowchart TD
    subgraph ZELLIJ_MEM["Zellij Nested Collection Architecture"]
        G["Grid"]
        G --> LA["lines_above: VecDeque&lt;Row&gt;"]
        G --> VP["viewport: VecDeque&lt;Row&gt;"]

        VP --> R0["Row 0: Vec&lt;TerminalCharacter&gt; (Heap Alloc)"]
        VP --> R1["Row 1: Vec&lt;TerminalCharacter&gt; (Heap Alloc)"]

        R0 --> TC["TerminalCharacter: char (4B) + packed (4B)"]
        TC --> RCS["styles: RcCharacterStyles (Heap Ptr)"]
        TC -.->|Tagged ID| CT["cluster_table (Shared Table)"]
    end
```

#### Observations & Bottlenecks:
- **Nested Collections Allocation (`VecDeque<Row>` of `Vec<TerminalCharacter>`)**:
  Every row in history and the viewport is an independently heap-allocated `Vec`. A 10,000-line scrollback buffer contains 10,000 individual heap allocations.
- **Reference Counting Overheads**: `TerminalCharacter` contains `RcCharacterStyles`. Cloning characters or updating cells requires incrementing/decrementing atomic or thread-local reference counts.
- **Dirty Tracking Overhead**:
  In [zellij/zellij-server/src/output/mod.rs:3466](file:///home/zerosign/Repositories/devtool/console/zellij/zellij-server/src/output/mod.rs#L3466):
  ```rust
  pub struct OutputBuffer {
      pub changed_lines: HashSet<usize>,
      pub should_update_all_lines: bool,
      ...
  }
  ```
  Using a hash set (`HashSet<usize>`) to track dirty line indices involves hashing and hash table lookups for every modified row, where a bitset would be single-cycle bitwise operations.
- **ThreadBus Multi-Threading Latency**:
  Zellij uses multiple asynchronous threads (Pty thread, Screen thread, Wasmer plugin thread, Server thread, Client thread) communicating over crossbeam/async channels. Keystrokes and terminal bytes undergo serialization, channel hops, and thread context switching before reaching the screen.

---

## 5. Comparative Summary

| Feature | tmux | GNU Screen | dvtm | Zellij |
| :--- | :--- | :--- | :--- | :--- |
| **Architecture** | Client/Server (Daemon + Socket) | Client/Server (Daemon + Socket) | Single process (Direct TTY) | Client/Server + Multi-threaded Actor Bus |
| **Cell Memory** | 5-byte packed + extd pointer | 5 parallel SoA arrays | 16-24 bytes Cell | 16 bytes (Rc style + cluster table) |
| **Grid Lines** | Flat pointer array (`grid_line*`) | Flat pointer array (`mline*`) | Pointer array (`Row*`) | `VecDeque<Row>` (each row is `Vec<Cell>`) |
| **Scrollback** | `memmove` on 10% trim | Linked/indexed history | Circular Ring Buffer | `VecDeque` push/pop |
| **Damage Tracking**| `write_list` (TAILQ linked items) | Mark dirty flags | 1-bit `Row.dirty` flag | `HashSet<usize>` of dirty row indices |
| **Splitting Engine**| N-ary `layout_cell` tree | Orthogonal slice hierarchy | DWM master-and-stack list | Geometric split tree |
| **Output Protocol**| ANSI VT diffing + scene spans | ANSI VT diffing | curses `doupdate()` | ANSI VT diffing + Kitty graphics |
