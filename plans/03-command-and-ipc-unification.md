# Plan 03: Command & IPC Surface Unification

## Problem Today

User actions and IPC control commands duplicate orchestration logic across `src/mux/input.rs`, `src/mux/ipc.rs`, and `src/mux/session.rs`:

1. **Duplicated PTY Split Logic**:
   - `input.rs::spawn_split` and `ipc.rs::cmd_split_pane` duplicate: sizing via `active_pane_size()` -> `axis.second_pane_size(...)`, resolving `active_pane_cwd()`, `open_pty`, `spawn_login_shell`, and calling `self.split_pane(...)`.
2. **Parallel Action Execution (`Action` vs `ControlCommand`)**:
   - Operations like new tab, rename tab, select tab, close tab, close pane, choose-tree, split pane, swap, and flip exist in `input.rs::execute_action` and again in `ipc.rs::dispatch_command`, sometimes with subtle side-effect drift (e.g. `needs_render` / `tab_bar.mark_dirty()` / `close_switcher()`).
3. **Asymmetric Feature Surface**:
   - `set-theme` and `focus <query>` are only wired through `ControlCommand`, while `ToggleZoom` and `ResizePane` are only wired through `Action`.

---

## Proposed Design

### 1. Move All Mutating Operations onto `Session` Once
- Extract `Session::spawn_split(&mut self, axis: SplitAxis) -> io::Result<u32>` so both `input.rs` and `ipc.rs` call the exact same path (IPC only maps the returned `u32` / `io::Error` to JSON).
- Audit every shared command (`rename_tab`, `select_tab_by_id` vs `switch_tab`, `close_pane`, `stash_pane`, `restore_pane`) so invariants (`tab_bar.mark_dirty()`, `update_window_title()`, `needs_render`) live strictly on `Session` methods rather than caller wrappers.

### 2. Optional Unified `MuxCommand` Layer (for Shared Keybind + IPC Dispatch)
- Define a `MuxCommand` (or share variants cleanly between `Action` and `ControlCommand`) if you want any IPC command to be bindable in `keybinds.toml` and vice versa:
  - Keep read-only JSON queries (`list-tabs`, `list-tree`, `list-panes`, `list-stashed`, `session`) in `ipc.rs`.
  - Keep local keystroke-only actions (`SendLiteral`, `PasteBuffer`, `EnterCopyMode`) in `input.rs`.
  - Share structural workspace mutations (`Split`, `NewTab`, `RenameTab`, `CloseTab`, `ClosePane`, `StashPane`, `UnstashPane`, `Focus`, `SwitchTab`, `Resize`, `Zoom`, `FlipSplit`, `SwapPane`, `SetTheme`) through one `Session::apply_command` entry point.

---

## Verification Checklist
- `open_pty` + `spawn_login_shell` for splits appears in **one** function (`Session::spawn_split`).
- `cargo test` passes including all `ipc` and `session_tests` cases.
