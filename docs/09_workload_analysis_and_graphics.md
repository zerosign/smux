# Real-World Technical Workloads and Terminal Graphics Protocols

This document analyzes the exact behavior, escape patterns, and multiplexing demands of primary technical workloads—**Neovim**, **btop / nvtop**, and **developer CLI streams**—as well as the mechanics of **Sixel**, **Kitty**, and **Rio/iTerm2 graphics protocols** in a split-pane environment.

---

## 1. Technical Workload Profiles

### 1.1 Neovim & Modern Text Editors
Neovim is one of the most latency-sensitive and feature-rich terminal applications.

#### Characteristic Terminal Escape Sequences:
- **Alternate Screen Buffer (`\033[?1049h` / `\033[?1049l`)**:
  Neovim immediately switches to the alternate screen on startup and restores normal screen on exit.
  - *Multiplexer Requirement*: Virtualize alternate screen per pane. The host terminal stays in alternate screen continuously; only the pane's internal buffer switches.
- **Scroll Regions (`DECSTBM: \033[top;botr`)**:
  When scrolling text inside a code window (with statusline and tabline remaining fixed), Neovim establishes a scroll region. When new lines are inserted, Neovim issues Index (`\033D`) or Reverse Index (`\033M`) rather than redrawing the whole file.
  - *Multiplexer Requirement*: The virtual buffer must support region-constrained scrolling without corrupting lines above `top` or below `bot`.
- **Floating Windows & Popups (`nvim-cmp`, Telescope, LSP Hover)**:
  Neovim implements popups by overwriting character cells in a rectangular sub-region and redrawing original text when closed.
  - *Multiplexer Requirement*: Fast, fine-grained row damage tracking. When an autocomplete popup closes, only the rows covered by the popup should be diffed and sent to the host terminal.
- **24-bit TrueColor Syntax Highlighting**:
  Modern color schemes emit continuous runs of `\033[38;2;R;G;Bm` and `\033[48;2;R;G;Bm`.
  - *Multiplexer Requirement*: Run-length attribute coalescing so color sequences are only emitted once per span rather than before every single character.
- **Focus Reporting (`DEC Mode 1004: \033[?1004h`) & Bracketed Paste (`DEC Mode 2004`)**:
  Neovim uses focus events (`\033[I` / `\033[O`) to trigger auto-saving and file-change reloading (`checktime`).
  - *Multiplexer Requirement*: Multiplexer must intercept focus and synthesize `\033[I` / `\033[O` when the user switches panes via keyboard shortcuts.

---

### 1.2 System Monitors: `btop`, `nvtop`, and `htop`
System monitors present a continuous, high-frequency, full-viewport updating workload.

#### Characteristic Workload Behavior:
- **Dense Braille Graphs (`U+2800` through `U+28FF`)**:
  `btop` and `nvtop` use 8-dot Unicode Braille characters to render smooth CPU/GPU load curves, memory usage bars, and temperature histories at 2–10 Hz (every 100ms–500ms).
- **Full Viewport Invalidations**:
  On every timer tick, `btop` updates the entire pane area with dynamic RGB color gradients representing percentage thresholds.
- **The Split Contention Problem (The "Janky Split" Phenomenon)**:
  - *Scenario*: Pane 1 runs `btop` updating at 10 Hz; Pane 2 runs `neovim` where the user is typing code.
  - *Why tmux / naive multiplexers feel janky*:
    In tmux, `btop`'s continuous high-volume output floods the single server-to-client IPC socket and Libevent queue. Keystrokes intended for Neovim get stuck behind `btop`'s redraw frames in the write buffer, causing typing lag and cursor jitter.
  - *How our architecture solves this*:
    1. **Independent Virtual Ring Buffers**: `btop`'s PTY output is ingested and parsed into Pane 1's virtual buffer asynchronously.
    2. **Frame-Paced Composition (120 Hz)**: The multiplexer composes the screen only at fixed refresh intervals (e.g. 8ms). Multiple `btop` updates between ticks are collapsed into a single diff pass.
    3. **Sub-millisecond Keystroke Priority**: User keystrokes bypass rendering queues and are immediately written to Neovim's PTY master in the same `epoll` iteration.

---

### 1.3 High-Throughput CLI Tools (`git diff`, `cat`, compilers, log streams)
Developer CLI tools emit massive bursts of text that rapidly scroll the scrollback buffer.

