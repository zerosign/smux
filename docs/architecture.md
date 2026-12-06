# Architecture & Ownership

## 1. Design Principles

- **Single-threaded reactor (`calloop`)**: One event loop drives host stdin, PTY masters, `pidfd` child exit watches, the paste retry timer, `SIGWINCH`/`SIGCHLD`, and the Unix IPC listener — zero mutexes and zero background threads.
- **Parse, Don't Validate**: Protocols and configs are parsed once at the boundary into typed values (`ControlCommand::parse`, `KvHeader::parse`, `expand_key_seq`, `CopyInput`, `SwitcherInput`).
- **Latch, Never Queue**: Frame-coalesced state (`DamageTracker`, `SixelState`, `bell_latched`, `tab_bar` dirty flags) uses O(1) latches and `note_*` / `take_*` transitions rather than unbounded queues.
- **Data-oriented hot path**: Fixed-size `TerminalCell` grids, `memfd`-backed scrollback rings (`Buffer`), and reusable read/output buffers keep the PTY/VTE/render loop effectively allocation-free.

## 2. Module Layout (`smux/src/`)

| Domain | Modules | Responsibility |
| :--- | :--- | :--- |
| `parser/` | `mod.rs`, `params.rs`, `scan.rs` | SIMD ASCII run scanner + VT/CSI/OSC/DCS/APC state machine |
| `vte/` | `mod.rs`, `modes.rs`, `screen.rs`, `sgr.rs`, `extras.rs`, `host.rs`, `dcs_apc.rs`, `sixel.rs`, `graphics.rs` | Terminal grid, primary/alt screens, modes, Sixel/Kitty ledgers, host event bridge |
| `term/` | `cell.rs`, `cursor.rs`, `pen.rs`, `ring.rs` | `TerminalCell` layout, wide-char pair helpers, cursor/pen diff state, `memfd` scrollback `Buffer` |
| `layout/` | `bsp.rs`, `geom.rs` | Index-based `BspArena`, split ratios, dividers, `Rect`/`CellSize`/`ColSpan`/`RowFlow` algebra |
| `ui/` | `compositor.rs`, `simd.rs`, `sink.rs`, `scheduler.rs`, `tabbar.rs`, `switcher.rs`, `theme.rs` | Double-buffered `Compositor`, AVX2/SSE2 cell diff, `Display` output sink, `FrameScheduler`, chrome widgets |
| `input/` | `bindings.rs`, `mouse.rs`, `copy_mode.rs`, `paste.rs`, `clipboard.rs` | Keybinding trie, SGR mouse parser, scrollback/copy mode, `Paste` framer+timer, `Clipboard` |
| `mux/` | `session.rs`, `workspace.rs`, `pty.rs`, `attention.rs`, `ipc.rs`, `osc_7501.rs`, `tree_event.rs` | `Session` orchestrator, `Workspace`/`Tab`/`Pane`, `PtySession`, attention routing, IPC |

## 3. Core Lifecycles

- **`Session` (`mux/session.rs`)**: Top-level coordinator bridging `workspace`, `display`, `compositor`, `interaction`, `paste`, `clipboard`, `scheduler`, and `calloop`.
- **`Workspace`, `Tab`, `Pane` (`mux/workspace.rs`)**: Owns `tabs`, `active_tab_idx`, monotonic `next_tab_id` / `next_pane_id`, `stashed`, and `pid_to_pane`. `Pane` owns `PtySession`, `Buffer`, `Viewport`, `PaneGrid`, `SmuxParser`, and `CopyModeState` (including mouse `begin_selection` / `extend_selection` / `finish_selection`).
- **`PtySession` (`mux/pty.rs`)**: Owns non-blocking PTY master fd, child PID, queued `pending_out` writes (`EAGAIN` backpressure), and foreground-child exit detection (`child_exited` resets TUI-scoped modes on `PaneGrid::on_child_exit`).
- **`Display` (`ui/sink.rs`)**: Owns `HostStdout`, `FrameBuffer`, `PhysicalCursor`, `Pen`, and outer-terminal mirrors (`osc9`, `pointer`), exposing `begin_frame`, `clear_screen`, `emit`, `set_title`, `set_progress`, `set_pointer`, and `flush`.
- **`InteractionMode` (`mux/session.rs`)**: Exclusive modal UI state (`Normal | RenamingTab(String) | Switcher(PaneSwitcher) | DraggingSplit(SplitDragState)`).
- **`HostInfo` (`mux/session.rs`)**: Multiplexer `pid`, parent `terminal_pid`, controlling `tty`, and `sock_path`.
- **`Paste` (`input/paste.rs`) & `Clipboard` (`input/clipboard.rs`)**: `Paste` pairs `PasteFramer` (DEC 2004 framing) with `PasteFlush` (25 ms `timerfd`); `Clipboard` owns the internal copy buffer, `wl-copy` fallback, and OSC 52 generation.
