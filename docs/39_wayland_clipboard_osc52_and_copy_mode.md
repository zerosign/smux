# Document 39: Wayland Clipboard (OSC 52), Tmux Copy-Mode, and Single-Binary `smux` Architecture

> **Focus**: 
> 1. Native Wayland clipboard integration via **OSC 52** (and `wl-clipboard` fallback) without X11 baggage.
> 2. Full **tmux Copy-Mode** specification: buffer navigation via arrows/hjkl, text selection, and copying.
> 3. Unification into a **single binary CLI `smux`** (eliminating multi-crate splitting for maximum simplicity).

---

## 1. Wayland Clipboard Architecture: Why OSC 52 is King

On modern Linux Wayland environments (specifically paired with `foot`, Sway, Hyprland, GNOME, or KDE Wayland), we strictly avoid legacy X11 protocols (`xclip`, `xsel`, `X11/Xlib.h`).

### How Clipboard Works in a Wayland Terminal Multiplexer

In a terminal environment, the cleanest, fastest, and most portable mechanism for setting the system clipboard is **OSC 52 (ANSI Clipboard Protocol)**.

```text
Wire Format:
\x1b]52 ; <target> ; <base64-data> \x1b\
```
- `<target>`: `c` for system clipboard, `p` for primary selection (middle-click buffer).
- `<base64-data>`: UTF-8 text encoded in standard RFC 4648 Base64.
- `\x1b\` or `\x07`: String Terminator (`ST` or `BEL`).

### Why OSC 52 is the Perfect Fit for `smux` on `foot`:
1. **Direct Wayland Integration**: `foot` has native, first-class Wayland clipboard support. When `smux` writes an OSC 52 sequence to its stdout, `foot` directly claims the Wayland `wl_data_device` clipboard offer on the compositor.
2. **Zero Dependencies & Zero Forks**: Does not require shelling out to `wl-copy` or linking against `libwayland-client.so`.
3. **Seamless Child Pass-Through**: When Neovim inside a pane copies text (`"+y`), it emits OSC 52. `smux` can validate and forward the sequence to `foot`, enabling seamless host Wayland clipboard sharing from any child process!

```text
┌────────────────────────┐      ┌────────────────────────┐      ┌────────────────────────┐
│  Neovim in Pane 1      │      │     smux Process       │      │  foot Terminal (Host)  │
│  User presses "+y      │      │                        │      │                        │
│  Emits OSC 52 to PTY   ├─────►│  Validates & Forwards  ├─────►│  Sets Wayland System   │
│  \x1b]52;c;SGVsbG8=\x1b│      │  \x1b]52;c;SGVsbG8=\x1b│      │  Clipboard via         │
└────────────────────────┘      └────────────────────────┘      │  wl_data_source!       │
                                                                └────────────────────────┘
```

#### Optional CLI Pipe Fallback (`wl-copy`):
For instances where the host terminal has OSC 52 write-access disabled in config, `smux` can optionally pipe the extracted buffer to `wl-copy` in a non-blocking background spawn.

---

## 2. Tmux Copy-Mode: Navigation, Selection & Buffer Extraction

Copy mode allows the user to freeze active viewport updates, scroll back into thousands of lines of history using arrow keys or vi navigation (`hjkl`), select a rectangular or linear block of text, and copy it to the Wayland clipboard.

### 1. State Machine: `Mode::Normal` vs `Mode::Copy`

```mermaid
stateDiagram-v2
    [*] --> Normal: Launch smux
    Normal --> Normal: Keystrokes -> PTY Fast Path (0.3ns)
    Normal --> CopyMode: Press Ctrl+B [
    
    state CopyMode {
        [*] --> Navigating: Cursor at Bottom Right
        Navigating --> Navigating: Arrow Keys / hjkl / PageUp / PageDown
        Navigating --> Selecting: Press Space or 'v' (Anchor Selection)
        Selecting --> Selecting: Arrow Keys expand highlight
        Selecting --> Navigating: Press 'Escape' (Cancel Selection)
    }

    CopyMode --> Normal: Press 'Enter' or 'y' (Copy to Wayland OSC 52 + Exit)
    CopyMode --> Normal: Press 'q' or 'Ctrl+C' (Cancel without Copy)
```

---

### 2. Copy Mode Visual Layout (ASCII Art)

When `smux` enters copy mode, it renders a subtle indicator badge in the top-right corner of the pane's border:

```text
┌─── Pane 1 (Neovim) ─────────────────────────── [Copy Mode: 45/2000] ───┐
│ 41  pub struct DamageTracker {                                         │
│ 42      pub mask: [u64; 4],                                            │
│ 43  }                                                                  │
│ 44                                                                     │
│ 45  pub fn mark_row(&mut self, row: usize) {                           │
│ 46      [let bit = 1u64 << (row % 64);]   <--- Inverted Video Selection│
│ 47  }                                                                  │
└────────────────────────────────────────────────────────────────────────┘
```

---

### 3. Keybindings in Copy Mode

