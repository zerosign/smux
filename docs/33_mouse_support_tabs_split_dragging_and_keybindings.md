# Document 33: Mouse Support — Tabs, Split Dragging, and Keybindings

> **Focus**: Comprehensive mouse architecture for terminal multiplexers—parsing SGR 1006 sequences, tab clicking, interactive split border dragging, pane-relative coordinate virtualization, native text selection, and synchronized keyboard bindings.

---

## 1. High-Level Mouse Routing Architecture

When mouse tracking is enabled on the host terminal (`\x1b[?1000h\x1b[?1002h\x1b[?1006h`), mouse events arrive on `stdin` as SGR 1006 escape sequences:
```text
\x1b[<{button};{col};{row}{M/m}
```

The multiplexer partitions the host screen into **3 distinct spatial zones**:

```
┌─────────────────────────────────────────────────────────────────────────┐
│ ZONE A: TAB BAR (Row 0)                                                 │
│ [1: Main] [2: Logs] [3: Shell] [+]                                      │
├───────────────────────────────────┬─────────────────────────────────────┤
│ ZONE C: PANE 1 (Interior)         │ ZONE B: BORDER                      │ ZONE C: PANE 2 (Interior)         │
│                                   │                                     │                                   │
│ Click inside:                     │ Left-click + drag:                  │ Click inside:                     │
│ 1. Switches focus to Pane 1       │ Interactively resizes               │ 1. Switches focus to Pane 2       │
│ 2. Translates to pane coordinates │ split ratio in real-time            │ 2. Translates to pane coordinates │
│ 3. Forwards to Pane 1 PTY         │ (0 child PTY events)                │ 3. Forwards to Pane 2 PTY         │
│                                   │                                     │                                   │
└───────────────────────────────────┴─────────────────────────────────────┴───────────────────────────────────┘
```

---

## 2. Fast SGR 1006 Mouse Parser

An allocation-free byte parser converting raw stdin sequences into a typed `MouseEvent`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Press(MouseButton),
    Release(MouseButton),
    Drag(MouseButton),
    ScrollUp,
    ScrollDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub col: u16, // 1-based host coordinates
    pub row: u16, // 1-based host coordinates
}

/// Parses an SGR 1006 sequence: \x1b[<{btn};{col};{row}{M/m}
pub fn parse_sgr_mouse(input: &[u8]) -> Option<(MouseEvent, usize)> {
    if input.len() < 7 || !input.starts_with(b"\x1b[<") {
        return None;
    }

    let mut cursor = 3;
    let btn = parse_next_u16(input, &mut cursor)?;
    if cursor >= input.len() || input[cursor] != b';' { return None; }
    cursor += 1;

    let col = parse_next_u16(input, &mut cursor)?;
    if cursor >= input.len() || input[cursor] != b';' { return None; }
    cursor += 1;

    let row = parse_next_u16(input, &mut cursor)?;
    if cursor >= input.len() { return None; }

    let action = input[cursor];
    cursor += 1;

    let kind = match (btn, action) {
        (0, b'M') => MouseKind::Press(MouseButton::Left),
        (1, b'M') => MouseKind::Press(MouseButton::Middle),
        (2, b'M') => MouseKind::Press(MouseButton::Right),
        (32, b'M') => MouseKind::Drag(MouseButton::Left),
        (33, b'M') => MouseKind::Drag(MouseButton::Middle),
        (34, b'M') => MouseKind::Drag(MouseButton::Right),
        (0..=2, b'm') => MouseKind::Release(match btn {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            _ => MouseButton::Right,
        }),
        (64, b'M') => MouseKind::ScrollUp,
        (65, b'M') => MouseKind::ScrollDown,
        _ => return None,
    };

    Some((MouseEvent { kind, col, row }, cursor))
}

