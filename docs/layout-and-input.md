# Layout Geometry & Input Subsystems

## 1. BSP Tree & Geometry (`layout/`)

- **`BspArena` (`layout/bsp.rs`)**: Arena-allocated binary space partition tree with `SplitAxis` (`Horizontal | Vertical`), permille `SplitRatio`, min-size clamping, `toggle_split_axis`, `swap_sibling_panes`, `resize_pane`, divider hit-testing (`find_divider_at`), and `for_each_divider`. Workspace splits from both keybindings and IPC go through `Session::spawn_split` (`mux/session.rs`) so sizing, CWD inheritance, and PTY spawn invariants live in one place.
- **`geom.rs`**: Unit-typed cell/pixel primitives (`CellSize`, `CellPx`, `ColSpan`, `RowFlow`, `ScreenLayout`, `order_grid_points`) shared across `TabBar`, `PaneSwitcher`, and `Pane` selection without ad-hoc pixel/cell arithmetic.

## 2. Input Subsystems (`input/`)

- **Configuration (`config.rs`) & Keybindings (`bindings.rs`)**: `Config::load` resolves XDG `smux.toml` (with `keybinds.toml` layering) into theme, UI, performance, `[features]` (`FeaturePolicy`), and keybinding settings; `ConfigWatcher` watches config directories (and resolved symlink targets) via non-blocking `inotify` on `calloop` for lock-free live hot-reload (`Config::try_load` -> `Session::apply_config`, keeping the prior valid config on TOML syntax errors); sequence-trie `KeyEngine` translates key tokens into `Action` values and replays unmatched prefix sequences cleanly.
- **Mouse (`mouse.rs`)**: SGR mouse parser (`MouseEvent` with `shift` flag; gated by `feature = "mouse"` and `FeaturePolicy::mouse`). `Shift+Mouse` bypasses child mouse reporting for host selection/scrolling; split divider drags update `SplitRatio` live via `InteractionMode::DraggingSplit`.
- **Copy Mode & Selection (`copy_mode.rs`, `workspace.rs`)**:
  - `CopyModeState` holds scrollback cursor, `scroll_offset`, `selection_anchor`, and `/` search state (honoring `FeaturePolicy::copy_mode`).
  - Mouse selection uses a unified lifecycle on `Pane` (`begin_selection` -> `extend_selection` -> `finish_selection` -> `Session::copy_to_clipboard`).
- **Bracketed Paste (`paste.rs`)**: `Paste` combines `PasteFramer` (zero-copy fast path for normal keys, span-annotated DEC 2004 framing across split reads; honors `FeaturePolicy::bracketed_paste`) with `PasteFlush` (25 ms `timerfd` retrying non-blocking PTY `Pending` writes).
- **Clipboard (`clipboard.rs`)**: `Clipboard` stores the internal copy buffer, invokes `wl-copy` when available, and formats OSC 52 sequences.
