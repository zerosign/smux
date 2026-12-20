# Terminal Protocols & Attention

## 1. Host Policy: foot-first & Single Binary

- `smux` targets **foot** as its primary host terminal: host-facing sequences are emitted when foot consumes them natively or when `smux` surfaces them in its own UI (badges, switcher, copy mode, IPC).
- `smux` is a **clientless single binary** — the control plane uses one-shot line-delimited JSON commands rather than persistent streaming subscriptions.

## 2. Protocol Coverage

| Protocol | Handling | Notes |
| :--- | :--- | :--- |
| **OSC 0 / 2** (title) | Full | Stored per pane; drives outer window title (`smux: <title> (<tty>)`) and notification attribution |
| **OSC 7** (cwd) | Full | `Workspace::active_pane_cwd()` prefers OSC 7, falling back to `/proc/<pid>/cwd` |
| **OSC 8** (hyperlinks) | Full | Stored in `CellExtras`; emitted per damaged cell during SIMD render |
| **OSC 9;4;…** (progress) | Full | Mirrored to host via `Display::set_progress` (change-only, cleared on focus switch) |
| **OSC 9 / 99 / 777** (notify) | Full | Routed through `mux/attention.rs` with pane attribution and control-char sanitization |
| **OSC 10 / 11 `?`** (colors) | Full | Non-blocking RGB query replies |
| **OSC 22** (pointer shape) | Full | Mirrored to host via `Display::set_pointer` |
| **OSC 52** (clipboard) | Outbound | Copy mode / mouse selection emits OSC 52 + `wl-copy`; child OSC 52 queries return empty |
| **OSC 7501** (program status) | Partial | Parsed into `ProgramStatus`; drives tab-bar badges, switcher labels, and IPC |
| **OSC 133** (semantic prompt) | Ingest | Recorded in `HostBridge` |
| **DCS Sixel** | Full | `SixelState` overlay extent tracking + damage-driven erase lifecycle |
| **DCS XTGETTCAP / CSI 6n** | Full | Immediate capability and cursor-position replies |
| **APC Kitty graphics** | Gated | `GraphicsState` slot ledger; forwarded only when host supports Kitty graphics |

## 3. Attention Routing (`mux/attention.rs`)

- **Coordinator (`Attention`)**: Owns cross-frame watch history (`prev_active_key`) and runtime attention policy (`BellMode`, `notifications`, `osc_7501`).
- **Derivation (`Attention::pane`, `Attention::tabs`, `Attention::tab_badges`)**: Combines `bell_latched` and `ProgramStatus` into `Option<Urgency>` for IPC `list-tree` and maps down to `Option<char>` badges for `TabBar::note_badges` so `ui/` never depends on `mux/`.
- **Egress (`Attention::flush`)**:
  - **Visible pane**: forwards raw `BEL` when `BellMode::Watch` is active and continuously watched; silently clears `bell_latched` on the frame focus arrives.
  - **Hidden panes**: emits attributed OSC 777 notifications (`tab N · <title|proc>`) and preserves `bell_latched` for tab badges.
  - **Stashed panes**: emits attributed notifications (`stashed #id · <title|proc>`) and consumes bell latches.

## 4. Wide-Character & Mode Reset Invariants

- Wide characters occupy a primary cell + continuation spacer; `pair_start_at` and `pair_closed_cols` (`term/cell.rs`) keep edits, `DCH`/`ECH`/`EL`/`ED`, and text selection pair-atomic.
- `vte/modes.rs` partitions `MODE_SPECS` into `ModeScope::Session` vs `ModeScope::ForegroundChild`; when a child process exits, `PaneGrid::on_child_exit` resets leaked TUI modes (alt screen, mouse tracking, bracketed paste, focus reporting, sync output) while preserving session modes.