fn parse_next_u16(buf: &[u8], cursor: &mut usize) -> Option<u16> {
    let mut val: u16 = 0;
    let start = *cursor;
    while *cursor < buf.len() && buf[*cursor].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add((buf[*cursor] - b'0') as u16)?;
        *cursor += 1;
    }
    if *cursor == start { None } else { Some(val) }
}
```

---

## 3. Zone A: Tab Bar Hit-Testing & Clicking

The tab bar occupies row 0. Each tab spans a horizontal range `[start_col..end_col]`:

```rust
#[derive(Debug, Clone)]
pub struct TabHeader {
    pub tab_id: u32,
    pub start_col: u16, // inclusive
    pub end_col: u16,   // exclusive
}

impl Session {
    pub fn handle_tab_click(&mut self, col: u16) -> bool {
        // Tab bar is on row 1 (1-based)
        for (idx, tab) in self.tabs.iter().enumerate() {
            if col >= tab.header_start && col < tab.header_end {
                if self.active_tab_idx != idx {
                    self.active_tab_idx = idx;
                    self.needs_render = true;
                }
                return true;
            }
        }

        // Check if "+" (new tab button) was clicked
        if col >= self.new_tab_btn_start && col < self.new_tab_btn_end {
            self.create_tab("Shell".to_string());
            self.needs_render = true;
            return true;
        }

        false
    }
}
```

---

## 4. Zone B: Interactive Split Border Dragging

### Drag State Machine
When a user clicks on a split border, the multiplexer captures mouse motion. Moving the mouse interactively resizes the BSP tree split ratio:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    Vertical,   // Left / Right split (moving along X axis)
    Horizontal, // Top / Bottom split (moving along Y axis)
}

#[derive(Debug, Clone, Copy)]
pub struct DragState {
    pub split_node_idx: usize,
    pub axis: SplitAxis,
    pub origin_coord: u16,
    pub total_span: u16,
    pub start_offset: u16,
}
```

### Hit-Testing Split Borders:
```rust
impl Session {
    pub fn hit_test_border(&self, col: u16, row: u16) -> Option<DragState> {
        let active_tab = &self.tabs[self.active_tab_idx];

        for (node_idx, node) in active_tab.bsp_tree.nodes.iter().enumerate() {
            let BspNode::Split { axis, ratio, rect, .. } = node else {
                continue;
            };

            match axis {
                SplitAxis::Vertical => {
                    // Vertical split line at X = rect.x + (rect.width * ratio)
                    let split_col = rect.x + (rect.width as f32 * ratio) as u16;
                    if col == split_col && row >= rect.y && row < rect.y + rect.height {
                        return Some(DragState {
                            split_node_idx: node_idx,
                            axis: SplitAxis::Vertical,
                            origin_coord: col,
                            total_span: rect.width,
                            start_offset: rect.x,
                        });
                    }
                }
                SplitAxis::Horizontal => {
                    // Horizontal split line at Y = rect.y + (rect.height * ratio)
                    let split_row = rect.y + (rect.height as f32 * ratio) as u16;
                    if row == split_row && col >= rect.x && col < rect.x + rect.width {
                        return Some(DragState {
                            split_node_idx: node_idx,
                            axis: SplitAxis::Horizontal,
                            origin_coord: row,
                            total_span: rect.height,
                            start_offset: rect.y,
                        });
                    }
                }
            }
        }
        None
    }
}
```

### Drag Updating:
```rust
impl Session {
    pub fn handle_mouse_drag(&mut self, current_col: u16, current_row: u16) {
        let Some(drag) = self.active_drag else { return; };

        let current_coord = match drag.axis {
            SplitAxis::Vertical => current_col,
            SplitAxis::Horizontal => current_row,
        };

        // Calculate new ratio clamped between 10% and 90%
        let delta = current_coord.saturating_sub(drag.start_offset) as f32;
        let new_ratio = (delta / drag.total_span as f32).clamp(0.10, 0.90);

        let active_tab = &mut self.tabs[self.active_tab_idx];
        if let Some(BspNode::Split { ratio, .. }) = active_tab.bsp_tree.nodes.get_mut(drag.split_node_idx) {
            *ratio = new_ratio;
            // Recompute layout & notify child PTYs via TIOCSWINSZ
            active_tab.recompute_layout(self.screen_cols, self.screen_rows);
            self.needs_render = true;
        }
    }

    pub fn handle_mouse_release(&mut self) {
        self.active_drag = None;
    }
}
```