#### Workload Demands:
- Outputting 50,000 lines from `git log` or a compiler build log tests the multiplexer's line scrolling speed.
- In **tmux**, this triggers `grid_collect_history()` which trims 10% of lines and calls `memmove` on 45,000 pointers repeatedly, driving CPU usage to 100%.
- In our **double-mapped virtual ring buffer**, scrolling 50,000 lines into history is simply 50,000 increments of `buffer.head++`, with **zero `memmove` and zero page copying**.

---

## 2. Terminal Graphics Protocols in a Multiplexer

Modern CLI tools (`yazi`, `viu`, `chafa`, `neovim` image plugins) render inline images using three primary protocols: **Sixel**, **Kitty Graphics Protocol**, and **Rio / iTerm2 Inline Images**.

---

### 2.1 Sixel Graphics Protocol
- **Format**: Device Control String (`DCS q ... ST`). Pixels are encoded as 6-pixel vertical slices per ASCII character with a 256-color palette.
- **Supported by**: `foot` (built-in in [foot/sixel.c](file:///home/zerosign/Repositories/devtool/console/foot/sixel.c)), `zellij`, recent `tmux` (`image-sixel.c`).
- **Multiplexing Challenges & Solution**:
  1. **Bounding Box Clipping**: A child process in Pane 1 might output a Sixel image 800 pixels wide, but Pane 1 is only 400 pixels wide (50 columns).
     - *Solution*: The multiplexer must parse Sixel raster bands and clip the 6-pixel columns that extend past Pane 1's right border. Otherwise, the Sixel data will overwrite neighboring panes.
  2. **Scroll Tracking**: When text scrolls below the Sixel image, the image must move upward line-by-line along with the text.

---

### 2.2 Kitty Graphics Protocol
- **Format**: Application Program Command (`APC G ... ST`).
  Example: `\033_Ga=T,f=32,s=100,v=100,m=1;[Base64 RGBA Data]\033\\`
- **Supported by**: Kitty, Ghostty, Foot (via extensions), Zellij (`zellij-server/src/panes/kitty_graphics`), tmux (`image-kitty.c`).
- **Features**:
  - Direct 32-bit RGBA pixel buffers.
  - Image IDs and placement IDs (`i=ID,p=PLACEMENT_ID`).
  - Shared memory transmission via `/dev/shm` (zero-copy memory transfer on Linux).
- **Multiplexing Challenges & Solution**:
  1. **ID Virtualization**: Two independent panes might both create image `i=1`. The multiplexer must rewrite image IDs:
     $$\text{host\_id} = (\text{pane\_id} \ll 16) \;\vert\; \text{child\_id}$$
  2. **Placement Coordinate Offsetting**:
     Kitty placements specify cell columns and rows (`x=col, y=row`). The multiplexer translates placement coordinates by adding the pane's top-left offset:
     $$x_{\text{host}} = \text{pane.x} + x_{\text{child}}, \quad y_{\text{host}} = \text{pane.y} + y_{\text{child}}$$
  3. **Shared Memory (`/dev/shm`) Passthrough**:
     On Linux, when a child writes an image to `/dev/shm/kitty-*`, the multiplexer can inspect the header, calculate clipping, and forward the shared memory key directly to the host terminal without re-encoding base64!

---

### 2.3 Rio / iTerm2 Inline Images (`OSC 1337`)
- **Format**: Operating System Command (`OSC 1337;File=... : [Base64 Data] ^G`).
- **Supported by**: `rio` (via `rio-graphics`), WezTerm, iTerm2.
- **Multiplexing Handling**:
  - The payload specifies `width` and `height` in character cells (e.g. `width=40;height=20`).
  - The multiplexer reserves a $40 \times 20$ cell rectangular placeholder in the pane's virtual grid.
  - If a split border bisects the image, the multiplexer truncates the image dimensions to fit within the pane's visible rectangle.

---

## 3. Summary: The Golden Rules for Graphics & Workloads

1. **Prioritize Keystrokes over Viewport Updates**: User keystrokes on STDIN must be delivered to the focused child PTY immediately, never waiting for background monitor panes (`btop`) to finish redrawing.
2. **Never Let Graphics Overflow Split Boundaries**: Sixel and Kitty image geometries must always be clipped to the pane's bounding rectangle.
3. **Pace Frame Redraws with DEC Mode 2026**: High-density workloads (`btop` Braille curves or Neovim telescope fuzzy finders) must always be committed atomically inside `\033[?2026h` ... `\033[?2026l` to prevent screen tearing in `foot`.
