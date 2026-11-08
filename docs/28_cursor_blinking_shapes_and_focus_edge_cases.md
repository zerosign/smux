# Document 28: Cursor Blinking, Shapes (DECSCUSR), Mode 12, and Focus Edge Cases

> **Focus**: Resolving the critical edge cases of blinking cursors in terminal multiplexers—including inactive pane isolation, the Mode 2026 blink-timer freeze bug, the 0.00% CPU quiescence constraint, DECSCUSR vs DEC Mode 12 interactions, and safe terminal shutdown restoration.

---

## 1. The Anatomy of Cursor Blinking in Terminal Emulators

Terminal emulators (such as `foot`, `xterm`, `alacritty`, `kitty`) control cursor shape and blinking via two distinct escape sequence protocols:

### 1. `DECSCUSR` (DEC Set Cursor Style: `CSI Ps SP q`)
| Parameter ($P_s$) | Shape | Blinking State |
| :---: | :---: | :---: |
| `0` | Default | Terminal user preference (e.g. `foot.ini`) |
| `1` | Block | **Blinking** |
| `2` | Block | **Steady** |
| `3` | Underline | **Blinking** |
| `4` | Underline | **Steady** |
| `5` | Bar / Beam | **Blinking** |
| `6` | Bar / Beam | **Steady** |

*Key Pattern*: Odd numbers ($1, 3, 5$) are **Blinking**; Even numbers ($2, 4, 6$) are **Steady**.

### 2. DEC Private Mode 12 (ATT610 / `CSI ? 12 h` / `CSI ? 12 l`)
- `CSI ? 12 h`: Start cursor blinking (overrides steady shapes).
- `CSI ? 12 l`: Stop cursor blinking (overrides blinking shapes).

### 3. DECTCEM (`CSI ? 25 h` / `CSI ? 25 l`)
- `CSI ? 25 h`: Make cursor visible.
- `CSI ? 25 l`: Make cursor invisible (hidden).

---

## 2. The 6 Critical Multiplexer Edge Cases

```
┌────────────────────────────────────────────────────────────────────────┐
│                        HOST TERMINAL (e.g. foot)                       │
│  - Exactly ONE physical hardware cursor                                │
│  - Internal blink timer (e.g. 500ms timerfd)                           │
│  - Rearms timer to "CURSOR_BLINK_ON" on every keystroke / ?25h toggle  │
└───────────────────────────────────┬────────────────────────────────────┘
                                    │ drives active pane cursor only
                                    ▼
┌────────────────────────────────────────────────────────────────────────┐
│                              SESSION                                   │
│                                                                        │
│  ┌──────────────────────────────┐    ┌──────────────────────────────┐  │
│  │     ACTIVE PANE (Focused)    │    │   INACTIVE PANE (Unfocused)  │  │
│  │                              │    │                              │  │
│  │  - Neovim in Insert Mode     │    │  - Compiler log streaming    │  │
│  │  - Requested: DECSCUSR 5     │    │  - Emitted: DECSCUSR 1       │  │
│  │    (Blinking Bar)            │    │    (Blinking Block)          │  │
│  │  - Hardware host cursor      │    │  - ISOLATED: Never sent to   │  │
│  │    is placed here            │    │    host terminal!            │  │
│  │                              │    │  - Drawn as STEADY hollow    │  │
│  │                              │    │    box (▯) with 0 CPU timers!│  │
│  └──────────────────────────────┘    └──────────────────────────────┘  │
└────────────────────────────────────────────────────────────────────────┘
```

---

### Edge Case 1: Inactive Pane Isolation
- **The Bug**: An inactive pane running `git log`, a build script, or background `neovim` emits `\x1b[1 q` (blinking block) while the user is actively typing in another pane with a steady bar (`\x1b[6 q`). If escape sequences are passed through or improperly scoped, the user's cursor abruptly mutates while typing.
- **The Rule**: `DECSCUSR`, Mode 12, and Mode 25 sequences from child PTYs **must never be forwarded directly to the host terminal**.
- **The Resolution**: Store cursor configuration locally inside `pane.cursor_style`. Only the **active pane** projects its cursor shape and blink state onto the host terminal's physical cursor.