---

## 5. Zone C: Pane-Relative Coordinate Virtualization

When a mouse event lands inside an application's viewport:
1. **Focus Switching**: If the clicked pane is not active, switch focus to it.
2. **Coordinate Translation**: Convert host screen coordinates to pane-relative coordinates:
   $$\text{child\_col} = \text{host\_col} - \text{pane.viewport.x}$$
   $$\text{child\_row} = \text{host\_row} - \text{pane.viewport.y}$$
3. **PTY Forwarding**: Format translated SGR 1006 packet and write to `pane.pty_master`.

```rust
impl Session {
    pub fn forward_mouse_to_pane(&mut self, pane_id: u32, ev: MouseEvent) -> io::Result<()> {
        let active_tab = &mut self.tabs[self.active_tab_idx];
        let Some(pane) = active_tab.panes.get_mut(&pane_id) else {
            return Ok(());
        };

        // Translate to 1-based pane coordinates
        let child_col = ev.col.saturating_sub(pane.viewport.x).max(1);
        let child_row = ev.row.saturating_sub(pane.viewport.y).max(1);

        if pane.mouse_reporting_enabled {
            let (btn, action_char) = match ev.kind {
                MouseKind::Press(MouseButton::Left) => (0, 'M'),
                MouseKind::Press(MouseButton::Middle) => (1, 'M'),
                MouseKind::Press(MouseButton::Right) => (2, 'M'),
                MouseKind::Drag(MouseButton::Left) => (32, 'M'),
                MouseKind::Drag(MouseButton::Middle) => (33, 'M'),
                MouseKind::Drag(MouseButton::Right) => (34, 'M'),
                MouseKind::Release(_) => (0, 'm'),
                MouseKind::ScrollUp => (64, 'M'),
                MouseKind::ScrollDown => (65, 'M'),
            };

            let seq = format!("\x1b[<{btn};{child_col};{child_row}{action_char}");
            nix::unistd::write(&pane.pty_master, seq.as_bytes())?;
        }

        Ok(())
    }
}
```

---

## 6. Keyboard Bindings Complementing Mouse Actions

Every mouse capability has a fast, keyboard-driven equivalent:

| Action | Mouse Operation | Default Keybinding | Vi-Style Alternative |
| :--- | :--- | :--- | :--- |
| **Switch Active Tab** | Click Tab in Tab Bar | `Alt+1` .. `Alt+9` | `Ctrl+B n` / `Ctrl+B p` |
| **Create New Tab** | Click `[+]` button | `Ctrl+B c` | `Ctrl+B t` |
| **Close Tab** | Click `[x]` button | `Ctrl+B &` | `Ctrl+B w` |
| **Focus Split Pane** | Click inside Pane | `Ctrl+B ArrowKeys` | `Ctrl+B h/j/k/l` |
| **Resize Split Ratio**| Drag Split Border | `Ctrl+B Ctrl+ArrowKeys` | `Ctrl+B Shift+H/J/K/L` |
| **Split Vertically** | — | `Ctrl+B %` | `Ctrl+B v` |
| **Split Horizontally**| — | `Ctrl+B "` | `Ctrl+B s` |
| **Toggle Zoom** | Double-click Border | `Ctrl+B z` | `Ctrl+B m` |

---

## 7. Concrete Verification in `calloop_mux.rs`

Validated in [`playground/bench-all/src/calloop_mux.rs`](file:///home/zerosign/Repositories/devtool/console/playground/bench-all/src/calloop_mux.rs):
- Unit test verifying SGR 1006 parser (`Press`, `Drag`, `Release`, `ScrollUp`).
- Unit test verifying tab click hit-testing.
- Unit test verifying border hit-testing and drag ratio adjustment.
- Unit test verifying child PTY coordinate subtraction.
