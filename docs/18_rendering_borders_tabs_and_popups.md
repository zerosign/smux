# Rendering Split Borders, Tab Bars, and Floating Selector Popups

This document details the exact algorithms and data structures for rendering **horizontal and vertical split borders**, **top or bottom tab bars**, and **modal selector popups** (similar to tmux's `display-menu` and `choose-tree`).

---

## 1. Algorithmic Split Border Rendering: The 4-Bit Bitmask

When drawing split boundaries between panes, a common trap is writing dozens of tangled `if-else` branches to determine whether a border cell should be a line (`│`, `─`), a corner (`┌`, `┐`, `└`, `┘`), a tee (`┬`, `┴`, `├`, `┤`), or a cross (`┼`).

The optimal mathematical solution is the **4-Bit Directional Bitmask**:

```
Bit 0 (1): Connects UP    ▲
Bit 1 (2): Connects RIGHT ►
Bit 2 (4): Connects DOWN  ▼
Bit 3 (8): Connects LEFT  ◄
```

```mermaid
flowchart TD
    subgraph BITMASK["4-Bit Directional Encoding"]
        U["Bit 0: UP (1)"]
        R["Bit 1: RIGHT (2)"]
        D["Bit 2: DOWN (4)"]
        L["Bit 3: LEFT (8)"]
    end

    subgraph TABLE["O(1) Direct Lookup Table: BOX_CHARS[mask]"]
        M1["Mask 0b0101 (UP + DOWN = 5) ---> '│' (U+2502)"]
        M2["Mask 0b1010 (LEFT + RIGHT = 10) -> '─' (U+2500)"]
        M3["Mask 0b0110 (DOWN + RIGHT = 6) --> '┌' (U+250C)"]
        M4["Mask 0b1100 (DOWN + LEFT = 12) --> '┐' (U+2510)"]
        M5["Mask 0b0011 (UP + RIGHT = 3) ----> '└' (U+2514)"]
        M6["Mask 0b1001 (UP + LEFT = 9) -----> '┘' (U+2518)"]
        M7["Mask 0b1110 (L + D + R = 14) -----> '┬' (U+252C)"]
        M8["Mask 0b1011 (L + U + R = 11) -----> '┴' (U+2534)"]
        M9["Mask 0b0111 (U + D + R = 7) ------> '├' (U+251C)"]
        M10["Mask 0b1101 (L + U + D = 13) ----> '┤' (U+2524)"]
        M11["Mask 0b1111 (L + U + D + R = 15) -> '┼' (U+253C)"]
    end

    BITMASK --> TABLE
```

---

### Rust Implementation of Border Junction Lookup:
```rust
/// Single-width Unicode Box Drawing Characters mapped directly by 4-bit mask
pub const BOX_CHARS: [char; 16] = [
    ' ',  // 0000: isolated
    '╵',  // 0001: up only
    '╶',  // 0010: right only
    '└',  // 0011: up + right
    '╷',  // 0100: down only
    '│',  // 0101: up + down (vertical line)
    '┌',  // 0110: down + right (top-left corner)
    '├',  // 0111: up + down + right (left tee)
    '╴',  // 1000: left only
    '┘',  // 1001: up + left (bottom-right corner)
    '─',  // 1010: left + right (horizontal line)
    '┴',  // 1011: up + left + right (bottom tee)
    '┐',  // 1100: down + left (top-right corner)
    '┤',  // 1101: up + down + left (right tee)
    '┬',  // 1110: down + left + right (top tee)
    '┼',  // 1111: up + down + left + right (cross intersection)
];

/// O(1) Border character resolution during composition pass
#[inline(always)]
pub fn resolve_border_cell(up: bool, right: bool, down: bool, left: bool) -> char {
    let mask = (up as usize) | ((right as usize) << 1) | ((down as usize) << 2) | ((left as usize) << 3);
    BOX_CHARS[mask]
}
```

### Why This Is Lightning-Fast in `foot`:
In `foot`, the source file `foot/box-drawing.c` recognizes `U+2500` through `U+257F` and draws the vector lines directly via pixman without ever calling FreeType, HarfBuzz, or rasterizing font glyphs. It renders in **single-digit nanoseconds** per cell.

---

## 2. Tab Bar Architecture (Top or Bottom)

A tab bar requires no complex window manager protocol. It is simply **one reserved row** in the screen buffer.

```
Top Tab Bar Mode:
Row 0:  [ 1: nvim* ] [ 2: btop ] [ 3: git ]                         [ 09:30 ]
Row 1+: ┌───────────────────────────┬───────────────────────────────────────┐
        │ Active Tab Panes...       │                                       │
```

```mermaid
flowchart TD
    subgraph TAB_LAYOUT["Tab Bar Layout Bounding Box Split"]
        SCREEN["Total Screen (Width: 160, Height: 50)"]
        
        SCREEN --> TAB_ROW["Row 0: Tab Bar Header (Height: 1)"]
        SCREEN --> BSP_AREA["Rows 1..49: Active Tab BSP Tree (Height: 49)"]
        
        TAB_ROW --> T1["Tab 1: 'nvim*' (Active) -> Inverse Color"]
        TAB_ROW --> T2["Tab 2: 'btop' -> Dimmed Color"]
        TAB_ROW --> T3["Tab 3: 'zsh'  -> Dimmed Color"]
        
        BSP_AREA --> PANE1["Pane 1 (Left Split)"]
        BSP_AREA --> PANE2["Pane 2 (Right Split)"]
    end
```

### Layout Offset Math in Rust:
```rust
pub enum TabPosition {
    Top,
    Bottom,
    Hidden,
}

impl Multiplexer {
    pub fn recompute_layout(&mut self) {
        let (bsp_y, bsp_height) = match self.tab_position {
            TabPosition::Top => (1, self.screen_rows.saturating_sub(1)),
            TabPosition::Bottom => (0, self.screen_rows.saturating_sub(1)),
            TabPosition::Hidden => (0, self.screen_rows),
        };

        // Pass offset bounding box directly into active tab's BSP root!
        let active_tab = &mut self.tabs[self.active_tab];
        active_tab.layout.compute_geometry(
            active_tab.layout.root_index,
            0,
            bsp_y,
            self.screen_cols,
            bsp_height,
        );
    }
}
```

---

## 3. Modal Selector Popup Architecture (`choose-tree` / `display-menu`)

In tmux, selector menus (`display-menu`) and session choosers (`choose-tree`) are implemented using complex internal sub-windows.
In our **Double-Buffer architecture**, a modal popup is **trivially simple** and requires zero extra window infrastructure.

### The Mechanism: Layered Composition
```
Stage 1: Render Active Tab Viewports & Borders into back_buffer
Stage 2: IF Popup Active -> Stamp Popup Box & Menu Items directly on top of back_buffer
Stage 3: SIMD Diff back_buffer vs front_buffer -> Emit differences to STDOUT
```

```mermaid
flowchart TD
    subgraph COMPOSITION["Layered Screen Composition"]
        direction TB
        L1["Layer 1: Panes Viewports (Neovim & btop)"]
        L2["Layer 2: Split Borders (│, ─, ┼)"]
        L3["Layer 3: Top Tab Bar (Row 0)"]
        POPUP["Layer 4: Modal Selector Popup (Overwrites Center Sub-Rectangle)"]

        L1 --> L2 --> L3 --> POPUP
        POPUP --> BACK_BUFFER["Unified back_buffer[128][256]"]
    end

    subgraph DIFF["SIMD Diff & Flush"]
        BACK_BUFFER --> SIMD["AVX2 / std::simd Diff"]
        SIMD --> OUT["Host Terminal (foot)"]
    end
```

---

### Rust Implementation of Floating Selector Popup:
```rust
pub struct MenuItem {
    pub key: char,        // Shortcut key (e.g. 'h', 'v', 'c')
    pub label: &'static str,
}

pub struct SelectorPopup {
    pub title: &'static str,
    pub items: &'static [MenuItem],
    pub selected_index: usize,
    pub width: u16,
    pub height: u16,
}

impl Multiplexer {
    pub fn draw_popup(&mut self, popup: &SelectorPopup) {
        // 1. Center the popup window on screen
        let start_x = (self.screen_cols.saturating_sub(popup.width)) / 2;
        let start_y = (self.screen_rows.saturating_sub(popup.height)) / 2;
        let end_x = start_x + popup.width;
        let end_y = start_y + popup.height;

        // 2. Draw border box with rounded corners
        for y in start_y..end_y {
            for x in start_x..end_x {
                let mut cell = TerminalCell::default();
                cell.bg_color = 0x00282830; // Dark slate popup background
                cell.fg_color = 0x00E0E0E0;

                if y == start_y && x == start_x {
                    cell.codepoint = '╭' as u32; // Rounded top-left
                } else if y == start_y && x == end_x - 1 {
                    cell.codepoint = '╮' as u32; // Rounded top-right
                } else if y == end_y - 1 && x == start_x {
                    cell.codepoint = '╰' as u32; // Rounded bottom-left
                } else if y == end_y - 1 && x == end_x - 1 {
                    cell.codepoint = '╯' as u32; // Rounded bottom-right
                } else if y == start_y || y == end_y - 1 {
                    cell.codepoint = '─' as u32; // Horizontal line
                } else if x == start_x || x == end_x - 1 {
                    cell.codepoint = '│' as u32; // Vertical line
                } else {
                    cell.codepoint = ' ' as u32; // Popup interior clear
                }

                self.back_buffer[y as usize][x as usize] = cell;
            }
        }

        // 3. Draw Menu Items
        for (i, item) in popup.items.iter().enumerate() {
            let row = start_y + 2 + i as u16;
            if row >= end_y - 1 { break; }

            let is_selected = i == popup.selected_index;
            let line_text = format!(
                " {} [{}] {} ",
                if is_selected { ">" } else { " " },
                item.key,
                item.label
            );

            for (col_idx, ch) in line_text.chars().enumerate() {
                let col = start_x + 2 + col_idx as u16;
                if col < end_x - 1 {
                    let cell = &mut self.back_buffer[row as usize][col as usize];
                    cell.codepoint = ch as u32;
                    if is_selected {
                        cell.bg_color = 0x00505070; // Highlight selection
                        cell.fg_color = 0x00FFFFFF;
                        cell.attr |= 1; // Bold
                    }
                }
            }
        }

        // Mark the covered rows as dirty so diff engine catches the popup!
        for y in start_y..end_y {
            self.global_dirty[y as usize >> 6] |= 1u64 << (y as usize & 63);
        }
    }
}
```

---

## 4. Key Advantages of This Architecture

1. **Zero-Flicker Dismissal**:
   When the user presses `Esc` or makes a selection:
   - Simply set `self.active_popup = None`.
   - The next 120 Hz render tick re-composes the underlying pane cells into `back_buffer`.
   - The SIMD diff engine compares the restored text against the popup in `front_buffer`, and atomically overwrites only the cells where the popup was.
   - **Result**: Immediate, seamless dismissal with **zero screen flicker** and **zero custom damage repair logic**.
2. **Key Routing**:
   - While a popup is active, incoming keystrokes from `STDIN` are captured by the popup handler (`j`/`k` to navigate, `Enter` to select, `Esc` to cancel) rather than forwarding to the child PTY.