---

### Edge Case 2: The 0.00% CPU Quiescence Trap (Software Blinking)
- **The Trap**: If an inactive pane has a cursor, how should it render?
  - If a multiplexer tries to make inactive cursors blink using software timers (waking up every 500ms to invert the cell), the multiplexer **destroys idle CPU quiescence**.
  - A 2 Hz wakeup timer forces Linux cgroup v2 to record continuous CPU activity, keeps the CPU in higher C-states (preventing package C6/C7 sleep), and drains laptop battery.
- **The Resolution**:
  - **Inactive pane cursors NEVER blink.**
  - Inactive cursors are rendered as a **steady hollow box** (`▯` / `U+25AF`) or dimmed cell in the composite character grid.
  - Only the active pane's cursor blinks, and it blinks **in hardware** inside the host terminal emulator (`foot`) with **strictly 0 multiplexer CPU wakeups**.

---

### Edge Case 3: Mode 2026 & The Blink-Timer Reset Bug (The "Frozen Steady" Cursor)
- **The Bug in Host Terminals**:
  In `foot/terminal.c`:
  ```c
  /* Prevent blinking while typing */
  if (term->cursor_blink.fd >= 0) {
      term->cursor_blink.state = CURSOR_BLINK_ON;
      cursor_blink_rearm_timer(term);
  }
  ```
  Terminal emulators deliberately reset their blink timer to the visible phase whenever cursor visibility (`\x1b[?25l` / `\x1b[?25h`) is toggled or when characters are output.
  - If a multiplexer hides the cursor at `begin_frame` (`\x1b[?25l`) and restores it at `end_frame` (`\x1b[?25h`) on **every single frame** (e.g. 60 Hz rendering while compiling or streaming):
  - The host terminal's blink timer is repeatedly re-armed before the 500ms timer can ever expire!
  - **Result: The cursor NEVER blinks!** It stays permanently frozen in the steady ON state!
- **The Resolution**:
  1. Under Synchronous Update Mode 2026 (`\x1b[?2026h` ... `\x1b[?2026l`), modern terminal emulators already buffer and render updates atomically. Toggling `\x1b[?25l` on every frame is completely redundant.
  2. Cache physical cursor visibility in `PhysicalCursor`: only emit `\x1b[?25l` if the child application explicitly requested hiding the cursor (`DECTCEM`), or when jumping across non-adjacent rows if Mode 2026 is unsupported.

---

### Edge Case 4: The Interaction Between `DECSCUSR` and DEC Mode 12
- What happens if an application emits:
  1. `DECSCUSR 2` (steady block)
  2. `CSI ? 12 h` (enable blinking)
  In `foot/csi.c`:
  ```c
  bool enable = term->cursor_blink.decset || term->cursor_blink.deccsusr;
  ```
  `Mode 12` (`decset`) and `DECSCUSR` (`deccsusr`) are OR-ed together!
