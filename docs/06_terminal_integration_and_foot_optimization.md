# Reference Terminal Edge Cases & Foot Optimization Guide

This document investigates terminal integration edge cases across **foot**, **alacritty**, and **rio**, with a specialized focus on optimizing the multiplexer as a native, zero-latency split/tab companion for **foot**.

---

## 1. Why `foot` is the Primary Optimization Target

`foot` is a minimalist, fast, Wayland-native terminal emulator written in C.
- **Design Philosophy**: The author of `foot` intentionally omitted window splits and tabs, asserting that tab/split logic belongs in a window manager or dedicated multiplexer.
- **The Problem Today**: When users run `tmux` inside `foot`, tmux's client-server IPC, `memmove` history shifts, and uncoalesced TTY writes degrade `foot`'s sub-millisecond input responsiveness and smooth 144+ Hz Wayland frame presentation.
- **The Goal**: Build a multiplexer that acts as an invisible, zero-latency extension of `foot`, adding splits and tabs while matching `foot`'s native performance.

---

## 2. Terminal Feature Comparison: foot vs. alacritty vs. rio

| Terminal Feature | `foot` (C / Wayland) | `alacritty` (Rust / OpenGL) | `rio` (Rust / WebGPU) | Multiplexer Edge Case Strategy |
| :--- | :--- | :--- | :--- | :--- |
| **Synchronized Output** | Full (`DEC Mode 2026`) | Full (`DEC Mode 2026`) | Full (`DEC Mode 2026`) | **Mandatory**: Wrap every diff frame in `\033[?2026h` ... `\033[?2026l`. |
| **Box Drawing** | Native built-in glyph renderer | Native built-in glyph renderer | Font fallback / Sugarloaf | Use standard box drawing characters (`U+2500`–`U+257F`). In `foot`, these bypass font lookups completely. |
| **Cell Memory Layout** | 12 bytes (`char32_t` + 8B attrs) | 24 bytes (Rust struct) | 24 bytes (Rust struct) | Multiplexer's 16-byte packed cell aligns cleanly with cache lines and maps 1:1 to `foot`. |
| **Combining Chars** | Index > `0x00200000` | Interned zero-width list | Grapheme cluster cache | Clip combining marks with base character. |
| **Wide Characters** | `CELL_SPACER` (second cell) | `FLAGS_WIDE_CHAR_SPACER` | Spacer flag | Replace half-clipped wide characters on split borders with spaces (` `). |
| **Focus Reporting** | Full (`DEC Mode 1004`) | Full (`DEC Mode 1004`) | Full (`DEC Mode 1004`) | Virtualize per pane; synthesize `\033[I` / `\033[O` on pane focus switch. |
| **Mouse Tracking** | SGR 1006, 1000, 1002, 1003 | SGR 1006, 1000, 1002, 1003 | SGR 1006, 1002 | Intercept border clicks; translate coordinates for child PTYs. |
| **Keyboard Protocol**| Kitty CSI u (`\033[>1u`) | Kitty CSI u | Basic escape sequences | Pass through CSI u negotiation per pane. |

---

## 3. Exhaustive Edge Cases and Resolution Patterns

### 3.1 Edge Case 1: Synchronized Output & Wayland Frame Commit (DEC Mode 2026)
In `foot`, rendering is tightly coupled to Wayland frame callbacks (`wl_surface.frame` in `foot/wayland.c`):
- When `foot` receives terminal data, it parses and damages pixman regions.
- If a multiplexer writes split Pane 1, sleeps for 1ms, then writes split Pane 2, `foot` may render Pane 1 on Wayland Frame $N$ and Pane 2 on Wayland Frame $N+1$, causing visual tearing.
- **The Solution**: 
  Wrap every composite output in:
  ```
  \033[?2026h
  [All dirty spans across all split panes and borders]
  \033[?2026l
  ```
  `foot` halts rendering while Mode 2026 is active and commits the entire composed surface atomically to the Wayland compositor upon receiving `\033[?2026l`.

---

### 3.2 Edge Case 2: Boundary Clipping of 2-Column Wide Characters (CJK & Emojis)
In `foot`, a wide character occupies two cells: the left cell stores the Unicode codepoint, and the right cell stores `CELL_SPACER` (`foot/terminal.h:66`).
- **The Hazard**: When a vertical split boundary cuts through a wide character:
  - If Pane 1's boundary falls between the primary character and its spacer, Pane 1 emits the wide character without room for the second half.
  - The host terminal shifts all subsequent columns to the right by 1, corrupting border alignment and causing jagged splits.
- **The Solution**:
  ```c
  /* During composition into back_buffer at split edge: */
  if (cell->width == 2 && col == pane->width - 1) {
      /* Wide char would spill over border; truncate to space */
      back_buf[y][x] = space_cell;
  } else if (cell->codepoint == CELL_SPACER && col == 0) {
      /* Left half was truncated; emit space */
      back_buf[y][x] = space_cell;
  }
  ```

