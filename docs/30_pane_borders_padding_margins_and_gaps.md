# Document 30: Pane Borders, Padding, Margins, and Gaps

> **Focus**: Designing clean, flexible layout geometry for borders, inner padding, outer margins, and i3/hyprland-style gaps between terminal panes—calculating PTY dimensions, TIOCSWINSZ propagation, and rendering directional box glyphs.

---

## 1. Why Multiplexers Need First-Class Padding and Margins

In traditional `tmux`:
- Borders are rigidly **1 column** wide (`│`) and directly touch the character cells of adjacent panes.
- There is **zero padding**: text in the left pane is right up against the vertical border line `│`, creating visual crowding and making code harder to read.
- There is no support for **margins or gaps** (like i3-gaps or Hyprland), which many modern terminal users desire for clean, distinct window splits.

In our Data-First architecture, we treat **borders, padding, and margins** as first-class geometric insets:

```
┌─────────────────────────────────────────────────────────────────────────┐
│ Host Screen Boundary / Outer Margin                                     │
│  ┌───────────────────────────┬───┬───────────────────────────┐          │
│  │ Pane 1 Outer Bounding Box │   │ Pane 2 Outer Bounding Box │          │
│  │  ┌─────────────────────┐  │   │  ┌─────────────────────┐  │          │
│  │  │ Padding (Top/Left)  │  │ B │  │ Padding (Top/Left)  │  │          │
│  │  │  ┌───────────────┐  │  │ O │  │  ┌───────────────┐  │  │          │
│  │  │  │ PTY Content   │  │  │ R │  │  │ PTY Content   │  │  │          │
│  │  │  │ Area          │  │  │ D │  │  │ Area          │  │  │          │
│  │  │  │ (Cols x Rows) │  │  │ E │  │  │ (Cols x Rows) │  │  │          │
│  │  │  └───────────────┘  │  │ R │  │  └───────────────┘  │  │          │
│  │  │ Padding (Bot/Right) │  │   │  │ Padding (Bot/Right) │  │          │
│  │  └─────────────────────┘  │   │  └─────────────────────┘  │          │
│  └───────────────────────────┴───┴───────────────────────────┘          │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## 2. Geometric Definitions: Outer Box vs Inner Content

Every split node in the layout owns a total bounding rectangle:
$$\text{Outer Rect} = (X_{\text{outer}}, Y_{\text{outer}}, W_{\text{outer}}, H_{\text{outer}})$$

From this outer box, we derive the actual **PTY visible content area**:

### The 4 Geometric Layers:
1. **Outer Margin (`margin: Insets`)**:
   Spacing between the window edge or adjacent splits and the pane's frame.
2. **Border (`border_type: BorderType`)**:
   The border separator line (0 columns if `BorderType::None`, 1 column/row if single/double/rounded).
3. **Inner Padding (`padding: Insets`)**:
   Breathing space inside the border before terminal text begins (e.g. 1 blank space on the left and right).
4. **PTY Content Area (`viewport: Viewport`)**:
   The character grid exposed to the child shell/app (`Cols \times Rows`).

### Mathematical Invariants:
$$\text{Content Width} = W_{\text{outer}} - (\text{margin.left} + \text{margin.right}) - \text{border\_width} - (\text{padding.left} + \text{padding.right})$$
$$\text{Content Height} = H_{\text{outer}} - (\text{margin.top} + \text{margin.bottom}) - \text{border\_height} - (\text{padding.top} + \text{padding.bottom})$$

$$X_{\text{content}} = X_{\text{outer}} + \text{margin.left} + \text{border\_left} + \text{padding.left}$$
$$Y_{\text{content}} = Y_{\text{outer}} + \text{margin.top} + \text{border\_top} + \text{padding.top}$$

---

## 3. Concrete Rust Data Structures

```rust
/// Inset dimensions in character cells
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Insets {
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
}

impl Insets {
    pub const ZERO: Self = Self { top: 0, bottom: 0, left: 0, right: 0 };

    pub const fn uniform(val: u16) -> Self {
        Self { top: val, bottom: val, left: val, right: val }
    }

    pub const fn horizontal_vertical(horizontal: u16, vertical: u16) -> Self {
        Self { top: vertical, bottom: vertical, left: horizontal, right: horizontal }
    }

    #[inline(always)]
    pub fn horizontal(&self) -> u16 {
        self.left + self.right
    }

    #[inline(always)]
    pub fn vertical(&self) -> u16 {
        self.top + self.bottom
    }
}

