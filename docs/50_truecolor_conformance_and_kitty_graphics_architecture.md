# 50. TrueColor Standards Conformance (T.416) and Kitty Graphics Architecture

## 1. Executive Summary

Following reference verification against the [vtdn.dev](https://vtdn.dev) terminal compatibility database, this document records:
1. **Full 24-bit TrueColor Conformance**: Exporting `COLORTERM=truecolor` to child PTY environments and implementing ITU-T T.416 colon-separated sub-parameter syntax (`38:2::r:g:b`, `38:2:r:g:b`, `48:2::r:g:b`, `48:2:r:g:b`) alongside standard semicolon syntax (`38;2;r;g;b`).
2. **Current State & Architecture Roadmap for Fast Kitty Graphics**: Analysis of why multiplexers (`tmux`, `screen`) historically lack Kitty graphics support, the multi-pane clipping challenge, and the zero-copy shared memory (`/dev/shm`) design for `smux`.

---

## 2. TrueColor Conformance

### 2.1 The Two Missing Links
While `smux`'s internal 16-byte aligned `TerminalCell` already packed 24-bit RGB colors and emitted TrueColor via `write_rgb_fg` / `write_rgb_bg`, two compatibility issues existed:
1. **Unadvertised Capability (`COLORTERM`)**:
   In [`smux/src/pty.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/pty.rs#L66-L73), child shells received `TERM=xterm-256color` without `COLORTERM=truecolor`. Modern CLI tools (`bat`, `delta`, `neovim`, `btop`, `micro`) inspect `COLORTERM` to determine if 24-bit direct color is supported; without it, many fall back to the 256-color palette.
2. **Colon Separator Syntax (ITU-T T.416 / ISO 8613-6)**:
   As documented in [vtdn.dev/docs/sgr/truecolor-colon](file:///home/zerosign/Repositories/devtool/console/vtdn.dev/docs/sgr/truecolor-colon.mdx), modern terminal standards use colons (`:`) to separate sub-parameters within a single SGR parameter:
   - `CSI 38:2::r:g:b m` (empty color space ID, double colon)
   - `CSI 38:2:r:g:b m` (single colon)
   - `CSI 38:5:idx m` (256-color indexed via colon)

### 2.2 Implementation in `smux`
1. **Exporting `COLORTERM=truecolor`**:
   In [`smux/src/pty.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/pty.rs#L72):
   ```rust
   std::env::set_var("TERM", "xterm-256color");
   std::env::set_var("COLORTERM", "truecolor");
   ```
2. **Sub-Parameter Parser**:
   In [`smux/src/vte_handler.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/vte_handler.rs#L355-L390), added `parse_sgr_color`:
   - Inspects `p: &[u16]` for subparameters: `p[1] == 2` reads `p[2..5]` or `p[3..6]`.
   - Falls back gracefully to `p_iter` for traditional semicolon format (`38;2;r;g;b`).
   - Handles both foreground (`38`) and background (`48`).
3. **Automated Unit Testing**:
   Added [`test_vte_truecolor_colon_and_semicolon_syntax`](file:///home/zerosign/Repositories/devtool/console/smux/src/vte_handler.rs#L1439-L1477). All 26 unit tests pass cleanly.

---

## 3. Fast Kitty Graphics Protocol: Landscape & Technical Architecture

### 3.1 Industry Status (per `vtdn.dev`)
According to the `vtdn.dev` terminal compatibility database:
- **Multiplexers**:
  - `tmux`: **Not supported** (`version_added: false`). APC strings are recognized but only used for window titles, not graphics.
  - `screen`: **Not supported** (`version_added: false`).
  - `cy`: **Not supported** (`version_added: false`).
  - `zellij`: Partial passthrough (`version_added: v0.31.0`).
- **Terminal Emulators**:
  - `ghostty`, `kitty`, `wezterm`: Full native implementation (`version_added: true`).
  - `foot`, `alacritty`: **Not supported** (`foot` supports Sixel, not Kitty graphics; `alacritty` lacks both).

### 3.2 The Multiplexer Challenge: Split Boundary Containment
In a standalone terminal, an image can be drawn at any pixel coordinates. In a multiplexer:
1. **Border Clipping**: If a child process in a 50%-split left pane renders a 600x400 image, the image **must not** bleed into the right pane or overwrite the split border line.
2. **Coordinate Offset Translation**: An image output at cursor `(0, 0)` in Pane 2 (which starts at screen column 60) must have its placement coordinates translated by the multiplexer before being emitted to the host terminal.
3. **Scroll & History Ring**: When lines scroll in the pane, image placements must move up accordingly.

### 3.3 Fast Architecture for `smux`
To implement fast Kitty Graphics in `smux`:
1. **APC Stream Interceptor**:
   Intercept `\x1b_G...` in the PTY ingestion pipe before standard VTE parsing (since standard `vte::Parser` treats APC as an ignore state).
2. **Placement Rewriting**:
   Parse the Kitty graphics control keys (`a=T`, `f=32`, `s=w`, `v=h`, `c=cols`, `r=rows`):
   - Translate cell offset `(c, r)` to `(c + pane.origin_x, r + pane.origin_y)`.
   - Restrict maximum columns/rows to `pane.content_size()`.
3. **Zero-Copy Shared Memory (`t=s`)**:
   Kitty protocol supports transmitting image data via shared memory:
   `\x1b_Ga=T,t=s,s=400,v=300;[shm_name]\x1b\\`
   `smux` can inspect the header, rewrite offsets, and forward the shared memory key directly to the host terminal without decoding or copying pixel bytes.

---

## 4. Native Host Theme Palette Preservation (Eliminating Dim Colors)

### 4.1 The "Dim Colors" Root Cause
When comparing applications (e.g., Neovim, Fish, shell prompts, `ls` colors) running inside `smux` vs directly in standalone `foot`, users observed that colors appeared noticeably "dimmer" inside the multiplexer.

Investigation revealed:
1. **Hardcoded Tango RGB Override**:
   In `smux/src/vte_handler.rs`, standard ANSI color codes `30..=37` and `90..=97` were previously hardcoded to 20-year-old Gnome/Tango RGB hex codes (`0xCC0000FF`, `0x4E9A06FF`, `0x3465A4FF`, `0x555753FF`).
2. **Host Theme Bypass**:
   `smux` rendered these cells to the host terminal as direct 24-bit TrueColor (`\x1b[38;2;...m`). The host terminal (`foot`, configured with a modern vibrant theme like Tokyo Night) was prevented from applying its native color palette. Instead of rendering Tokyo Night's bright vibrant green (`#9ece6a`) or sky blue (`#7aa2f7`), the terminal was forced to draw dull, dark Tango olive green (`#4e9a06`) and muddy slate blue (`#3465a4`).

### 4.2 The Tagged Color Representation
To guarantee 100% visual fidelity with standalone terminals while maintaining zero memory overhead (fitting within the 16-byte cache-aligned `TerminalCell`), [`smux/src/pen.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/pen.rs#L4-L26) implements tagged 32-bit color words:

| Color Type | Bitmask / Tag | Format | Terminal Emission |
| :--- | :--- | :--- | :--- |
| **Default Color** | `0x00_00_00_00` | Unset / Default FG or BG | `\x1b[39m` / `\x1b[49m` |
| **Native ANSI 16** | `0x01_00_00_00` | `0x01000000 \| idx` (0..15) | `\x1b[30..37m`, `\x1b[90..97m`, `\x1b[40..47m`, `\x1b[100..107m` |
| **Indexed 256** | `0x02_00_00_00` | `0x02000000 \| idx` (0..255) | `\x1b[38;5;Nm` / `\x1b[48;5;Nm` |
| **24-bit TrueColor** | `0x03_00_00_00` | `0x03000000 \| (r<<16) \| (g<<8) \| b` | `\x1b[38;2;r;g;bm` / `\x1b[48;2;r;g;bm` |

### 4.3 Results & Verification
- **Host Theme Parity**: Standard ANSI colors pass directly through to the host terminal, allowing the user's terminal theme (Tokyo Night, Catppuccin, Gruvbox) to render with full native saturation, contrast, and brightness.
- **24-bit TrueColor Preserved**: When Neovim or CLI tools emit 24-bit TrueColor gradients (via semicolon or colon syntax), they are accurately preserved and output via `\x1b[38;2;r;g;bm`.
- **Zero Overhead**: All 27 automated unit tests pass in 0.00s. The static musl binary footprint remains 843 KB.