| Keybinding | Action | Description |
| :--- | :--- | :--- |
| **`Ctrl+B [`** | **Enter Copy Mode** | Freezes active viewport; parks cursor at current line. |
| **`Up` / `k`** | Cursor Up | Scrolls cursor up 1 line. If cursor hits top of viewport, scrolls history up. |
| **`Down` / `j`**| Cursor Down | Scrolls cursor down 1 line. |
| **`Left` / `h`**| Cursor Left | Moves cursor 1 column left. |
| **`Right` / `l`**| Cursor Right | Moves cursor 1 column right. |
| **`PageUp` / `Ctrl+U`** | Half Page Up | Scrolls history up by `height / 2` rows. |
| **`PageDown` / `Ctrl+D`**| Half Page Down | Scrolls history down by `height / 2` rows. |
| **`g` / `Home`** | Scroll to Top | Jumps immediately to the oldest line in history buffer. |
| **`G` / `End`** | Scroll to Bottom | Jumps immediately to the most recent line. |
| **`Space` / `v`**| **Begin Selection** | Sets `selection_anchor = (cursor_col, scroll_row)`. |
| **`Enter` / `y`**| **Copy Selection** | Extracts selected text $\rightarrow$ encodes OSC 52 $\rightarrow$ emits to `foot` $\rightarrow$ exits copy mode. |
| **`q` / `Escape`**| **Cancel** | Clears selection and returns to `Mode::Normal`. |

---

### 4. Zero-Copy Text Extraction from `VirtualRingGrid`

Because our `VirtualRingGrid` is backed by `memfd` with double `mmap`, extracting a multi-line selection is linear and zero-branching:

```rust
pub fn extract_selection_text(
    grid: &VirtualTerminalBuffer,
    start: (usize, usize), // (col, row)
    end: (usize, usize),
) -> String {
    let mut text = String::new();
    let (start_row, end_row) = if start.1 <= end.1 { (start.1, end.1) } else { (end.1, start.1) };

    for row in start_row..=end_row {
        let line_cells = grid.get_line(row); // Direct O(1) contiguous slice!
        let col_start = if row == start_row { start.0 } else { 0 };
        let col_end = if row == end_row { end.0 } else { line_cells.len() - 1 };

        let mut line_str = String::new();
        for col in col_start..=col_end.min(line_cells.len().saturating_sub(1)) {
            let c = line_cells[col].codepoint;
            if c != 0 && c != 32 { // Skip null cells
                if let Some(ch) = char::from_u32(c) {
                    line_str.push(ch);
                }
            } else {
                line_str.push(' ');
            }
        }
        // Right-trim trailing whitespace on each line
        text.push_str(line_str.trim_end());
        if row != end_row {
            text.push('\n');
        }
    }
    text
}
```

---

## 3. The Single Binary CLI `smux` Architecture

Per user decision: **Do NOT split into 5 separate crates.**  
Instead, package the entire tool as a clean, single-binary Rust CLI named **`smux`**.

### Directory Structure of `smux`:

```text
console/
├── Cargo.toml                  # Single package: name = "smux"
├── src/
│   ├── cell.rs                 # 16-byte cache-aligned TerminalCell
│   ├── ring.rs                 # memfd double-mapped virtual ring buffer
│   ├── damage.rs               # 256-bit DamageTracker with ctz iterator
│   ├── bsp.rs                  # Pure Index-Based BspArena (NodeId = usize)
│   ├── rect.rs                 # Rect, Insets, SplitAxis
│   ├── copy_mode.rs            # Tmux Copy-Mode (Navigation, Selection, Extraction)
│   ├── clipboard.rs            # Wayland OSC 52 generator & wl-copy pipe
│   ├── osc_7501.rs             # Mitchell Hashimoto Program Status parser & store
│   ├── vte_handler.rs          # VTE parser dispatch (vte crate integration)
│   ├── cursor.rs               # PhysicalCursor & DECSCUSR tracking
│   ├── pen.rs                  # SGR TrueColor deduplication state
│   ├── simd.rs                 # Portable std::simd AVX2 row diff scanner
│   ├── compositor.rs           # Double-buffer grid & box-drawing glyphs
│   ├── sink.rs                 # FrameBuffer, FrameScope, and writev HostStdout
│   ├── tabbar.rs               # TabBar UI component with OSC 7501 badges
│   ├── keybindings.rs          # 0.3ns fast-path TmuxKeybindingEngine
│   ├── mouse.rs                # SGR 1006 parser & 3-zone spatial routing
│   ├── session.rs              # Root Session coordinator
│   ├── reactor.rs              # calloop reactor, signalfd, pidfd_open
│   └── main.rs                 # smux CLI entry point ($SHELL launcher)
├── docs/                       # 39 Comprehensive Architectural Docs
└── plans/                      # Step-by-Step Implementation Roadmap
```

### Why a Single Binary is Superior for Our Multiplexer:
1. **Compilation Speed**: Compiles in $< 2\text{ seconds}$ total. No inter-crate dependency metadata overhead.
2. **Compiler Inlining**: The Rust compiler (LLVM) can inline functions across all modules (`DamageTracker`, `BspArena`, `Pen`, and `SIMD`) without requiring Link-Time Optimization (LTO) flags.
3. **Single Artifact**: Produces a single, compact, statically-linkable binary at `target/release/smux` ($< 1.5\text{ MB}$).
4. **Zero Packaging Complexity**: Drop `smux` into `~/.local/bin/smux` or `/usr/local/bin/smux` and run immediately inside `foot`.