/// Border styling options
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderType {
    /// No border line (pure gap spacing)
    None,
    /// Standard single line: │ ─ ┼ ┌ ┐ └ ┘
    Single,
    /// Rounded line: │ ─ ┼ ╭ ╮ ╰ ╯
    Rounded,
    /// Heavy / bold line: ┃ ━ ╋ ┏ ┓ ┗ ┛
    Heavy,
    /// Double line: ║ ═ ╬ ╔ ╗ ╚ ╝
    Double,
    /// ASCII fallback: | - + + + + +
    Ascii,
}

/// Border & split visual theme
#[derive(Debug, Clone, Copy)]
pub struct FrameStyle {
    pub border_type: BorderType,
    pub padding: Insets,
    pub margin: Insets,
    pub active_border_fg: u32,
    pub inactive_border_fg: u32,
    pub bg_color: u32,
}

impl Default for FrameStyle {
    fn default() -> Self {
        Self {
            border_type: BorderType::Rounded,
            padding: Insets { top: 0, bottom: 0, left: 1, right: 1 }, // 1 space padding left/right
            margin: Insets::ZERO,
            active_border_fg: 0x00A6E3A1,   // Highlighted green (e.g. Catppuccin)
            inactive_border_fg: 0x006C7086, // Dim overlay gray
            bg_color: 0x001E1E2E,
        }
    }
}
```

---

## 4. Popular Layout Presets

With `FrameStyle`, users can easily toggle between 4 distinct visual aesthetics:

### Preset A: Modern Clean (Rounded + 1-Space Padding) — *Default*
```text
╭────── Pane 1 ──────╮ ╭────── Pane 2 ──────╮
│  $ cargo build     │ │  $ git status      │
│  Compiling...      │ │  On branch main    │
╰────────────────────╯ ╰────────────────────╯
```
- `border_type: BorderType::Rounded`
- `padding: Insets { top: 0, bottom: 0, left: 1, right: 1 }`
- Text has 1 character of breathing space from the vertical line.

### Preset B: Classic tmux (Single Line, Zero Padding)
```text
$ cargo build        │$ git status
Compiling...         │On branch main
```
- `border_type: BorderType::Single`
- `padding: Insets::ZERO`
- `margin: Insets::ZERO`
- Maximize screen real estate.

### Preset C: Window Manager Gaps (No Border Line, 1-Column Gap)
```text
$ cargo build          $ git status
Compiling...           On branch main
```
- `border_type: BorderType::None`
- `margin: Insets { top: 0, bottom: 0, left: 1, right: 1 }`
- Pure gaps separating splits, exactly like i3-gaps or Hyprland.

---

## 5. PTY Resizing & `TIOCSWINSZ` Notification

When padding or borders are applied, the child process (`nvim`, `htop`, `bash`) **must only know about the interior content dimensions**.

If the PTY size is miscalculated (e.g. telling Neovim the outer width instead of the padded width), Neovim will write characters into the border or margin region!

```rust
pub fn update_pane_geometry(
    pane: &mut Pane,
    outer_x: u16,
    outer_y: u16,
    outer_w: u16,
    outer_h: u16,
    style: &FrameStyle,
) -> nix::Result<()> {
    // 1. Calculate border consumption
    let border_w = if style.border_type != BorderType::None { 1 } else { 0 };
    let border_h = if style.border_type != BorderType::None { 1 } else { 0 };

    // 2. Subtract margins, borders, and padding
    let content_w = outer_w
        .saturating_sub(style.margin.horizontal())
        .saturating_sub(border_w)
        .saturating_sub(style.padding.horizontal())
        .max(1);

    let content_h = outer_h
        .saturating_sub(style.margin.vertical())
        .saturating_sub(border_h)
        .saturating_sub(style.padding.vertical())
        .max(1);

    let content_x = outer_x + style.margin.left + style.padding.left;
    let content_y = outer_y + style.margin.top + style.padding.top;

    // 3. Update Viewport
    pane.viewport.x = content_x;
    pane.viewport.y = content_y;
    pane.viewport.width = content_w;
    pane.viewport.height = content_h;

    // 4. Notify child process via TIOCSWINSZ ioctl if dimensions changed
    let ws = libc::winsize {
        ws_row: content_h,
        ws_col: content_w,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    unsafe {
        if libc::ioctl(pane.pty_master.as_raw_fd(), libc::TIOCSWINSZ, &ws) < 0 {
            return Err(nix::errno::Errno::last());
        }
    }

    Ok(())
}
```

---

## 6. Rendering Borders and Padding in the Compositor

During frame composition, the multiplexer renders the 3 layers:

1. **PTY Content**: Blit cells from `pane.buffer` into `(viewport.x..viewport.x + viewport.width)`.
2. **Padding Cells**: Fill `(viewport.x - padding.left .. viewport.x)` with blank cells `' '` using the pane's background color.
3. **Border Cells**: Draw the directional box glyphs:

```rust
pub fn render_pane_frame(
    compositor: &mut Compositor,
    outer_x: usize,
    outer_y: usize,
    outer_w: usize,
    outer_h: usize,
    is_active: bool,
    style: &FrameStyle,
) {
    if style.border_type == BorderType::None {
        return;
    }

    let fg = if is_active { style.active_border_fg } else { style.inactive_border_fg };
    let (v_char, h_char, tl, tr, bl, br) = get_box_glyphs(style.border_type);

    let x_end = outer_x + outer_w - 1;
    let y_end = outer_y + outer_h - 1;

    // Top & Bottom horizontal lines
    for x in (outer_x + 1)..x_end {
        set_border_cell(compositor, x, outer_y, h_char, fg, style.bg_color);
        set_border_cell(compositor, x, y_end, h_char, fg, style.bg_color);
    }

    // Left & Right vertical lines
    for y in (outer_y + 1)..y_end {
        set_border_cell(compositor, outer_x, y, v_char, fg, style.bg_color);
        set_border_cell(compositor, x_end, y, v_char, fg, style.bg_color);
    }

    // Four corners
    set_border_cell(compositor, outer_x, outer_y, tl, fg, style.bg_color);
    set_border_cell(compositor, x_end, outer_y, tr, fg, style.bg_color);
    set_border_cell(compositor, outer_x, y_end, bl, fg, style.bg_color);
    set_border_cell(compositor, x_end, y_end, br, fg, style.bg_color);
}

#[inline(always)]
fn set_border_cell(comp: &mut Compositor, x: usize, y: usize, ch: char, fg: u32, bg: u32) {
    if x < comp.cols && y < comp.rows {
        let idx = y * comp.cols + x;
        comp.front[idx].codepoint = ch as u32;
        comp.front[idx].width = 1;
        comp.front[idx].fg_color = fg;
        comp.front[idx].bg_color = bg;
        comp.damage.mark_row(y);
    }
}

fn get_box_glyphs(bt: BorderType) -> (char, char, char, char, char, char) {
    match bt {
        BorderType::Rounded => ('│', '─', '╭', '╮', '╰', '╯'),
        BorderType::Single => ('│', '─', '┌', '┐', '└', '┘'),
        BorderType::Heavy => ('┃', '━', '┏', '┓', '┗', '┛'),
        BorderType::Double => ('║', '═', '╔', '╗', '╚', '╝'),
        BorderType::Ascii => ('|', '-', '+', '+', '+', '+'),
        BorderType::None => (' ', ' ', ' ', ' ', ' ', ' '),
    }
}
```

---

## 7. Interactive Border Dragging & Hit-Testing

When user clicks on a split border:
```rust
impl Session {
    /// Hit-test mouse coordinates against all active pane borders
    pub fn is_on_border(&self, host_x: u16, host_y: u16) -> Option<BorderHit> {
        let active_tab = &self.tabs[self.active_tab_idx];
        for pane in active_tab.panes.values() {
            let right_border = pane.viewport.x + pane.viewport.width;
            let bottom_border = pane.viewport.y + pane.viewport.height;

            if host_x == right_border && host_y >= pane.viewport.y && host_y < bottom_border {
                return Some(BorderHit::VerticalSplit(pane.id));
            }
            if host_y == bottom_border && host_x >= pane.viewport.x && host_x < right_border {
                return Some(BorderHit::HorizontalSplit(pane.id));
            }
        }
        None
    }
}
```

---

## 8. Summary

| Feature | Classic tmux | Our Data-First Architecture |
| :--- | :--- | :--- |
| **Borders** | Rigid 1-column single/double lines | Single, Double, Rounded, Heavy, Ascii, or None |
| **Inner Padding** | ❌ None (text touches border) | ✅ Configurable `Insets` (e.g. 1 space left/right padding) |
| **Outer Margins / Gaps**| ❌ Unsupported | ✅ Configurable `Insets` (i3-gaps style window separation) |
| **PTY Size Isolation** | Fixed | Accurately calculates $W_{\text{content}} = W_{\text{outer}} - \text{margin} - \text{border} - \text{padding}$ |
| **Resize Dragging** | Mouse drag on 1-col border | Clean hit-testing over border cells |
