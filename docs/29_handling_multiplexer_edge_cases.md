# Document 29: Handling the 7 Core Multiplexer Edge Cases

> **Focus**: Concrete, zero-trait implementations for the 7 classic terminal multiplexer edge cases: CPR query interception, border-edge wide character clipping, SGR 1006 mouse translation, Mode 1004 focus synthesis, alternate screen scrollback routing, window title virtualization, and Mode 2026 update coalescing.

---

## 1. Overview of the 7 Edge Cases & Handlers

```
┌────────────────────────────────────────────────────────────────────────────────────────┐
│                                   MULTIPLEXER CORE                                     │
├────────────────────────────────────────────────────────────────────────────────────────┤
│                                                                                        │
│  [1. CPR Query (\x1b[6n)]      --> Intercepted in PTY parser; replies (row;col)R to    │
│                                    child PTY with zero host communication.              │
│                                                                                        │
│  [2. Wide Characters & Emoji]  --> col + 2 > pane.width? Pads with ' ' and wraps to     │
│                                    prevent border and neighbor pane corruption.        │
│                                                                                        │
│  [3. SGR 1006 Mouse Tracking]  --> Translates (host_x - pane.x, host_y - pane.y);      │
│                                    intercepts clicks on borders for pane resizing.     │
│                                                                                        │
│  [4. Focus Events (Mode 1004)] --> Synthesizes \x1b[O (FocusOut) and \x1b[I (FocusIn)  │
│                                    on internal pane switch; forwards OS window focus.  │
│                                                                                        │
│  [5. Alt Screen vs Scrollback] --> Alt Screen (\x1b[?1049h)? Mouse wheel sends Up/Down │
│                                    arrows to child PTY; otherwise scrolls history.     │
│                                                                                        │
│  [6. Title Virtualization]     --> OSC 0/2 saved to pane.title; only forwarded to host │
│                                    when pane is active (prevents window flickering).   │
│                                                                                        │
│  [7. Mode 2026 Batching]       --> Consumed locally as dirty batch signal; multiplexer │
│                                    emits its own single outer Mode 2026 to host.       │
│                                                                                        │
└────────────────────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Edge Case 1: Cursor Position Report (`\x1b[6n` / CPR)

### The Problem
Tools like `fzf`, `vim`, `gum`, `starship`, and `fish` query their cursor position at startup:
- Child sends `\x1b[6n` to stdout.
- Child blocks reading `stdin`, expecting: `\x1b[{row};{col}R` (1-based indices).
- **If forwarded to host**: The host terminal replies with the physical screen position (e.g. row 45, col 90). The child app thinks its terminal is huge, resulting in broken text rendering or fatal crashes.

### The Concrete Handler
Intercept `\x1b[6n` inside the pane's input scanner and write the answer **directly back into the child PTY master fd**:

```rust
use std::os::fd::AsFd;

pub fn handle_device_status_report(pane: &Pane) -> nix::Result<()> {
    // Escape positions are 1-based
    let row = pane.viewport.cursor_row + 1;
    let col = pane.viewport.cursor_col + 1;

    let mut response = [0u8; 32];
    let len = format_cpr_response(&mut response, row, col);

    // Write directly into child PTY master (delivered to child stdin)
    nix::unistd::write(&pane.pty_master, &response[..len])?;
    Ok(())
}

#[inline(always)]
fn format_cpr_response(buf: &mut [u8; 32], row: u16, col: u16) -> usize {
    let mut cursor = 0;
    buf[cursor..cursor + 2].copy_from_slice(b"\x1b[");
    cursor += 2;

    cursor += write_u16_to_slice(&mut buf[cursor..], row);
    buf[cursor] = b';';
    cursor += 1;

    cursor += write_u16_to_slice(&mut buf[cursor..], col);
    buf[cursor] = b'R';
    cursor += 1;

    cursor
}

#[inline(always)]
fn write_u16_to_slice(slice: &mut [u8], mut val: u16) -> usize {
    if val == 0 {
        slice[0] = b'0';
        return 1;
    }
    let mut temp = [0u8; 5];
    let mut idx = 5;
    while val > 0 {
        idx -= 1;
        temp[idx] = b'0' + (val % 10) as u8;
        val /= 10;
    }
    let len = 5 - idx;
    slice[..len].copy_from_slice(&temp[idx..]);
    len
}
```

---

## 3. Edge Case 2: Wide Characters & Emojis on Split Borders

### The Problem
Double-width characters (`🦀`, CJK ideographs, Nerd Font icons) occupy 2 columns:
- If a wide character is printed at `col = pane.width - 1` (the last column before a border):
  - Its second half spills into `col = pane.width` (the vertical split line `│` or neighboring pane).
  - Terminal emulators handle boundary overflows inconsistently: some wrap prematurely, displacing the following lines; others clip the glyph into visual corruption.

### The Concrete Handler
When processing characters in the VTE line grid:
1. If `cell.width == 2` and `col + 2 > pane.width`:
   - Store a `CELL_SPACER` (space `' '`) in `col`.
   - Advance cursor to `col = 0, row = row + 1` (or drop the char if auto-wrap is disabled).
2. During composite blitting:
   - Ensure the blit loop never copies past `pane.viewport.x + pane.viewport.width`.

```rust
pub const FLAG_WIDE_CHAR: u8 = 0x01;
pub const FLAG_SPACER: u8 = 0x02;

#[inline(always)]
pub fn put_char(
    buffer: &mut [TerminalCell],
    cols: usize,
    col: &mut usize,
    row: usize,
    codepoint: u32,
    width: u8,
) {
    if width == 2 {
        if *col + 1 >= cols {
            // Does not fit on this row: pad with space and wrap
            let idx = row * cols + *col;
            buffer[idx].codepoint = ' ' as u32;
            buffer[idx].width = 1;
            buffer[idx].flags |= FLAG_SPACER;

            // Soft-wrap to next row (if within bounds)
            *col = 0;
            return;
        }

        // Store primary cell
        let idx = row * cols + *col;
        buffer[idx].codepoint = codepoint;
        buffer[idx].width = 2;
        buffer[idx].flags |= FLAG_WIDE_CHAR;

        // Store trailing continuation spacer cell
        let spacer_idx = idx + 1;
        buffer[spacer_idx].codepoint = ' ' as u32;
        buffer[spacer_idx].width = 0; // 0-width continuation cell
        buffer[spacer_idx].flags |= FLAG_SPACER;

        *col += 2;
    } else {
        let idx = row * cols + *col;
        buffer[idx].codepoint = codepoint;
        buffer[idx].width = 1;
        buffer[idx].flags &= !(FLAG_WIDE_CHAR | FLAG_SPACER);
        *col += 1;
    }
}
```

---

## 4. Edge Case 3: SGR 1006 Mouse Event Translation

### The Problem
Modern TUIs enable SGR 1006 mouse tracking (`\x1b[<btn;col;rowM`).
- The host terminal reports coordinates relative to the **entire terminal window**.
- If the user clicks inside a split pane at `host_x = 95, host_y = 30`, but the pane is located at `x = 80, y = 20`, the child application must receive `col = 16, row = 11`.
- If the click is on a **border**, the multiplexer must initiate pane resizing instead of forwarding the event.

### The Concrete Handler

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
}

#[derive(Debug, Clone, Copy)]
pub struct SgrMouseEvent {
    pub button: u16,
    pub host_x: u16, // 1-based
    pub host_y: u16, // 1-based
    pub action: MouseAction,
}

impl Session {
    pub fn handle_mouse_event(&mut self, ev: SgrMouseEvent) -> io::Result<()> {
        let active_tab = &mut self.tabs[self.active_tab_idx];

        // 1. Check if click landed on a border (for interactive split resizing)
        if self.is_on_border(ev.host_x, ev.host_y) {
            self.handle_border_drag(ev);
            return Ok(());
        }

        // 2. Identify which pane contains the mouse coordinates
        let mut target_pane_id = None;
        for pane in active_tab.panes.values() {
            let px = pane.viewport.x + 1;
            let py = pane.viewport.y + 1;
            let pw = pane.viewport.width;
            let ph = pane.viewport.height;

            if ev.host_x >= px && ev.host_x < px + pw && ev.host_y >= py && ev.host_y < py + ph {
                target_pane_id = Some(pane.id);
                break;
            }
        }

        let Some(pane_id) = target_pane_id else {
            return Ok(());
        };

        // 3. Auto-focus pane if clicking an inactive pane
        if active_tab.active_pane_id != pane_id {
            self.switch_pane_focus(pane_id)?;
        }

        // 4. Translate coordinates and forward to child PTY
        if let Some(pane) = active_tab.panes.get(&pane_id) {
            let child_x = ev.host_x - pane.viewport.x;
            let child_y = ev.host_y - pane.viewport.y;

            let mut buf = [0u8; 32];
            let len = format_sgr_mouse(&mut buf, ev.button, child_x, child_y, ev.action);
            nix::unistd::write(&pane.pty_master, &buf[..len])?;
        }

        Ok(())
    }
}

fn format_sgr_mouse(buf: &mut [u8; 32], btn: u16, x: u16, y: u16, act: MouseAction) -> usize {
    let suffix = match act {
        MouseAction::Press => b'M',
        MouseAction::Release => b'm',
    };
    // \x1b[<{btn};{x};{y}{M/m}
    let s = format!("\x1b[<{btn};{x};{y}{}", suffix as char);
    let bytes = s.as_bytes();
    buf[..bytes.len()].copy_from_slice(bytes);
    bytes.len()
}
```

---

## 5. Edge Case 4: Focus Events (DEC Private Mode 1004)

### The Problem
Neovim uses Mode 1004 to trigger `FocusGained` / `FocusLost` events (`\x1b[I` and `\x1b[O`).
- **External Focus**: When the OS window gains/loses focus, the host terminal sends `\x1b[I` or `\x1b[O`.
- **Internal Focus**: When the user switches between splits (`Ctrl+B o`), the host window never loses focus! Without multiplexer intervention, Neovim never detects that the pane was deactivated.

### The Concrete Handler
Synthesize focus sequences on internal pane transitions:

```rust
impl Session {
    pub fn switch_pane_focus(&mut self, new_pane_id: u32) -> io::Result<()> {
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let old_pane_id = active_tab.active_pane_id;

        if old_pane_id == new_pane_id {
            return Ok(());
        }

        // 1. Send FocusOut (\x1b[O) to old pane
        if let Some(old_pane) = active_tab.panes.get(&old_pane_id) {
            let _ = nix::unistd::write(&old_pane.pty_master, b"\x1b[O");
        }

        // 2. Set new active pane
        active_tab.active_pane_id = new_pane_id;

        // 3. Send FocusIn (\x1b[I) to new pane
        if let Some(new_pane) = active_tab.panes.get(&new_pane_id) {
            let _ = nix::unistd::write(&new_pane.pty_master, b"\x1b[I");
        }

        self.needs_render = true;
        Ok(())
    }

    /// Forward external OS window focus events received on stdin
    pub fn handle_host_focus(&mut self, is_focused: bool) -> io::Result<()> {
        let active_tab = &self.tabs[self.active_tab_idx];
        if let Some(pane) = active_tab.panes.get(&active_tab.active_pane_id) {
            let seq = if is_focused { b"\x1b[I" } else { b"\x1b[O" };
            let _ = nix::unistd::write(&pane.pty_master, seq);
        }
        Ok(())
    }
}
```

---

## 6. Edge Case 5: Alternate Screen vs Scrollback Mouse Wheel

### The Problem
- **Primary Screen (Shell)**: Mouse wheel scrolling should view **multiplexer history** (`scroll_offset += 3`).
- **Alternate Screen (`nvim`, `less`, `htop`)**: Mouse wheel scrolling must **never scroll history**.
  - If mouse tracking is enabled: forward mouse events.
  - If mouse tracking is disabled: translate mouse wheel into **3x Up Arrow (`\x1b[A`) or Down Arrow (`\x1b[B`)** so `less`/`vim` scrolls text smoothly!

### The Concrete Handler

```rust
pub fn handle_mouse_wheel(
    pane: &mut Pane,
    is_wheel_up: bool,
    lines: usize,
) -> io::Result<()> {
    if pane.is_alternate_screen {
        // In Alternate Screen: simulate arrow keys
        let seq = if is_wheel_up { b"\x1b[A" } else { b"\x1b[B" };
        for _ in 0..lines {
            nix::unistd::write(&pane.pty_master, seq)?;
        }
    } else {
        // In Primary Screen: scroll multiplexer history
        if is_wheel_up {
            pane.viewport.scroll_offset += lines;
        } else {
            pane.viewport.scroll_offset = pane.viewport.scroll_offset.saturating_sub(lines);
        }
        // Force full viewport repaint
        pane.viewport.damage.mark_all(pane.viewport.height as usize);
    }
    Ok(())
}
```

---

## 7. Edge Case 6: Terminal Title Virtualization (OSC 0 / OSC 2)

### The Problem
Background jobs emit `\x1b]0;Title\x07`. If allowed to pass to the host terminal, the window title will constantly flicker between active and background processes.

### The Concrete Handler
1. Always parse and update `pane.title = new_title`.
2. Only forward to the host terminal if `pane.id == active_tab.active_pane_id`:

```rust
impl Session {
    pub fn handle_pane_title_change(&mut self, pane_id: u32, new_title: String) -> io::Result<()> {
        let active_tab = &mut self.tabs[self.active_tab_idx];

        if let Some(pane) = active_tab.panes.get_mut(&pane_id) {
            pane.title = new_title;
        }

        // Only emit to host terminal if this is the active pane
        if active_tab.active_pane_id == pane_id {
            let mut buf = FrameBuffer::with_capacity(128);
            buf.write_str("\x1b]0;");
            buf.write_str(&active_tab.panes[&pane_id].title);
            buf.push(0x07); // BEL termination
            self.host_stdout.flush(&buf)?;
        }

        Ok(())
    }
}
```

---

## 8. Edge Case 7: Mode 2026 Batching and Outer Emission

### The Problem
Child apps emit `\x1b[?2026h` and `\x1b[?2026l`. If passed to the host, they interfere with the multiplexer's own Mode 2026 frame wrapper.

### The Concrete Handler
1. Consume child Mode 2026 internally:
   - When child emits `\x1b[?2026h`: set `pane.in_sync_batch = true`. **Suppress frame rendering.**
   - When child emits `\x1b[?2026l`: set `pane.in_sync_batch = false`. Mark `session.needs_render = true`.
2. In `Session::render_frame`:
   - Emit a single, clean outer `\x1b[?2026h` ... `\x1b[?2026l` pair to the host terminal.

---

## 9. Verification & Summary

| Edge Case | Interception Point | Destination | Key Action |
| :--- | :--- | :--- | :--- |
| **CPR (`\x1b[6n`)** | PTY Read Stream | Child PTY Master | Immediate reply with `(row;col)R` (1-based) |
| **Wide Chars / Emoji** | Character Grid Put | Line Buffer | Pad with space and soft-wrap if `col + 2 > width` |
| **SGR 1006 Mouse** | Stdin Event Stream | Child PTY Master / Multiplexer | Border check $\rightarrow$ resize; pane check $\rightarrow$ translate $(x - px, y - py)$ |
| **Mode 1004 Focus** | Stdin / Split Switch | Child PTY Master | Synthesize `\x1b[O` / `\x1b[I` on internal switch |
| **Alt Screen Wheel** | Mouse Wheel Event | Child PTY / Viewport | Alt screen $\rightarrow$ 3x arrow keys; Primary $\rightarrow$ `scroll_offset` |
| **OSC 0/2 Title** | PTY Read Stream | `pane.title` / Host Stdout | Filtered; emitted to host only for active pane |
| **Mode 2026 Nesting** | PTY Read Stream | Multiplexer State | Batch cue; child sequences suppressed from host |
