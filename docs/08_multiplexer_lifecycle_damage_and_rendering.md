# Multiplexer Internal Lifecycle: Data Structures, Damage, and Rendering

This document examines what a terminal multiplexer actually does under the hood—tracing the complete lifecycle of data structures, damage propagation, layout composition, and differential rendering from byte arrival to screen commit.

---

## 1. The Core Data Model: State Virtualization

A terminal multiplexer is fundamentally a **virtual terminal supervisor**. For every split pane, it maintains an independent, virtualized terminal state machine that isolates child processes from the physical host terminal.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                             Per-Pane Virtual State                          │
├─────────────────────────────────────────────────────────────────────────────┤
│ 1. Cursor State      : cx, cy, visible, shape (block/bar/underline), attr   │
│ 2. Screen Modes      : Normal Grid vs Alternate Screen Grid (DEC 1049)     │
│ 3. Scroll Regions    : Top margin, Bottom margin (DECSTBM)                  │
│ 4. Character Set     : G0/G1 charsets, UTF-8 state, grapheme cluster state   │
│ 5. Mouse Mode        : Disabled / Normal (1000) / Button (1002) / SGR (1006) │
│ 6. Protocol States   : Kitty Keyboard mode, Focus Reporting (DEC 1004)     │
│ 7. Line & History    : Active viewport rows + Circular history ring buffer   │
│ 8. Damage Bitmask    : Bitset of modified rows since last render tick        │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. The 7-Stage Multiplexer Frame Lifecycle

Every cycle of the multiplexer follows a deterministic 7-stage pipeline:

```
[ PTY Master ] ──(1. Batch Drain)──► [ VTE Parser ] ──(2. Grid Mutation)──► [ Virtual Buffer ]
                                                                                   │
                                                                           (3. Mark Damage)
                                                                                   │
                                                                                   ▼
[ Host Terminal ] ◄──(7. writev)─── [ ANSI Serializer ] ◄──(5. Diff)─── [ 4. Composition Pass ]
                                                                        (Clip to BSP Splits)
```

---

### Stage 1: Ingestion & PTY Read Batching
- **The Pitfall**: Reading 64 bytes from a PTY and immediately triggering a render pass will saturate the CPU when running commands like `find /` or `btop`.
- **The Mechanism**:
  1. `epoll_wait()` returns all ready PTY file descriptors.
  2. For each active PTY, read in a loop using a stack-allocated buffer (e.g. 16 KB or 64 KB) until `read()` returns `-1` with `errno == EAGAIN` (non-blocking drain).
  3. Batch the raw bytes directly into that pane's VTE parser without intermediate memory copies or allocations.

---

### Stage 2: VTE Parsing & Grid Mutation
As control characters and UTF-8 codepoints are parsed:
- **Plain Text / Wide Characters**:
  1. Retrieve pointer to current row:
     $$\text{row} = \text{vt\_get\_line}(\text{buffer}, \text{buffer.head} + \text{cursor.y})$$
  2. Write cell data: `row[cursor.x] = (TerminalCell){ .codepoint = cp, .fg = current_fg, .bg = current_bg, ... };`
  3. If wide character (2 columns), write `cp` at `cursor.x` and write `CELL_SPACER` at `cursor.x + 1`. Advance cursor by 2.
- **Line Scrolling**:
  - If cursor hits bottom of scroll region (`cursor.y == scroll_bot`):
    - Increment `buffer.head++` in the virtual ring buffer ($O(1)$ pointer math, zero `memmove`).
    - The bottom row is zeroed for new incoming characters.
- **Scroll Regions (DECSTBM: `\033[top;botr`)**:
  - When scrolling inside a sub-region (used heavily by Neovim and `less`), only lines within `[top, bot]` are rotated; lines outside remain stationary.

---

### Stage 3: Damage Classification and Propagation
Instead of tracking individual character positions (which causes allocation overhead), multiplexers classify damage hierarchically:

1. **Row-Level Damage Bitmask**:
   - Each pane holds a compact bitset: `uint64_t dirty_mask[2]` (1 bit per row, supporting up to 128 rows).
   - Any mutation to `row[y]` executes:
     $$\text{dirty\_mask}[y / 64] \;\vert=\; (1\text{ULL} \ll (y \;\%\; 64))$$
2. **Scroll Damage Optimization**:
   - If a pane scrolls up by $K$ lines, the multiplexer records: `pane.scroll_delta += K`.
   - On terminals supporting terminal scrolling sequences (`\033[M` or `\033[K`), whole rectangular blocks can be scrolled with a single escape code rather than rewriting all text.
3. **Full Invalidation Damage**:
   - Triggered when switching tabs, resizing splits, or when a pane toggles the alternate screen (`\033[?1049h`). All rows are marked dirty: `dirty_mask = { ~0ULL, ~0ULL }`.

---

