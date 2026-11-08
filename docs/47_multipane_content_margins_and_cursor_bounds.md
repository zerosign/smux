# 47. Multi-Pane Border Margin Containment: Resolving PTY Size Mismatch and Cursor Overflow

## 1. Issue Summary & Visual Artifact

When multiple panes were created via vertical or horizontal splits (`Ctrl+b %` or `Ctrl+b "`), entering commands or pressing Enter down to the bottom of a pane caused the shell prompt and cursor to penetrate the bottom border line (`└────────┘`), overwriting the border margin and occasionally spilling into the tab bar row (as captured in the user screenshot).

---

## 2. Root Cause Analysis

### 2.1 The Geometric Size Discrepancy

When rendering multi-pane layouts, [`smux/src/compositor.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/compositor.rs) draws a 4-sided box border around each pane:
- Top border at `y`
- Bottom border at `y + height - 1`
- Left border at `x`
- Right border at `x + width - 1`

Inside [`smux/src/session.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs), the content rendering origin and dimensions were inset:
```rust
inner_x = pane.viewport.x + 1;
inner_y = pane.viewport.y + 1;
inner_w = pane.viewport.width - 2;
inner_h = pane.viewport.height - 2;
```

**The Flaw**:
While the visible viewport was reduced to `(width - 2, height - 2)`, the child process PTY and [`PaneGrid`](file:///home/zerosign/Repositories/devtool/console/smux/src/vte_handler.rs) were initialized and resized to the **full outer viewport dimensions**:
```rust
// session.rs (Previous)
pane.grid.resize(pane.viewport.width as usize, pane.viewport.height as usize);
let child_ws = nix::pty::Winsize {
    ws_row: pane.viewport.height,
    ws_col: pane.viewport.width,
    ...
};
unsafe { tiocswinsz(pane.pty_master.as_raw_fd(), &child_ws); }
```

### 2.2 Cascading Failure Effects
1. **Shell Buffer Overshoot**:
   The child shell (`fish`, `bash`, `zsh`) was informed via `TIOCSWINSZ` that it had `pane.viewport.height` (e.g. 40) rows. Consequently, the shell only scrolled when its cursor reached row index 39.
2. **Border Row Collision**:
   Row 38 in the child grid was rendered at `inner_y + 38 = (y + 1) + 38 = y + 39`, which is the exact row of the bottom border line. The prompt text overwrote the border glyphs `───`.
3. **Cursor Spillover**:
   The physical cursor calculation computed:
   $$\text{cursor\_row} = \text{base\_y} + \text{grid.cursor\_row} = (y + 1) + 39 = y + 40$$
   This placed the physical cursor on row $y + 40$ (the tab bar row or outside the pane boundary), visually bypassing the bottom border margin completely.

---

## 3. Architectural Resolution

### 3.1 Synchronized Content Dimension Helpers (`content_size` & `content_origin`)

In [`smux/src/session.rs`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs), helper methods were added to [`Pane`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs#L24):

```rust
impl Pane {
    #[inline(always)]
    pub fn content_size(&self, is_single_pane: bool) -> (u16, u16) {
        if is_single_pane {
            (self.viewport.width.max(1), self.viewport.height.max(1))
        } else {
            (
                self.viewport.width.saturating_sub(2).max(1),
                self.viewport.height.saturating_sub(2).max(1),
            )
        }
    }

    #[inline(always)]
    pub fn content_origin(&self, is_single_pane: bool) -> (u16, u16) {
        if is_single_pane {
            (self.viewport.x, self.viewport.y)
        } else {
            (self.viewport.x + 1, self.viewport.y + 1)
        }
    }
}
```

### 3.2 Unified Layout & PTY Notification (`apply_layout_and_notify_children`)

A centralized layout propagation method was added to [`Tab`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs#L128):

```rust
pub fn apply_layout_and_notify_children(&mut self) {
    self.sync_viewports();
    let is_single = self.panes.len() <= 1 || self.zoomed_pane.is_some();
    for pane in self.panes.values_mut() {
        let (cw, ch) = pane.content_size(is_single);
        pane.grid.resize(cw as usize, ch as usize);
        pane.viewport.damage.mark_all(ch as usize);
        let child_ws = nix::pty::Winsize {
            ws_row: ch,
            ws_col: cw,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            let _ = tiocswinsz(pane.pty_master.as_raw_fd(), &child_ws);
        }
    }
}
```

This method is called across all layout-altering transitions:
- `split_active_pane`
- `handle_resize` (host window SIGWINCH)
- `toggle_zoom_active_pane` (zoom / unzoom)
- `close_pane_and_check_exit` (pane termination)
- `add_pane`

### 3.3 Strict Cursor Containment Clamping

In [`Session::render_frame()`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs#L809), cursor positioning clamps to `max_c = cw - 1` and `max_r = ch - 1`:

```rust
let (base_x, base_y) = pane.content_origin(is_single_pane);
let (cw, ch) = pane.content_size(is_single_pane);
let max_c = cw.saturating_sub(1);
let max_r = ch.saturating_sub(1);

(
    (base_x + (pane.grid.cursor_col as u16).min(max_c)).min(self.screen_cols.saturating_sub(1)),
    (base_y + (pane.grid.cursor_row as u16).min(max_r)).min(self.screen_rows.saturating_sub(1)),
    pane.grid.cursor_style,
)
```

At maximum row offset, $\text{base\_y} + \text{max\_r} = (y + 1) + (h - 3) = y + h - 2$, which is guaranteed to be strictly above the bottom border row ($y + h - 1$). The shell naturally scrolls within its inner boundary without ever overwriting the border.

---

## 4. Verification

- Added automated unit test [`test_multipane_content_margins_and_cursor_bounds`](file:///home/zerosign/Repositories/devtool/console/smux/src/session.rs#L1318).
- Verified that all 23 unit tests pass cleanly:
  ```text
  test session::tests::test_multipane_content_margins_and_cursor_bounds ... ok
  test result: ok. 23 passed; 0 failed; 0 ignored; finished in 0.00s
  ```
- Binaries rebuilt in release (`smux/target/release/smux`) and profiling (`smux/target/profiling/smux`).