- **The Resolution**: Each `Pane` tracks both components independently:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum CursorShape {
      Default = 0,
      Block = 1,
      Underline = 2,
      Bar = 3,
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub struct CursorStyle {
      pub shape: CursorShape,
      pub deccsusr_blink: bool,
      pub mode12_blink: bool,
      pub visible: bool,
  }

  impl CursorStyle {
      pub fn is_blinking(&self) -> bool {
          self.deccsusr_blink || self.mode12_blink
      }

      /// Converts current shape + blink state to the standard DECSCUSR Ps code (1..6)
      pub fn decscusr_param(&self) -> u16 {
          match (self.shape, self.is_blinking()) {
              (CursorShape::Block, true) => 1,
              (CursorShape::Block, false) => 2,
              (CursorShape::Underline, true) => 3,
              (CursorShape::Underline, false) => 4,
              (CursorShape::Bar, true) => 5,
              (CursorShape::Bar, false) => 6,
              (CursorShape::Default, true) => 1,
              (CursorShape::Default, false) => 0,
          }
      }
  }
  ```

---

### Edge Case 5: Focus Switching Synchronization
- When the user switches focus from Pane 1 (Neovim with blinking bar `\x1b[5 q`) to Pane 2 (Bash with steady block `\x1b[2 q`):
  - The multiplexer must compare the active pane's `decscusr_param()` with `physical_cursor.current_param`.
  - If they differ, emit `\x1b[{param} q` inside the atomic frame.
  - The previously active pane's cursor is automatically blitted as a steady hollow box `▯`.

---

### Edge Case 6: Safe Terminal Restoration on Shutdown or Crash
- If a child process crashes or the multiplexer terminates while the physical cursor is in an unusual state (e.g. blinking bar `\x1b[5 q` or invisible `\x1b[?25l`):
  - The user returns to their outer shell with a permanently broken, invisible, or blinking beam cursor.
- **The Resolution**:
  - `Session` implements `Drop` and registers `signalfd` termination hooks (`SIGINT`, `SIGTERM`, `SIGHUP`).
  - On exit, it unconditionally emits:
    ```text
    \x1b[0 q\x1b[?12l\x1b[?25h
    ```
    - `\x1b[0 q`: Reset cursor shape and blink to terminal user default.
    - `\x1b[?12l`: Force disable software blinking override.
    - `\x1b[?25h`: Ensure cursor is visible.

---

## 3. Concrete Code Implementation

Implemented in [`playground/bench-all/src/calloop_mux.rs`](file:///home/zerosign/Repositories/devtool/console/playground/bench-all/src/calloop_mux.rs):

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Default = 0,
    Block = 1,
    Underline = 2,
    Bar = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorStyle {
    pub shape: CursorShape,
    pub deccsusr_blink: bool,
    pub mode12_blink: bool,
    pub visible: bool,
}

impl CursorStyle {
    pub const DEFAULT: Self = Self {
        shape: CursorShape::Default,
        deccsusr_blink: false,
        mode12_blink: false,
        visible: true,
    };

    #[inline]
    pub fn is_blinking(&self) -> bool {
        self.deccsusr_blink || self.mode12_blink
    }

    #[inline]
    pub fn decscusr_code(&self) -> u16 {
        match (self.shape, self.is_blinking()) {
            (CursorShape::Block, true) => 1,
            (CursorShape::Block, false) => 2,
            (CursorShape::Underline, true) => 3,
            (CursorShape::Underline, false) => 4,
            (CursorShape::Bar, true) => 5,
            (CursorShape::Bar, false) => 6,
            (CursorShape::Default, true) => 1,
            (CursorShape::Default, false) => 0,
        }
    }
}
```

### Physical Cursor Synchronization:
```rust
impl PhysicalCursor {
    /// Synchronize the host terminal's physical cursor with the target style
    pub fn sync_style(&mut self, target: CursorStyle, buf: &mut FrameBuffer) {
        let target_code = target.decscusr_code();
        if self.style_code != target_code {
            self.style_code = target_code;
            buf.write_str("\x1b[");
            buf.write_u16(target_code);
            buf.write_str(" q");
        }

        self.set_visible(target.visible, buf);
    }
}
```

---

## 4. Empirical Summary

| Edge Case | Naive Pass-Through Multiplexer | Our Data-First Architecture |
| :--- | :--- | :--- |
| **Inactive Pane Escape Leak** | Inactive pane mutates active cursor shape | Strictly isolated in `Pane.cursor_style` |
| **Inactive Pane Blinking** | Wakes CPU at 2 Hz, burning idle battery | Rendered as steady hollow box `▯` (**0.00% CPU**) |
| **Mode 2026 Blink Freeze** | `?25l`/`?25h` re-arms host timer every frame (frozen cursor) | Mode 2026 atomic updates without redundant visibility toggling |
| **DECSCUSR + Mode 12 Mix** | Conflicting state overrides | Composite `enable = deccsusr || mode12` |
| **Focus Switch Sync** | Cursor left in previous pane's shape | Delta-synchronized via `sync_style()` |
| **Multiplexer Exit** | Cursor left as invisible or blinking beam | Clean reset via `\x1b[0 q\x1b[?12l\x1b[?25h` on Drop |