### Stage 4: Composition Pass (Clipping to Split Rectangles)
Before sending bytes to the host terminal, the multiplexer composes the active tab's layout into a single unified 2D screen grid (`back_buffer`):

```
Active Tab Bounding Box: (Cols: 160, Rows: 50)
┌─────────────────────────────────┬─────────────────────────────────┐
│ Pane 1 (Neovim)                 │ Pane 2 (btop)                   │
│ Bounds: x=0, y=0, w=79, h=50    │ Bounds: x=80, y=0, w=80, h=50   │
│                                 │                                 │
│ [Viewport cells copied to       │ [Viewport cells copied to       │
│  back_buffer[0..49][0..78]]     │  back_buffer[0..49][80..159]]   │
└─────────────────────────────────┴─────────────────────────────────┘
                                  ▲
                         Border Column (x=79)
                   Unicode vertical line: U+2502 ('│')
```

#### Composition Algorithm:
1. Traverse the BSP tree to visit each leaf node (Pane).
2. If `pane.dirty_mask == 0`, skip copying that pane!
3. For each damaged row $y$ in the pane:
   - Copy `pane.viewport[y][0 .. width-1]` to `back_buffer[pane.y + y][pane.x .. pane.x + width - 1]`.
   - **Boundary Wide-Char Guard**: If `pane.viewport[y][width-1].width == 2`, replace it with an empty space to prevent CJK characters from bleeding into the border.
4. Draw borders along split intersections into `back_buffer`.

---

### Stage 5: Differential Rendering (Front Buffer vs Back Buffer)
To minimize the number of bytes written to `STDOUT`, the multiplexer compares the freshly composed `back_buffer` against the `front_buffer` (which represents the exact current visual state of the host terminal):

```rust
use std::simd::prelude::*;
use std::simd::u8x32;

pub fn diff_screen_simd(
    front: &[TerminalCell],
    back: &[TerminalCell],
    dirty_mask: [u64; 2],
    cols: usize,
    rows: usize,
    out: &mut Vec<u8>,
) {
    for y in 0..rows {
        if (dirty_mask[y / 64] & (1u64 << (y % 64))) == 0 {
            continue; // Skip clean row in 1 CPU cycle
        }

        let f_row = &front[y * cols..(y + 1) * cols];
        let b_row = &back[y * cols..(y + 1) * cols];

        let f_bytes: &[u8] = bytemuck::cast_slice(f_row);
        let b_bytes: &[u8] = bytemuck::cast_slice(b_row);

        let mut offset = 0;
        let chunk_size = 32; // 2 cells per 32-byte SIMD vector

        while offset + chunk_size <= f_bytes.len() {
            let f_chunk = u8x32::from_slice(&f_bytes[offset..offset + chunk_size]);
            let b_chunk = u8x32::from_slice(&b_bytes[offset..offset + chunk_size]);

            if f_chunk != b_chunk {
                // Change detected within these 2 cells: emit formatted ANSI run
                let cell_idx = offset / 16;
                emit_cell_diff(y, cell_idx, &f_row[cell_idx..], &b_row[cell_idx..], out);
            }
            offset += chunk_size;
        }
    }
}
```

---

### Stage 6: Terminal Escape Serialization & Minimization
When differences are detected, serialize them using the shortest possible ANSI escape sequences:

1. **Cursor Positioning Optimization**:
   - Compare byte length of:
     - Absolute move: `\033[%d;%dH` (6–10 bytes).
     - Relative move: `\033[%dC` (horizontal forward) or `\r\n` (newline).
   - If the new span immediately follows the previous span, emit **zero cursor movement bytes**.
2. **Run-Length Attribute Coalescing (SGR)**:
   - Track active host attributes (`last_fg`, `last_bg`, `last_attr`).
   - If adjacent cells share identical color and style attributes, emit color escape codes **only once at the start of the span**, followed by raw UTF-8 character bytes.
3. **Box Drawing Fast-Path**:
   - Box-drawing characters (`│`, `─`, `┌`, etc.) are written directly as 3-byte UTF-8 sequences. In `foot`, these are recognized and rendered in software without font lookups.

---

### Stage 7: Delivery & Atomic Commit
1. **Atomic Synchronization Wrap**:
   - Prepend `\033[?2026h` (DEC Mode 2026: Begin Synchronized Update).
   - Append `\033[?2026l` (DEC Mode 2026: End Synchronized Update).
2. **Hardware Cursor Placement**:
   - Position host cursor matching the **active focused pane**:
     ```rust
     let cursor_seq = format!("\x1b[{};{}H", active_pane.y + active_pane.cy + 1, active_pane.x + active_pane.cx + 1);
     ```
3. **Vectorized Flush**:
   - Send the entire assembled frame buffer in a single `writev()` system call to `STDOUT_FILENO`.
4. **Buffer Swap**:
   - Copy `back_buffer` into `front_buffer`:
     ```rust
     front_buffer.copy_from_slice(&back_buffer);
     ```
   - Reset all damage bitmasks to `0`.