---

### 3.3 Edge Case 3: Mouse Coordinate Translation & Split Resizing
`foot` supports SGR 1006 extended mouse tracking: `\033[<Button;Col;RowM`.
- When mouse tracking is enabled:
  1. **Border Clicks**: If `Col` and `Row` land on a border cell between panes:
     - Set multiplexer state to `DRAGGING_BORDER`.
     - Dragging horizontally or vertically recalculates `split_ratio` in the BSP layout tree and triggers an immediate recalculation.
  2. **Tab Bar Clicks**: If `Row == 0` (or the status/tab line):
     - Click switches the active tab or closes a tab.
  3. **Pane Client Area**:
     - Focus the clicked pane.
     - If the child application in that pane requested mouse tracking (e.g. `vim`, `micro`), translate the absolute coordinates:
       $$\text{child\_col} = \text{host\_col} - \text{pane.x} + 1$$
       $$\text{child\_row} = \text{host\_row} - \text{pane.y} + 1$$
     - Send `\033[<Button;child_col;child_rowM` to the pane's PTY master.

---

### 3.4 Edge Case 4: Virtualizing the Cursor and Cursor Shapes (DECSCUSR)
In a multi-pane split, each pane has its own cursor position, visibility state (`\033[?25h`/`l`), and shape (block, underline, bar: `\033[1..6 q`):
- **The Trap**: If an inactive pane runs a shell script that outputs `\033[?25l` (hide cursor), it must NOT hide the cursor on the host terminal!
- **The Solution**:
  - Virtualize cursor state per `Pane`:
    ```c
    pane->cursor_visible = false;
    pane->cursor_shape = CURSOR_BAR;
    ```
  - Only when rendering the **active (focused) pane**:
    - If `active_pane->cursor_visible == false`, emit `\033[?25l` to the host.
    - Otherwise, emit `\033[?25h`, position the host cursor at `active_pane.x + active_pane.cursor_x`, and apply `\033[%d q` matching `active_pane->cursor_shape`.
    - Inactive panes render their cursor as a hollow outline box (`▯`) directly in the character buffer if desired, without moving the host hardware cursor.

---

### 3.5 Edge Case 5: Focus In/Out Virtualization (DEC Mode 1004)
Interactive applications request focus reporting using `\033[?1004h`:
- When switching focus from Pane 1 to Pane 2 via keybindings (e.g. `Alt+h`/`Alt+l`):
  1. If Pane 1 requested Mode 1004, write Focus Out (`\033[O`) to Pane 1's PTY.
  2. If Pane 2 requested Mode 1004, write Focus In (`\033[I`) to Pane 2's PTY.
- When the host terminal window (`foot`) gains or loses OS focus, forward the focus event to the currently active pane.

---

### 3.6 Edge Case 6: Fast Built-in Box Drawing Characters
In `foot`, the source file [foot/box-drawing.c](file:///home/zerosign/Repositories/devtool/console/foot/box-drawing.c) contains a custom algorithmic renderer for box-drawing characters (`U+2500` through `U+257F`).
- `foot` renders lines, corners, tees, and crosses directly via pixman without performing FreeType font rasterization or HarfBuzz shaping.
- **Optimization**: The multiplexer should use standard Unicode box-drawing codepoints for all split borders:
  - Horizontal: `─` (`U+2500`)
  - Vertical: `│` (`U+2502`)
  - Cross: `┼` (`U+253C`)
  - Corners: `┌` (`U+250C`), `┐` (`U+2510`), `└` (`U+2514`), `┘` (`U+2518`)
  - Tees: `┬` (`U+252C`), `┴` (`U+2534`), `├` (`U+251C`), `┤` (`U+2524`)
- This ensures split borders render with pixel-perfect alignment and zero glyph shaping latency in `foot`.

---

## 4. Summary of Foot-First Optimizations

1. **Wayland VSync Matching**: Pace rendering to match `foot`'s frame clock (or throttle to 120/144 Hz) to prevent queueing unrendered frames in the Wayland compositor.
2. **Synchronized Output Atomic Swaps**: Never emit unbracketed ANSI sequences; always wrap frame updates in `\033[?2026h` ... `\033[?2026l`.
3. **Single System Call Delivery (`writev`)**: Push the synchronization prefix, composed line diffs, and synchronization postfix in a single `writev` call to ensure the kernel PTY driver and `foot` consume the entire frame in a single read.
4. **Zero-IPC Direct Pipeline**: By running as a single process in `foot` without client-server sockets, keystrokes flow immediately from `foot`'s STDIN to the child PTY in under 0.1 milliseconds.
