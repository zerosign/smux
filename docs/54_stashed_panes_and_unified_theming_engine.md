# Document 54: Stashed Panes Architecture and Unified Theming Engine

> **Objective**: Non-static tiling layout management through a session-wide background stash pool and an extensible theme palette with auto-detection for Foot light/dark modes.

---

## 1. Stashed Panes: The Terminal Scratchpad

In modern developer workflows with AI agents (`antigravity`), long builds, and servers, tiling layouts should not be rigidly locked. `smux` introduces a session-wide **Stash Pool** (`HashMap<u32, StashedPane>`):

1. **Stash Action (`Ctrl+B s` / `smux hide-pane`)**:
   - The active pane is collapsed out of the visible BSP tree. Sibling panes expand dynamically and receive `SIGWINCH`.
   - The pane is moved into the background stash pool, recording its `origin_tab_id` and `origin_axis`.
   - **PTY Non-Blocking Invariant**: The PTY master remains registered in `calloop`. Background processes continue ingesting into virtual ring buffers without blocking.
2. **Interactive Summoning (`Ctrl+B w`)**:
   - The `choose_tree` modal renders an extra `── Stashed Panes [N] ──` section displaying process name, dimensions, and parked duration.
   - Selecting a stashed pane and pressing `Enter` summons it back into the active tab as a split along its original orientation, or as a new tab if space is constrained.
3. **Dynamic Split Axis Inversion (`Ctrl+B Space`)**:
   - Flips any active split between Horizontal and Vertical in $O(1)$ without scrambling the rest of the tab.
4. **Sibling Swapping (`Ctrl+B {` / `Ctrl+B }`)**:
   - Inverts the order of sibling panes in $O(1)$.

---

## 2. Centralized Theming Engine (`src/theme.rs`)

Decouples hardcoded RGBA constants into a unified `Theme` struct:
- Presets: `light`, `tokyo-night`, `catppuccin`, `gruvbox`, `nord`, and `ansi`.
- Auto-detection: Inspects `~/.config/foot/foot.ini` on startup (`initial-color-theme=light`) or `~/.config/smux/smux.toml`.
- Live runtime switching via `smux set-theme <NAME>`.
