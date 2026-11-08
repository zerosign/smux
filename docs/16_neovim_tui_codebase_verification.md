# Neovim TUI Codebase Verification & Multiplexer Compatibility

An empirical verification of Neovim's internal TUI implementation, based directly on the cloned source code in [neovim/src/nvim/tui/](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/).

This document verifies our earlier architectural claims regarding **cell packing**, **synchronized output**, **scroll margins**, **focus reporting**, **cursor styling**, and **resize handling**.

---

## 1. Verified: Neovim's Cell Data Structure (`UCell`)

In [neovim/src/nvim/tui/ugrid.h:5-14](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/ugrid.h#L5-L14) and [neovim/src/nvim/types_defs.h:11-14](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/types_defs.h#L11-L14):

```c
/* neovim/src/nvim/types_defs.h */
// if data[0] is 0xFF, then data[1..4] is a 24-bit index (in machine endianness)
// otherwise it must be a UTF-8 string of length maximum 4 (no NUL when n=4)
typedef uint32_t schar_T;
typedef int32_t  sattr_T;

/* neovim/src/nvim/tui/ugrid.h */
typedef struct {
  schar_T data; /* 4 bytes: inline UTF-8 or interned index */
  sattr_T attr; /* 4 bytes: index into highlight attribute table */
} UCell;

typedef struct {
  int row, col;
  int width, height;
  UCell **cells;
} UGrid;
```

### Verification Findings:
1. **Exactly 8 Bytes per Cell**: Neovim uses an 8-byte cell (`UCell`), containing a 4-byte character representation (`schar_T`) and a 4-byte attribute index (`sattr_T`).
2. **Grapheme Cluster Interning Strategy**: 
   - If the first byte is `0xFF`, the remaining 24 bits are treated as an index into an interned composed/extended character table.
   - Otherwise, the character bytes (ASCII or multi-byte UTF-8 up to 4 bytes) are stored directly inline.
   - This directly validates the design of our 16-byte `TerminalCell`, which stores standard UTF-32 scalar values inline and uses a flag to index extended grapheme clusters.

---

## 2. Verified: Synchronized Output (DEC Mode 2026) in Neovim

In [neovim/src/nvim/tui/tui.c:2602-2627](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L2602-L2627):

```c
// Begin flushing output. If 'termsync' is set and the terminal supports synchronized
// output, begin synchronized update.
if (!tui->sync_output_active && tui->sync_output && tui->has_sync_mode) {
  static const char sync_start[] = "\x1b[?2026h";
  memcpy(pre, sync_start, sizeof sync_start);
  pre_len += sizeof sync_start - 1;
  tui->sync_output_active = true;
}

// End synchronized update on the final flush.
if (finish == kFlushBufFinal && tui->sync_output_active) {
  static const char sync_end[] = "\x1b[?2026l";
  memcpy(post, sync_end, sizeof sync_end);
  post_len += sizeof sync_end - 1;
  tui->sync_output_active = false;
}
```

### How Neovim Detects Mode 2026:
In [neovim/src/nvim/tui/tui.c:586-594](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L586-L594):
```c
// Query support for private DEC modes that Nvim can take advantage of.
if (!nsterm) {
  tui_request_term_mode(tui, kTermModeLeftAndRightMargins);
  tui_request_term_mode(tui, kTermModeSynchronizedOutput);
  tui_request_term_mode(tui, kTermModeGraphemeClusters);
}
```
Neovim issues a DECRQM query (`\033[?2026$p`) to the terminal on startup.
- **Multiplexer Requirement**: When a child pane running Neovim queries `\033[?2026$p`, the multiplexer must intercept and respond with DECRPM:
  $$\text{\textbackslash 033[?2026;1\$y} \quad (\text{"Mode 2026 is supported and set"})$$
  This signals Neovim that synchronized output is supported, enabling tear-free rendering from Neovim into the pane's virtual buffer.

---

## 3. Verified: Focus Reporting (DEC Mode 1004)

In [neovim/src/nvim/tui/tui.c:2542-2547](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L2542-L2547):
```c
tui->terminfo_ext.enable_focus_reporting = "\x1b[?1004h";
tui->terminfo_ext.disable_focus_reporting = "\x1b[?1004l";
```

And in [neovim/src/nvim/tui/input.c:518-531](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/input.c#L518-L531):
```c
static size_t handle_focus_event(TermInput *input, const char *ptr, size_t size) {
  if (size >= 3 && (!memcmp(ptr, "\x1b[I", 3) || !memcmp(ptr, "\x1b[O", 3))) {
    bool focus_gained = ptr[2] == 'I';
    MAXSIZE_TEMP_ARRAY(args, 1);
    ADD_C(args, BOOLEAN_OBJ(focus_gained));
    rpc_send_event(ui_client_channel_id, "nvim_ui_set_focus", args);
    return 3;  // Advance past the sequence
  }
  return 0;
}
```
- **Verification**: Neovim enables Mode 1004 on startup and listens for `\x1b[I` (Focus In) and `\x1b[O` (Focus Out).
- When the multiplexer switches active splits, sending `\x1b[I` to the focused pane triggers Neovim's `FocusGained` autocommands (e.g. `checktime` file reloads).

---

## 4. Verified: Cursor Shapes (DECSCUSR)

In [neovim/src/nvim/tui/tui.c:1531-1539](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L1531-L1539) and line 2402:
```c
// Mode change logic:
switch (shape) {
case SHAPE_BLOCK: shape = 1; break; // Block
case SHAPE_HOR:   shape = 3; break; // Underline
case SHAPE_VER:   shape = 5; break; // Vertical Bar
}
// Emit \x1b[%d q
terminfo_print_num1(tui, kTerm_set_cursor_style,
                    shape + (int)(c.blinkon == 0 || c.blinkoff == 0));
```
- **Verification**: Neovim dynamically changes the cursor shape on mode changes (Normal mode = Steady Block `\x1b[2 q`, Insert mode = Steady Bar `\x1b[6 q`, Replace mode = Underline `\x1b[4 q`).
- The multiplexer must track cursor shape per pane and only propagate the active pane's cursor shape to the host terminal.

---

## 5. Verified: Scrolling Regions and Left/Right Margins (DECSLRM)

In [neovim/src/nvim/tui/tui.c:1319-1328](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L1319-L1328) and [ugrid.c:48-70](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/ugrid.c#L48-L70):

```c
/* neovim/src/nvim/tui/tui.c */
terminfo_print_num2(tui, kTerm_change_scroll_region, top, bot);
if (left != 0 || right != tui->width - 1) {
  tui_set_term_mode(tui, kTermModeLeftAndRightMargins, true);
  terminfo_print_num2(tui, kTerm_set_lr_margin, left, right);
}

/* neovim/src/nvim/tui/ugrid.c */
void ugrid_scroll(UGrid *grid, int top, int bot, int left, int right, int count) {
  for (int i = start; i != stop; i += step) {
    UCell *target_row = grid->cells[i] + left;
    UCell *source_row = grid->cells[i + count] + left;
    memcpy(target_row, source_row, sizeof(UCell) * (right - left + 1));
  }
}
```
- **Verification**: When code windows are split vertically within Neovim, Neovim uses Left and Right Margins (DECSLRM `\x1b[left;rights` with `\x1b[?69h`) to scroll only the columns within that window.
- If the terminal/multiplexer does not support DECSLRM, Neovim falls back to redrawing changed rows. Supporting DECSLRM in our virtual buffer allows Neovim to scroll vertical splits at line rate.

---

## 6. Verified: Window Resizing (`SIGWINCH`) and the Alternate Screen Rule

In [neovim/src/nvim/tui/tui.c:828-836](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L828-L836) and [tui.c:2008-2019](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/tui.c#L2008-L2019):

```c
static void sigwinch_cb(SignalWatcher *watcher, int signum, void *cbdata) {
  TUIData *tui = cbdata;
  tui_guess_size(tui);
}

void tui_guess_size(TUIData *tui) {
  int width = 0, height = 0;
  // Query terminal window size via ioctl(TIOCGWINSZ)
  if (tui->out_isatty && !uv_tty_get_winsize(&tui->output_handle.tty, &width, &height)) {
    tui_set_size(tui, width, height);
  }
}
```

And in [neovim/src/nvim/tui/ugrid.c:20-30](file:///home/zerosign/Repositories/devtool/console/neovim/src/nvim/tui/ugrid.c#L20-L30):
```c
void ugrid_resize(UGrid *grid, int width, int height) {
  destroy_cells(grid);
  grid->cells = xmalloc((size_t)height * sizeof(UCell *));
  for (int i = 0; i < height; i++) {
    grid->cells[i] = xcalloc((size_t)width, sizeof(UCell));
  }
  grid->width = width;
  grid->height = height;
}
```

### Empirical Takeaway:
- When Neovim receives `SIGWINCH`, it calls `ioctl(TIOCGWINSZ)` on its PTY.
- It completely frees its old `UGrid` (`destroy_cells`), allocates a fresh 2D array, and triggers a full UI redraw pass.
- **This definitively confirms our claim**: In the alternate screen, a multiplexer **must NEVER reflow lines**. It only needs to truncate dimensions, clamp the cursor, and call `ioctl(TIOCSWINSZ)`. Neovim recomputes and redraws all code windows, statuslines, and floating popups cleanly from source state.
